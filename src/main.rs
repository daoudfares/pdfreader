// No console window next to the app on Windows, except in debug builds.
#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod app;
#[cfg_attr(windows, path = "associate_windows.rs")]
#[cfg_attr(not(windows), path = "associate_none.rs")]
mod associate;
mod document;
mod links;
#[cfg_attr(windows, path = "print_windows.rs")]
#[cfg_attr(not(windows), path = "print_none.rs")]
mod print;
mod text;

use std::path::PathBuf;

use eframe::egui;

fn main() -> eframe::Result {
    // "Open with" and double-clicking a PDF pass the file as first argument.
    let file = std::env::args_os().nth(1).map(PathBuf::from);

    let icon = eframe::icon_data::from_png_bytes(include_bytes!("../assets/icon.png"))
        .expect("the bundled icon is a valid PNG");
    let options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_title("Lecteur PDF")
            .with_inner_size([1280.0, 850.0])
            .with_min_inner_size([640.0, 400.0])
            .with_icon(icon)
            .with_drag_and_drop(true),
        ..Default::default()
    };
    eframe::run_native(
        "Lecteur PDF",
        options,
        Box::new(move |cc| Ok(Box::new(app::App::new(cc, file)))),
    )
}
