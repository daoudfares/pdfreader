//! Printing is only written for Windows: elsewhere the window does not offer
//! it, and nothing here can be reached.

use std::convert::Infallible;

use eframe::egui::ColorImage;

/// Whether this system can print: the window offers it only then.
pub const AVAILABLE: bool = false;

pub struct Request(Infallible);

impl Request {
    pub fn page_count(&self) -> usize {
        match self.0 {}
    }
}

pub fn ask(_page_count: usize, _name: &str) -> Option<Request> {
    None
}

pub struct Placement {
    pub scale: f32,
    pub turns: u8,
}

pub struct Run(Infallible);

impl Run {
    pub fn begin(request: Request) -> Result<Self, String> {
        match request.0 {}
    }

    pub fn next_page(&self) -> Option<usize> {
        match self.0 {}
    }

    pub fn progress(&self) -> (usize, usize) {
        match self.0 {}
    }

    pub fn placement(&self, _size: (f32, f32)) -> Placement {
        match self.0 {}
    }

    pub fn print(&mut self, _image: &ColorImage, _placement: &Placement) -> Result<(), String> {
        match self.0 {}
    }

    pub fn finish(self) -> Result<(), String> {
        match self.0 {}
    }
}
