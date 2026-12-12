//! Where a document leads: the links of a page, areas that open a web address
//! or another place in the document, and its table of contents.

use std::collections::HashMap;

use eframe::egui::{Pos2, Rect, pos2};
use hayro::hayro_interpret::util::TransformExt;
use hayro::hayro_syntax::object::{self, Array, Dict, MaybeRef, Name, Object, ObjectIdentifier};
use hayro::hayro_syntax::page::{Page, Pages};
use hayro::kurbo;

/// Named destinations and the table of contents are trees: deeper than
/// this, they are broken.
const MAX_TREE_DEPTH: usize = 32;
/// A table of contents is not read past this many entries: one that loops
/// back on itself would never end.
const MAX_OUTLINE_ENTRIES: usize = 5000;

pub struct Link {
    /// In points, in the unrotated page with the origin at its top left.
    pub rect: Rect,
    pub target: Target,
}

#[derive(Clone, Debug, PartialEq)]
pub enum Target {
    Url(String),
    Page {
        index: usize,
        /// The point of the page to show, in the same coordinates as
        /// [`Link::rect`], when the link names one.
        at: Option<Pos2>,
    },
}

/// An entry of the table of contents.
pub struct OutlineEntry {
    pub title: String,
    /// Where it leads, when that is a place this program can go to.
    pub target: Option<Target>,
    pub children: Vec<OutlineEntry>,
}

/// What is needed from the document to tell where its links lead.
pub struct LinkReader<'a> {
    pages: &'a [Page<'a>],
    by_object: HashMap<ObjectIdentifier, usize>,
    catalog: Option<Dict<'a>>,
}

impl<'a> LinkReader<'a> {
    pub fn new(pages: &'a Pages<'a>) -> Self {
        let by_object = pages
            .iter()
            .enumerate()
            .filter_map(|(index, page)| Some((page.raw().obj_id()?, index)))
            .collect();
        let xref = pages.xref();
        Self {
            pages,
            by_object,
            catalog: xref.get(xref.root_id()),
        }
    }

