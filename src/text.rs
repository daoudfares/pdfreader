//! Text of a page with the position of every character: what search and
//! selection work on.

use std::ops::Range;

use eframe::egui::{Pos2, Rect, Vec2, pos2, vec2};
use hayro::hayro_interpret::font::{Glyph, GlyphRun};
use hayro::hayro_interpret::hayro_cmap::BfString;
use hayro::hayro_interpret::{
    BlendMode, ClipPath, Context, Device, DrawMode, DrawProps, Image, ImageDrawProps,
    InterpreterCache, InterpreterSettings, SoftMask, interpret_page,
};
use hayro::hayro_syntax::page::Page;
use hayro::kurbo;
use hayro::kurbo::BezPath;

use hayro::hayro_interpret::util::TransformExt;

/// Glyph outlines are described in thousandths of the font size.
const UNITS_PER_EM: f64 = 1000.0;
// Fonts do not all expose their metrics here, so every character gets the
// same typical box: it only has to look right as a highlight.
const ASCENT: f64 = 0.78 * UNITS_PER_EM;
const DESCENT: f64 = -0.22 * UNITS_PER_EM;
const FALLBACK_ADVANCE: f64 = 0.5 * UNITS_PER_EM;

/// Horizontal gap between two characters, as a share of the line height,
/// from which they belong to different words.
const WORD_GAP: f32 = 0.15;

pub struct TextChar {
    pub ch: char,
    /// In points, in the unrotated page with the origin at its top left.
    /// Empty for the separators that are not drawn in the PDF.
    pub rect: Rect,
}

#[derive(Default)]
pub struct PageText {
    pub chars: Vec<TextChar>,
    /// `chars` in the form used for comparing, one entry per character.
    folded: Vec<char>,
}

impl PageText {
    pub fn extract(page: &Page<'_>) -> Self {
        let (width, height) = page.render_dimensions();
        let cache = InterpreterCache::new();
        let mut context = Context::new(
            page.initial_transform(true).to_kurbo(),
            kurbo::Rect::new(0.0, 0.0, width as f64, height as f64),
            &cache,
            page.xref(),
            InterpreterSettings::default(),
        );
        let mut extractor = Extractor::default();
        interpret_page(page, &mut context, &mut extractor);

        let folded = extractor.chars.iter().map(|c| fold(c.ch)).collect();
        Self {
            chars: extractor.chars,
            folded,
        }
    }

    /// Every place where `needle` (already folded) occurs, without overlaps.
    pub fn find(&self, needle: &[char]) -> Vec<Range<usize>> {
        let mut found = Vec::new();
        if needle.is_empty() || needle.len() > self.folded.len() {
            return found;
        }
        let mut start = 0;
        while start + needle.len() <= self.folded.len() {
            if self.folded[start..start + needle.len()] == *needle {
                found.push(start..start + needle.len());
                start += needle.len();
            } else {
                start += 1;
            }
        }
        found
    }

    /// One rectangle per line of text covered by `range`.
    pub fn line_rects(&self, range: Range<usize>) -> Vec<Rect> {
        let mut lines: Vec<Rect> = Vec::new();
        for c in &self.chars[range] {
            if c.rect.width() <= 0.0 {
                continue;
            }
            match lines.last_mut() {
                Some(line) if same_line(*line, c.rect) => *line = line.union(c.rect),
                _ => lines.push(c.rect),
            }
        }
        lines
    }

    pub fn text(&self, range: Range<usize>) -> String {
        self.chars[range].iter().map(|c| c.ch).collect()
    }

    /// The drawn character under `pos`, if any.
    pub fn char_at(&self, pos: Pos2) -> Option<usize> {
        self.chars.iter().position(|c| c.rect.contains(pos))
    }

    /// The drawn character closest to `pos`.
    pub fn nearest_char(&self, pos: Pos2) -> Option<usize> {
        self.chars
            .iter()
            .enumerate()
            .filter(|(_, c)| c.rect.width() > 0.0)
            .min_by(|(_, a), (_, b)| {
                a.rect
                    .distance_sq_to_pos(pos)
                    .total_cmp(&b.rect.distance_sq_to_pos(pos))
            })
            .map(|(index, _)| index)
    }
}

fn same_line(a: Rect, b: Rect) -> bool {
    (a.center().y - b.center().y).abs() < a.height().max(b.height()) * 0.5
}

/// The form in which text is compared: case and the usual Latin accents are
/// ignored, every kind of blank is a space.
pub fn fold(c: char) -> char {
    let c = c.to_lowercase().next().unwrap_or(c);
    match c {
        'à' | 'â' | 'ä' | 'á' | 'ã' | 'å' => 'a',
        'ç' => 'c',
        'é' | 'è' | 'ê' | 'ë' => 'e',
        'î' | 'ï' | 'í' | 'ì' => 'i',
        'ñ' => 'n',
        'ô' | 'ö' | 'ó' | 'ò' | 'õ' => 'o',
        'ù' | 'û' | 'ü' | 'ú' => 'u',
        'ÿ' | 'ý' => 'y',
        '’' => '\'',
        _ if c.is_whitespace() => ' ',
        _ => c,
    }
}

