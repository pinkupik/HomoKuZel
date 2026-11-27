//! The GUI application: owns all tabs and global settings, runs the per-frame
//! layout, and carries out user actions.
//!
//! Panels never perform file or tab operations directly; they return an
//! [`Action`], and [`HomoKuzelApp::perform`] executes it after layout. Edits
//! set `dirty` flags, and derived state (calibrations, previews, the merged
//! map) is recomputed once at the end of the frame.

pub mod assets;
mod dialogs;
mod image_tab;
mod image_view;
mod map_preview;
mod merge_view;
mod status;
mod theme;
mod toolbar;
mod viewport;

use std::path::{Path, PathBuf};

use anyhow::Context as _;
use egui::TextureHandle;

use crate::project::{Project, DEFAULT_MARGIN_M, DEFAULT_PIXELS_PER_METER};
use crate::warp::{self, RenderParams};
use image_tab::ImageTab;
use merge_view::MergedMap;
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
}

impl Default for RenderSettings {
    fn default() -> Self {
        Self { pixels_per_meter: DEFAULT_PIXELS_PER_METER, margin_m: DEFAULT_MARGIN_M }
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

/// A user request raised during layout, executed afterwards.
#[derive(Debug, Clone, Copy)]
pub enum Action {
    OpenImage,
    AddImageTab,
    CloseTab(usize),
    Select(ActiveTab),
    SaveProject,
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
    export_with_grid: bool,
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
            export_with_grid: true,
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
            ActiveTab::Image(i) => self.merged.selected_layer = i,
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
            if current >= index {
                self.active = ActiveTab::Image(current.saturating_sub(1));
            }
        }
        self.merged.selected_layer = self.merged.selected_layer.min(self.tabs.len() - 1);
        self.merged.dirty = true;
    }

    /// Directory to start file dialogs in: the active photo's folder, else the project's.
    fn start_dir(&self) -> Option<PathBuf> {
        let active_image_dir = match self.active {
            ActiveTab::Image(i) => self.tabs.get(i).and_then(ImageTab::image_dir),
            ActiveTab::Merge => None,
        };
        active_image_dir.or_else(|| self.project_path.as_deref().and_then(Path::parent)).map(Path::to_path_buf)
    }

    // ----- Opening files ----------------------------------------------------

    /// Opens a project or an image, deciding by file extension.
    fn open_path(&mut self, ctx: &egui::Context, path: &Path) {
        if dialogs::is_project_file(path) {
            self.load_project_reporting(ctx, path);
        } else if dialogs::is_image_file(path) {
            let target = match self.active {
                ActiveTab::Image(i) if !self.tabs[i].has_image() => i,
                _ => self.push_tab(),
            };
            self.open_image_in(ctx, target, path);
        } else {
            self.status = Status::error(format!("Unsupported file: {}", dialogs::display_name(path)));
        }
    }

    fn open_image_in(&mut self, ctx: &egui::Context, index: usize, path: &Path) {
        match self.tabs[index].open_image(ctx, path) {
            Ok(()) => {
                self.status =
                    Status::info(format!("Loaded {}. Click the photo to add reference points.", self.tabs[index].name));
                self.merged.dirty = true;
            }
            Err(e) => self.status = Status::error(format!("Failed to load {}: {e}", path.display())),
        }
        self.select(ActiveTab::Image(index));
    }

    fn handle_dropped_files(&mut self, ctx: &egui::Context) {
        let dropped: Vec<PathBuf> = ctx.input(|i| i.raw.dropped_files.iter().map(|f| f.path().to_path_buf()).collect());
        for path in dropped {
            self.open_path(ctx, &path);
        }
    }

    // ----- Projects ---------------------------------------------------------

    fn save_project(&mut self, path: &Path) -> anyhow::Result<()> {
        let project = Project {
            tabs: self.tabs.iter().map(|t| t.to_record(path)).collect(),
            pixels_per_meter: self.settings.pixels_per_meter,
            margin_m: self.settings.margin_m,
            image_path: None,
            points: None,
        };
        project.save(path)?;
        self.project_path = Some(path.to_path_buf());
        Ok(())
    }

    fn load_project(&mut self, ctx: &egui::Context, path: &Path) -> anyhow::Result<Vec<String>> {
        let project = Project::load(path).with_context(|| format!("reading {}", path.display()))?;

        let mut warnings = Vec::new();
        self.tabs.clear();
        self.next_tab_id = FIRST_TAB_ID;
        for record in project.tabs {
            let name = record.name.clone();
            let (tab, error) = ImageTab::from_record(ctx, self.next_tab_id, record, path);
            if let Some(e) = error {
                warnings.push(format!("{name}: {e}"));
            }
            self.tabs.push(tab);
            self.next_tab_id += 1;
        }
        if self.tabs.is_empty() {
            self.push_tab();
        }

        self.settings = RenderSettings { pixels_per_meter: project.pixels_per_meter, margin_m: project.margin_m };
        self.project_path = Some(path.to_path_buf());
        self.merged = MergedMap { dirty: true, ..MergedMap::default() };
        self.active = ActiveTab::Image(0);
        // Recalibrate now so the load summary isn't replaced by a per-tab status.
        self.recompute_dirty(ctx);
        Ok(warnings)
    }

