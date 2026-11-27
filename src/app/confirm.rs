//! A modal asking the user to confirm an action that discards work.

use egui::{Id, RichText};

use super::{theme, Action};

/// An action held back until the user confirms it.
pub struct Confirmation {
    pub message: String,
    /// Label of the button that carries out the action, e.g. "Discard".
    pub confirm_label: &'static str,
    pub action: Action,
}

pub enum Choice {
    Confirmed,
    Cancelled,
}

/// Shows the modal; returns the user's choice once they make one.
pub fn show(ctx: &egui::Context, confirmation: &Confirmation) -> Option<Choice> {
    let mut choice = None;
    let modal = egui::Modal::new(Id::unique("confirm_discard")).show(ctx, |ui| {
        ui.heading("Are you sure?");
        ui.add_space(theme::DIALOG_SPACING);
        ui.label(&confirmation.message);
        ui.add_space(theme::DIALOG_SPACING);
        ui.horizontal(|ui| {
            if ui.button(RichText::new(confirmation.confirm_label).color(theme::ERROR)).clicked() {
                choice = Some(Choice::Confirmed);
            }
            if ui.button("Cancel").clicked() {
                choice = Some(Choice::Cancelled);
            }
        });
    });
    choice.or_else(|| modal.should_close().then_some(Choice::Cancelled))
}