    pub fn links(&self, page: &Page<'a>) -> Vec<Link> {
        let Some(annotations) = page.raw().get::<Array<'a>>(b"Annots") else {
            return Vec::new();
        };
        let to_page = page.initial_transform(true).to_kurbo();
        annotations
            .iter::<Dict<'a>>()
            .filter_map(|annotation| {
                if annotation.get::<Name<'a>>(b"Subtype")?.as_str() != "Link" {
                    return None;
                }
                let area = annotation.get::<object::Rect>(b"Rect")?;
                let target = self.target(&annotation)?;
                let area = to_page
                    .transform_rect_bbox(kurbo::Rect::new(area.x0, area.y0, area.x1, area.y1));
                Some(Link {
                    rect: Rect::from_min_max(
                        pos2(area.x0 as f32, area.y0 as f32),
                        pos2(area.x1 as f32, area.y1 as f32),
                    ),
                    target,
                })
            })
            .collect()
    }

    /// The table of contents, empty when the document has none.
    pub fn outline(&self) -> Vec<OutlineEntry> {
        let root = self
            .catalog
            .as_ref()
            .and_then(|catalog| catalog.get::<Dict<'a>>(b"Outlines"));
        let mut left = MAX_OUTLINE_ENTRIES;
        match root {
            Some(root) => self.outline_under(&root, 0, &mut left),
            None => Vec::new(),
        }
    }

    /// The entries listed under `parent`. `left` is how many more may be
    /// read in the whole table.
    fn outline_under(&self, parent: &Dict<'a>, depth: usize, left: &mut usize) -> Vec<OutlineEntry> {
        let mut entries = Vec::new();
        if depth > MAX_TREE_DEPTH {
            return entries;
        }
        let mut next = parent.get::<Dict<'a>>(b"First");
        while let Some(entry) = next
            && *left > 0
        {
            *left -= 1;
            let title = entry
                .get::<object::String<'a>>(b"Title")
                .map(|title| text_string(title.as_bytes()))
                .unwrap_or_default();
            entries.push(OutlineEntry {
                title,
                // An entry says where it leads the way a link does.
                target: self.target(&entry),
                children: self.outline_under(&entry, depth + 1, left),
            });
            next = entry.get::<Dict<'a>>(b"Next");
        }
        entries
    }

    /// Where a link, or an entry of the table of contents, leads.
    fn target(&self, annotation: &Dict<'a>) -> Option<Target> {
        let Some(action) = annotation.get::<Dict<'a>>(b"A") else {
            return self.destination(annotation.get(b"Dest")?);
        };
        match action.get::<Name<'a>>(b"S")?.as_str() {
            "URI" => {
                let address = action.get::<object::String<'a>>(b"URI")?;
                let address = String::from_utf8_lossy(address.as_bytes()).trim().to_owned();
                opens_safely(&address).then_some(Target::Url(address))
            }
            "GoTo" => self.destination(action.get(b"D")?),
            _ => None,
        }
    }

    fn destination(&self, destination: Object<'a>) -> Option<Target> {
        let place = match destination {
            Object::Array(place) => place,
            Object::Name(name) => self.named(&name)?,
            Object::String(name) => self.named(name.as_bytes())?,
            _ => return None,
        };
        let mut items = place.raw_iter();
        let MaybeRef::Ref(page) = items.next()? else {
            return None;
        };
        let index = *self.by_object.get(&page.into())?;

        // What follows the page says how to show it: only the point to bring
        // into view is used.
        let Some(MaybeRef::NotRef(Object::Name(fit))) = items.next() else {
            return Some(Target::Page { index, at: None });
        };
        let mut number = || match items.next() {
            Some(MaybeRef::NotRef(value)) => value.into_f32(),
            _ => None,
        };
        let (left, top) = match fit.as_str() {
            "XYZ" => {
                let left = number();
                (left, number())
            }
            "FitH" | "FitBH" => (None, number()),
            "FitR" => {
                let left = number();
                number();
                number();
                (left, number())
            }
            _ => (None, None),
        };
        let at = top.map(|top| {
            let page = &self.pages[index];
            let left = left.map_or(page.intersected_crop_box().x0, f64::from);
            let point = page.initial_transform(true).to_kurbo() * kurbo::Point::new(left, top as f64);
            pos2(point.x as f32, point.y as f32)
        });
        Some(Target::Page { index, at })
    }

    /// The place a destination name stands for.
    fn named(&self, name: &[u8]) -> Option<Array<'a>> {
        let catalog = self.catalog.as_ref()?;
        // Two generations of the format: a plain dictionary, then a tree.
        let listed = catalog
            .get::<Dict<'a>>(b"Dests")
            .and_then(|places| places.get::<Object<'a>>(name));
        let place = match listed {
            Some(place) => place,
            None => {
                let tree = catalog.get::<Dict<'a>>(b"Names")?.get::<Dict<'a>>(b"Dests")?;
                find_in_tree(&tree, name, 0)?
            }
        };
        match place {
            Object::Array(place) => Some(place),
            Object::Dict(wrapped) => wrapped.get(b"D"),
            _ => None,
        }
    }
}

/// The value stored under `key` in a name tree.
fn find_in_tree<'a>(node: &Dict<'a>, key: &[u8], depth: usize) -> Option<Object<'a>> {
    if depth > MAX_TREE_DEPTH {
        return None;
    }
    if let Some(names) = node.get::<Array<'a>>(b"Names") {
        let mut entries = names.iter::<Object<'a>>();
        while let (Some(name), Some(value)) = (entries.next(), entries.next()) {
            if name.into_string().is_some_and(|name| name.as_bytes() == key) {
                return Some(value);
            }
        }
    }
    node.get::<Array<'a>>(b"Kids")?.iter::<Dict<'a>>().find_map(|kid| {
        // A node says which keys it covers; one that does not is searched.
        let covers = kid.get::<Array<'a>>(b"Limits").is_none_or(|limits| {
            let mut limits = limits.iter::<object::String<'a>>();
            match (limits.next(), limits.next()) {
                (Some(first), Some(last)) => first.as_bytes() <= key && key <= last.as_bytes(),
                _ => true,
            }
        });
        covers.then(|| find_in_tree(&kid, key, depth + 1)).flatten()
    })
}

