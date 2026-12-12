//! The window: toolbar, thumbnails, page view and the state behind them.

use std::ops::{Range, RangeInclusive};
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::sync::mpsc::TryRecvError;
use std::time::{Duration, Instant};

use eframe::egui::{
    self, Align, Align2, Color32, Context, CursorIcon, FontId, Id, Key, Layout, Modifiers, Panel,
    Pos2, Rect, RichText, ScrollArea, Sense, Stroke, StrokeKind, TextEdit, TextureHandle,
    TextureOptions, Ui, Vec2, pos2, vec2,
};

use crate::associate;
use crate::document::{Event, Job, KEEP_AROUND, NIGHT_PAPER, Source, Worker};
use crate::links::{Link, OutlineEntry, Target};
use crate::print;
use crate::text::{PageText, fold_query, rotate_pos, rotate_rect, rotate_size, unrotate_pos};

/// Screen points per PDF point at 100 %: a PDF point is 1/72 inch, a screen
/// point 1/96 inch.
const BASE_SCALE: f32 = 96.0 / 72.0;
const MIN_ZOOM: f32 = 0.1;
const MAX_ZOOM: f32 = 8.0;
/// "Automatic" fits the width but does not enlarge past this.
const MAX_AUTO_ZOOM: f32 = 1.25;
const ZOOM_PRESETS: [f32; 8] = [0.5, 0.75, 1.0, 1.25, 1.5, 2.0, 3.0, 4.0];

const MARGIN: f32 = 12.0;
const PAGE_GAP: f32 = 12.0;
/// A rendered page is capped at this many pixels; beyond, it is enlarged.
const MAX_PAGE_PIXELS: f32 = 20_000_000.0;
/// Pages are rendered again only once the zoom has stopped changing.
const ZOOM_SETTLE: Duration = Duration::from_millis(150);

const THUMB_WIDTH: f32 = 120.0;
const THUMB_HEIGHT: f32 = 170.0;
const THUMB_ROW: f32 = THUMB_HEIGHT + 26.0;
const THUMBS_KEPT_AROUND: usize = 30;

const OUTLINE_WIDTH: f32 = 260.0;
/// Width the search needs at the least: its two buttons, its count and a
/// field narrowed to `SEARCH_FIELD.min`.
const SEARCH_ROOM: f32 = 400.0;
/// The search field takes what the row leaves it, within these widths.
const SEARCH_FIELD: egui::Rangef = egui::Rangef {
    min: 110.0,
    max: 190.0,
};

const ERROR_SHOWN_FOR: Duration = Duration::from_secs(6);
const NOTICE_SHOWN_FOR: Duration = Duration::from_secs(12);
const ERROR_COLOR: Color32 = Color32::from_rgb(180, 35, 24);
const NOTICE_COLOR: Color32 = Color32::from_rgb(28, 92, 160);
const KEY_SCROLL: f32 = 60.0;
/// Fastest scroll, per frame, while a selection is dragged past an edge.
const DRAG_SCROLL: f32 = 40.0;

const MATCH_COLOR: Color32 = Color32::from_rgba_premultiplied(120, 105, 0, 90);
const CURRENT_MATCH_COLOR: Color32 = Color32::from_rgba_premultiplied(150, 70, 0, 130);
const SELECTION_COLOR: Color32 = Color32::from_rgba_premultiplied(0, 55, 110, 90);

pub struct App {
    loading: Option<Loading>,
    doc: Option<Doc>,
    password: Option<PasswordPrompt>,
    error: Option<(String, Instant)>,
    /// Something to tell the reader that is not a failure.
    notice: Option<(String, Instant)>,
    /// Whether PDF files are offered this program.
    associated: bool,
    /// Dark interface, and pages light on dark.
    night: bool,
    focus_search: bool,
}

/// Under which name the night mode is remembered between runs.
const NIGHT_KEY: &str = "night";

fn stored_night(storage: Option<&dyn eframe::Storage>) -> bool {
    storage
        .and_then(|storage| storage.get_string(NIGHT_KEY))
        .is_some_and(|night| night == "true")
}

/// A document whose worker has not answered yet.
struct Loading {
    name: String,
    worker: Worker,
    with_password: bool,
}

struct PasswordPrompt {
    name: String,
    data: Arc<Vec<u8>>,
    input: String,
    wrong: bool,
}

#[derive(Clone, Copy, PartialEq)]
enum Zoom {
    Auto,
    FitWidth,
    FitPage,
    /// 1.0 is 100 %.
    Factor(f32),
}

enum Goto {
    Page(usize),
    /// A point of a page, in points of the unrotated page.
    Place(usize, Pos2),
    /// Index into `Search::matches`.
    Match(usize),
}

#[derive(Default)]
struct PageSlot {
    texture: Option<PageTexture>,
    /// Scale (as bits), rotation and night colours of the render in progress.
    pending: Option<(u32, u8, bool)>,
    failed: bool,
}

struct PageTexture {
    handle: TextureHandle,
    scale: f32,
    turns: u8,
    night: bool,
}

#[derive(Default)]
struct ThumbSlot {
    texture: Option<TextureHandle>,
    requested: bool,
}

enum TextSlot {
    Missing,
    Requested,
    Ready(PageText),
}

struct Match {
    page: usize,
    range: Range<usize>,
}

#[derive(Default)]
struct Search {
    query: String,
    /// `query` in the form text is compared in.
    needle: Vec<char>,
    /// Sorted by page, then by position in the page.
    matches: Vec<Match>,
    current: Option<usize>,
}

/// Characters selected with the mouse, on one page or across several.
struct Selection {
    /// Page and character where the drag started.
    anchor: (usize, usize),
    /// Page and character the pointer is at.
    focus: (usize, usize),
}

impl Selection {
    fn pages(&self) -> RangeInclusive<usize> {
        self.anchor.0.min(self.focus.0)..=self.anchor.0.max(self.focus.0)
    }

    /// The selected characters of `page`, which has `len` of them.
    fn range_in(&self, page: usize, len: usize) -> Option<Range<usize>> {
        let (first, last) = (self.anchor.min(self.focus), self.anchor.max(self.focus));
        if !self.pages().contains(&page) {
            return None;
        }
        let start = if page == first.0 { first.1 } else { 0 };
        let end = if page == last.0 { (last.1 + 1).min(len) } else { len };
        (start < end).then_some(start..end)
    }
}

struct Doc {
    worker: Worker,
    /// Name of the file.
    name: String,
    /// In points, before rotation by the user.
    page_sizes: Vec<Vec2>,
    pages: Vec<PageSlot>,
    thumbnails: Vec<ThumbSlot>,
    texts: Vec<TextSlot>,
    /// Filled together with `texts`.
    links: Vec<Vec<Link>>,

    zoom: Zoom,
    turns: u8,
    /// Zoom factor and rotation the view was last laid out with.
    applied: Option<(f32, u8)>,
    generation: u64,
    changed_at: Instant,
    /// Point of the view, relative to its top left, that stays in place
    /// during the next zoom change.
    zoom_anchor: Option<Vec2>,

    offset: Vec2,
    view_rect: Rect,
    /// Scroll offset to apply on the next frame.
    jump: Option<Vec2>,
    goto: Option<Goto>,
    visible: Range<usize>,
    current_page: usize,
    page_input: String,

    show_thumbnails: bool,
    /// Table of contents of the document, and whether it is shown: it
    /// takes the place of the thumbnails.
    outline: Vec<OutlineEntry>,
    show_outline: bool,
    thumbs_visible: Range<usize>,
    thumbs_follow: bool,

    search: Search,
    selection: Option<Selection>,
    /// Where the pointer is while it drags a selection, on screen.
    drag_pointer: Option<Pos2>,
    /// Pages printed and pages to print, while the document is being printed.
    printing: Option<(usize, usize)>,
    /// Pages are shown light on dark.
    night: bool,
    worker_stopped: bool,
}

/// Where each page sits in the scrolled content, in screen points.
struct PageLayout {
    tops: Vec<f32>,
    bottoms: Vec<f32>,
    sizes: Vec<Vec2>,
    width: f32,
    height: f32,
}

impl PageLayout {
    fn new(page_sizes: &[Vec2], turns: u8, scale: f32) -> Self {
        let mut layout = Self {
            tops: Vec::with_capacity(page_sizes.len()),
            bottoms: Vec::with_capacity(page_sizes.len()),
            sizes: Vec::with_capacity(page_sizes.len()),
            width: 0.0,
            height: 0.0,
        };
        let mut y = MARGIN;
        for size in page_sizes {
            let size = rotate_size(*size, turns) * scale;
            layout.tops.push(y);
            layout.bottoms.push(y + size.y);
            layout.sizes.push(size);
            layout.width = layout.width.max(size.x);
            y += size.y + PAGE_GAP;
        }
        layout.width += 2.0 * MARGIN;
        layout.height = y - PAGE_GAP + MARGIN;
        layout
    }

    /// The page at height `y`, or the one just above a gap.
    fn page_at(&self, y: f32) -> usize {
        self.tops.partition_point(|top| *top <= y).saturating_sub(1)
    }

    /// Left edge of a page in content `content_width` wide: pages are centred.
    fn left(&self, index: usize, content_width: f32) -> f32 {
        (content_width - self.sizes[index].x) / 2.0
    }
}

impl App {
    pub fn new(cc: &eframe::CreationContext<'_>, file: Option<PathBuf>) -> Self {
        // Ctrl with + and - zoom the document here, not the whole interface.
        cc.egui_ctx.options_mut(|options| options.zoom_with_keyboard = false);
        let mut app = Self {
            loading: None,
            doc: None,
            password: None,
            error: None,
            notice: None,
            associated: associate::AVAILABLE && associate::is_registered(),
            night: false,
            focus_search: false,
        };
        app.set_night(stored_night(cc.storage), &cc.egui_ctx);
        if let Some(path) = file {
            app.open_path(path, &cc.egui_ctx);
        }
        app
    }

    fn open_path(&mut self, path: PathBuf, ctx: &Context) {
        let name = path
            .file_name()
            .unwrap_or(path.as_os_str())
            .to_string_lossy()
            .into_owned();
        self.password = None;
        self.loading = Some(Loading {
            name,
            worker: Worker::open(Source::File(path), String::new(), ctx.clone()),
            with_password: false,
        });
    }

    fn pick_file(&mut self, ctx: &Context, frame: &eframe::Frame) {
        let picked = rfd::FileDialog::new()
            .set_title("Ouvrir un PDF")
            .add_filter("Documents PDF", &["pdf"])
            .set_parent(frame)
            .pick_file();
        if let Some(path) = picked {
            self.open_path(path, ctx);
        }
    }

    fn show_error(&mut self, message: String) {
        self.error = Some((message, Instant::now()));
        self.notice = None;
    }

    fn show_notice(&mut self, message: &str) {
        self.notice = Some((message.to_owned(), Instant::now()));
        self.error = None;
    }

