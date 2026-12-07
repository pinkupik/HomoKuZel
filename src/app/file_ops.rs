//! File-level operations: opening images and projects, saving, exporting,
//! and the dialog flows around them.

use std::path::{Path, PathBuf};

use anyhow::Context as _;
use rayon::prelude::*;

use super::image_tab::{self, ImageTab, PhotoLoad};
use super::merge_view::{self, MergeMode, MergedMap};
use super::status::Status;
use super::task::Task;
use super::{dialogs, Action, ActiveTab, HomoKuzelApp, FIRST_TAB_ID};
use crate::geometry::CanvasTransform;
use crate::georef;
use crate::progress::{Cancelled, Progress};
use crate::project::{self, JsonDocument, Project};
use crate::track::{self, TrackLayout};
use crate::warp::MapLayer;

const EXPORT_TASK: &str = "Export";
const OPEN_PHOTOS_TASK: &str = "Opening photos";
const LOAD_PROJECT_TASK: &str = "Loading project";
/// Progress stage while photos are decoded, one unit per photo.
const DECODE_STAGE: &str = "Decoding photos";

/// Where newly opened photos go.
#[derive(Debug, Clone, Copy)]
enum PhotoDestination {
    /// Replaces the photo of the tab with this id, if it still exists.
    Tab(usize),
    /// The active tab if it is empty, otherwise new tabs.
    FreeTabs,
}

/// A project read from disk with its photos decoded, ready to replace the
/// session.
pub(super) struct LoadedProject {
    project: Project,
    /// Per tab: its photo, if it has one.
    photos: Vec<Option<PhotoLoad>>,
}

impl LoadedProject {
    /// Reads `path` and decodes the photos it refers to: the slow part of
    /// loading a project, done on a worker thread.
    pub(super) fn read(path: &Path, progress: &Progress) -> Result<anyhow::Result<Self>, Cancelled> {
        let project = match Project::load(path).with_context(|| format!("reading {}", path.display())) {
            Ok(project) => project,
            Err(e) => return Ok(Err(e)),
        };
        let paths = project.tabs.iter().map(|record| image_tab::record_photo_path(record, path)).collect();
        let photos = load_photos(paths, progress)?;
        Ok(Ok(Self { project, photos }))
    }
}

