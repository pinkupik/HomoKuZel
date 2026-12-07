//! Protecting the user's work: unsaved-change tracking, confirmation of
//! destructive actions, intercepting window close, and the window title.
//!
//! "Modified" is derived, not flagged: the current project record is compared
//! with the one last saved or loaded, so no edit can forget to mark it.

use std::path::Path;

use super::confirm::{self, Choice, Confirmation};
use super::{dialogs, Action, ActiveTab, HomoKuzelApp, APP_TITLE};
use crate::project::{self, JsonDocument, Project};
use crate::track::SimulatorMap;

const UNSAVED_PROJECT_NAME: &str = "untitled";
const MODIFIED_MARKER: &str = " *";

impl HomoKuzelApp {
    /// The session as a project record, with image paths made portable
    /// relative to the current project file (if any).
    pub(super) fn project_snapshot(&self, project_file: &Path) -> Project {
        Project {
            tabs: self.tabs.iter().map(|t| t.to_record(project_file)).collect(),
            settings: self.settings,
            track: SimulatorMap::from(self.track.layout()),
            ..Project::default()
        }
    }

    fn current_project_file(&self) -> &Path {
        self.project_path.as_deref().unwrap_or(Path::new(""))
    }

    /// Makes the current state the "saved" baseline.
    pub(super) fn mark_saved(&mut self) {
        self.saved_project = self.project_snapshot(self.current_project_file());
    }

    pub(super) fn is_modified(&self) -> bool {
        self.project_snapshot(self.current_project_file()) != self.saved_project
    }

    /// Why `action` needs confirming, if carrying it out would discard work.
    fn confirmation_for(&self, action: &Action) -> Option<Confirmation> {
        let discard =
            |message: String| Some(Confirmation { message, confirm_label: "Discard", action: action.clone() });
        let unsaved = || discard("You have unsaved changes. They will be lost.".to_string());
        match action {
            Action::LoadProject | Action::Quit if self.is_modified() => unsaved(),
            Action::OpenFile(path) if dialogs::is_project_file(path) => match project::classify_json(path) {
                Ok(JsonDocument::Project) if self.is_modified() => unsaved(),
                Ok(JsonDocument::TrackMap) if !self.track.layout().is_empty() => {
                    discard("Importing this track map replaces the current track layout.".to_string())
                }
                _ => None,
            },
            Action::CloseTab(i) => self.tabs.get(*i).filter(|t| !t.points.is_empty()).and_then(|t| {
                discard(format!("Close \"{}\"? Its {} reference points will be lost.", t.name, t.points.len()))
            }),
            Action::ClearTrack => discard("Delete all cones, the car pose and the timing lines?".to_string()),
            Action::ImportTrack if !self.track.layout().is_empty() => {
                discard("Importing replaces the current track layout.".to_string())
            }
            Action::ClearPoints(i) => self
                .tabs
                .get(*i)
                .filter(|t| !t.points.is_empty())
                .and_then(|t| discard(format!("Delete all {} reference points of \"{}\"?", t.points.len(), t.name))),
            Action::OpenImage => match self.active {
                ActiveTab::Image(i) if !self.tabs[i].points.is_empty() => discard(format!(
                    "Replace the photo in \"{}\"? Its {} reference points belong to the current photo and will \
                     be deleted. (Use \"+ Add Images\" to add other photos instead.)",
                    self.tabs[i].name,
                    self.tabs[i].points.len()
                )),
                _ => None,
            },
            _ => None,
        }
    }

    /// Carries out `action`, first asking for confirmation if it would
    /// discard work. Refused while it would have to wait for a running task.
    pub(super) fn request(&mut self, ctx: &egui::Context, action: Action) {
        if !self.may_start(&action) {
            return;
        }
        match self.confirmation_for(&action) {
            Some(confirmation) => self.confirmation = Some(confirmation),
            None => self.perform(ctx, action),
        }
    }

    /// Shows a pending confirmation and acts on the answer.
    pub(super) fn confirmation_ui(&mut self, ctx: &egui::Context) {
        let Some(confirmation) = &self.confirmation else { return };
        match confirm::show(ctx, confirmation) {
            Some(Choice::Confirmed) => {
                let action = self.confirmation.take().expect("checked above").action;
                // A task may have started while the dialog was open.
                if self.may_start(&action) {
                    self.perform(ctx, action);
                }
            }
            Some(Choice::Cancelled) => self.confirmation = None,
            None => {}
        }
    }

    /// Turns a window-close request into a confirmable [`Action::Quit`].
    pub(super) fn intercept_close(&mut self, ctx: &egui::Context) {
        if self.quit_confirmed || !ctx.input(|i| i.viewport().close_requested()) {
            return;
        }
        if self.is_modified() {
            ctx.send_viewport_cmd(egui::ViewportCommand::CancelClose);
            self.request(ctx, Action::Quit);
        }
    }

    pub(super) fn quit(&mut self, ctx: &egui::Context) {
        self.quit_confirmed = true;
        ctx.send_viewport_cmd(egui::ViewportCommand::Close);
    }

