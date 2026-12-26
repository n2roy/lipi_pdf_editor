#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod app;
mod compress;
mod font_manager;
mod icons;
mod image_adjust;
mod image_adjust_ui;
mod ocr_search;
mod pdf_doc;
mod pdf_text_edit;
mod print_dialog;
mod renderer;
mod shapes;
mod signature;
mod text_format;
mod updater;

use std::io::Cursor;
use std::path::PathBuf;

use app::LipiApp;
use eframe::egui;

const APP_ICON_PNG: &[u8] = include_bytes!("../assets/lipi_icon.png");

fn load_window_icon() -> Option<egui::IconData> {
    let pixmap = hayro::vello_cpu::Pixmap::from_png(Cursor::new(APP_ICON_PNG)).ok()?;
    let width = u32::from(pixmap.width());
    let height = u32::from(pixmap.height());
    let rgba = pixmap.take_rgba8(hayro::vello_cpu::peniko::ImageAlphaType::Alpha);
    Some(egui::IconData {
        rgba,
        width,
        height,
    })
}

fn main() -> eframe::Result<()> {
    let initial_files: Vec<PathBuf> = std::env::args_os().skip(1).map(PathBuf::from).collect();

    let mut viewport = egui::ViewportBuilder::default()
        .with_title("Lipi PDF Editor")
        .with_inner_size([1280.0, 820.0])
        .with_min_inner_size([820.0, 540.0])
        .with_drag_and_drop(true);
    if let Some(icon) = load_window_icon() {
        viewport = viewport.with_icon(icon);
    }

    let native_options = eframe::NativeOptions {
        viewport,
        ..Default::default()
    };

    eframe::run_native(
        "Lipi PDF Editor",
        native_options,
        Box::new(move |cc| Ok(Box::new(LipiApp::new(initial_files, &cc.egui_ctx)))),
    )
}
