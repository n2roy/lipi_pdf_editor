#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod app;
mod pdf_doc;
mod renderer;

use std::path::PathBuf;

use app::LipiApp;
use eframe::egui;

fn main() -> eframe::Result<()> {
    let initial_file: Option<PathBuf> = std::env::args_os().nth(1).map(PathBuf::from);

    let native_options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_title("Lipi PDF Editor")
            .with_inner_size([1280.0, 820.0])
            .with_min_inner_size([820.0, 540.0])
            .with_drag_and_drop(true),
        ..Default::default()
    };

    eframe::run_native(
        "Lipi PDF Editor",
        native_options,
        Box::new(move |cc| Ok(Box::new(LipiApp::new(initial_file, &cc.egui_ctx)))),
    )
}
