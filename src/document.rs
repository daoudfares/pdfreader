//! An open PDF. Parsing, rendering and text extraction run on a worker thread
//! so that the window never waits for them.

use std::collections::VecDeque;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::sync::mpsc::{Receiver, Sender, TryRecvError, channel};

use eframe::egui::{ColorImage, Context, Vec2, vec2};
use hayro::hayro_interpret::InterpreterSettings;
use hayro::hayro_interpret::util::TransformExt;
use hayro::hayro_syntax::page::Page;
use hayro::hayro_syntax::{DecryptionError, LoadPdfError, Pdf};
use hayro::kurbo::Affine;
use hayro::vello_cpu::color::palette::css::WHITE;
use hayro::vello_cpu::{Pixmap, RasterizerSettings, RenderContext, Resources, TargetInit};
use hayro::{RenderCache, RenderSettings, render_into};

use crate::links::{Link, LinkReader, OutlineEntry};
use crate::print;
use crate::text::PageText;

/// Pages this far outside the visible ones are still worth rendering.
pub const KEEP_AROUND: usize = 3;

/// Paper and ink of the night mode: not quite black, not quite white, which
/// tire the eyes in the dark.
pub const NIGHT_PAPER: u8 = 28;
const NIGHT_INK: u8 = 232;

pub enum Source {
    File(PathBuf),
    /// Content already read, for a second try with a password.
    Bytes(Arc<Vec<u8>>),
}

pub enum Job {
    Page {
        index: usize,
        /// Pixels per PDF point.
        scale: f32,
        /// Quarter turns clockwise.
        turns: u8,
        /// Light on dark instead of dark on light.
        night: bool,
        generation: u64,
    },
    Thumbnail {
        index: usize,
        scale: f32,
        night: bool,
    },
    Text {
        index: usize,
    },
    /// Pages are printed one at a time, when nothing is waiting to be shown.
    Print(print::Request),
    CancelPrint,
}

pub enum Event {
    /// The document is open. Sizes are in points, before any rotation by the
    /// user. `outline` is its table of contents, empty if it has none.
    Loaded {
        page_sizes: Vec<Vec2>,
        outline: Vec<OutlineEntry>,
    },
    PasswordNeeded { data: Arc<Vec<u8>> },
    LoadFailed(String),
    Page {
        index: usize,
        scale: f32,
        turns: u8,
        night: bool,
        image: ColorImage,
    },
    /// The page was no longer wanted when its turn came, or it could not be
    /// rendered (`failed`).
    PageSkipped {
        index: usize,
        scale: f32,
        turns: u8,
        night: bool,
        failed: bool,
    },
    Thumbnail {
        index: usize,
        night: bool,
        image: Option<ColorImage>,
    },
    /// What a page says and where it leads: the answer to [`Job::Text`].
    Text {
        index: usize,
        text: PageText,
        links: Vec<Link>,
    },
    /// Pages printed so far, and pages to print in all.
    PrintProgress { done: usize, total: usize },
    /// Printing is over: done, cancelled, or failed for the reason given.
    Printed(Result<(), String>),
}

/// What the window currently shows, read by the worker to drop page renders
/// that are out of date by the time they are reached.
#[derive(Default)]
pub struct View {
    pub generation: AtomicU64,
    pub first_visible: AtomicUsize,
    pub last_visible: AtomicUsize,
}

pub struct Worker {
    jobs: Sender<Job>,
    pub events: Receiver<Event>,
    pub view: Arc<View>,
}

impl Worker {
    /// Starts loading `source`. `repaint` is asked for a new frame each time
    /// an event is ready.
    pub fn open(source: Source, password: String, repaint: Context) -> Self {
        let (jobs, job_queue) = channel();
        let (event_sink, events) = channel();
        let view = Arc::new(View::default());
        let worker_view = view.clone();
        std::thread::spawn(move || {
            let send = |event| {
                let delivered = event_sink.send(event).is_ok();
                repaint.request_repaint();
                delivered
            };
            run(source, &password, &job_queue, &worker_view, &send);
        });
        Self { jobs, events, view }
    }

