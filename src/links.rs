//! Links of a page: the areas that lead to a web address or to another place
//! in the document.

use std::collections::HashMap;

use eframe::egui::{Pos2, Rect, pos2};
use hayro::hayro_interpret::util::TransformExt;
use hayro::hayro_syntax::object::{self, Array, Dict, MaybeRef, Name, Object, ObjectIdentifier};
use hayro::hayro_syntax::page::{Page, Pages};
use hayro::kurbo;

/// Named destinations are looked up in a tree: deeper than this, it is broken.
const MAX_TREE_DEPTH: usize = 32;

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
