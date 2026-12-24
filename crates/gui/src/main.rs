//! The desktop window. Everything it does is in `acidburn-core`.

// Without this, Windows opens a console next to the window.
#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod style;
mod window;
mod worker;

use std::path::PathBuf;

use eframe::egui;

use window::Window;
use worker::Worker;

fn main() -> eframe::Result {
    let icon = eframe::icon_data::from_png_bytes(include_bytes!("../../../assets/icon.png"));
    let mut viewport = egui::ViewportBuilder::default()
        .with_title("Acidburn")
        .with_app_id("acidburn")
        .with_inner_size([400.0, 600.0])
        .with_min_inner_size([340.0, 420.0]);
    if let Ok(icon) = icon {
        viewport = viewport.with_icon(icon);
    }
    let options = eframe::NativeOptions {
        viewport,
        ..Default::default()
    };
    eframe::run_native(
        "Acidburn",
        options,
        Box::new(|cc| {
            let data_dir = std::env::var_os("ACIDBURN_DATA_DIR").map(PathBuf::from);
            let ctx = cc.egui_ctx.clone();
            let worker = Worker::start(data_dir, move || ctx.request_repaint());
            Ok(Box::new(Window::new(&cc.egui_ctx, worker)))
        }),
    )
}