    /// Puts this program on the list of those Windows opens PDF files with,
    /// then shows where to make it the one used by default: Windows leaves
    /// that choice to the reader.
    fn associate(&mut self) {
        match associate::register() {
            Ok(()) => {
                self.associated = true;
                associate::choose_default();
                self.show_notice(
                    "Lecteur PDF est maintenant proposé pour les fichiers PDF. Dans les \
                     paramètres de Windows qui s'ouvrent, choisissez-le pour « .pdf ».",
                );
            }
            Err(reason) => self.show_error(format!("Association impossible : {reason}")),
        }
    }

    fn dissociate(&mut self) {
        match associate::unregister() {
            Ok(()) => {
                self.associated = false;
                self.show_notice("Lecteur PDF n'est plus proposé pour les fichiers PDF.");
            }
            Err(reason) => self.show_error(format!("Retrait impossible : {reason}")),
        }
    }

    /// Night mode: a dark interface whatever the system says, and pages
    /// light on dark. Without it the interface follows the system.
    fn set_night(&mut self, night: bool, ctx: &Context) {
        self.night = night;
        ctx.set_theme(if night {
            egui::ThemePreference::Dark
        } else {
            egui::ThemePreference::System
        });
        if let Some(doc) = &mut self.doc {
            doc.set_night(night);
        }
    }

    fn options_menu(&mut self, ui: &mut Ui) {
        let mut night = self.night;
        if ui
            .checkbox(&mut night, "Mode nuit")
            .on_hover_text("Interface sombre et pages en clair sur fond foncé")
            .changed()
        {
            self.set_night(night, ui.ctx());
        }
        if !associate::AVAILABLE {
            return;
        }
        ui.separator();
        if !self.associated {
            if ui.button("Associer les fichiers PDF à ce lecteur").clicked() {
                self.associate();
            }
            return;
        }
        if ui.button("Choisir comme lecteur par défaut…").clicked() {
            associate::choose_default();
        }
        if ui.button("Ne plus associer les fichiers PDF").clicked() {
            self.dissociate();
        }
    }

    /// Takes the answer of a document being loaded: it replaces the current
    /// one only once it has opened.
    fn poll_loading(&mut self, ctx: &Context) {
        let Some(loading) = &self.loading else { return };
        let event = match loading.worker.events.try_recv() {
            Ok(event) => event,
            Err(TryRecvError::Empty) => return,
            Err(TryRecvError::Disconnected) => Event::LoadFailed("erreur interne.".into()),
        };
        let Some(loading) = self.loading.take() else { return };
        match event {
            Event::Loaded {
                page_sizes,
                outline,
            } => {
                let title = format!("{} – Lecteur PDF", loading.name);
                ctx.send_viewport_cmd(egui::ViewportCommand::Title(title));
                let mut doc = Doc::new(loading.worker, page_sizes, loading.name);
                doc.night = self.night;
                doc.outline = outline;
                self.doc = Some(doc);
            }
            Event::PasswordNeeded { data } => {
                self.password = Some(PasswordPrompt {
                    name: loading.name,
                    data,
                    input: String::new(),
                    wrong: loading.with_password,
                });
            }
            Event::LoadFailed(reason) => {
                self.show_error(format!("Impossible d'ouvrir « {} » : {reason}", loading.name));
            }
            _ => {}
        }
    }

    fn shortcuts(&mut self, ctx: &Context, frame: &eframe::Frame) {
        if ctx.input_mut(|i| i.consume_key(Modifiers::COMMAND, Key::O)) {
            self.pick_file(ctx, frame);
        }
        let dropped = ctx.input(|i| i.raw.dropped_files.first().map(|file| file.path().to_owned()));
        if let Some(path) = dropped {
            self.open_path(path, ctx);
        }

        let Some(doc) = &mut self.doc else { return };
        if ctx.input_mut(|i| i.consume_key(Modifiers::COMMAND, Key::F)) {
            self.focus_search = true;
        }
        if print::AVAILABLE && ctx.input_mut(|i| i.consume_key(Modifiers::COMMAND, Key::P)) {
            doc.ask_print();
        }
        let zoom_in = ctx.input_mut(|i| {
            i.consume_key(Modifiers::COMMAND, Key::Plus) | i.consume_key(Modifiers::COMMAND, Key::Equals)
        });
        if zoom_in {
            doc.zoom_step(true);
        }
        if ctx.input_mut(|i| i.consume_key(Modifiers::COMMAND, Key::Minus)) {
            doc.zoom_step(false);
        }
        if ctx.input_mut(|i| i.consume_key(Modifiers::COMMAND, Key::Num0)) {
            doc.zoom = Zoom::Auto;
        }

        // Ctrl + wheel, or a pinch, over the pages.
        let (zoom_delta, pointer) = ctx.input(|i| (i.zoom_delta(), i.pointer.hover_pos()));
        if zoom_delta != 1.0
            && let Some(pointer) = pointer.filter(|pointer| doc.view_rect.contains(*pointer))
            && let Some((factor, _)) = doc.applied
        {
            doc.zoom = Zoom::Factor((factor * zoom_delta).clamp(MIN_ZOOM, MAX_ZOOM));
            doc.zoom_anchor = Some(pointer - doc.view_rect.min);
        }

        if ctx.input(|i| i.events.iter().any(|event| matches!(event, egui::Event::Copy)))
            && !ctx.egui_wants_keyboard_input()
            && let Some(text) = doc.selected_text()
        {
            ctx.copy_text(text);
        }

        if ctx.egui_wants_keyboard_input() {
            return;
        }
        let page = doc.view_rect.height() * 0.9;
        let pressed = |key| ctx.input(|i| i.key_pressed(key));
        if pressed(Key::ArrowLeft) {
            doc.go_to_page(doc.current_page.saturating_sub(1));
        } else if pressed(Key::ArrowRight) {
            doc.go_to_page(doc.current_page + 1);
        } else if pressed(Key::ArrowDown) {
            doc.scroll_by(KEY_SCROLL);
        } else if pressed(Key::ArrowUp) {
            doc.scroll_by(-KEY_SCROLL);
        } else if pressed(Key::PageDown) || pressed(Key::Space) {
            doc.scroll_by(page);
        } else if pressed(Key::PageUp) {
            doc.scroll_by(-page);
        } else if pressed(Key::Home) {
            doc.go_to_page(0);
        } else if pressed(Key::End) {
            doc.scroll_by(f32::INFINITY);
        }
    }

    fn toolbar(&mut self, ui: &mut Ui, frame: &eframe::Frame) {
        // Wrapped: in a narrow window the bar takes several rows instead of
        // losing its right end. Every control is placed on its own for that,
        // not in groups.
        ui.horizontal_wrapped(|ui| {
            let shown = self.doc.as_ref().is_some_and(|doc| doc.show_thumbnails);
            let thumbnails = egui::Button::selectable(shown, "Miniatures");
            if ui.add_enabled(self.doc.is_some(), thumbnails).clicked()
                && let Some(doc) = &mut self.doc
            {
                doc.show_thumbnails = !shown;
                doc.show_outline &= shown;
                doc.thumbs_follow = true;
            }
            let has_outline = self.doc.as_ref().is_some_and(|doc| !doc.outline.is_empty());
            let shown = self.doc.as_ref().is_some_and(|doc| doc.show_outline);
            if ui
                .add_enabled(has_outline, egui::Button::selectable(shown, "Sommaire"))
                .on_hover_text("Table des matières du document")
                .on_disabled_hover_text("Ce document n'a pas de table des matières")
                .clicked()
                && let Some(doc) = &mut self.doc
            {
                doc.show_outline = !shown;
                doc.show_thumbnails &= shown;
            }
            if ui
                .button(RichText::new("Ouvrir").strong())
                .on_hover_text("Ouvrir un PDF (Ctrl+O)")
                .clicked()
            {
                self.pick_file(ui.ctx(), frame);
            }
            ui.menu_button("Options", |ui| self.options_menu(ui));
            ui.separator();

            let focus_search = std::mem::take(&mut self.focus_search);
            match &mut self.doc {
                Some(doc) => doc.toolbar(ui, focus_search),
                None => {
                    // Same controls, greyed out, so the bar does not jump
                    // when a document opens.
                    let mut greyed = |text: &str| {
                        ui.add_enabled(false, egui::Button::new(text));
                    };
                    greyed("<");
                    greyed("– / –");
                    greyed(">");
                    greyed("−");
                    greyed("Automatique");
                    greyed("+");
                    greyed("Pivoter");
                    if print::AVAILABLE {
                        greyed("Imprimer");
                    }
                }
            }
        });
    }

    fn password_prompt(&mut self, ctx: &Context) {
        let Some(prompt) = &mut self.password else { return };
        let mut submitted = false;
        let mut cancelled = false;
        egui::Window::new("Document protégé")
            .collapsible(false)
            .resizable(false)
            .anchor(Align2::CENTER_CENTER, Vec2::ZERO)
            .show(ctx, |ui| {
                ui.label(if prompt.wrong {
                    "Mot de passe incorrect. Réessayez :".to_owned()
                } else {
                    format!("« {} » est protégé. Mot de passe :", prompt.name)
                });
                let field = ui.add(TextEdit::singleline(&mut prompt.input).password(true));
                name_for_screen_readers(ui, field.id, "Mot de passe");
                if !field.has_focus() && !field.lost_focus() {
                    field.request_focus();
                }
                let entered = field.lost_focus() && ui.input(|i| i.key_pressed(Key::Enter));
                ui.horizontal(|ui| {
                    submitted = ui.button("Ouvrir").clicked() || entered;
                    cancelled = ui.button("Annuler").clicked();
                });
            });
        if cancelled || ctx.input(|i| i.key_pressed(Key::Escape)) {
            self.password = None;
        } else if submitted && let Some(prompt) = self.password.take() {
            self.loading = Some(Loading {
                name: prompt.name,
                worker: Worker::open(Source::Bytes(prompt.data), prompt.input, ctx.clone()),
                with_password: true,
            });
        }
    }

    fn overlays(&mut self, ctx: &Context) {
        if ctx.input(|i| !i.raw.hovered_files.is_empty()) {
            let screen = ctx.content_rect();
            let painter = ctx.layer_painter(egui::LayerId::new(egui::Order::Foreground, Id::unique("drop")));
            painter.rect_filled(screen, 0.0, Color32::from_rgba_premultiplied(10, 30, 70, 150));
            painter.text(
                screen.center(),
                Align2::CENTER_CENTER,
                "Déposez le PDF pour l'ouvrir",
                FontId::proportional(22.0),
                Color32::WHITE,
            );
        }

        if let Some(error) = &self.error {
            if !toast(ctx, error, ERROR_SHOWN_FOR, ERROR_COLOR) {
                self.error = None;
            }
        } else if let Some(notice) = &self.notice
            && !toast(ctx, notice, NOTICE_SHOWN_FOR, NOTICE_COLOR)
        {
            self.notice = None;
        }
    }
}

