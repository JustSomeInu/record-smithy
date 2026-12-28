#![cfg_attr(all(windows, not(debug_assertions)), windows_subsystem = "windows")]

mod app;
mod app_audio;
mod advanced;
mod audio;
mod camera;
mod capture;
mod clicks;
mod clipboard;
mod draw;
mod encoder;
mod ffmpeg;
mod finish;
mod german;
mod hotkeys;
mod i18n;
mod marks;
mod ocr;
mod preview;
mod recent;
mod report;
mod settings;
mod shot;
#[allow(dead_code)] // this app only sends
mod suite;
mod ui;
mod undo;
mod update;

use eframe::egui;

const START_SIZE: [f32; 2] = [880.0, 300.0];

fn main() -> eframe::Result {
    let options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_title("Record Smithy")
            .with_app_id("clip-forge")
            .with_inner_size(START_SIZE)
            .with_min_inner_size([820.0, 260.0])
            .with_always_on_top()
            .with_icon(
                eframe::icon_data::from_png_bytes(include_bytes!("../assets/icon_256.png"))
                    .unwrap_or_default(),
            ),
        // eframe restores the window's place and size, but the height always follows the content.
        // Starting with the usual one avoids a jump after closing a taller window.
        window_builder: Some(Box::new(|mut v| {
            if let Some(size) = &mut v.inner_size {
                size.y = START_SIZE[1];
            }
            v
        })),
        ..Default::default()
    };
    eframe::run_native(
        "clip-forge",
        options,
        Box::new(|cc| Ok(Box::new(app::ClipForgeApp::new(cc)))),
    )
}
