//! File-level operations: opening images and projects, saving, exporting,
//! and the dialog flows around them.

use std::path::{Path, PathBuf};

use anyhow::Context as _;

use super::image_tab::ImageTab;
use super::merge_view::{self, MergeMode, MergedMap};
use super::status::Status;
use super::task::Task;
use super::{dialogs, Action, ActiveTab, HomoKuzelApp, FIRST_TAB_ID};
use crate::geometry::CanvasTransform;
use crate::georef;
use crate::project::{self, JsonDocument, Project};
use crate::track::{self, TrackLayout};
use crate::warp::MapLayer;

const EXPORT_TASK: &str = "Export";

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
            match project::classify_json(path) {
                Ok(JsonDocument::Project) => self.load_project_reporting(ctx, path),
                Ok(JsonDocument::TrackMap) => self.import_track_from(path),
                Err(e) => self.status = Status::error(format!("Cannot open: {e:#}")),
            }
        } else if dialogs::is_image_file(path) {
            self.open_images(ctx, &[path.to_path_buf()]);
        } else {
            self.status = Status::error(format!("Unsupported file: {}", dialogs::display_name(path)));
        }
    }

    /// Opens each photo in a tab of its own and shows the first one opened.
    pub(super) fn open_images(&mut self, ctx: &egui::Context, paths: &[PathBuf]) {
        let mut first_opened = None;
        let mut failures = Vec::new();
        for path in paths {
            match self.open_image_in_free_tab(ctx, path) {
                Ok(index) => first_opened = first_opened.or(Some(index)),
                Err(failure) => failures.push(failure),
            }
        }
        // Selecting shows the tab's own status ("Loaded ...").
        if let Some(index) = first_opened {
            self.select(ActiveTab::Image(index));
        }
        let opened = paths.len() - failures.len();
        if !failures.is_empty() {
            let failures = failures.join("; ");
            self.status = match opened {
                0 => Status::error(failures),
                _ => Status::warning(format!("Opened {opened} of {} photos. {failures}", paths.len())),
            };
        } else if opened > 1 {
            self.status = Status::success(format!("Opened {opened} photos."));
        }
    }

    /// Opens a photo in the active tab if that is empty, otherwise in a new
    /// tab (none is left behind on failure). Returns the tab's index.
    fn open_image_in_free_tab(&mut self, ctx: &egui::Context, path: &Path) -> Result<usize, String> {
        let (index, is_new) = match self.active {
            ActiveTab::Image(i) if !self.tabs[i].has_image() && self.tabs[i].points.is_empty() => (i, false),
            _ => (self.push_tab(), true),
        };
        let result = self.open_image_in(ctx, index, path);
        if result.is_err() && is_new {
            self.close_tab(index);
        }
        result.map(|()| index)
    }

    /// Replaces the photo of tab `index` and selects that tab.
    fn open_image_in(&mut self, ctx: &egui::Context, index: usize, path: &Path) -> Result<(), String> {
        self.tabs[index].open_image(ctx, path).map_err(|e| format!("Failed to load {}: {e}", path.display()))?;
        self.prefs.remember_file(path);
        self.merged.dirty = true;
        self.select(ActiveTab::Image(index));
        Ok(())
    }

    pub(super) fn open_image_dialog(&mut self, ctx: &egui::Context) {
        let Some(path) = dialogs::pick_image(self.start_dir().as_deref()) else { return };
        match self.active {
            ActiveTab::Image(i) => {
                if let Err(failure) = self.open_image_in(ctx, i, &path) {
                    self.status = Status::error(failure);
                }
            }
            ActiveTab::Merge => self.open_images(ctx, &[path]),
        }
    }

    /// Opens the picked photos; cancelling the picker adds nothing.
    pub(super) fn add_image_tab_dialog(&mut self, ctx: &egui::Context) {
        if let Some(paths) = dialogs::pick_images(self.start_dir().as_deref()) {
            self.open_images(ctx, &paths);
        }
    }

    /// Files dropped onto the window, as (confirmable) open actions; photos
    /// are opened together.
    pub(super) fn dropped_files(&self, ctx: &egui::Context) -> Vec<Action> {
        let paths: Vec<PathBuf> = ctx.input(|i| i.raw.dropped_files.iter().map(|f| f.path().to_path_buf()).collect());
        let (images, others): (Vec<_>, Vec<_>) = paths.into_iter().partition(|p| dialogs::is_image_file(p));
        let open_images = (!images.is_empty()).then_some(Action::OpenImages(images));
        others.into_iter().map(Action::OpenFile).chain(open_images).collect()
    }

    // ----- Projects ---------------------------------------------------------

    fn write_project(&mut self, path: &Path) -> anyhow::Result<()> {
        self.project_snapshot(path).save(path)?;
        self.project_path = Some(path.to_path_buf());
        self.prefs.remember_file(path);
        self.mark_saved();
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
    pub(super) fn load_project(&mut self, ctx: &egui::Context, path: &Path) -> anyhow::Result<Vec<String>> {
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

        self.settings = project.settings;
        let on_disk_track = project.track.clone();
        let imported = TrackLayout::from_map(project.track);
        let track_was_altered = !imported.warnings.is_empty();
        warnings.extend(imported.warnings.into_iter().map(|w| format!("track: {w}")));
        self.track.set_layout(imported.layout);
        self.project_path = Some(path.to_path_buf());
        self.prefs.remember_file(path);
        self.merged = MergedMap { dirty: true, ..MergedMap::default() };
        self.active = ActiveTab::Image(0);
        // Recalibrate now so the load summary isn't replaced by a per-tab
        // status; that also pins alignment pivots, which belong to the baseline.
        self.recompute_dirty(ctx);
        self.mark_saved();
        if track_was_altered {
            // The baseline is what is on disk: the dropped parts show as an
            // unsaved change instead of silently vanishing on the next save.
            self.saved_project.track = on_disk_track;
        }
        // Whatever was pending or undoable referred to the previous session.
        self.confirmation = None;
        self.reset_alignment_history();
        Ok(warnings)
    }

    fn load_project_reporting(&mut self, ctx: &egui::Context, path: &Path) {
        self.status = match self.load_project(ctx, path) {
            Ok(warnings) if warnings.is_empty() => Status::success(format!(
                "Loaded project {} with {} image tabs.",
                dialogs::display_name(path),
                self.tabs.len()
            )),
            Ok(warnings) => Status::warning(format!("Loaded project with missing images: {}", warnings.join("; "))),
            Err(e) => Status::error(format!("Load failed: {e:#}")),
        };
    }

    // ----- Track map ----------------------------------------------------------

    pub(super) fn import_track_dialog(&mut self) {
        if let Some(path) = dialogs::pick_track_map(self.start_dir().as_deref()) {
            self.import_track_from(&path);
        }
    }

    fn import_track_from(&mut self, path: &Path) {
        self.status = match track::load_map(path) {
            Ok(imported) => {
                self.prefs.remember_file(path);
                self.track.set_layout(imported.layout);
                // Without photos the empty-world backdrop is sized to the track.
                self.merged.dirty = true;
                self.merged.mode = MergeMode::Track;
                self.select(ActiveTab::Merge);
                let name = dialogs::display_name(path);
                match imported.warnings.as_slice() {
                    [] => Status::success(format!("Imported track from {name}")),
                    warnings => Status::warning(format!("Imported track from {name}, but: {}", warnings.join("; "))),
                }
            }
            Err(e) => Status::error(format!("Import failed: {e:#}")),
        };
    }

    pub(super) fn export_track_dialog(&mut self) {
        let Some(path) = dialogs::save_track_map(self.start_dir().as_deref()) else { return };
        let layout = self.track.export_layout();
        self.status = match track::save_map(&layout, &path) {
            Ok(()) => {
                self.prefs.remember_file(&path);
                let name = dialogs::display_name(&path);
                match layout.export_warnings() {
                    warnings if warnings.is_empty() => Status::success(format!("Exported track to {name}")),
                    warnings => Status::warning(format!("Exported track to {name}, but: {}", warnings.join(", "))),
                }
            }
            Err(e) => Status::error(format!("Track export failed: {e:#}")),
        };
    }

    // ----- Export -----------------------------------------------------------

    /// The layers of the visible map: the tab's photo alone, or every
    /// enabled, calibrated layer of the merged map.
    fn visible_layers(&self) -> Vec<MapLayer> {
        match self.active {
            ActiveTab::Image(i) => self.tabs[i].birdseye_layer().into_iter().collect(),
            ActiveTab::Merge => merge_view::layers(&self.tabs),
        }
    }

    /// Asks where to, then renders and saves the visible map with
    /// georeference sidecars in the background.
    pub(super) fn export_dialog(&mut self, ctx: &egui::Context) {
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
        self.start_export(ctx, path);
    }

    fn start_export(&mut self, ctx: &egui::Context, path: PathBuf) {
        let layers = self.visible_layers();
        let settings = self.settings;
        let with_grid = self.prefs.export_with_grid;
        self.status = Status::info(format!("Exporting {}…", dialogs::display_name(&path)));
        let request = ExportRequest { path: path.clone(), requested_ppm: settings.pixels_per_meter };
        let work = move |progress: &_| georef::export_map(&layers, &settings, with_grid, &path, progress);
        self.start_task(Task::spawn(ctx, EXPORT_TASK, request, work, Self::finish_export));
    }

    fn finish_export(
        &mut self,
        _ctx: &egui::Context,
        request: ExportRequest,
        result: anyhow::Result<Option<CanvasTransform>>,
    ) {
        self.status = match result {
            Ok(Some(canvas)) => {
                let summary = format!(
                    "Exported {} ({}x{} px @ {:.2} px/m) with georeference (.pgw, .georef.json)",
                    dialogs::display_name(&request.path),
                    canvas.width,
                    canvas.height,
                    canvas.pixels_per_meter
                );
                match georef::resolution_note(&canvas, request.requested_ppm) {
                    Some(note) => Status::warning(format!("{summary}; {note}")),
                    None => Status::success(summary),
                }
            }
            // The layers were disabled or recalibrated since the dialog opened.
            Ok(None) => Status::error("Export failed: nothing calibrated to export"),
            Err(e) => Status::error(format!("Export failed: {e:#}")),
        };
    }
}

