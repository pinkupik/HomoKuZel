#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod align;
mod app;
mod calibration;
mod cli;
mod console;
mod geometry;
mod georef;
mod homography;
mod photo;
mod progress;
mod project;
mod track;
mod updater;
mod warp;
mod window_backend;

use std::path::PathBuf;

use cli::Command;

const INITIAL_WINDOW_SIZE: [f32; 2] = [1400.0, 900.0];

/// Identifies the window to the desktop (Wayland app id, X11 WM_CLASS). Must
/// match `StartupWMClass` in packaging/linux/homokuzel.desktop.
const APP_ID: &str = "homokuzel";
/// File eframe stores preferences in, inside its storage directory.
const PREFERENCES_FILE: &str = "app.ron";

fn main() -> anyhow::Result<()> {
    let command = cli::parse_args(std::env::args().skip(1));
    if !matches!(command, Ok(Command::Gui { .. })) {
        console::attach_parent_console();
    }
    match command {
        Ok(Command::Gui { initial_file }) => run_gui(initial_file),
        Ok(Command::Export { project, output, with_grid }) => cli::run_export(&project, &output, with_grid),
        Ok(Command::ExportTrack { project, output, relative_to_car }) => {
            cli::run_export_track(&project, &output, relative_to_car)
        }
        Ok(Command::Update) => cli::run_update(),
        Ok(Command::Help) => {
            print!("{}", cli::USAGE);
            Ok(())
        }
        Err(e) => {
            eprintln!("Error: {e}\n\n{}", cli::USAGE);
            std::process::exit(1);
        }
    }
}

fn run_gui(initial_file: Option<PathBuf>) -> anyhow::Result<()> {
    let mut viewport = egui::ViewportBuilder::default()
        .with_inner_size(INITIAL_WINDOW_SIZE)
        .with_title(app::APP_TITLE)
        .with_app_id(APP_ID);
    if let Some(icon) = app::assets::window_icon() {
        viewport = viewport.with_icon(icon);
    }

    let native_options = eframe::NativeOptions {
        viewport,
        event_loop_builder: window_backend::event_loop_hook(),
        // Keyed by the title, as before the app id existed, so preferences survive.
        persistence_path: eframe::storage_dir(app::APP_TITLE).map(|dir| dir.join(PREFERENCES_FILE)),
        ..Default::default()
    };
    eframe::run_native(
        app::APP_TITLE,
        native_options,
        Box::new(|cc| Ok(Box::new(app::HomoKuzelApp::new(cc, initial_file)))),
    )
    .map_err(|e| anyhow::anyhow!("eframe error: {e}"))
}