/// Shows a message at the bottom of the window, for `shown_for` from the
/// moment it was set. Returns `false` once that time is over.
fn toast(ctx: &Context, (message, since): &(String, Instant), shown_for: Duration, fill: Color32) -> bool {
    let left = shown_for.saturating_sub(since.elapsed());
    if left.is_zero() {
        return false;
    }
    egui::Area::new(Id::unique("toast"))
        .anchor(Align2::CENTER_BOTTOM, vec2(0.0, -24.0))
        .order(egui::Order::Foreground)
        .show(ctx, |ui| {
            egui::Frame::new()
                .fill(fill)
                .corner_radius(8.0)
                .inner_margin(10.0)
                .show(ui, |ui| ui.colored_label(Color32::WHITE, message));
        });
    ctx.request_repaint_after(left);
    true
}

impl eframe::App for App {
    fn save(&mut self, storage: &mut dyn eframe::Storage) {
        storage.set_string(NIGHT_KEY, self.night.to_string());
    }

    fn ui(&mut self, ui: &mut Ui, frame: &mut eframe::Frame) {
        let ctx = ui.ctx().clone();
        self.poll_loading(&ctx);
        if let Some(problem) = self.doc.as_mut().and_then(|doc| doc.poll(&ctx)) {
            self.show_error(problem);
        }
        if self.password.is_none() {
            self.shortcuts(&ctx, frame);
        }

        Panel::top("toolbar").show(ui, |ui| {
            ui.add_space(4.0);
            self.toolbar(ui, frame);
            ui.add_space(4.0);
        });

        match &mut self.doc {
            Some(doc) => {
                if doc.show_thumbnails {
                    Panel::left("thumbnails")
                        .resizable(false)
                        .exact_size(THUMB_WIDTH + 36.0)
                        .show(ui, |ui| doc.thumbnail_list(ui));
                } else if doc.show_outline {
                    Panel::left("outline")
                        .default_size(OUTLINE_WIDTH)
                        .size_range(160.0..=480.0)
                        .show(ui, |ui| doc.outline_list(ui));
                }
                // Darker than the pages, so that their edges show.
                let background = if ui.visuals().dark_mode {
                    Color32::from_gray(22)
                } else {
                    Color32::from_gray(226)
                };
                egui::CentralPanel::default()
                    .frame(egui::Frame::new().fill(background))
                    .show(ui, |ui| doc.viewer(ui));
            }
            None => {
                egui::CentralPanel::default().show(ui, |ui| {
                    ui.centered_and_justified(|ui| {
                        ui.label(if self.loading.is_some() {
                            RichText::new("Ouverture…").size(18.0)
                        } else {
                            RichText::new(
                                "Aucun document ouvert\n\nGlissez un fichier PDF ici, ou cliquez sur « Ouvrir ».",
                            )
                            .size(16.0)
                        });
                    });
                });
            }
        }

        self.password_prompt(&ctx);
        self.overlays(&ctx);
    }
}

impl Doc {
    fn new(worker: Worker, page_sizes: Vec<Vec2>, name: String) -> Self {
        let count = page_sizes.len();
        Self {
            worker,
            name,
            page_sizes,
            pages: (0..count).map(|_| PageSlot::default()).collect(),
            thumbnails: (0..count).map(|_| ThumbSlot::default()).collect(),
            texts: (0..count).map(|_| TextSlot::Missing).collect(),
            links: (0..count).map(|_| Vec::new()).collect(),
            zoom: Zoom::Auto,
            turns: 0,
            applied: None,
            generation: 0,
            changed_at: Instant::now() - ZOOM_SETTLE,
            zoom_anchor: None,
            offset: Vec2::ZERO,
            view_rect: Rect::ZERO,
            jump: None,
            goto: None,
            visible: 0..0,
            current_page: 0,
            page_input: "1".into(),
            show_thumbnails: false,
            outline: Vec::new(),
            show_outline: false,
            thumbs_visible: 0..0,
            thumbs_follow: false,
            search: Search::default(),
            selection: None,
            drag_pointer: None,
            printing: None,
            night: false,
            worker_stopped: false,
        }
    }

    /// Takes what the worker has produced. Returns what went wrong, if
    /// anything the reader should be told did.
    fn poll(&mut self, ctx: &Context) -> Option<String> {
        let mut problem = None;
        loop {
            match self.worker.events.try_recv() {
                Ok(Event::Page {
                    index,
                    scale,
                    turns,
                    night,
                    image,
                }) => {
                    let wanted =
                        turns == self.turns && night == self.night && self.near_visible(index);
                    let slot = &mut self.pages[index];
                    if slot.pending == Some((scale.to_bits(), turns, night)) {
                        slot.pending = None;
                    }
                    if wanted {
                        let handle =
                            ctx.load_texture(format!("page-{index}"), image, TextureOptions::LINEAR);
                        slot.texture = Some(PageTexture {
                            handle,
                            scale,
                            turns,
                            night,
                        });
                        slot.failed = false;
                    }
                }
                Ok(Event::PageSkipped {
                    index,
                    scale,
                    turns,
                    night,
                    failed,
                }) => {
                    let slot = &mut self.pages[index];
                    if slot.pending == Some((scale.to_bits(), turns, night)) {
                        slot.pending = None;
                        slot.failed = failed;
                    }
                }
                Ok(Event::Thumbnail {
                    index,
                    night,
                    image,
                }) => {
                    // One asked for before the colours changed is not kept:
                    // it has been asked for again since.
                    if let Some(image) = image.filter(|_| night == self.night) {
                        let name = format!("thumbnail-{index}");
                        self.thumbnails[index].texture =
                            Some(ctx.load_texture(name, image, TextureOptions::LINEAR));
                    }
                }
                Ok(Event::Text { index, text, links }) => {
                    self.links[index] = links;
                    self.text_ready(index, text);
                }
                Ok(Event::PrintProgress { done, total }) => self.printing = Some((done, total)),
                Ok(Event::Printed(outcome)) => {
                    self.printing = None;
                    if let Err(reason) = outcome {
                        problem = Some(format!("Impression impossible : {reason}"));
                    }
                }
                Ok(_) => {}
                Err(TryRecvError::Empty) => return problem,
                Err(TryRecvError::Disconnected) => {
                    // Told once.
                    if !std::mem::replace(&mut self.worker_stopped, true) {
                        self.printing = None;
                        problem = Some("Le moteur PDF s'est arrêté sur ce document.".into());
                    }
                    return problem;
                }
            }
        }
    }

    /// Changes the colours of the pages. Those on screen stay as they are
    /// until they have been drawn again.
    fn set_night(&mut self, night: bool) {
        if self.night == night {
            return;
        }
        self.night = night;
        // Renders asked for in the other colours are no longer wanted.
        self.generation += 1;
        self.worker.view.generation.store(self.generation, Ordering::Relaxed);
        for slot in &mut self.thumbnails {
            *slot = ThumbSlot::default();
        }
    }

    /// The colour of a page before anything is drawn on it.
    fn paper(&self) -> Color32 {
        if self.night {
            Color32::from_gray(NIGHT_PAPER)
        } else {
            Color32::WHITE
        }
    }

    fn near_visible(&self, index: usize) -> bool {
        index + KEEP_AROUND >= self.visible.start && index < self.visible.end + KEEP_AROUND
    }

    // ------------------------------------------------------------ Navigation

    fn go_to_page(&mut self, index: usize) {
        self.goto = Some(Goto::Page(index.min(self.pages.len() - 1)));
    }

    fn scroll_by(&mut self, delta: f32) {
        self.jump = Some(vec2(self.offset.x, (self.offset.y + delta).max(0.0)));
    }

    fn zoom_step(&mut self, enlarge: bool) {
        let factor = self.applied.map_or(1.0, |(factor, _)| factor);
        // Steps of about 10 %, landing on round values.
        let stepped = if enlarge {
            (factor * 1.1 * 10.0).ceil() / 10.0
        } else {
            (factor / 1.1 * 10.0).floor() / 10.0
        };
        self.zoom = Zoom::Factor(stepped.clamp(MIN_ZOOM, MAX_ZOOM));
    }

    // ------------------------------------------------------------ Search

    fn text_ready(&mut self, index: usize, text: PageText) {
        if !self.search.needle.is_empty() {
            let found = text.find(&self.search.needle);
            let at = self.search.matches.partition_point(|m| m.page < index);
            if let Some(current) = &mut self.search.current
                && at <= *current
            {
                *current += found.len();
            }
            let found = found.into_iter().map(|range| Match { page: index, range });
            self.search.matches.splice(at..at, found);
        }
        self.texts[index] = TextSlot::Ready(text);
        self.select_first_match();
    }

    fn query_changed(&mut self) {
        self.search.needle = fold_query(&self.search.query);
        self.search.matches.clear();
        self.search.current = None;
        if self.search.needle.is_empty() {
            return;
        }
        for (page, slot) in self.texts.iter_mut().enumerate() {
            match slot {
                TextSlot::Ready(text) => {
                    let found = text.find(&self.search.needle);
                    self.search
                        .matches
                        .extend(found.into_iter().map(|range| Match { page, range }));
                }
                TextSlot::Requested => {}
                TextSlot::Missing => {
                    *slot = TextSlot::Requested;
                    self.worker.request(Job::Text { index: page });
                }
            }
        }
        self.select_first_match();
    }

    /// Jumps to the first match from the current page on, once there is one.
    fn select_first_match(&mut self) {
        if self.search.current.is_some() || self.search.matches.is_empty() {
            return;
        }
        let from_here = self
            .search
            .matches
            .partition_point(|m| m.page < self.current_page);
        let first = if from_here < self.search.matches.len() {
            from_here
        } else {
            0
        };
        self.search.current = Some(first);
        self.goto = Some(Goto::Match(first));
    }

    fn step_match(&mut self, forward: bool) {
        let count = self.search.matches.len();
        let Some(current) = self.search.current.filter(|_| count > 0) else {
            return;
        };
        let next = if forward {
            (current + 1) % count
        } else {
            (current + count - 1) % count
        };
        self.search.current = Some(next);
        self.goto = Some(Goto::Match(next));
    }

    fn search_status(&self) -> String {
        if self.search.needle.is_empty() {
            return String::new();
        }
        let searching = self
            .texts
            .iter()
            .any(|slot| !matches!(slot, TextSlot::Ready(_)));
        match self.search.current {
            Some(current) => format!("{} / {}", current + 1, self.search.matches.len()),
            None if searching => "Recherche…".into(),
            None => "Aucun résultat".into(),
        }
    }

    fn selected_text(&self) -> Option<String> {
        let selection = self.selection.as_ref()?;
        let pages: Vec<String> = selection
            .pages()
            .filter_map(|page| match &self.texts[page] {
                TextSlot::Ready(text) => {
                    Some(text.text(selection.range_in(page, text.chars.len())?))
                }
                _ => None,
            })
            .collect();
        (!pages.is_empty()).then(|| pages.join("\n"))
    }

    fn follow(&mut self, target: &Target, ctx: &Context) {
        match target {
            Target::Url(address) => ctx.open_url(egui::OpenUrl::new_tab(address)),
            Target::Page { index, at: None } => self.go_to_page(*index),
            Target::Page {
                index,
                at: Some(at),
            } => self.goto = Some(Goto::Place(*index, *at)),
        }
    }