/// Text meant to be read, such as a title, as PDF stores it: UTF-16 or UTF-8
/// when it starts with their mark, else one byte per character.
fn text_string(bytes: &[u8]) -> String {
    let utf16 = |bytes: &[u8], unit: fn([u8; 2]) -> u16| {
        let units: Vec<u16> = bytes.as_chunks::<2>().0.iter().map(|pair| unit(*pair)).collect();
        String::from_utf16_lossy(&units)
    };
    let text = match bytes {
        [0xFE, 0xFF, rest @ ..] => utf16(rest, u16::from_be_bytes),
        [0xFF, 0xFE, rest @ ..] => utf16(rest, u16::from_le_bytes),
        [0xEF, 0xBB, 0xBF, rest @ ..] => String::from_utf8_lossy(rest).into_owned(),
        _ => bytes.iter().map(|byte| pdf_doc_char(*byte)).collect(),
    };
    // Line breaks and the like have no place in a title.
    let text: String = text
        .chars()
        .map(|c| if c.is_control() { ' ' } else { c })
        .collect();
    text.trim().to_owned()
}

/// A character of the one-byte encoding of PDF text: Latin-1, except for two
/// ranges that hold accents and typographic signs.
fn pdf_doc_char(byte: u8) -> char {
    const ACCENTS: [char; 8] = ['˘', 'ˇ', 'ˆ', '˙', '˝', '˛', '˚', '˜'];
    const SIGNS: [char; 33] = [
        '•', '†', '‡', '…', '—', '–', 'ƒ', '⁄', '‹', '›', '−', '‰', '„', '“', '”', '‘', '’', '‚',
        '™', 'ﬁ', 'ﬂ', 'Ł', 'Œ', 'Š', 'Ÿ', 'Ž', 'ı', 'ł', 'œ', 'š', 'ž', '\u{fffd}', '€',
    ];
    match byte {
        0x18..=0x1F => ACCENTS[(byte - 0x18) as usize],
        0x80..=0xA0 => SIGNS[(byte - 0x80) as usize],
        _ => byte as char,
    }
}

/// A document can name any address: only those that open a web page or start
/// a message are followed, never a file or a program of this computer.
fn opens_safely(address: &str) -> bool {
    let address = address.to_ascii_lowercase();
    ["http://", "https://", "mailto:"]
        .iter()
        .any(|scheme| address.starts_with(scheme))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn titles_are_read_in_every_encoding() {
        assert_eq!(text_string(b"R\xe9sum\xe9 \x85 \x9cuvre \xa0"), "Résumé – œuvre €");
        assert_eq!(text_string(b"\xfe\xff\x00\xc9\x00t\x00\xe9"), "Été");
        assert_eq!(text_string(b"\xff\xfe\xc9\x00t\x00\xe9\x00"), "Été");
        assert_eq!(text_string("\u{feff}Été 日本".as_bytes()), "Été 日本");
        // An astral character, as a pair of UTF-16 units.
        assert_eq!(text_string(b"\xfe\xff\xd8\x3d\xdc\xd6"), "📖");
        assert_eq!(text_string(b"  Deux\r\nlignes "), "Deux  lignes");
        assert_eq!(text_string(b""), "");
    }

    #[test]
    fn only_web_and_mail_addresses_are_followed() {
        assert!(opens_safely("https://example.com/a?b=c"));
        assert!(opens_safely("HTTP://EXAMPLE.COM"));
        assert!(opens_safely("mailto:someone@example.com"));
        assert!(!opens_safely("file:///C:/Windows/System32/calc.exe"));
        assert!(!opens_safely("javascript:alert(1)"));
        assert!(!opens_safely("C:\\Windows\\System32\\calc.exe"));
        assert!(!opens_safely("ms-settings:privacy"));
    }
}
