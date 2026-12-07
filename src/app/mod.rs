//! The GUI application: owns all tabs and global settings, runs the per-frame
//! layout, and carries out user actions.
//!
//! Panels never perform file or tab operations directly; they return an
//! [`Action`], and [`HomoKuzelApp::perform`] executes it after layout. Edits
//! set `dirty` flags, and derived state (calibrations, previews, the merged
//! map) is recomputed once at the end of the frame.

pub mod assets;
mod auto_align;
mod auto_update;
mod confirm;
mod dialogs;
mod file_ops;
mod history;
mod image_tab;
mod image_view;
mod job;
mod map_preview;
mod merge_view;
mod overlay;
mod preferences;
mod session;
mod shortcuts;
mod status;
mod task;
#[cfg(test)]
mod test_support;
mod theme;
mod toolbar;
mod track_editor;
mod units;
mod viewport;

use std::path::PathBuf;

use egui::TextureHandle;
use history::History;
use overlay::WorldView;

pub use crate::project::RenderSettings;
use crate::project::{LayerAdjustment, Project};
use crate::updater::Updater;
use auto_update::AutoUpdate;
use confirm::Confirmation;
use image_tab::ImageTab;
use map_preview::PreviewQuality;
use merge_view::{MergeMode, MergedMap};
use preferences::Preferences;
use status::Status;
use track_editor::TrackEditor;

const PHOTO_PANEL_WIDTH_FRACTION: f32 = 0.55;
const MERGE_PANEL_DEFAULT_WIDTH: f32 = 340.0;
const MERGE_PANEL_MIN_WIDTH: f32 = 280.0;
const FIRST_TAB_ID: usize = 1;

/// Application name, used for the window title and eframe's storage id.
pub const APP_TITLE: &str = "HomoKuŽel";

#[derive(Debug, PartialEq, Eq, Clone, Copy)]
pub enum ActiveTab {
    Image(usize),
    Merge,
}

/// A user request raised during layout (or by a shortcut), executed afterwards.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Action {
    OpenImage,
    /// Open a project or image, deciding by extension (e.g. a dropped file).
    OpenFile(PathBuf),
    /// Open photos in tabs of their own (e.g. several dropped at once).
    OpenImages(Vec<PathBuf>),
    AddImageTab,
    CloseTab(usize),
    Select(ActiveTab),
    /// Save to the current project file (asks for one if there is none).
    SaveProject,
    SaveProjectAs,
    LoadProject,
    Export,
    SettingsChanged,
    ClearPoints(usize),
    ImportTrack,
    ExportTrack,
    ClearTrack,
    AutoAlign,
    /// Abandon the running background task.
    CancelTask,
    Undo,
    Redo,
    Quit,
}

impl Action {
    /// Whether the action runs as a background [`task::Task`] (possibly
    /// after a dialog), of which only one may run at a time.
    fn starts_task(&self) -> bool {
        matches!(
            self,
            Self::OpenImage
                | Self::OpenFile(_)
                | Self::OpenImages(_)
                | Self::AddImageTab
                | Self::LoadProject
                | Self::Export
                | Self::AutoAlign
        )
    }
}

pub struct HomoKuzelApp {
    logo: Option<TextureHandle>,
    tabs: Vec<ImageTab>,
    next_tab_id: usize,
    active: ActiveTab,
    settings: RenderSettings,
    prefs: Preferences,
    merged: MergedMap,
    track: TrackEditor,
    /// Undo for layer alignment; one entry per tab, so it is reset whenever
    /// the set of tabs changes.
    alignment_history: History<Vec<LayerAdjustment>>,
    /// The heavy operation running in the background, if any.
    task: Option<task::Task>,
    auto_update: AutoUpdate,
    /// Whether this build can update itself (offers the setting).
    can_auto_update: bool,
    project_path: Option<PathBuf>,
    status: Status,
    /// The project as last saved or loaded; "modified" is a difference from it.
    saved_project: Project,
    /// A destructive action waiting for the user to confirm it.
    confirmation: Option<Confirmation>,
    /// The user confirmed quitting; let the next close request through.
    quit_confirmed: bool,
    window_title: String,
}

impl HomoKuzelApp {
    pub fn new(cc: &eframe::CreationContext<'_>, initial_file: Option<PathBuf>) -> Self {
        let mut app = Self::with_preferences(&cc.egui_ctx, Preferences::load(cc.storage));
        app.start_auto_update(&cc.egui_ctx);
        if let Some(path) = initial_file {
            app.open_path(&cc.egui_ctx, &path);
        }
        app
    }