    // ------------------------------------------------------------ Printing

    /// Shows the print dialog of the system, and prints what is chosen there.
    fn ask_print(&mut self) {
        if self.printing.is_none()
            && let Some(request) = print::ask(self.pages.len(), &self.name)
        {
            self.print(request);
        }
    }

    fn print(&mut self, request: print::Request) {
        self.printing = Some((0, request.page_count()));
        self.worker.request(Job::Print(request));
    }

    // ------------------------------------------------------------ Toolbar

    fn toolbar(&mut self, ui: &mut Ui, focus_search: bool) {
        let count = self.pages.len();

        if ui
            .add_enabled(self.current_page > 0, egui::Button::new("<"))
            .on_hover_text("Page précédente")
            .clicked()
        {
            self.go_to_page(self.current_page - 1);
        }
        let field = ui.add(
            TextEdit::singleline(&mut self.page_input)
                .desired_width(44.0)
                .align(Align2::RIGHT_CENTER),
        );
        name_for_screen_readers(ui, field.id, "Numéro de page");
        if field.lost_focus() {
            match self.page_input.trim().parse::<usize>() {
                Ok(number) if (1..=count).contains(&number) => self.go_to_page(number - 1),
                _ => self.page_input = (self.current_page + 1).to_string(),
            }
        } else if !field.has_focus() {
            self.page_input = (self.current_page + 1).to_string();
        }
        ui.label(format!("/ {count}"));
        if ui
            .add_enabled(self.current_page + 1 < count, egui::Button::new(">"))
            .on_hover_text("Page suivante")
            .clicked()
        {
            self.go_to_page(self.current_page + 1);
        }
        ui.separator();

        if ui.button("−").on_hover_text("Zoom arrière (Ctrl+-)").clicked() {
            self.zoom_step(false);
        }
        let percent = |factor: f32| format!("{} %", (factor * 100.0).round());
        let label = match self.zoom {
            Zoom::Auto => "Automatique".to_owned(),
            Zoom::FitWidth => "Largeur de page".to_owned(),
            Zoom::FitPage => "Page entière".to_owned(),
            Zoom::Factor(factor) => percent(factor),
        };
        let zoom_list = egui::ComboBox::from_id_salt("zoom")
            .selected_text(label)
            .width(130.0)
            .show_ui(ui, |ui| {
                ui.selectable_value(&mut self.zoom, Zoom::Auto, "Automatique");
                ui.selectable_value(&mut self.zoom, Zoom::FitWidth, "Largeur de page");
                ui.selectable_value(&mut self.zoom, Zoom::FitPage, "Page entière");
                for preset in ZOOM_PRESETS {
                    ui.selectable_value(&mut self.zoom, Zoom::Factor(preset), percent(preset));
                }
            });
        name_for_screen_readers(ui, zoom_list.response.id, "Zoom");
        if ui.button("+").on_hover_text("Zoom avant (Ctrl++)").clicked() {
            self.zoom_step(true);
        }
        if ui.button("Pivoter").on_hover_text("Pivoter de 90°").clicked() {
            self.turns = (self.turns + 1) % 4;
        }
        if print::AVAILABLE {
            match self.printing {
                None => {
                    if ui.button("Imprimer").on_hover_text("Imprimer (Ctrl+P)").clicked() {
                        self.ask_print();
                    }
                }
                // The same button stops what it started.
                Some((done, total)) => {
                    if ui
                        .button(format!("Annuler ({done} / {total})"))
                        .on_hover_text("Annuler l'impression en cours")
                        .clicked()
                    {
                        self.worker.request(Job::CancelPrint);
                    }
                }
            }
        }

        // Search, at the right end of the bar: laid out from right to left.
        // On a row of its own when the rest leaves it no room.
        // What is left of the row: `available_width` would be that of a new one.
        if ui.available_size_before_wrap().x < SEARCH_ROOM {
            ui.end_row();
        }
        let room = vec2(ui.available_size_before_wrap().x, ui.spacing().interact_size.y);
        ui.allocate_ui_with_layout(room, Layout::right_to_left(Align::Center), |ui| {
            let matched = self.search.current.is_some();
            if ui
                .add_enabled(matched, egui::Button::new("Suivant"))
                .on_hover_text("Résultat suivant (Entrée)")
                .clicked()
            {
                self.step_match(true);
            }
            if ui
                .add_enabled(matched, egui::Button::new("Précédent"))
                .on_hover_text("Résultat précédent (Maj+Entrée)")
                .clicked()
            {
                self.step_match(false);
            }
            ui.label(self.search_status());

            let width = SEARCH_FIELD.clamp(ui.available_width() - ui.spacing().item_spacing.x);
            let field = ui.add(
                TextEdit::singleline(&mut self.search.query)
                    .desired_width(width)
                    .hint_text("Rechercher…"),
            );
            if focus_search {
                field.request_focus();
            }
            if field.changed() {
                self.query_changed();
            }
            if field.lost_focus() && ui.input(|i| i.key_pressed(Key::Enter)) {
                self.step_match(!ui.input(|i| i.modifiers.shift));
                field.request_focus();
            }
            if (field.has_focus() || field.lost_focus()) && ui.input(|i| i.key_pressed(Key::Escape)) {
                self.search.query.clear();
                self.query_changed();
                field.surrender_focus();
            }
        });
    }

    // ------------------------------------------------------------ Thumbnails

    fn thumbnail_list(&mut self, ui: &mut Ui) {
        let count = self.pages.len();
        let row_step = THUMB_ROW + ui.spacing().item_spacing.y;
        let mut area = ScrollArea::vertical().id_salt("thumbnails").auto_shrink(false);
        // Keep the current page in sight when it changes elsewhere.
        if std::mem::take(&mut self.thumbs_follow) && !self.thumbs_visible.contains(&self.current_page)
        {
            let centred = self.current_page as f32 * row_step - ui.available_height() / 2.0;
            area = area.vertical_scroll_offset(centred.max(0.0));
        }

        let pixels_per_point = ui.ctx().pixels_per_point();
        let mut clicked = None;
        let mut shown = 0..0;
        area.show_rows(ui, THUMB_ROW, count, |ui, rows| {
            shown = rows.clone();
            for index in rows {
                let (row, response) =
                    ui.allocate_exact_size(vec2(ui.available_width(), THUMB_ROW), Sense::click());
                let size = self.page_sizes[index];
                let fit = (THUMB_WIDTH / size.x).min(THUMB_HEIGHT / size.y);
                let image = Rect::from_center_size(
                    pos2(row.center().x, row.top() + 4.0 + THUMB_HEIGHT / 2.0),
                    size * fit,
                );
                let painter = ui.painter();
                painter.rect_filled(image, 0.0, self.paper());

                let slot = &mut self.thumbnails[index];
                if let Some(texture) = &slot.texture {
                    painter.image(texture.id(), image, FULL_UV, Color32::WHITE);
                } else if !slot.requested {
                    slot.requested = true;
                    self.worker.request(Job::Thumbnail {
                        index,
                        scale: fit * pixels_per_point,
                        night: self.night,
                    });
                }

                let current = index == self.current_page;
                let stroke = if current {
                    Stroke::new(2.0, ui.visuals().selection.bg_fill)
                } else if response.hovered() {
                    Stroke::new(1.0, ui.visuals().widgets.hovered.fg_stroke.color)
                } else {
                    Stroke::new(1.0, ui.visuals().widgets.noninteractive.bg_stroke.color)
                };
                painter.rect_stroke(image, 0.0, stroke, StrokeKind::Outside);
                let color = if current {
                    ui.visuals().strong_text_color()
                } else {
                    ui.visuals().weak_text_color()
                };
                painter.text(
                    pos2(row.center().x, row.bottom() - 2.0),
                    Align2::CENTER_BOTTOM,
                    index + 1,
                    FontId::proportional(12.0),
                    color,
                );
                if response.on_hover_cursor(CursorIcon::PointingHand).clicked() {
                    clicked = Some(index);
                }
            }
        });
        self.thumbs_visible = shown;

        // Thumbnails far from the visible ones are dropped and drawn again
        // when they come back.
        let keep = self.thumbs_visible.start.saturating_sub(THUMBS_KEPT_AROUND)
            ..self.thumbs_visible.end + THUMBS_KEPT_AROUND;
        for (index, slot) in self.thumbnails.iter_mut().enumerate() {
            if slot.texture.is_some() && !keep.contains(&index) {
                *slot = ThumbSlot::default();
            }
        }
        if let Some(index) = clicked {
            self.go_to_page(index);
        }
    }

    // ------------------------------------------------------------ Outline

    fn outline_list(&mut self, ui: &mut Ui) {
        let mut chosen = None;
        ScrollArea::vertical()
            .id_salt("outline")
            .auto_shrink(false)
            .show(ui, |ui| {
                // Long titles are cut, and shown whole when pointed at.
                ui.style_mut().wrap_mode = Some(egui::TextWrapMode::Truncate);
                outline_entries(ui, &self.outline, Id::unique("outline"), true, &mut chosen);
            });
        if let Some(target) = chosen {
            self.follow(&target, ui.ctx());
        }
    }

    // ------------------------------------------------------------ Pages

    /// The zoom factor the current mode gives in a view of `view` points.
    fn zoom_factor(&self, view: Vec2) -> f32 {
        let room = (view - Vec2::splat(2.0 * MARGIN)).max(Vec2::splat(1.0));
        let widest = self
            .page_sizes
            .iter()
            .map(|size| rotate_size(*size, self.turns).x)
            .fold(1.0, f32::max);
        let fit_width = room.x / (widest * BASE_SCALE);
        let factor = match self.zoom {
            Zoom::Factor(factor) => factor,
            Zoom::FitWidth => fit_width,
            Zoom::Auto => fit_width.min(MAX_AUTO_ZOOM),
            Zoom::FitPage => {
                let page = rotate_size(self.page_sizes[self.current_page], self.turns) * BASE_SCALE;
                (room.x / page.x).min(room.y / page.y)
            }
        };
        factor.clamp(MIN_ZOOM, MAX_ZOOM)
    }

