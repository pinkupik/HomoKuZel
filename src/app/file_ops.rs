//! File-level operations: opening images and projects, saving, exporting,
//! and the dialog flows around them.

use std::path::{Path, PathBuf};

use anyhow::Context as _;

use super::image_tab::ImageTab;
use super::merge_view::{self, MergedMap};
use super::status::Status;
use super::{dialogs, ActiveTab, HomoKuzelApp, RenderSettings, FIRST_TAB_ID};
use crate::project::Project;
use crate::warp;

impl HomoKuzelApp {
    /// Directory to start file dialogs in: the active photo's folder, then
    /// the project's folder, then wherever the user last opened something.
    pub(super) fn start_dir(&self) -> Option<PathBuf> {
        let active_image_dir = match self.active {
            ActiveTab::Image(i) => self.tabs.get(i).and_then(ImageTab::image_dir),
            ActiveTab::Merge => None,
        };
        active_image_dir
            .or_else(|| self.project_path.as_deref().and_then(Path::parent))
            .map(Path::to_path_buf)
            .or_else(|| self.prefs.last_dir.clone())
    }

    // ----- Opening ----------------------------------------------------------

    /// Opens a project or an image, deciding by file extension. Images go
    /// into the active tab if it is empty, otherwise into a new tab.
    pub(super) fn open_path(&mut self, ctx: &egui::Context, path: &Path) {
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

    pub(super) fn open_image_in(&mut self, ctx: &egui::Context, index: usize, path: &Path) {
        match self.tabs[index].open_image(ctx, path) {
            Ok(()) => {
                self.prefs.remember_file(path);
                self.status =
                    Status::info(format!("Loaded {}. Click the photo to add reference points.", self.tabs[index].name));
                self.merged.dirty = true;
            }
            Err(e) => self.status = Status::error(format!("Failed to load {}: {e}", path.display())),
        }
        self.select(ActiveTab::Image(index));
    }

    pub(super) fn open_image_dialog(&mut self, ctx: &egui::Context) {
        let Some(path) = dialogs::pick_image(self.start_dir().as_deref()) else { return };
        let target = match self.active {
            ActiveTab::Image(i) => i,
            ActiveTab::Merge => self.push_tab(),
        };
        self.open_image_in(ctx, target, &path);
    }

    pub(super) fn add_image_tab_dialog(&mut self, ctx: &egui::Context) {
        let index = self.push_tab();
        match dialogs::pick_image(self.start_dir().as_deref()) {
            Some(path) => self.open_image_in(ctx, index, &path),
            None => self.select(ActiveTab::Image(index)),
        }
        self.merged.dirty = true;
    }

    pub(super) fn handle_dropped_files(&mut self, ctx: &egui::Context) {
        let dropped: Vec<PathBuf> = ctx.input(|i| i.raw.dropped_files.iter().map(|f| f.path().to_path_buf()).collect());
        for path in dropped {
            self.open_path(ctx, &path);
        }
    }

    // ----- Projects ---------------------------------------------------------

    fn write_project(&mut self, path: &Path) -> anyhow::Result<()> {
        let project = Project {
            tabs: self.tabs.iter().map(|t| t.to_record(path)).collect(),
            pixels_per_meter: self.settings.pixels_per_meter,
            margin_m: self.settings.margin_m,
            max_range_m: self.settings.max_range_m,
            image_path: None,
            points: None,
        };
        project.save(path)?;
        self.project_path = Some(path.to_path_buf());
        self.prefs.remember_file(path);
        Ok(())
    }

    fn write_project_reporting(&mut self, path: &Path) {
        self.status = match self.write_project(path) {
            Ok(()) => Status::success(format!("Saved project to {}", dialogs::display_name(path))),
            Err(e) => Status::error(format!("Save failed: {e:#}")),
        };
    }

    /// Saves to the current project file, asking for one if there is none.
    pub(super) fn save_project(&mut self) {
        match self.project_path.clone() {
            Some(path) => self.write_project_reporting(&path),
            None => self.save_project_as(),
        }
    }

    pub(super) fn save_project_as(&mut self) {
        let file_name = self
            .project_path
            .as_deref()
            .map_or_else(|| dialogs::DEFAULT_PROJECT_FILE.to_string(), dialogs::display_name);
        if let Some(path) = dialogs::save_project(self.start_dir().as_deref(), &file_name) {
            self.write_project_reporting(&path);
        }
    }

    pub(super) fn load_project_dialog(&mut self, ctx: &egui::Context) {
        if let Some(path) = dialogs::pick_project(self.start_dir().as_deref()) {
            self.load_project_reporting(ctx, &path);
        }
    }

    /// Replaces the session with a saved project. Returns one warning per tab
    /// whose image could not be loaded.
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

        self.settings = RenderSettings {
            pixels_per_meter: project.pixels_per_meter,
            margin_m: project.margin_m,
            max_range_m: project.max_range_m,
        };
        self.project_path = Some(path.to_path_buf());
        self.prefs.remember_file(path);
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
        if self.prefs.export_with_grid {
            warp::draw_grid_overlay(&mut map.image, &map.canvas);
        }
        map.image.save(path)?;
        Ok(())
    }

    pub(super) fn export_dialog(&mut self) {
        if !self.can_export() {
            self.status = Status::error("Nothing calibrated to export yet.");
            return;
        }
        let (title, default_name) = match self.active {
            ActiveTab::Image(_) => ("Export Birdseye Image", dialogs::DEFAULT_BIRDSEYE_FILE),
            ActiveTab::Merge => ("Export Merged Map", dialogs::DEFAULT_MERGED_FILE),
        };
        let Some(path) = dialogs::save_png(title, self.start_dir().as_deref(), default_name) else { return };
        self.prefs.remember_file(&path);
        self.status = match self.export(&path) {
            Ok(()) => Status::success(format!("Exported to {}", dialogs::display_name(&path))),
            Err(e) => Status::error(format!("Export failed: {e:#}")),
        };
    }
}