/// What a finished export reports on.
struct ExportRequest {
    path: PathBuf,
    /// The resolution asked for; the canvas cap may have lowered it.
    requested_ppm: f64,
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::app::preferences::Preferences;
    use crate::app::status::StatusKind;
    use crate::app::test_support::app_with_calibrated_tabs;

    fn app() -> HomoKuzelApp {
        HomoKuzelApp::with_preferences(&egui::Context::default(), Preferences::default())
    }

    fn photo(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("homokuzel_file_ops_{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join(name);
        image::RgbImage::new(4, 3).save(&path).unwrap();
        path
    }

    fn tab_names(app: &HomoKuzelApp) -> Vec<&str> {
        app.tabs.iter().map(|t| t.name.as_str()).collect()
    }

    #[test]
    fn several_photos_open_in_their_own_tabs_and_the_first_is_shown() {
        let ctx = egui::Context::default();
        let mut app = app();
        app.open_images(&ctx, &[photo("a.png"), photo("b.png"), photo("c.png")]);
        assert_eq!(tab_names(&app), ["a.png", "b.png", "c.png"], "the empty first tab is used");
        assert_eq!(app.active, ActiveTab::Image(0));

        app.open_images(&ctx, &[photo("d.png")]);
        assert_eq!(tab_names(&app), ["a.png", "b.png", "c.png", "d.png"], "existing photos are kept");
        assert_eq!(app.active, ActiveTab::Image(3));
    }

    #[test]
    fn export_runs_in_the_background_and_writes_the_georeferenced_map() {
        let ctx = egui::Context::default();
        let mut app = app_with_calibrated_tabs(2);
        app.select(ActiveTab::Merge);
        let dir = std::env::temp_dir().join(format!("homokuzel_export_{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("merged.png");

        app.start_export(&ctx, path.clone());
        assert!(app.is_busy());
        app.finish_task(&ctx);
        assert_eq!(app.status.kind, StatusKind::Success, "{}", app.status.text);
        assert!(path.exists() && path.with_extension("pgw").exists());
        std::fs::remove_dir_all(dir).ok();
    }

    #[test]
    fn an_unreadable_photo_does_not_stop_the_others_or_leave_an_empty_tab() {
        let ctx = egui::Context::default();
        let mut app = app();
        app.open_images(&ctx, &[photo("ok1.png"), PathBuf::from("missing.png"), photo("ok2.png")]);
        assert_eq!(tab_names(&app), ["ok1.png", "ok2.png"]);
        assert!(app.tabs.iter().all(ImageTab::has_image));
    }
}