    pub fn request(&self, job: Job) {
        // Fails only once the worker has stopped, which the events report.
        let _ = self.jobs.send(job);
    }
}

fn run(
    source: Source,
    password: &str,
    jobs: &Receiver<Job>,
    view: &View,
    send: &dyn Fn(Event) -> bool,
) {
    let data = match source {
        Source::Bytes(data) => data,
        Source::File(path) => match std::fs::read(&path) {
            Ok(bytes) => Arc::new(bytes),
            Err(error) => {
                send(Event::LoadFailed(format!("lecture impossible ({error}).")));
                return;
            }
        },
    };
    let pdf = match Pdf::new_with_password(data.clone(), password) {
        Ok(pdf) => pdf,
        Err(LoadPdfError::Decryption(DecryptionError::PasswordProtected)) => {
            send(Event::PasswordNeeded { data });
            return;
        }
        Err(LoadPdfError::Decryption(_)) => {
            send(Event::LoadFailed("chiffrement non pris en charge.".into()));
            return;
        }
        Err(LoadPdfError::Invalid) => {
            send(Event::LoadFailed("ce n'est pas un fichier PDF valide.".into()));
            return;
        }
    };
    let pages = pdf.pages();
    if pages.is_empty() {
        send(Event::LoadFailed("le document ne contient aucune page.".into()));
        return;
    }
    let page_sizes = pages
        .iter()
        .map(|page| {
            let (width, height) = page.render_dimensions();
            vec2(width, height)
        })
        .collect();
    let link_reader = LinkReader::new(pages);
    let outline = catch_unwind(AssertUnwindSafe(|| link_reader.outline())).unwrap_or_default();
    if !send(Event::Loaded { page_sizes, outline }) {
        return;
    }

    let settings = InterpreterSettings::default();
    let mut cache = RenderCache::new();
    let mut queue = Queue::default();
    let mut printing: Option<print::Run> = None;
    'serve: loop {
        let mut received = Vec::new();
        if queue.is_empty() && printing.is_none() {
            match jobs.recv() {
                Ok(job) => received.push(job),
                Err(_) => break 'serve,
            }
        }
        loop {
            match jobs.try_recv() {
                Ok(job) => received.push(job),
                Err(TryRecvError::Empty) => break,
                Err(TryRecvError::Disconnected) => break 'serve,
            }
        }
        for job in received {
            match job {
                Job::Print(request) => match print::Run::begin(request) {
                    Ok(run) => printing = Some(run),
                    Err(reason) => {
                        send(Event::Printed(Err(reason)));
                    }
                },
                // Dropped unfinished, the document is withdrawn.
                Job::CancelPrint => {
                    if printing.take().is_some() {
                        send(Event::Printed(Ok(())));
                    }
                }
                job => queue.push(job),
            }
        }

        let Some(job) = queue.pop() else {
            // Nothing to show: time for one page of the document being
            // printed.
            if let Some(mut run) = printing.take() {
                let event = match print_next(&mut run, pages, &mut cache, &settings) {
                    Err(reason) => Event::Printed(Err(reason)),
                    Ok(()) if run.next_page().is_none() => Event::Printed(run.finish()),
                    Ok(()) => {
                        let (done, total) = run.progress();
                        printing = Some(run);
                        Event::PrintProgress { done, total }
                    }
                };
                if !send(event) {
                    break 'serve;
                }
            }
            continue;
        };

        let event = match job {
            Job::Page {
                index,
                scale,
                turns,
                night,
                generation,
            } => {
                let Some(page) = pages.get(index) else { continue };
                let first = view.first_visible.load(Ordering::Relaxed);
                let last = view.last_visible.load(Ordering::Relaxed);
                let wanted = generation == view.generation.load(Ordering::Relaxed)
                    && index + KEEP_AROUND >= first
                    && index <= last + KEEP_AROUND;
                let image = wanted.then(|| {
                    guarded(&mut cache, |cache| {
                        render(page, cache, &settings, scale, turns, night)
                    })
                });
                match image {
                    Some(Some(image)) => Event::Page {
                        index,
                        scale,
                        turns,
                        night,
                        image,
                    },
                    other => Event::PageSkipped {
                        index,
                        scale,
                        turns,
                        night,
                        failed: other.is_some(),
                    },
                }
            }
            Job::Thumbnail {
                index,
                scale,
                night,
            } => {
                let Some(page) = pages.get(index) else { continue };
                Event::Thumbnail {
                    index,
                    night,
                    image: guarded(&mut cache, |cache| {
                        render(page, cache, &settings, scale, 0, night)
                    }),
                }
            }
            Job::Text { index } => {
                let Some(page) = pages.get(index) else { continue };
                Event::Text {
                    index,
                    text: catch_unwind(AssertUnwindSafe(|| PageText::extract(page)))
                        .unwrap_or_default(),
                    links: catch_unwind(AssertUnwindSafe(|| link_reader.links(page)))
                        .unwrap_or_default(),
                }
            }
            Job::Print(_) | Job::CancelPrint => continue,
        };
        if !send(event) {
            break 'serve;
        }
    }

    // The window let go of the document: what it sent to the printer is
    // still printed to the end.
    if let Some(mut run) = printing {
        while run.next_page().is_some() {
            if print_next(&mut run, pages, &mut cache, &settings).is_err() {
                return;
            }
        }
        let _ = run.finish();
    }
}

