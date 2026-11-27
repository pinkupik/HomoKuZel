//! The GUI application: owns all tabs and global settings, runs the per-frame
//! layout, and carries out user actions.
//!
//! Panels never perform file or tab operations directly; they return an
//! [`Action`], and [`HomoKuzelApp::perform`] executes it after layout. Edits
//! set `dirty` flags, and derived state (calibrations, previews, the merged
//! map) is recomputed once at the end of the frame.

pub mod assets;
mod dialogs;
mod file_ops;
mod image_tab;
mod image_view;
mod map_preview;
mod merge_view;
mod overlay;
mod preferences;
mod shortcuts;
mod status;
mod theme;
mod toolbar;
mod units;
mod viewport;

use std::path::PathBuf;

use egui::TextureHandle;

use crate::project::{DEFAULT_MARGIN_M, DEFAULT_MAX_RANGE_M, DEFAULT_PIXELS_PER_METER};
use crate::warp::RenderParams;
use image_tab::ImageTab;
use map_preview::PreviewQuality;
use merge_view::MergedMap;
use preferences::Preferences;
use status::Status;

const PHOTO_PANEL_WIDTH_FRACTION: f32 = 0.55;
const MERGE_PANEL_DEFAULT_WIDTH: f32 = 340.0;
const MERGE_PANEL_MIN_WIDTH: f32 = 280.0;
const FIRST_TAB_ID: usize = 1;

/// Global render settings shared by every tab and the merged map.
#[derive(Debug, Clone, Copy)]
pub struct RenderSettings {
    pub pixels_per_meter: f64,
    pub margin_m: f64,
    pub max_range_m: f64,
}

impl Default for RenderSettings {
    fn default() -> Self {
        Self {
            pixels_per_meter: DEFAULT_PIXELS_PER_METER,
            margin_m: DEFAULT_MARGIN_M,
            max_range_m: DEFAULT_MAX_RANGE_M,
        }
    }
}

impl RenderSettings {
    pub fn params(&self, max_canvas_dim: u32) -> RenderParams {
        RenderParams { pixels_per_meter: self.pixels_per_meter, margin_m: self.margin_m, max_canvas_dim }
    }
}

#[derive(Debug, PartialEq, Eq, Clone, Copy)]
pub enum ActiveTab {
    Image(usize),
    Merge,
}

/// A user request raised during layout (or by a shortcut), executed afterwards.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Action {
    OpenImage,
    AddImageTab,
    CloseTab(usize),
    Select(ActiveTab),
    /// Save to the current project file (asks for one if there is none).
    SaveProject,
    SaveProjectAs,
    LoadProject,
    Export,
    SettingsChanged,
}

pub struct HomoKuzelApp {
    logo: Option<TextureHandle>,
    tabs: Vec<ImageTab>,
    next_tab_id: usize,
    active: ActiveTab,
    settings: RenderSettings,
    prefs: Preferences,
    merged: MergedMap,
    project_path: Option<PathBuf>,
    status: Status,
}

impl HomoKuzelApp {
    pub fn new(cc: &eframe::CreationContext<'_>, initial_file: Option<PathBuf>) -> Self {
        let mut app = Self {
            logo: assets::logo_texture(&cc.egui_ctx),
            tabs: vec![ImageTab::new(FIRST_TAB_ID)],
            next_tab_id: FIRST_TAB_ID + 1,
            active: ActiveTab::Image(0),
            settings: RenderSettings::default(),
            prefs: Preferences::load(cc.storage),
            merged: MergedMap::default(),
            project_path: None,
            status: Status::info("Load an image or project to begin."),
        };
        if let Some(path) = initial_file {
            app.open_path(&cc.egui_ctx, &path);
        }
        app
    }

    // ----- Tabs -------------------------------------------------------------

    fn push_tab(&mut self) -> usize {
        self.tabs.push(ImageTab::new(self.next_tab_id));
        self.next_tab_id += 1;
        self.tabs.len() - 1
    }

    fn select(&mut self, tab: ActiveTab) {
        self.active = tab;
        match tab {
            ActiveTab::Image(i) => {
                self.merged.selected_layer = i;
                self.status = self.tabs[i].status().clone();
            }
            ActiveTab::Merge if !self.merged.dirty => self.status = self.merged.summary(&self.tabs),
            ActiveTab::Merge => {}
        }
    }

    fn close_tab(&mut self, index: usize) {
        if self.tabs.len() <= 1 || index >= self.tabs.len() {
            return;
        }
        self.tabs.remove(index);
        if let ActiveTab::Image(current) = self.active {
            self.active = ActiveTab::Image(index_after_removal(current, index));
        }
        self.merged.selected_layer = index_after_removal(self.merged.selected_layer, index);
        self.merged.dirty = true;
        // Show the newly active tab's status, not the closed tab's.
        self.select(self.active);
    }

    fn awaiting_dialog_input(&self) -> bool {
        self.tabs.iter().any(|t| t.pending.is_some())
    }