    fn viewer(&mut self, ui: &mut Ui) {
        let view = ui.available_size();
        let factor = self.zoom_factor(view);
        let scale = factor * BASE_SCALE;
        let layout = PageLayout::new(&self.page_sizes, self.turns, scale);
        let content_width = layout.width.max(view.x);

        // After a zoom or a rotation, scroll so that the reader stays at the
        // same place in the document.
        if let Some((old_factor, old_turns)) = self.applied
            && (old_factor != factor || old_turns != self.turns)
        {
            if old_turns != self.turns {
                self.jump = Some(vec2(
                    (content_width - view.x) / 2.0,
                    layout.tops[self.current_page] - MARGIN / 2.0,
                ));
                self.selection = None;
            } else {
                let old = PageLayout::new(&self.page_sizes, old_turns, old_factor * BASE_SCALE);
                let anchor = self.zoom_anchor.unwrap_or(vec2(view.x / 2.0, 0.0));
                let y = self.offset.y + anchor.y;
                let page = old.page_at(y);
                let within = (y - old.tops[page]) / old.sizes[page].y;
                let from_centre = self.offset.x + anchor.x - old.width.max(view.x) / 2.0;
                self.jump = Some(vec2(
                    content_width / 2.0 + from_centre * factor / old_factor - anchor.x,
                    layout.tops[page] + within * layout.sizes[page].y - anchor.y,
                ));
            }
            self.generation += 1;
            self.worker.view.generation.store(self.generation, Ordering::Relaxed);
            self.changed_at = Instant::now();
        }
        self.applied = Some((factor, self.turns));
        self.zoom_anchor = None;

        match self.goto.take() {
            Some(Goto::Page(index)) => {
                self.jump = Some(vec2(self.offset.x, layout.tops[index] - MARGIN / 2.0));
            }
            Some(Goto::Place(index, at)) => {
                let index = index.min(self.pages.len() - 1);
                let at = rotate_pos(at, self.page_sizes[index], self.turns);
                self.jump = Some(vec2(
                    self.offset.x,
                    layout.tops[index] + at.y * scale - MARGIN / 2.0,
                ));
            }
            Some(Goto::Match(index)) => {
                if let Some(found) = self.search.matches.get(index)
                    && let TextSlot::Ready(text) = &self.texts[found.page]
                    && let Some(line) = text.line_rects(found.range.clone()).first()
                {
                    let size = self.page_sizes[found.page];
                    let centre = rotate_rect(*line, size, self.turns).center().to_vec2() * scale;
                    let left = layout.left(found.page, content_width);
                    self.jump = Some(vec2(
                        left + centre.x - view.x / 2.0,
                        layout.tops[found.page] + centre.y - view.y / 3.0,
                    ));
                }
            }
            None => {}
        }

        let mut area = ScrollArea::both().id_salt("pages").auto_shrink(false);
        if let Some(jump) = self.jump.take() {
            let furthest = vec2(content_width - view.x, layout.height - view.y).max(Vec2::ZERO);
            area = area.scroll_offset(jump.clamp(Vec2::ZERO, furthest));
        }

        let settled = self.changed_at.elapsed() >= ZOOM_SETTLE;
        if !settled {
            ui.ctx().request_repaint_after(ZOOM_SETTLE);
        }
        let previous_page = self.current_page;
        let output = area.show_viewport(ui, |ui, viewport| {
            let content = vec2(content_width, layout.height.max(viewport.height()));
            let (content_rect, _) = ui.allocate_exact_size(content, Sense::hover());

            let first = layout.bottoms.partition_point(|bottom| *bottom < viewport.top());
            let mut end = first;
            let mut most_visible = (first.min(layout.tops.len() - 1), 0.0);
            // The worker must know what is visible before it gets the jobs.
            for index in first..layout.tops.len() {
                if layout.tops[index] > viewport.bottom() {
                    break;
                }
                end = index + 1;
                let visible_height = layout.bottoms[index].min(viewport.bottom())
                    - layout.tops[index].max(viewport.top());
                if visible_height > most_visible.1 {
                    most_visible = (index, visible_height);
                }
            }
            self.visible = first..end;
            self.current_page = most_visible.0;
            let shared = &self.worker.view;
            shared.first_visible.store(first, Ordering::Relaxed);
            shared.last_visible.store(end.saturating_sub(1), Ordering::Relaxed);

            for index in first..end {
                let min = content_rect.min
                    + vec2(layout.left(index, content_width), layout.tops[index]);
                self.page(ui, index, Rect::from_min_size(min, layout.sizes[index]), scale, settled);
            }

            // A selection ends on the page under the pointer, which is not
            // always the one it started on.
            if let Some(pointer) = self.drag_pointer.take()
                && let Some(selection) = &mut self.selection
            {
                let index = layout.page_at(pointer.y - content_rect.top());
                if let TextSlot::Ready(text) = &self.texts[index] {
                    let min = content_rect.min
                        + vec2(layout.left(index, content_width), layout.tops[index]);
                    let in_page = ((pointer - min) / scale).to_pos2();
                    let in_page = unrotate_pos(in_page, self.page_sizes[index], self.turns);
                    if let Some(character) = text.nearest_char(in_page) {
                        selection.focus = (index, character);
                    }
                }
                // Dragging past the top or the bottom scrolls that way.
                let shown = ui.clip_rect();
                let past = (pointer.y - shown.bottom()).max(0.0) - (shown.top() - pointer.y).max(0.0);
                if past != 0.0 {
                    let step = past.clamp(-DRAG_SCROLL, DRAG_SCROLL);
                    self.jump = Some(vec2(self.offset.x, (self.offset.y + step).max(0.0)));
                    ui.ctx().request_repaint();
                }
            }
        });
        self.offset = output.state.clamped_offset();
        self.view_rect = output.inner_rect;

        if self.current_page != previous_page {
            self.thumbs_follow = true;
            // The toolbar and the thumbnails were drawn before the pages
            // this frame: draw them again with the new page number.
            ui.ctx().request_repaint();
        }
        // Rendered pages are large: keep only those around the visible ones.
        for index in 0..self.pages.len() {
            if self.pages[index].texture.is_some() && !self.near_visible(index) {
                self.pages[index].texture = None;
            }
        }
    }

    fn page(&mut self, ui: &mut Ui, index: usize, rect: Rect, scale: f32, settled: bool) {
        let size = self.page_sizes[index];
        let turns = self.turns;
        let painter = ui.painter().clone();
        painter.rect_filled(rect, 0.0, self.paper());
        let border = ui.visuals().widgets.noninteractive.bg_stroke;
        painter.rect_stroke(rect, 0.0, border, StrokeKind::Outside);

        // Sharp at the pixel density of the screen, within limits.
        let max_side = ui.ctx().input(|i| i.max_texture_side) as f32;
        let wanted = (scale * ui.ctx().pixels_per_point())
            .min((MAX_PAGE_PIXELS / (size.x * size.y)).sqrt())
            .min(max_side.min(u16::MAX as f32) / size.x.max(size.y));
        let night = self.night;
        let wanted_key = (wanted.to_bits(), turns, night);

        let slot = &mut self.pages[index];
        let mut up_to_date = false;
        if let Some(texture) = slot.texture.as_ref().filter(|texture| texture.turns == turns) {
            // A render at another zoom, or in the other colours, is shown
            // until the new one is ready.
            painter.image(texture.handle.id(), rect, FULL_UV, Color32::WHITE);
            up_to_date = texture.scale == wanted && texture.night == night;
        } else {
            let message = if slot.failed {
                "Cette page n'a pas pu être affichée."
            } else {
                "Chargement…"
            };
            painter.text(
                rect.center(),
                Align2::CENTER_CENTER,
                message,
                FontId::proportional(15.0),
                Color32::GRAY,
            );
        }
        if !up_to_date && settled && slot.pending != Some(wanted_key) && !slot.failed {
            slot.pending = Some(wanted_key);
            self.worker.request(Job::Page {
                index,
                scale: wanted,
                turns,
                night,
                generation: self.generation,
            });
        }

        if matches!(self.texts[index], TextSlot::Missing) {
            self.texts[index] = TextSlot::Requested;
            self.worker.request(Job::Text { index });
        }
        let response = ui.interact(rect, ui.scope_id().with(("page", index)), Sense::click_and_drag());
        let TextSlot::Ready(text) = &self.texts[index] else {
            return;
        };

        let highlight = |range: Range<usize>, color: Color32| {
            for line in text.line_rects(range) {
                let line = rotate_rect(line, size, turns);
                let on_screen = Rect::from_min_max(
                    rect.min + line.min.to_vec2() * scale,
                    rect.min + line.max.to_vec2() * scale,
                );
                painter.rect_filled(on_screen, 2.0, color);
            }
        };
        let first_match = self.search.matches.partition_point(|m| m.page < index);
        for (offset, found) in self.search.matches[first_match..]
            .iter()
            .take_while(|m| m.page == index)
            .enumerate()
        {
            let current = self.search.current == Some(first_match + offset);
            highlight(
                found.range.clone(),
                if current { CURRENT_MATCH_COLOR } else { MATCH_COLOR },
            );
        }
        if let Some(range) = self
            .selection
            .as_ref()
            .and_then(|selection| selection.range_in(index, text.chars.len()))
        {
            highlight(range, SELECTION_COLOR);
        }

        // Selecting text with the mouse.
        let in_page = |pointer: egui::Pos2| {
            unrotate_pos(((pointer - rect.min) / scale).to_pos2(), size, turns)
        };
        if response.hover_pos().is_some_and(|pointer| text.char_at(in_page(pointer)).is_some()) {
            ui.ctx().set_cursor_icon(CursorIcon::Text);
        }
        if response.clicked() {
            self.selection = None;
        }
        if response.drag_started() {
            // A drag is recognised a few pixels after the button went down:
            // the selection starts where it went down.
            let origin = ui
                .input(|i| i.pointer.press_origin())
                .or(response.interact_pointer_pos());
            self.selection = origin
                .and_then(|origin| text.nearest_char(in_page(origin)))
                .map(|character| Selection {
                    anchor: (index, character),
                    focus: (index, character),
                });
        }
        if response.dragged() {
            // Where it ends is worked out once all the pages are laid out.
            self.drag_pointer = response.interact_pointer_pos();
        }

        let link = response.hover_pos().and_then(|pointer| {
            let pointer = in_page(pointer);
            self.links[index].iter().find(|link| link.rect.contains(pointer))
        });
        if let Some(link) = link {
            ui.ctx().set_cursor_icon(CursorIcon::PointingHand);
            let target = link.target.clone();
            // Shown before the click: a link does not always lead where its
            // text says.
            response.clone().on_hover_text_at_pointer(match &target {
                Target::Url(address) => address.clone(),
                Target::Page { index, .. } => format!("Page {}", index + 1),
            });
            if response.clicked() {
                self.follow(&target, ui.ctx());
            }
        }
    }
}

/// Draws one level of the table of contents, the first one unfolded. The
/// target of the entry clicked, if one is, goes to `chosen`.
fn outline_entries(
    ui: &mut Ui,
    entries: &[OutlineEntry],
    id: Id,
    first_level: bool,
    chosen: &mut Option<Target>,
) {
    for (index, entry) in entries.iter().enumerate() {
        let id = id.with(index);
        let title = |ui: &mut Ui, chosen: &mut Option<Target>| {
            let title = if entry.title.is_empty() {
                "(sans titre)"
            } else {
                &entry.title
            };
            if ui.selectable_label(false, title).on_hover_text(title).clicked()
                && let Some(target) = &entry.target
            {
                *chosen = Some(target.clone());
            }
        };
        if entry.children.is_empty() {
            ui.horizontal(|ui| {
                // In line with the titles that have an arrow before them.
                ui.add_space(ui.spacing().indent);
                title(ui, chosen);
            });
        } else {
            egui::collapsing_header::CollapsingState::load_with_default_open(ui.ctx(), id, first_level)
                .show_header(ui, |ui| title(ui, chosen))
                .body(|ui| outline_entries(ui, &entry.children, id, false, chosen));
        }
    }
}