    /// A fresh, unmodified session (no window needed, so tests can use it).
    fn with_preferences(ctx: &egui::Context, prefs: Preferences) -> Self {
        let mut app = Self {
            logo: assets::logo_texture(ctx),
            tabs: vec![ImageTab::new(FIRST_TAB_ID)],
            next_tab_id: FIRST_TAB_ID + 1,
            active: ActiveTab::Image(0),
            settings: RenderSettings::default(),
            prefs,
            merged: MergedMap::default(),
            track: TrackEditor::default(),
            alignment_history: History::new(Vec::new()),
            task: None,
            auto_update: AutoUpdate::default(),
            can_auto_update: Updater::for_this_build().is_some(),
            project_path: None,
            status: Status::info("Load an image or project to begin."),
            saved_project: Project::default(),
            confirmation: None,
            quit_confirmed: false,
            window_title: String::new(),
        };
        app.reset_alignment_history();
        app.mark_saved();
        app
    }

    fn alignments(&self) -> Vec<LayerAdjustment> {
        self.tabs.iter().map(|t| t.adjustment.clone()).collect()
    }

    fn reset_alignment_history(&mut self) {
        self.alignment_history.reset(self.alignments());
    }

    fn undo_alignment(&mut self, direction: UndoDirection) -> bool {
        let current = self.alignments();
        let restored = match direction {
            UndoDirection::Undo => self.alignment_history.undo(&current),
            UndoDirection::Redo => self.alignment_history.redo(&current),
        };
        let Some(adjustments) = restored else { return false };
        for (tab, adjustment) in self.tabs.iter_mut().zip(adjustments) {
            tab.adjustment = adjustment;
        }
        self.merged.dirty = true;
        true
    }

    // ----- Tabs -------------------------------------------------------------

    fn push_tab(&mut self) -> usize {
        self.tabs.push(ImageTab::new(self.next_tab_id));
        self.next_tab_id += 1;
        self.reset_alignment_history();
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
        self.reset_alignment_history();
        if let ActiveTab::Image(current) = self.active {
            self.active = ActiveTab::Image(index_after_removal(current, index));
        }
        self.merged.selected_layer = index_after_removal(self.merged.selected_layer, index);
        self.merged.dirty = true;
        // Show the newly active tab's status, not the closed tab's.
        self.select(self.active);
    }

    fn awaiting_dialog_input(&self) -> bool {
        self.confirmation.is_some() || self.tabs.iter().any(|t| t.pending.is_some())
    }

    // ----- Actions ----------------------------------------------------------

    /// Executes an action unconditionally; see [`Self::request`] for the
    /// guarded entry point.
    fn perform(&mut self, ctx: &egui::Context, action: Action) {
        match action {
            Action::OpenImage => self.open_image_dialog(ctx),
            Action::OpenFile(path) => self.open_path(ctx, &path),
            Action::OpenImages(paths) => self.open_images(ctx, paths),
            Action::AddImageTab => self.add_image_tab_dialog(ctx),
            Action::CloseTab(i) => self.close_tab(i),
            Action::Select(tab) => self.select(tab),
            Action::SaveProject => self.save_project(),
            Action::SaveProjectAs => self.save_project_as(),
            Action::LoadProject => self.load_project_dialog(ctx),
            Action::Export => self.export_dialog(ctx),
            Action::SettingsChanged => {
                self.tabs.iter_mut().for_each(|t| t.dirty = true);
                self.merged.dirty = true;
            }
            Action::ClearPoints(i) => {
                if let Some(tab) = self.tabs.get_mut(i) {
                    tab.clear_points();
                }
            }
            Action::ImportTrack => self.import_track_dialog(),
            Action::ExportTrack => self.export_track_dialog(),
            Action::ClearTrack => self.track.clear(),
            Action::AutoAlign => self.start_auto_align(ctx),
            Action::CancelTask => self.cancel_task(),
            Action::Undo => self.undo_redo(UndoDirection::Undo),
            Action::Redo => self.undo_redo(UndoDirection::Redo),
            Action::Quit => self.quit(ctx),
        }
    }

    fn undo_redo(&mut self, direction: UndoDirection) {
        let changed = match self.active {
            ActiveTab::Image(i) => match direction {
                UndoDirection::Undo => self.tabs[i].undo_points(),
                UndoDirection::Redo => self.tabs[i].redo_points(),
            },
            ActiveTab::Merge => match (self.merged.mode, direction) {
                (MergeMode::Track, UndoDirection::Undo) => self.track.undo(),
                (MergeMode::Track, UndoDirection::Redo) => self.track.redo(),
                (MergeMode::Align, direction) => self.undo_alignment(direction),
            },
        };
        if !changed {
            self.status = Status::info(direction.nothing_to_do());
        }
    }