/// Draws and prints the next page of `run`.
fn print_next<'a>(
    run: &mut print::Run,
    pages: &'a [Page<'a>],
    cache: &mut RenderCache<'a>,
    settings: &InterpreterSettings,
) -> Result<(), String> {
    let Some(index) = run.next_page() else {
        return Ok(());
    };
    let unreadable = || format!("la page {} n'a pas pu être dessinée.", index + 1);
    let page = pages.get(index).ok_or_else(unreadable)?;
    let placement = run.placement(page.render_dimensions());
    // Paper is white: a page is never printed in its night colours.
    let image = guarded(cache, |cache| {
        render(page, cache, settings, placement.scale, placement.turns, false)
    })
    .ok_or_else(unreadable)?;
    run.print(&image, &placement)
}

/// Runs a render and survives a panic of the PDF engine on a broken page: the
/// page is reported as failed and the cache, possibly left half updated, is
/// replaced.
fn guarded<'a, T>(
    cache: &mut RenderCache<'a>,
    render: impl FnOnce(&RenderCache<'a>) -> T,
) -> Option<T> {
    let result = catch_unwind(AssertUnwindSafe(|| render(cache))).ok();
    if result.is_none() {
        *cache = RenderCache::new();
    }
    result
}

pub(crate) fn render<'a>(
    page: &'a Page<'a>,
    cache: &RenderCache<'a>,
    settings: &InterpreterSettings,
    scale: f32,
    turns: u8,
    night: bool,
) -> ColorImage {
    let (width, height) = page.render_dimensions();
    let (width, height) = (width as f64, height as f64);
    // Quarter turns clockwise, each moved back into the positive quadrant.
    let (rotation, width, height) = match turns % 4 {
        0 => (Affine::IDENTITY, width, height),
        1 => (Affine::new([0.0, 1.0, -1.0, 0.0, height, 0.0]), height, width),
        2 => (Affine::new([-1.0, 0.0, 0.0, -1.0, width, height]), width, height),
        _ => (Affine::new([0.0, -1.0, 1.0, 0.0, 0.0, width]), height, width),
    };
    let scale = scale as f64;
    let pixel_width = (width * scale).round().clamp(1.0, u16::MAX as f64) as u16;
    let pixel_height = (height * scale).round().clamp(1.0, u16::MAX as f64) as u16;

    let mut context = RenderContext::new(pixel_width, pixel_height);
    let transform = Affine::scale(scale) * rotation * page.initial_transform(true).to_kurbo();
    render_into(
        page,
        cache,
        settings,
        &RenderSettings::default(),
        &mut context,
        transform,
    );
    context.flush();

    let mut pixmap = Pixmap::new(pixel_width, pixel_height);
    context.render_with(
        &mut pixmap,
        &mut Resources::default(),
        RasterizerSettings {
            target_init: TargetInit::Clear(WHITE),
            ..Default::default()
        },
    );
    let size = [pixel_width as usize, pixel_height as usize];
    if night {
        let mut pixels = pixmap.data_as_u8_slice().to_vec();
        to_night(&mut pixels);
        ColorImage::from_rgba_premultiplied(size, &pixels)
    } else {
        ColorImage::from_rgba_premultiplied(size, pixmap.data_as_u8_slice())
    }
}