const FULL_UV: Rect = Rect::from_min_max(pos2(0.0, 0.0), pos2(1.0, 1.0));

/// Gives a name to a control that shows no text of its own.
fn name_for_screen_readers(ui: &Ui, id: Id, name: &str) {
    ui.ctx().accesskit_node_builder(id, |node| node.set_label(name));
}

#[cfg(test)]
mod tests {
    use egui_kittest::Harness;
    use egui_kittest::kittest::{NodeT, Queryable};

    use super::*;

    /// Twelve pages; "pomme" appears on pages 2, 5 and 9. Page 1 has four
    /// links: to a web address, to the middle of page 7, to page 9 by the
    /// name "chapitre", and to a program. The table of contents has
    /// "Introduction" (page 1), under it "Été" (middle of page 7), then
    /// "Résumé" (page 9).
    fn sample_pdf() -> Vec<u8> {
        let font = "<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica /Encoding /WinAnsiEncoding >>";
        let mut objects = vec![String::new(), String::new(), font.to_owned()];
        let mut kids = Vec::new();
        for page in 1..=12 {
            let second = if [2, 5, 9].contains(&page) {
                "Une pomme rouge"
            } else {
                "Rien de special ici"
            };
            let stream = format!(
                "BT /F1 24 Tf 72 720 Td (Page {page} - bonjour lecteur) Tj 0 -40 Td ({second}) Tj ET"
            );
            objects.push(format!(
                "<< /Length {} >>\nstream\n{stream}\nendstream",
                stream.len()
            ));
            let content = objects.len();
            // Page n is object 2n + 3.
            let links = if page == 1 {
                "/Annots [\
                 << /Subtype /Link /Rect [72 715 400 745] \
                    /A << /S /URI /URI (https://example.com/doc) >> >> \
                 << /Subtype /Link /Rect [72 675 400 705] /Dest [17 0 R /XYZ 0 400 null] >> \
                 << /Subtype /Link /Rect [72 600 400 630] /A << /S /GoTo /D (chapitre) >> >> \
                 << /Subtype /Link /Rect [72 550 400 580] \
                    /A << /S /URI /URI (file:///C:/Windows/System32/calc.exe) >> >>]"
            } else {
                ""
            };
            objects.push(format!(
                "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 612 792] \
                 /Resources << /Font << /F1 3 0 R >> >> /Contents {content} 0 R {links} >>"
            ));
            kids.push(format!("{} 0 R", objects.len()));
        }
        // Titles in the three ways PDF writes text: plain, UTF-16, and one
        // byte per character with an accent written as an octal code.
        let contents = objects.len() + 1;
        let (introduction, summer, summary) = (contents + 1, contents + 2, contents + 3);
        objects.push(format!(
            "<< /Type /Outlines /First {introduction} 0 R /Last {summary} 0 R /Count 2 >>"
        ));
        objects.push(format!(
            "<< /Title (Introduction) /Parent {contents} 0 R /Next {summary} 0 R \
             /First {summer} 0 R /Last {summer} 0 R /Count 1 /Dest [5 0 R /Fit] >>"
        ));
        objects.push(format!(
            "<< /Title <FEFF00C9007400E9> /Parent {introduction} 0 R \
             /Dest [17 0 R /XYZ 0 400 null] >>"
        ));
        objects.push(format!(
            "<< /Title (R\\351sum\\351) /Parent {contents} 0 R /Prev {introduction} 0 R \
             /A << /S /GoTo /D (chapitre) >> >>"
        ));
        objects[0] = format!(
            "<< /Type /Catalog /Pages 2 0 R /Outlines {contents} 0 R \
             /Names << /Dests << /Names [(chapitre) [21 0 R /Fit]] >> >> >>"
        );
        objects[1] = format!("<< /Type /Pages /Kids [{}] /Count {} >>", kids.join(" "), kids.len());

        let mut out = String::from("%PDF-1.4\n");
        let mut offsets = Vec::new();
        for (index, object) in objects.iter().enumerate() {
            offsets.push(out.len());
            out += &format!("{} 0 obj\n{object}\nendobj\n", index + 1);
        }
        let xref = out.len();
        out += &format!("xref\n0 {}\n0000000000 65535 f \n", objects.len() + 1);
        for offset in offsets {
            out += &format!("{offset:010} 00000 n \n");
        }
        out += &format!(
            "trailer\n<< /Size {} /Root 1 0 R >>\nstartxref\n{xref}\n%%EOF\n",
            objects.len() + 1
        );
        out.into_bytes()
    }

    fn temp_file(name: &str, content: &[u8]) -> PathBuf {
        let path = std::env::temp_dir().join(format!("pdfreader-{}-{name}", std::process::id()));
        std::fs::write(&path, content).unwrap();
        path
    }

    /// Steps the app until `done`: the worker thread answers in its own time.
    fn wait(harness: &mut Harness<'_, App>, what: &str, done: impl Fn(&App) -> bool) {
        let start = Instant::now();
        loop {
            harness.step();
            if done(harness.state()) {
                return;
            }
            assert!(start.elapsed() < Duration::from_secs(30), "timed out waiting for {what}");
            std::thread::sleep(Duration::from_millis(10));
        }
    }