    /// Keeps the window title as "<project>[ *] — HomoKuŽel".
    pub(super) fn update_title(&mut self, ctx: &egui::Context) {
        let name = self.project_path.as_deref().map_or_else(|| UNSAVED_PROJECT_NAME.to_string(), dialogs::display_name);
        let marker = if self.is_modified() { MODIFIED_MARKER } else { "" };
        let title = format!("{name}{marker} — {APP_TITLE}");
        if title != self.window_title {
            ctx.send_viewport_cmd(egui::ViewportCommand::Title(title.clone()));
            self.window_title = title;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::app::file_ops::LoadedProject;
    use crate::app::preferences::Preferences;
    use crate::progress::Progress;

    fn app() -> HomoKuzelApp {
        HomoKuzelApp::with_preferences(&egui::Context::default(), Preferences::default())
    }

    fn sample_map() -> std::path::PathBuf {
        Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/sample_map.json")
    }

    fn temp_file(name: &str, contents: &str) -> std::path::PathBuf {
        let dir = std::env::temp_dir().join(format!("homokuzel_session_{}_{name}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join(name);
        std::fs::write(&path, contents).unwrap();
        path
    }

    #[test]
    fn opening_a_track_map_imports_it_instead_of_replacing_the_session() {
        let ctx = egui::Context::default();
        let mut app = app();
        app.tabs[0].add_point((1.0, 2.0), (3.0, 4.0));
        assert!(app.confirmation_for(&Action::OpenFile(sample_map())).is_none(), "no track yet: nothing to replace");

        app.open_path(&ctx, &sample_map());
        assert_eq!(app.tabs[0].points.len(), 1, "photo tabs untouched");
        assert_eq!(app.track.layout().count(crate::track::ConeKind::Yellow), 99);
        assert!(app.confirmation_for(&Action::OpenFile(sample_map())).is_some(), "would replace the track");
    }

    #[test]
    fn layer_alignment_can_be_undone() {
        let ctx = egui::Context::default();
        let mut app = app();
        app.select(ActiveTab::Merge);
        app.tabs[0].adjustment.offset_x = 3.0;
        app.observe_edits(&ctx);
        app.perform(&ctx, Action::Undo);
        assert_eq!(app.tabs[0].adjustment.offset_x, 0.0);
        app.perform(&ctx, Action::Redo);
        assert_eq!(app.tabs[0].adjustment.offset_x, 3.0);
    }

    #[test]
    fn a_pending_confirmation_freezes_input_and_stale_indices_are_harmless() {
        let ctx = egui::Context::default();
        let mut app = app();
        app.tabs[0].add_point((1.0, 2.0), (3.0, 4.0));
        app.request(&ctx, Action::ClearPoints(0));
        assert!(app.awaiting_dialog_input(), "drops and shortcuts are ignored while the dialog is open");
        app.perform(&ctx, Action::ClearPoints(7));
        app.perform(&ctx, Action::CloseTab(7));
    }

    #[test]
    fn a_project_with_a_damaged_track_loads_what_it_can_and_counts_as_modified() {
        let ctx = egui::Context::default();
        let mut app = app();
        let file =
            temp_file("damaged.json", r#"{"tabs": [], "track": {"blue_cones": [[1, 2]], "start_line": [[0, 0]]}}"#);
        let loaded = LoadedProject::read(&file, &Progress::new()).unwrap().unwrap();
        let warnings = app.apply_project(&ctx, &file, loaded);
        assert_eq!(warnings.len(), 1, "{warnings:?}");
        assert_eq!(app.track.layout().count(crate::track::ConeKind::Blue), 1, "valid cones kept");
        assert!(app.is_modified(), "saving would change the file, so the user must be told");
    }

    #[test]
    fn modified_is_derived_from_the_saved_baseline() {
        let mut app = app();
        assert!(!app.is_modified(), "a fresh session has nothing to lose");
        app.tabs[0].add_point((1.0, 2.0), (3.0, 4.0));
        assert!(app.is_modified());
        app.mark_saved();
        assert!(!app.is_modified());
        app.settings.max_range_m += 1.0;
        assert!(app.is_modified(), "settings are part of the project");
        app.mark_saved();
        let cone = crate::track::Cone { kind: crate::track::ConeKind::Big, position: [1.0, 1.0] };
        app.track.set_layout(crate::track::TrackLayout { cones: vec![cone], ..Default::default() });
        assert!(app.is_modified(), "the track is part of the project");
    }

    #[test]
    fn only_destructive_actions_ask_for_confirmation() {
        let mut app = app();
        app.push_tab();
        assert!(app.is_modified(), "a new tab is part of the project");
        app.mark_saved();
        assert!(app.confirmation_for(&Action::LoadProject).is_none(), "nothing unsaved yet");
        assert!(app.confirmation_for(&Action::CloseTab(1)).is_none(), "empty tab");

        app.tabs[1].add_point((1.0, 2.0), (3.0, 4.0));
        assert!(app.confirmation_for(&Action::CloseTab(1)).is_some());
        assert!(app.confirmation_for(&Action::ClearPoints(1)).is_some());
        assert!(app.confirmation_for(&Action::LoadProject).is_some());
        assert!(app.confirmation_for(&Action::Quit).is_some());
        let project_file = temp_file("project.json", r#"{"tabs": []}"#);
        assert!(app.confirmation_for(&Action::OpenFile(project_file)).is_some());
        assert!(app.confirmation_for(&Action::OpenFile("x.png".into())).is_none(), "images open in a free tab");
        assert!(app.confirmation_for(&Action::SaveProject).is_none());
        assert!(app.confirmation_for(&Action::ImportTrack).is_none(), "empty track: nothing to replace");
        app.track.set_layout(crate::track::TrackLayout { car: Some(Default::default()), ..Default::default() });
        assert!(app.confirmation_for(&Action::ImportTrack).is_some());
        assert!(app.confirmation_for(&Action::ClearTrack).is_some());
    }
}
