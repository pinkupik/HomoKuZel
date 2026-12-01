//! Updating the installed binary in the background at startup.

use std::sync::mpsc::{self, Receiver};

use super::status::Status;
use super::HomoKuzelApp;
use crate::updater::Updater;

/// Progress of the startup update.
#[derive(Default)]
pub enum AutoUpdate {
    /// Not started, or finished without an update.
    #[default]
    Idle,
    Running(Receiver<Result<String, String>>),
    /// The executable was replaced by this commit; a restart will run it.
    Installed {
        commit: String,
    },
}

impl HomoKuzelApp {
    /// Starts updating, if the user wants that and this build supports it.
    pub(super) fn start_auto_update(&mut self, ctx: &egui::Context) {
        if !self.prefs.auto_update {
            return;
        }
        let Some(updater) = Updater::for_this_build() else { return };
        let (sender, receiver) = mpsc::channel();
        let ctx = ctx.clone();
        std::thread::spawn(move || {
            updater.remove_retired();
            let Some(outcome) = update(&updater) else { return };
            // The receiver is gone if the app is closing; nothing to do then.
            let _ = sender.send(outcome);
            ctx.request_repaint();
        });
        self.auto_update = AutoUpdate::Running(receiver);
    }

    /// Reports a finished update; call once per frame.
    pub(super) fn poll_auto_update(&mut self) {
        let AutoUpdate::Running(receiver) = &self.auto_update else { return };
        match receiver.try_recv() {
            Ok(Ok(commit)) => self.auto_update = AutoUpdate::Installed { commit },
            Ok(Err(failure)) => {
                self.auto_update = AutoUpdate::Idle;
                self.status = Status::warning(format!("Update failed: {failure}"));
            }
            Err(mpsc::TryRecvError::Disconnected) => self.auto_update = AutoUpdate::Idle,
            Err(mpsc::TryRecvError::Empty) => {}
        }
    }
}

/// The installed commit or why installing failed; `None` if there was nothing
/// to install. Being unable to check (e.g. offline) is not worth a warning.
fn update(updater: &Updater) -> Option<Result<String, String>> {
    match updater.check() {
        Ok(update) => update.map(|update| match updater.install(&update) {
            Ok(()) => Ok(update.short_commit().to_string()),
            Err(e) => Err(format!("{e:#}")),
        }),
        Err(e) => {
            eprintln!("Update check failed: {e:#}");
            None
        }
    }
}