    fn load_project_reporting(&mut self, ctx: &egui::Context, path: &Path) {
        self.status = match self.load_project(ctx, path) {
            Ok(warnings) if warnings.is_empty() => Status::success(format!(
                "Loaded project {} with {} image tabs.",
                dialogs::display_name(path),
                self.tabs.len()
            )),
            Ok(warnings) => Status::error(format!("Loaded project with missing images: {}", warnings.join("; "))),
            Err(e) => Status::error(format!("Load failed: {e:#}")),
        };
    }

    // ----- Export -----------------------------------------------------------

    fn export(&self, path: &Path) -> anyhow::Result<()> {
        let mut map = match self.active {
            ActiveTab::Image(i) => self.tabs[i].render(&self.settings, warp::EXPORT_MAX_CANVAS_DIM),
            ActiveTab::Merge => merge_view::render_layers(&self.tabs, &self.settings, warp::EXPORT_MAX_CANVAS_DIM),
        }
        .context("nothing calibrated to export")?;
        if self.export_with_grid {
            warp::draw_grid_overlay(&mut map.image, &map.canvas);
        }
        map.image.save(path)?;
        Ok(())
    }

    // ----- Actions ----------------------------------------------------------

    fn perform(&mut self, ctx: &egui::Context, action: Action) {
        match action {
            Action::OpenImage => {
                if let Some(path) = dialogs::pick_image(self.start_dir().as_deref()) {
                    let target = match self.active {
                        ActiveTab::Image(i) => i,
                        ActiveTab::Merge => self.push_tab(),
                    };
                    self.open_image_in(ctx, target, &path);
                }
            }
            Action::AddImageTab => {
                let index = self.push_tab();
                match dialogs::pick_image(self.start_dir().as_deref()) {
                    Some(path) => self.open_image_in(ctx, index, &path),
                    None => self.select(ActiveTab::Image(index)),
                }
                self.merged.dirty = true;
            }
            Action::CloseTab(i) => self.close_tab(i),
            Action::Select(tab) => self.select(tab),
            Action::SaveProject => self.save_project_dialog(),
            Action::LoadProject => {
                let start = self.project_path.as_deref().and_then(Path::parent);
                if let Some(path) = dialogs::pick_project(start) {
                    self.load_project_reporting(ctx, &path);
                }
            }
            Action::Export => self.export_dialog(),
            Action::SettingsChanged => {
                self.tabs.iter_mut().for_each(|t| t.dirty = true);
                self.merged.dirty = true;
            }
        }
    }

    fn save_project_dialog(&mut self) {
        let file_name = self
            .project_path
            .as_deref()
            .map_or_else(|| dialogs::DEFAULT_PROJECT_FILE.to_string(), dialogs::display_name);
        let start = self.project_path.as_deref().and_then(Path::parent);
        let Some(path) = dialogs::save_project(start, &file_name) else { return };
        self.status = match self.save_project(&path) {
            Ok(()) => Status::success(format!("Saved project to {}", dialogs::display_name(&path))),
            Err(e) => Status::error(format!("Save failed: {e:#}")),
        };
    }

    fn export_dialog(&mut self) {
        let (title, default_name) = match self.active {
            ActiveTab::Image(_) => ("Export Birdseye Image", dialogs::DEFAULT_BIRDSEYE_FILE),
            ActiveTab::Merge => ("Export Merged Map", dialogs::DEFAULT_MERGED_FILE),
        };
        let Some(path) = dialogs::save_png(title, self.start_dir().as_deref(), default_name) else { return };
        self.status = match self.export(&path) {
            Ok(()) => Status::success(format!("Exported to {}", dialogs::display_name(&path))),
            Err(e) => Status::error(format!("Export failed: {e:#}")),
        };
    }

    // ----- Derived state ----------------------------------------------------

    /// Recalibrates dirty tabs and, if it is visible, the merged map. Returns
    /// the status of whatever the user is looking at, if it was recomputed.
    fn recompute_dirty(&mut self, ctx: &egui::Context) -> Option<Status> {
        let mut status = None;
        for (i, tab) in self.tabs.iter_mut().enumerate().filter(|(_, t)| t.dirty) {
            let tab_status = tab.recompute(ctx, &self.settings);
            self.merged.dirty = true;
            if self.active == ActiveTab::Image(i) {
                status = Some(tab_status);
            }
        }
        // The composite is only needed on screen; exports render their own.
        if self.merged.dirty && self.active == ActiveTab::Merge {
            status = Some(self.merged.recompute(ctx, &self.tabs, &self.settings));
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

        egui::CentralPanel::default().show(ui, |ui| {
            image_view::points_table(ui, tab);
            ui.separator();
            image_view::preview_panel(ui, tab);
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
        egui::CentralPanel::default().show(ui, |ui| merge_view::map_view(ui, &mut self.merged));
    }
}

impl eframe::App for HomoKuzelApp {
    fn ui(&mut self, ui: &mut egui::Ui, _frame: &mut eframe::Frame) {
        let ctx = ui.ctx().clone();
        self.handle_dropped_files(&ctx);

        let mut actions = self.toolbar(ui);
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
}