pub fn fold_query(query: &str) -> Vec<char> {
    query.chars().map(fold).collect()
}

/// Size of a page of `size` after `turns` quarter turns clockwise.
pub fn rotate_size(size: Vec2, turns: u8) -> Vec2 {
    if turns % 2 == 1 {
        vec2(size.y, size.x)
    } else {
        size
    }
}

/// Where the point `p` of a page of `size` lands after `turns` quarter turns
/// clockwise. Both positions are relative to the top left of the page.
pub fn rotate_pos(p: Pos2, size: Vec2, turns: u8) -> Pos2 {
    match turns % 4 {
        0 => p,
        1 => pos2(size.y - p.y, p.x),
        2 => pos2(size.x - p.x, size.y - p.y),
        _ => pos2(p.y, size.x - p.x),
    }
}

/// Inverse of [`rotate_pos`]: `size` is still the size before rotation.
pub fn unrotate_pos(p: Pos2, size: Vec2, turns: u8) -> Pos2 {
    rotate_pos(p, rotate_size(size, turns), (4 - turns % 4) % 4)
}

pub fn rotate_rect(rect: Rect, size: Vec2, turns: u8) -> Rect {
    Rect::from_two_pos(
        rotate_pos(rect.min, size, turns),
        rotate_pos(rect.max, size, turns),
    )
}

/// Collects the characters a page draws instead of painting them.
#[derive(Default)]
struct Extractor {
    chars: Vec<TextChar>,
    last_drawn: Option<Rect>,
}

impl Extractor {
    fn push(&mut self, ch: char, rect: Rect) {
        if ch.is_control() {
            return;
        }
        // PDF text has no line breaks and often no spaces: both are positions
        // on the page. Put them back so that words can be searched and copied.
        let after_blank = self.chars.last().is_none_or(|c| c.ch.is_whitespace());
        if let Some(previous) = self.last_drawn
            && !after_blank
            && !ch.is_whitespace()
        {
            let separator = if !same_line(previous, rect) {
                Some('\n')
            } else {
                let gap = WORD_GAP * previous.height();
                let apart = rect.left() - previous.right() > gap || rect.right() < previous.left();
                apart.then_some(' ')
            };
            if let Some(separator) = separator {
                self.chars.push(TextChar {
                    ch: separator,
                    rect: Rect::from_min_size(previous.right_top(), Vec2::ZERO),
                });
            }
        }
        self.chars.push(TextChar { ch, rect });
        self.last_drawn = Some(rect);
    }
}

impl<'a> Device<'a> for Extractor {
    fn draw_glyph_run(&mut self, run: &GlyphRun<'_, 'a>, props: DrawProps<'a>, _: &DrawMode) {
        for glyph in run.glyphs() {
            let Some(text) = glyph.as_unicode() else {
                continue;
            };
            let advance = match &**glyph {
                Glyph::Outline(outline) => outline.advance_width(),
                Glyph::Type3(type3) => type3.advance_width(),
            };
            let advance = advance
                .map(f64::from)
                .filter(|width| *width > 0.0)
                .unwrap_or(FALLBACK_ADVANCE);

            let to_page = props.transform * glyph.transform();
            let bounds =
                to_page.transform_rect_bbox(kurbo::Rect::new(0.0, DESCENT, advance, ASCENT));
            let rect = Rect::from_min_max(
                pos2(bounds.x0 as f32, bounds.y0 as f32),
                pos2(bounds.x1 as f32, bounds.y1 as f32),
            );
            match text {
                BfString::Char(ch) => self.push(ch, rect),
                // A ligature: several characters drawn as one glyph.
                BfString::String(string) => string.chars().for_each(|ch| self.push(ch, rect)),
            }
        }
    }

    fn draw_path(&mut self, _: &BezPath, _: DrawProps<'a>, _: &DrawMode) {}
    fn push_clip_path(&mut self, _: &ClipPath) {}
    fn push_transparency_group(
        &mut self,
        _: f32,
        _: Option<SoftMask<'a>>,
        _: BlendMode,
        _: bool,
        _: bool,
    ) {
    }
    fn draw_image(&mut self, _: Image<'a, '_>, _: ImageDrawProps<'a>) {}
    fn pop_clip(&mut self) {}
    fn pop_transparency_group(&mut self) {}
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn folding_ignores_case_and_accents() {
        assert_eq!(fold_query("Résumé À\u{a0}l’œil"), fold_query("resume a l'œil"));
    }

    #[test]
    fn rotation_round_trips() {
        let size = vec2(600.0, 800.0);
        let p = pos2(100.0, 250.0);
        for turns in 0..4 {
            let rotated = rotate_pos(p, size, turns);
            let rotated_size = rotate_size(size, turns);
            assert!(rotated.x >= 0.0 && rotated.x <= rotated_size.x);
            assert!(rotated.y >= 0.0 && rotated.y <= rotated_size.y);
            assert_eq!(unrotate_pos(rotated, size, turns), p);
        }
        // A quarter turn clockwise sends the top left corner to the top right.
        assert_eq!(rotate_pos(pos2(0.0, 0.0), size, 1), pos2(800.0, 0.0));
    }
}