    // ----- Actions ----------------------------------------------------------

    fn perform(&mut self, ctx: &egui::Context, action: Action) {
        match action {
            Action::OpenImage => self.open_image_dialog(ctx),
            Action::AddImageTab => self.add_image_tab_dialog(ctx),
            Action::CloseTab(i) => self.close_tab(i),
            Action::Select(tab) => self.select(tab),
            Action::SaveProject => self.save_project(),
            Action::SaveProjectAs => self.save_project_as(),
            Action::LoadProject => self.load_project_dialog(ctx),
            Action::Export => self.export_dialog(),
            Action::SettingsChanged => {
                self.tabs.iter_mut().for_each(|t| t.dirty = true);
                self.merged.dirty = true;
            }
        }
    }

    // ----- Derived state ----------------------------------------------------

    /// Recalibrates dirty tabs and, if it is visible, the merged map. Returns
    /// the status of whatever the user is looking at, if it was recomputed.
    fn recompute_dirty(&mut self, ctx: &egui::Context) -> Option<Status> {
        let mut status = None;
        for (i, tab) in self.tabs.iter_mut().enumerate().filter(|(_, t)| t.dirty) {
            let tab_status = tab.recompute(&self.settings);
            self.merged.dirty = true;
            if self.active == ActiveTab::Image(i) {
                status = Some(tab_status);
            }
        }

        // Rendering is the expensive part: only what is on screen, and only at
        // draft resolution while the user is still dragging.
        let quality = PreviewQuality::for_current_input(ctx);
        match self.active {
            ActiveTab::Image(i) => self.tabs[i].refresh_preview(ctx, &self.settings, quality),
            ActiveTab::Merge if self.merged.needs_refresh(quality) => {
                status = Some(self.merged.recompute(ctx, &self.tabs, &self.settings, quality));
            }
            ActiveTab::Merge => {}
        }
        status
    }

    // ----- Layout -----------------------------------------------------------

    fn image_tab_ui(&mut self, ui: &mut egui::Ui, index: usize) -> Option<Action> {
        let tab = &mut self.tabs[index];
        let photo_width = ui.available_width() * PHOTO_PANEL_WIDTH_FRACTION;
        let action = egui::Panel::left("photo_panel")
            .resizable(true)
            .default_size(photo_width)
            .show(ui, |ui| image_view::photo_panel(ui, tab, self.logo.as_ref()))
            .inner;

        let show_grid = self.prefs.show_view_grid;
        egui::CentralPanel::default().show(ui, |ui| {
            image_view::points_table(ui, tab);
            ui.separator();
            image_view::preview_panel(ui, tab, show_grid);
        });

        image_view::point_entry_modal(ui.ctx(), tab);
        action
    }

    fn merge_tab_ui(&mut self, ui: &mut egui::Ui) {
        egui::Panel::right("merge_controls_panel")
            .resizable(true)
            .default_size(MERGE_PANEL_DEFAULT_WIDTH)
            .min_size(MERGE_PANEL_MIN_WIDTH)
            .show(ui, |ui| {
                if merge_view::layer_controls(ui, &mut self.tabs, &mut self.merged.selected_layer) {
                    self.merged.dirty = true;
                }
            });
        let show_grid = self.prefs.show_view_grid;
        egui::CentralPanel::default().show(ui, |ui| merge_view::map_view(ui, &mut self.merged, show_grid));
    }
}

impl eframe::App for HomoKuzelApp {
    fn ui(&mut self, ui: &mut egui::Ui, _frame: &mut eframe::Frame) {
        let ctx = ui.ctx().clone();
        self.handle_dropped_files(&ctx);

        // While a dialog waits for input, shortcuts must not act behind it.
        let mut actions = if self.awaiting_dialog_input() { Vec::new() } else { shortcuts::pressed(&ctx) };
        actions.extend(self.toolbar(ui));
        match self.active {
            ActiveTab::Image(i) => actions.extend(self.image_tab_ui(ui, i)),
            ActiveTab::Merge => self.merge_tab_ui(ui),
        }
        for action in actions {
            self.perform(&ctx, action);
        }

        if let Some(status) = self.recompute_dirty(&ctx) {
            self.status = status;
        }
    }

    fn save(&mut self, storage: &mut dyn eframe::Storage) {
        self.prefs.save(storage);
    }
}

/// Where an index into a list ends up after the element at `removed` is
/// deleted: later elements shift down, and a deleted selection falls back to
/// its predecessor.
fn index_after_removal(index: usize, removed: usize) -> usize {
    if index >= removed {
        index.saturating_sub(1)
    } else {
        index
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn indices_shift_after_removal() {
        assert_eq!(index_after_removal(0, 2), 0);
        assert_eq!(index_after_removal(3, 1), 2);
        assert_eq!(index_after_removal(2, 2), 1);
        assert_eq!(index_after_removal(0, 0), 0);
    }
}