/// Turns opaque pixels (red, green, blue, alpha) into their night colours:
/// what was light becomes dark and what was dark light, and a colour keeps
/// its hue, so that a red title stays red and a picture is not a negative.
fn to_night(pixels: &mut [u8]) {
    let range = (NIGHT_INK - NIGHT_PAPER) as i32;
    for pixel in pixels.as_chunks_mut::<4>().0 {
        let [red, green, blue, _] = *pixel;
        let lightest = red.max(green).max(blue) as i32;
        let darkest = red.min(green).min(blue) as i32;
        // Lightness is mirrored: the three channels move by the same amount,
        // which leaves them between 0 and 255.
        let shift = 255 - lightest - darkest;
        for channel in &mut pixel[..3] {
            let mirrored = *channel as i32 + shift;
            *channel = (NIGHT_PAPER as i32 + mirrored * range / 255) as u8;
        }
    }
}

/// Jobs waiting for the worker. Pages come first, the most recently asked
/// first since it is the one on screen; then text, then thumbnails.
#[derive(Default)]
struct Queue {
    pages: Vec<Job>,
    texts: VecDeque<Job>,
    thumbnails: VecDeque<Job>,
}

impl Queue {
    fn push(&mut self, job: Job) {
        match job {
            Job::Page { .. } => self.pages.push(job),
            Job::Text { .. } => self.texts.push_back(job),
            Job::Thumbnail { .. } => self.thumbnails.push_back(job),
            // Handled as they arrive.
            Job::Print(_) | Job::CancelPrint => {}
        }
    }

    fn pop(&mut self) -> Option<Job> {
        self.pages
            .pop()
            .or_else(|| self.texts.pop_front())
            .or_else(|| self.thumbnails.pop_front())
    }

    fn is_empty(&self) -> bool {
        self.pages.is_empty() && self.texts.is_empty() && self.thumbnails.is_empty()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn night_swaps_light_and_dark_and_keeps_hues() {
        let mut pixels = [
            255, 255, 255, 255, // paper
            0, 0, 0, 255, // ink
            200, 0, 0, 255, // a red title
            230, 240, 255, 255, // a pale blue box
        ];
        to_night(&mut pixels);
        let pixel = |index: usize| &pixels[4 * index..4 * index + 3];
        assert_eq!(pixel(0), [NIGHT_PAPER; 3]);
        assert_eq!(pixel(1), [NIGHT_INK; 3]);
        // Still red, and lighter than the paper around it.
        let [red, green, blue] = *pixel(2) else { unreachable!() };
        assert!(red > 150 && green == blue && green < 90, "{:?}", pixel(2));
        // Still bluish, now dark.
        let [red, green, blue] = *pixel(3) else { unreachable!() };
        assert!(blue > green && green > red && blue < 80, "{:?}", pixel(3));
        // Opacity is not touched.
        assert!(pixels.iter().skip(3).step_by(4).all(|alpha| *alpha == 255));
    }
}