/// Decodes the given photos in parallel, one progress unit each; `None`s
/// (tabs without a photo) stay `None`.
fn load_photos(paths: Vec<Option<PathBuf>>, progress: &Progress) -> Result<Vec<Option<PhotoLoad>>, Cancelled> {
    progress.begin(DECODE_STAGE, paths.iter().flatten().count() as u64);
    paths
        .into_par_iter()
        .map(|path| {
            progress.check()?;
            let load = path.map(PhotoLoad::run);
            progress.advance();
            Ok(load)
        })
        .collect()
}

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
                Ok(JsonDocument::Project) => self.start_loading_project(ctx, path.to_path_buf()),
                Ok(JsonDocument::TrackMap) => self.import_track_from(path),
                Err(e) => self.status = Status::error(format!("Cannot open: {e:#}")),
            }
        } else if dialogs::is_image_file(path) {
            self.open_images(ctx, vec![path.to_path_buf()]);
        } else {
            self.status = Status::error(format!("Unsupported file: {}", dialogs::display_name(path)));
        }
    }

    /// Opens each photo in a tab of its own (the active one if it is empty).
    pub(super) fn open_images(&mut self, ctx: &egui::Context, paths: Vec<PathBuf>) {
        self.start_opening_photos(ctx, paths, PhotoDestination::FreeTabs);
    }

    /// Decodes photos in the background; they are put into tabs once all
    /// are done.
    fn start_opening_photos(&mut self, ctx: &egui::Context, paths: Vec<PathBuf>, destination: PhotoDestination) {
        let work = move |progress: &_| {
            let loads = load_photos(paths.into_iter().map(Some).collect(), progress)?;
            Ok(loads.into_iter().flatten().collect())
        };
        self.start_task(Task::spawn(ctx, OPEN_PHOTOS_TASK, destination, work, Self::finish_opening_photos));
    }

    /// Puts every photo that loaded into a tab, shows the first one and
    /// reports the others. No tab is created for a photo that failed.
    fn finish_opening_photos(&mut self, ctx: &egui::Context, destination: PhotoDestination, loads: Vec<PhotoLoad>) {
        let requested = loads.len();
        let mut first_opened = None;
        let mut failures = Vec::new();
        for PhotoLoad { path, decoded } in loads {
            match decoded {
                Ok(decoded) => {
                    let index = self.tab_for_photo(destination);
                    self.tabs[index].open_image(ctx, &path, decoded);
                    self.prefs.remember_file(&path);
                    self.merged.dirty = true;
                    first_opened = first_opened.or(Some(index));
                }
                Err(e) => failures.push(format!("Failed to load {}: {e}", path.display())),
            }
        }
        // Selecting shows the tab's own status ("Loaded ...").
        if let Some(index) = first_opened {
            self.select(ActiveTab::Image(index));
        }
        let opened = requested - failures.len();
        if !failures.is_empty() {
            let failures = failures.join("; ");
            self.status = match opened {
                0 => Status::error(failures),
                _ => Status::warning(format!("Opened {opened} of {requested} photos. {failures}")),
            };
        } else if opened > 1 {
            self.status = Status::success(format!("Opened {opened} photos."));
        }
    }

    /// The index of the tab a newly opened photo goes into: the destination
    /// tab if it still exists, else the active tab if it is empty, else a new one.
    fn tab_for_photo(&mut self, destination: PhotoDestination) -> usize {
        if let PhotoDestination::Tab(id) = destination {
            if let Some(index) = self.tabs.iter().position(|tab| tab.id == id) {
                return index;
            }
        }
        match self.active {
            ActiveTab::Image(i) if !self.tabs[i].has_image() && self.tabs[i].points.is_empty() => i,
            _ => self.push_tab(),
        }
    }

    /// Replaces the active tab's photo (on the merged map: opens one in a free tab).
    pub(super) fn open_image_dialog(&mut self, ctx: &egui::Context) {
        let Some(path) = dialogs::pick_image(self.start_dir().as_deref()) else { return };
        let destination = match self.active {
            ActiveTab::Image(i) => PhotoDestination::Tab(self.tabs[i].id),
            ActiveTab::Merge => PhotoDestination::FreeTabs,
        };
        self.start_opening_photos(ctx, vec![path], destination);
    }

    /// Opens the picked photos; cancelling the picker adds nothing.
    pub(super) fn add_image_tab_dialog(&mut self, ctx: &egui::Context) {
        if let Some(paths) = dialogs::pick_images(self.start_dir().as_deref()) {
            self.open_images(ctx, paths);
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
            self.start_loading_project(ctx, path);
        }
    }

    /// Reads the project and decodes its photos in the background; the
    /// session is replaced once that is done.
    fn start_loading_project(&mut self, ctx: &egui::Context, path: PathBuf) {
        self.status = Status::info(format!("Loading project {}…", dialogs::display_name(&path)));
        let file = path.clone();
        let work = move |progress: &_| LoadedProject::read(&file, progress);
        self.start_task(Task::spawn(ctx, LOAD_PROJECT_TASK, path, work, Self::finish_loading_project));
    }

    fn finish_loading_project(&mut self, ctx: &egui::Context, path: PathBuf, loaded: anyhow::Result<LoadedProject>) {
        self.status = match loaded.map(|loaded| self.apply_project(ctx, &path, loaded)) {
            Ok(warnings) if warnings.is_empty() => Status::success(format!(
                "Loaded project {} with {} image tabs.",
                dialogs::display_name(&path),
                self.tabs.len()
            )),
            Ok(warnings) => Status::warning(format!("Loaded project with missing images: {}", warnings.join("; "))),
            Err(e) => Status::error(format!("Load failed: {e:#}")),
        };
    }

    /// Replaces the session with a loaded project. Returns one warning per
    /// tab whose image could not be loaded, and per part of the track that
    /// had to be dropped.
    pub(super) fn apply_project(&mut self, ctx: &egui::Context, path: &Path, loaded: LoadedProject) -> Vec<String> {
        let LoadedProject { project, photos } = loaded;
        let mut warnings = Vec::new();
        self.tabs.clear();
        self.next_tab_id = FIRST_TAB_ID;
        for (record, photo) in project.tabs.into_iter().zip(photos) {
            let name = record.name.clone();
            let (tab, error) = ImageTab::from_record(ctx, self.next_tab_id, record, photo);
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
        self.merged = MergedMap::default();
        self.merged.dirty = true;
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
        warnings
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

    fn open_and_wait(ctx: &egui::Context, app: &mut HomoKuzelApp, paths: Vec<PathBuf>) {
        app.open_images(ctx, paths);
        app.finish_task(ctx);
    }

    fn tab_names(app: &HomoKuzelApp) -> Vec<&str> {
        app.tabs.iter().map(|t| t.name.as_str()).collect()
    }

    #[test]
    fn several_photos_open_in_their_own_tabs_and_the_first_is_shown() {
        let ctx = egui::Context::default();
        let mut app = app();
        open_and_wait(&ctx, &mut app, vec![photo("a.png"), photo("b.png"), photo("c.png")]);
        assert_eq!(tab_names(&app), ["a.png", "b.png", "c.png"], "the empty first tab is used");
        assert_eq!(app.active, ActiveTab::Image(0));

        open_and_wait(&ctx, &mut app, vec![photo("d.png")]);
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
    fn a_project_loads_in_the_background_with_its_photos() {
        let ctx = egui::Context::default();
        let mut app = app();
        let photo = photo("project_photo.png");
        let project = photo.with_file_name("loaded.json");
        let json =
            serde_json::json!({ "tabs": [ { "name": "with photo", "image_path": photo }, { "name": "no photo" } ] });
        std::fs::write(&project, json.to_string()).unwrap();

        app.request(&ctx, Action::OpenFile(project.clone()));
        assert!(app.is_busy());
        app.finish_task(&ctx);
        assert_eq!(app.status.kind, StatusKind::Success, "{}", app.status.text);
        assert_eq!(tab_names(&app), ["with photo", "no photo"]);
        assert!(app.tabs[0].has_image());
        assert_eq!(app.project_path.as_deref(), Some(project.as_path()));
        assert!(!app.is_modified());
    }

    #[test]
    fn a_photo_for_a_tab_closed_meanwhile_opens_in_a_free_tab() {
        let ctx = egui::Context::default();
        let mut app = app();
        app.push_tab();
        let closed = app.tabs[1].id;
        app.start_opening_photos(&ctx, vec![photo("late.png")], PhotoDestination::Tab(closed));
        app.close_tab(1);
        app.finish_task(&ctx);
        assert_eq!(tab_names(&app), ["late.png"], "the active, empty tab is used");
    }

    #[test]
    fn an_unreadable_photo_does_not_stop_the_others_or_leave_an_empty_tab() {
        let ctx = egui::Context::default();
        let mut app = app();
        open_and_wait(&ctx, &mut app, vec![photo("ok1.png"), PathBuf::from("missing.png"), photo("ok2.png")]);
        assert_eq!(tab_names(&app), ["ok1.png", "ok2.png"]);
        assert!(app.tabs.iter().all(ImageTab::has_image));
    }
}