    fn start(file: Option<PathBuf>) -> Harness<'static, App> {
        Harness::builder()
            .with_size(vec2(1200.0, 700.0))
            .wgpu()
            .build_eframe(move |cc| App::new(cc, file))
    }

    fn open_sample(name: &str) -> Harness<'static, App> {
        let mut harness = start(Some(temp_file(name, &sample_pdf())));
        wait(&mut harness, "the document", |app| app.doc.is_some());
        wait(&mut harness, "the first page", |app| doc(app).pages[0].texture.is_some());
        harness
    }

    fn doc(app: &App) -> &Doc {
        app.doc.as_ref().expect("a document is open")
    }

    fn page_text(app: &App, index: usize) -> Option<&PageText> {
        match &doc(app).texts[index] {
            TextSlot::Ready(text) => Some(text),
            _ => None,
        }
    }

    /// Where a point of a page, in points, is on screen.
    fn on_screen(app: &App, page: usize, point: Pos2) -> Pos2 {
        let document = doc(app);
        let scale = document.applied.unwrap().0 * BASE_SCALE;
        let layout = PageLayout::new(&document.page_sizes, 0, scale);
        let content_width = layout.width.max(document.view_rect.width());
        document.view_rect.min - document.offset
            + vec2(layout.left(page, content_width), layout.tops[page])
            + point.to_vec2() * scale
    }

    /// Where a character of a page is on screen.
    fn character(app: &App, page: usize, index: usize) -> Pos2 {
        on_screen(app, page, page_text(app, page).unwrap().chars[index].rect.center())
    }

    fn drag(harness: &mut Harness<'_, App>, from: Pos2, to: Pos2) {
        harness.hover_at(from);
        harness.step();
        harness.drag_at(from);
        harness.step();
        harness.hover_at(to);
        harness.step();
        harness.drop_at(to);
        harness.step();
    }

    /// A click that leaves the pointer where it is, as a mouse does.
    fn click(harness: &mut Harness<'_, App>, at: Pos2) {
        harness.hover_at(at);
        harness.step();
        for pressed in [true, false] {
            harness.event(egui::Event::PointerButton {
                pos: at,
                button: egui::PointerButton::Primary,
                pressed,
                modifiers: Modifiers::NONE,
            });
            harness.step();
        }
    }

    fn save(harness: &mut Harness<'_, App>, name: &str) {
        if let Ok(dir) = std::env::var("PDFREADER_SHOTS") {
            harness.step();
            let image = harness.render().expect("the frame renders");
            image.save(PathBuf::from(dir).join(name)).unwrap();
        }
    }

    #[test]
    fn opens_renders_and_reads_text() {
        let mut harness = open_sample("open.pdf");
        let app = harness.state();
        assert_eq!(doc(app).pages.len(), 12);
        assert_eq!(doc(app).current_page, 0);
        assert_eq!(doc(app).zoom_factor(vec2(1200.0, 600.0)), MAX_AUTO_ZOOM);

        // A letter page at 125 %, on a 1x screen.
        let texture = doc(app).pages[0].texture.as_ref().unwrap();
        let expected = vec2(612.0, 792.0) * BASE_SCALE * MAX_AUTO_ZOOM;
        let size = texture.handle.resolution_vec2();
        assert!((size - expected).abs().max_elem() <= 1.0, "{size:?} vs {expected:?}");
        // Only the pages near the visible ones are rendered.
        assert!(doc(app).pages[11].texture.is_none());

        wait(&mut harness, "the text of page 1", |app| page_text(app, 0).is_some());
        let text = page_text(harness.state(), 0).unwrap();
        assert_eq!(
            text.text(0..text.chars.len()),
            "Page 1 - bonjour lecteur\nRien de special ici"
        );
        // "P" starts at x = 72 pt and sits on the baseline 720 pt above the
        // bottom of a 792 pt page.
        let first = text.chars[0].rect;
        assert!((first.left() - 72.0).abs() < 0.5, "{first:?}");
        assert!(first.top() < 72.0 && first.bottom() > 72.0, "{first:?}");
        assert!((first.width() - 24.0 * 0.667).abs() < 0.5, "{first:?}");
        save(&mut harness, "open.png");
    }

    #[test]
    fn searches_and_steps_through_matches() {
        let mut harness = open_sample("search.pdf");
        harness.key_press_modifiers(Modifiers::COMMAND, Key::F);
        harness.step();
        harness.event(egui::Event::Text("POMME".into()));
        wait(&mut harness, "three matches", |app| {
            doc(app).search.matches.len() == 3 && doc(app).search_status() == "1 / 3"
        });
        let pages: Vec<_> = doc(harness.state()).search.matches.iter().map(|m| m.page).collect();
        assert_eq!(pages, [1, 4, 8]);
        wait(&mut harness, "the jump to page 2", |app| doc(app).current_page == 1);
        save(&mut harness, "search.png");

        harness.key_press(Key::Enter);
        wait(&mut harness, "the second match", |app| {
            doc(app).search_status() == "2 / 3" && doc(app).current_page == 4
        });
        harness.key_press_modifiers(Modifiers::SHIFT, Key::Enter);
        wait(&mut harness, "the first match again", |app| {
            doc(app).search_status() == "1 / 3" && doc(app).current_page == 1
        });

        harness.key_press(Key::Escape);
        wait(&mut harness, "the search to clear", |app| {
            doc(app).search.matches.is_empty() && doc(app).search_status().is_empty()
        });

        harness.key_press_modifiers(Modifiers::COMMAND, Key::F);
        harness.step();
        harness.event(egui::Event::Text("introuvable".into()));
        wait(&mut harness, "no result", |app| doc(app).search_status() == "Aucun résultat");
    }

    #[test]
    fn zooms_rotates_and_refits() {
        let mut harness = open_sample("zoom.pdf");
        let factor = |app: &App| doc(app).applied.unwrap().0;
        assert_eq!(factor(harness.state()), MAX_AUTO_ZOOM);

        harness.get_by_label("+").click();
        wait(&mut harness, "a larger zoom", |app| factor(app) > MAX_AUTO_ZOOM);
        assert_eq!(factor(harness.state()), 1.4);
        harness.get_by_label("−").click();
        harness.get_by_label("−").click();
        wait(&mut harness, "a smaller zoom", |app| factor(app) < MAX_AUTO_ZOOM);

        harness.get_by_label("Pivoter").click();
        wait(&mut harness, "the rotated page", |app| {
            doc(app).pages[0]
                .texture
                .as_ref()
                .is_some_and(|texture| texture.turns == 1)
        });
        let size = doc(harness.state()).pages[0].texture.as_ref().unwrap().handle.resolution();
        assert!(size[0] > size[1], "a rotated portrait page is wider than tall: {size:?}");
        save(&mut harness, "rotated.png");

        // "Page width" follows the size of the window.
        harness.state_mut().doc.as_mut().unwrap().zoom = Zoom::FitWidth;
        harness.step();
        let wide = factor(harness.state());
        harness.set_size(vec2(700.0, 700.0));
        harness.step();
        let narrow = factor(harness.state());
        assert!((narrow / wide - (700.0 - 2.0 * MARGIN) / (1200.0 - 2.0 * MARGIN)).abs() < 0.01);
    }

    #[test]
    fn moves_between_pages() {
        let mut harness = open_sample("pages.pdf");
        harness.get_by_label(">").click();
        wait(&mut harness, "page 2", |app| doc(app).current_page == 1);
        wait(&mut harness, "the page number", |app| doc(app).page_input == "2");
        harness.key_press(Key::End);
        wait(&mut harness, "the last page", |app| doc(app).current_page == 11);
        wait(&mut harness, "the last page to render", |app| {
            doc(app).pages[11].texture.is_some()
        });
        // Pages left far behind are released.
        assert!(doc(harness.state()).pages[0].texture.is_none());
        harness.key_press(Key::Home);
        wait(&mut harness, "the first page", |app| doc(app).current_page == 0);
        harness.key_press(Key::ArrowRight);
        wait(&mut harness, "page 2 again", |app| doc(app).current_page == 1);
    }

    #[test]
    fn draws_thumbnails_on_demand() {
        let mut harness = open_sample("thumbs.pdf");
        assert!(doc(harness.state()).thumbnails.iter().all(|slot| !slot.requested));
        harness.get_by_label("Miniatures").click();
        wait(&mut harness, "the first thumbnail", |app| {
            doc(app).thumbnails[0].texture.is_some()
        });
        assert!(!doc(harness.state()).thumbnails[11].requested);
        save(&mut harness, "thumbnails.png");
    }

    #[test]
    fn selects_and_copies_text() {
        let mut harness = open_sample("select.pdf");
        wait(&mut harness, "the text of page 1", |app| page_text(app, 0).is_some());

        // From "P" to "1" on the first line of page 1.
        let (from, to) = (character(harness.state(), 0, 0), character(harness.state(), 0, 5));
        drag(&mut harness, from, to);
        assert_eq!(doc(harness.state()).selected_text().as_deref(), Some("Page 1"));

        harness.event(egui::Event::Copy);
        harness.step();
        let copied = harness.output().platform_output.commands.iter().any(|command| {
            matches!(command, egui::OutputCommand::CopyText(text) if text == "Page 1")
        });
        assert!(copied, "the selection goes to the clipboard");
        save(&mut harness, "selection.png");
    }

    #[test]
    fn selects_across_pages() {
        let mut harness = open_sample("select-pages.pdf");
        // Small enough for two pages to show at once.
        harness.state_mut().doc.as_mut().unwrap().zoom = Zoom::Factor(0.25);
        wait(&mut harness, "the text of pages 1 and 2", |app| {
            doc(app).applied.unwrap().0 == 0.25
                && page_text(app, 0).is_some()
                && page_text(app, 1).is_some()
        });

        let (from, to) = (character(harness.state(), 0, 0), character(harness.state(), 1, 5));
        assert!(doc(harness.state()).view_rect.contains(to), "page 2 is on screen");
        drag(&mut harness, from, to);
        assert_eq!(
            doc(harness.state()).selected_text().as_deref(),
            Some("Page 1 - bonjour lecteur\nRien de special ici\nPage 2")
        );
        save(&mut harness, "selection-pages.png");

        // Backwards, from page 2 up into page 1: the same text.
        drag(&mut harness, to, from);
        assert_eq!(
            doc(harness.state()).selected_text().as_deref(),
            Some("Page 1 - bonjour lecteur\nRien de special ici\nPage 2")
        );
    }

    #[test]
    fn scrolls_while_selecting_past_the_edge() {
        let mut harness = open_sample("select-scroll.pdf");
        wait(&mut harness, "the text of page 1", |app| page_text(app, 0).is_some());
        let from = character(harness.state(), 0, 0);
        let below = pos2(from.x, doc(harness.state()).view_rect.bottom() + 30.0);
        harness.hover_at(from);
        harness.step();
        harness.drag_at(from);
        harness.step();
        harness.hover_at(below);
        wait(&mut harness, "page 2 to scroll in", |app| {
            doc(app).selection.as_ref().is_some_and(|selection| selection.focus.0 == 1)
        });
        harness.drop_at(below);
        harness.step();
        let offset = doc(harness.state()).offset.y;
        assert!(offset > 600.0, "the view followed the pointer: {offset}");
        let text = doc(harness.state()).selected_text().unwrap();
        // Down to the top of page 2, which came into view.
        assert!(
            text.starts_with("Page 1 - bonjour lecteur\nRien de special ici\nP"),
            "{text}"
        );
        // Released, it stays where it is.
        harness.step();
        harness.step();
        assert_eq!(doc(harness.state()).offset.y, offset);
    }

    #[test]
    fn follows_links() {
        let mut harness = open_sample("links.pdf");
        wait(&mut harness, "the text of page 1", |app| page_text(app, 0).is_some());
        let targets: Vec<_> = doc(harness.state()).links[0]
            .iter()
            .map(|link| link.target.clone())
            .collect();
        // The link to a program is not kept.
        assert_eq!(
            targets,
            [
                Target::Url("https://example.com/doc".into()),
                Target::Page {
                    index: 6,
                    at: Some(pos2(0.0, 392.0))
                },
                Target::Page { index: 8, at: None },
            ]
        );
        let link = |app: &App, index: usize| {
            on_screen(app, 0, doc(app).links[0][index].rect.center())
        };

        let at = link(harness.state(), 0);
        click(&mut harness, at);
        let opened = harness.output().platform_output.commands.iter().any(|command| {
            matches!(command, egui::OutputCommand::OpenUrl(open) if open.url == "https://example.com/doc")
        });
        assert!(opened, "a click on a web link opens it");
        assert_eq!(doc(harness.state()).current_page, 0);

        let at = link(harness.state(), 1);
        click(&mut harness, at);
        wait(&mut harness, "page 7", |app| doc(app).current_page == 6);
        // The point the link names, 392 pt down the page, is at the top.
        let document = doc(harness.state());
        let top = on_screen(harness.state(), 6, pos2(0.0, 392.0)).y;
        assert!((top - document.view_rect.top() - MARGIN / 2.0).abs() < 1.0, "{top}");

        harness.key_press(Key::Home);
        wait(&mut harness, "page 1", |app| doc(app).current_page == 0);
        let at = link(harness.state(), 2);
        click(&mut harness, at);
        wait(&mut harness, "page 9", |app| doc(app).current_page == 8);
    }

    #[test]
    fn asks_for_the_password_of_a_protected_document() {
        // Two pages, RC4 with a 40-bit key, user password "secret".
        let protected = include_bytes!("../testdata/protected.pdf");
        let mut harness = start(Some(temp_file("protected.pdf", protected)));
        wait(&mut harness, "the password prompt", |app| app.password.is_some());
        assert!(!harness.state().password.as_ref().unwrap().wrong);
        assert!(harness.state().doc.is_none());

        let answer = |harness: &mut Harness<'_, App>, password: &str| {
            // The field takes the focus on its own.
            harness.step();
            harness.step();
            harness.event(egui::Event::Text(password.into()));
            harness.step();
            harness.key_press(Key::Enter);
            harness.step();
        };
        answer(&mut harness, "faux");
        wait(&mut harness, "the prompt again", |app| {
            app.password.as_ref().is_some_and(|prompt| prompt.wrong)
        });
        assert!(harness.state().doc.is_none());

        answer(&mut harness, "secret");
        wait(&mut harness, "the document", |app| app.doc.is_some());
        assert!(harness.state().password.is_none());
        assert_eq!(doc(harness.state()).pages.len(), 2);
        wait(&mut harness, "the text of page 1", |app| page_text(app, 0).is_some());
        let text = page_text(harness.state(), 0).unwrap();
        assert_eq!(text.text(0..text.chars.len()), "Document protege, page 1");
        wait(&mut harness, "the first page", |app| doc(app).pages[0].texture.is_some());
        save(&mut harness, "protected.png");
    }

    /// A device for the printer of Windows that writes PDF files, and the
    /// file it is told to write: nothing reaches paper.
    #[cfg(windows)]
    fn file_printer(name: &str) -> Option<(print::Device, PathBuf)> {
        let Some(device) = print::Device::open(print::FILE_PRINTER) else {
            eprintln!("skipped: no \"{}\" printer here", print::FILE_PRINTER);
            return None;
        };
        let output = std::env::temp_dir().join(format!("pdfreader-{}-{name}", std::process::id()));
        let _ = std::fs::remove_file(&output);
        Some((device, output))
    }

    #[test]
    #[cfg(windows)]
    fn prints_the_chosen_pages() {
        use hayro::RenderCache;
        use hayro::hayro_interpret::InterpreterSettings;
        use hayro::hayro_syntax::Pdf;

        let Some((device, output)) = file_printer("printed.pdf") else {
            return;
        };
        let mut harness = open_sample("print.pdf");
        let request = print::Request::to_file(device, 1..=2, output.clone());
        harness.state_mut().doc.as_mut().unwrap().print(request);
        harness.step();
        // While it prints, the button is the one that stops it.
        assert!(doc(harness.state()).printing.is_some_and(|(_, total)| total == 2));
        harness.get_by_label_contains("Annuler");
        wait(&mut harness, "the end of printing", |app| doc(app).printing.is_none());
        assert!(harness.state().error.is_none(), "{:?}", harness.state().error);
        harness.get_by_label("Imprimer");

        // The printer writes its file in its own time.
        let start = Instant::now();
        let printed = loop {
            let read = std::fs::read(&output).ok().and_then(|data| Pdf::new(Arc::new(data)).ok());
            if let Some(printed) = read {
                break printed;
            }
            assert!(start.elapsed() < Duration::from_secs(30), "nothing was printed");
            std::thread::sleep(Duration::from_millis(100));
        };
        assert_eq!(printed.pages().len(), 2);

        // Each sheet carries its page as an image: ink where the two lines
        // of text are, near the top, and none in the lower half.
        for page in printed.pages().iter() {
            let image = crate::document::render(
                page,
                &RenderCache::new(),
                &InterpreterSettings::default(),
                1.0,
                0,
                false,
            );
            let [width, height] = image.resolution();
            let ink = |rows: Range<usize>| {
                image.as_raw()[4 * width * rows.start..4 * width * rows.end]
                    .as_chunks::<4>()
                    .0
                    .iter()
                    .filter(|pixel| pixel[0] < 128)
                    .count()
            };
            assert!(ink(0..height / 4) > 200, "{}", ink(0..height / 4));
            assert_eq!(ink(height / 2..height), 0);
        }
        let _ = std::fs::remove_file(&output);
    }

    #[test]
    #[cfg(windows)]
    fn cancels_printing() {
        let Some((device, output)) = file_printer("cancelled.pdf") else {
            return;
        };
        let mut harness = open_sample("print-cancel.pdf");
        let request = print::Request::to_file(device, 0..=11, output.clone());
        harness.state_mut().doc.as_mut().unwrap().print(request);
        harness.step();
        harness.get_by_label_contains("Annuler").click();
        wait(&mut harness, "printing to stop", |app| doc(app).printing.is_none());
        assert!(harness.state().error.is_none(), "{:?}", harness.state().error);
        // The document is still there to read.
        harness.key_press(Key::End);
        wait(&mut harness, "the last page", |app| {
            doc(app).pages[11].texture.is_some()
        });
        let _ = std::fs::remove_file(&output);
    }

    /// Only looks at the menu: choosing an entry would change what opens
    /// PDF files on this computer.
    #[test]
    #[cfg(windows)]
    fn offers_to_open_pdf_files() {
        let mut harness = start(None);
        harness.state_mut().associated = false;
        harness.step();
        harness.get_by_label("Options").click();
        harness.step();
        harness.step();
        harness.get_by_label("Associer les fichiers PDF à ce lecteur");
        assert!(harness.query_by_label("Ne plus associer les fichiers PDF").is_none());

        // Once it is done, the menu offers the next step and the way back.
        harness.state_mut().associated = true;
        harness.step();
        harness.get_by_label("Choisir comme lecteur par défaut…");
        harness.get_by_label("Ne plus associer les fichiers PDF");
        assert!(harness.query_by_label("Associer les fichiers PDF à ce lecteur").is_none());
    }

    #[test]
    fn switches_to_night_mode_and_back() {
        let mut harness = open_sample("night.pdf");
        assert!(!harness.state().night);
        assert!(!doc(harness.state()).pages[0].texture.as_ref().unwrap().night);

        let toggle = |harness: &mut Harness<'_, App>| {
            harness.get_by_label("Options").click();
            harness.step();
            harness.step();
            harness.get_by_label("Mode nuit").click();
            harness.step();
        };
        toggle(&mut harness);
        wait(&mut harness, "the page in night colours", |app| {
            app.night
                && doc(app).pages[0]
                    .texture
                    .as_ref()
                    .is_some_and(|texture| texture.night)
        });
        assert_eq!(harness.ctx.theme(), egui::Theme::Dark);
        assert_eq!(doc(harness.state()).paper(), Color32::from_gray(NIGHT_PAPER));

        // A document opened at night is shown that way from the start.
        let other = temp_file("night-other.pdf", &sample_pdf());
        let ctx = harness.ctx.clone();
        harness.state_mut().open_path(other, &ctx);
        wait(&mut harness, "the other document", |app| {
            app.loading.is_none()
                && doc(app).pages[0]
                    .texture
                    .as_ref()
                    .is_some_and(|texture| texture.night)
        });

        toggle(&mut harness);
        wait(&mut harness, "the page in day colours", |app| {
            !app.night
                && doc(app).pages[0]
                    .texture
                    .as_ref()
                    .is_some_and(|texture| !texture.night)
        });
        assert_eq!(doc(harness.state()).paper(), Color32::WHITE);
    }

    #[test]
    fn draws_a_page_light_on_dark_at_night() {
        use hayro::RenderCache;
        use hayro::hayro_interpret::InterpreterSettings;
        use hayro::hayro_syntax::Pdf;

        let Ok(pdf) = Pdf::new(Arc::new(sample_pdf())) else {
            panic!("the sample opens");
        };
        let draw = |night: bool| {
            crate::document::render(
                &pdf.pages()[0],
                &RenderCache::new(),
                &InterpreterSettings::default(),
                1.0,
                0,
                night,
            )
        };
        let (day, night) = (draw(false), draw(true));
        let [width, height] = day.resolution();
        assert_eq!(night.resolution(), [width, height]);
        // Paper, far from the two lines of text.
        let paper = 4 * (width * (height / 2) + width / 2);
        assert_eq!(day.as_raw()[paper..paper + 3], [255; 3]);
        assert_eq!(night.as_raw()[paper..paper + 3], [NIGHT_PAPER; 3]);
        // The darkest pixel of the day, ink, is the lightest of the night.
        let (index, darkest) = day
            .as_raw()
            .as_chunks::<4>()
            .0
            .iter()
            .enumerate()
            .min_by_key(|(_, pixel)| pixel[0])
            .unwrap();
        assert!(darkest[0] < 20, "{darkest:?}");
        let lightest = night.as_raw().as_chunks::<4>().0.iter().map(|pixel| pixel[0]).max();
        assert_eq!(Some(night.as_raw()[4 * index]), lightest);
        assert!(lightest.unwrap() > 210, "{lightest:?}");
    }

    #[derive(Default)]
    struct MemoryStorage(std::collections::HashMap<String, String>);

    impl eframe::Storage for MemoryStorage {
        fn get_string(&self, key: &str) -> Option<String> {
            self.0.get(key).cloned()
        }

        fn set_string(&mut self, key: &str, value: String) {
            self.0.insert(key.to_owned(), value);
        }

        fn remove_string(&mut self, key: &str) {
            self.0.remove(key);
        }

        fn flush(&mut self) {}
    }

    #[test]
    fn shows_the_table_of_contents() {
        let mut harness = open_sample("outline.pdf");
        let outline = &doc(harness.state()).outline;
        let titles: Vec<_> = outline.iter().map(|entry| entry.title.as_str()).collect();
        assert_eq!(titles, ["Introduction", "Résumé"]);
        assert_eq!(outline[0].target, Some(Target::Page { index: 0, at: None }));
        assert_eq!(outline[0].children.len(), 1);
        assert_eq!(outline[0].children[0].title, "Été");
        assert_eq!(outline[1].target, Some(Target::Page { index: 8, at: None }));

        harness.get_by_label("Sommaire").click();
        harness.step();
        harness.step();
        save(&mut harness, "outline.png");
        // The first level is unfolded.
        harness.get_by_label("Été").click();
        wait(&mut harness, "page 7", |app| doc(app).current_page == 6);
        harness.get_by_label("Résumé").click();
        wait(&mut harness, "page 9", |app| doc(app).current_page == 8);
        harness.get_by_label("Introduction").click();
        wait(&mut harness, "page 1", |app| doc(app).current_page == 0);

        // It takes the place of the thumbnails, and gives it back.
        harness.get_by_label("Miniatures").click();
        harness.step();
        assert!(!doc(harness.state()).show_outline && doc(harness.state()).show_thumbnails);
        harness.get_by_label("Sommaire").click();
        harness.step();
        assert!(doc(harness.state()).show_outline && !doc(harness.state()).show_thumbnails);
    }

    #[test]
    fn has_no_table_of_contents_to_show_without_one() {
        // The protected sample has none.
        let protected = include_bytes!("../testdata/protected.pdf");
        let mut harness = start(Some(temp_file("no-outline.pdf", protected)));
        wait(&mut harness, "the password prompt", |app| app.password.is_some());
        harness.step();
        harness.step();
        harness.event(egui::Event::Text("secret".into()));
        harness.step();
        harness.key_press(Key::Enter);
        wait(&mut harness, "the document", |app| app.doc.is_some());
        assert!(doc(harness.state()).outline.is_empty());
        harness.step();
        assert!(harness.get_by_label("Sommaire").accesskit_node().is_disabled());
    }

    #[test]
    fn keeps_every_control_in_a_narrow_window() {
        let mut harness = open_sample("narrow.pdf");
        harness.key_press_modifiers(Modifiers::COMMAND, Key::F);
        harness.step();
        harness.event(egui::Event::Text("pomme".into()));
        wait(&mut harness, "the matches", |app| doc(app).search_status() == "1 / 3");

        let controls = [
            "Miniatures", "Sommaire", "Ouvrir", "Options", "<", ">", "−", "+", "Pivoter",
            "Imprimer", "1 / 3", "Précédent", "Suivant",
        ];
        for width in [1280.0, 1200.0, 900.0, 640.0] {
            harness.set_size(vec2(width, 500.0));
            harness.step();
            harness.step();
            let places: Vec<Rect> = controls
                .iter()
                .map(|label| {
                    let place = harness.get_by_label(label).accesskit_node().bounding_box();
                    let place = place.unwrap_or_else(|| panic!("{label} is drawn"));
                    Rect::from_min_max(
                        pos2(place.x0 as f32, place.y0 as f32),
                        pos2(place.x1 as f32, place.y1 as f32),
                    )
                })
                .collect();
            for (index, place) in places.iter().enumerate() {
                let label = controls[index];
                assert!(
                    place.left() >= 0.0 && place.right() <= width,
                    "{label} is cut off at {width}: {place:?}"
                );
                for (other, taken) in places.iter().enumerate().skip(index + 1) {
                    assert!(
                        !place.shrink(0.5).intersects(*taken),
                        "{label} and {} overlap at {width}",
                        controls[other]
                    );
                }
            }
            save(&mut harness, &format!("narrow-{width}.png"));
        }
    }

    #[test]
    fn remembers_night_mode() {
        let mut harness = start(None);
        let mut storage = MemoryStorage::default();
        assert!(!stored_night(None));
        assert!(!stored_night(Some(&storage)));

        let ctx = harness.ctx.clone();
        harness.state_mut().set_night(true, &ctx);
        eframe::App::save(harness.state_mut(), &mut storage);
        assert!(stored_night(Some(&storage)));

        harness.state_mut().set_night(false, &ctx);
        eframe::App::save(harness.state_mut(), &mut storage);
        assert!(!stored_night(Some(&storage)));
    }

    #[test]
    fn reports_a_file_that_is_not_a_pdf() {
        let mut harness = open_sample("good.pdf");
        let bad = temp_file("bad.pdf", b"this is not a pdf");
        let ctx = harness.ctx.clone();
        harness.state_mut().open_path(bad, &ctx);
        wait(&mut harness, "the error", |app| app.error.is_some());
        let (message, _) = harness.state().error.as_ref().unwrap();
        assert!(message.ends_with("ce n'est pas un fichier PDF valide."), "{message}");
        // The document that was open stays.
        assert_eq!(doc(harness.state()).pages.len(), 12);

        let mut harness = start(Some(PathBuf::from("does-not-exist.pdf")));
        wait(&mut harness, "the error", |app| app.error.is_some());
        assert!(harness.state().doc.is_none());
    }
}