    /// Records finished edits of the visible tab as undo steps. An edit is
    /// still in progress while a pointer button is held or a text field has
    /// focus, so a drag or a typed number becomes a single step.
    fn observe_edits(&mut self, ctx: &egui::Context) {
        let editing = ctx.input(|i| i.pointer.any_down()) || ctx.text_edit_focused();
        match self.active {
            ActiveTab::Image(i) => self.tabs[i].observe_point_edits(editing),
            ActiveTab::Merge if self.merged.mode == MergeMode::Track => self.track.observe_edits(editing),
            ActiveTab::Merge => {}
        }
        // Alignment can also change outside the Align view (a replaced photo
        // resets it), so it is observed always and undone in Align mode.
        let alignments = self.alignments();
        self.alignment_history.observe(&alignments, editing);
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
            ActiveTab::Merge => {
                if self.merged.needs_refresh(quality) {
                    let track_bounds = self.track.layout().bounds();
                    let rendered = self.merged.refresh(ctx, &self.tabs, &self.settings, quality, track_bounds);
                    status = rendered.or(status);
                }
                status = self.merged.poll(ctx, &self.tabs).or(status);
            }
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
        let table_action = egui::CentralPanel::default()
            .show(ui, |ui| {
                let table_action = image_view::points_table(ui, tab, index);
                ui.separator();
                image_view::preview_panel(ui, tab, show_grid);
                table_action
            })
            .inner;

        image_view::point_entry_modal(ui.ctx(), tab);
        action.or(table_action)
    }

    fn merge_tab_ui(&mut self, ui: &mut egui::Ui) -> Option<Action> {
        let action = egui::Panel::right("merge_controls_panel")
            .resizable(true)
            .default_size(MERGE_PANEL_DEFAULT_WIDTH)
            .min_size(MERGE_PANEL_MIN_WIDTH)
            .show(ui, |ui| {
                merge_view::mode_selector(ui, &mut self.merged.mode);
                match self.merged.mode {
                    MergeMode::Align => {
                        let action = merge_view::auto_align_button(ui, self.is_busy());
                        if merge_view::layer_controls(ui, &mut self.tabs, &mut self.merged.selected_layer) {
                            self.merged.dirty = true;
                        }
                        action
                    }
                    MergeMode::Track => self.track.panel(ui),
                }
            })
            .inner;

        let show_grid = self.prefs.show_view_grid;
        egui::CentralPanel::default().show(ui, |ui| {
            let mode = self.merged.mode;
            if let Some((frame, preview)) = merge_view::map_view(ui, &mut self.merged, show_grid) {
                if mode == MergeMode::Track {
                    let view = WorldView { frame: &frame, canvas: &preview.canvas };
                    self.track.interact_and_draw(ui, &view);
                }
            }
        });
        action
    }
}

impl eframe::App for HomoKuzelApp {
    fn ui(&mut self, ui: &mut egui::Ui, _frame: &mut eframe::Frame) {
        let ctx = ui.ctx().clone();
        self.intercept_close(&ctx);
        // While a dialog waits for input, nothing may change the state the
        // dialog refers to (e.g. tab indices in a pending confirmation).
        let mut actions = Vec::new();
        if !self.awaiting_dialog_input() {
            actions.extend(self.dropped_files(&ctx));
            actions.extend(shortcuts::pressed(&ctx));
        }
        actions.extend(self.toolbar(ui));
        match self.active {
            ActiveTab::Image(i) => actions.extend(self.image_tab_ui(ui, i)),
            ActiveTab::Merge => actions.extend(self.merge_tab_ui(ui)),
        }
        for action in actions {
            self.request(&ctx, action);
        }
        self.confirmation_ui(&ctx);
        self.poll_task(&ctx);
        self.poll_auto_update();

        self.observe_edits(&ctx);
        if let Some(status) = self.recompute_dirty(&ctx) {
            self.status = status;
        }
        self.update_title(&ctx);
    }

    fn save(&mut self, storage: &mut dyn eframe::Storage) {
        self.prefs.save(storage);
    }
}

#[derive(Debug, Clone, Copy)]
enum UndoDirection {
    Undo,
    Redo,
}

impl UndoDirection {
    fn nothing_to_do(self) -> &'static str {
        match self {
            Self::Undo => "Nothing to undo.",
            Self::Redo => "Nothing to redo.",
        }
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
