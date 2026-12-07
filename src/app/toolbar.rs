//! Top panel: file actions, render settings, the tab bar and the status line.

use std::ops::RangeInclusive;

use egui::{DragValue, RichText};

use super::auto_update::AutoUpdate;
use super::merge_view::enabled_calibrated_count;
use super::shortcuts;
use super::task;
use super::{theme, Action, ActiveTab, HomoKuzelApp};

const ROW_SPACING: f32 = 2.0;

/// A numeric render setting in the toolbar.
struct SettingField {
    label: &'static str,
    hint: &'static str,
    range: RangeInclusive<f64>,
    speed: f64,
}

const PPM_FIELD: SettingField =
    SettingField { label: "px/m:", hint: "Resolution (pixels per metre)", range: 1.0..=500.0, speed: 1.0 };
const MARGIN_FIELD: SettingField = SettingField {
    label: "margin (m):",
    hint: "Border padding around the area in metres",
    range: 0.0..=50.0,
    speed: 0.1,
};
const RANGE_FIELD: SettingField = SettingField {
    label: "range (m):",
    hint: "How far beyond its reference points each photo is rendered.\n\
           Limits badly extrapolated ground near the horizon of oblique photos.",
    range: 1.0..=2000.0,
    speed: 1.0,
};

fn setting_field(ui: &mut egui::Ui, field: &SettingField, value: &mut f64) -> bool {
    ui.label(field.label);
    // Clamp only while dragging; keep out-of-range values loaded from a project.
    let drag = DragValue::new(value).range(field.range.clone()).clamp_existing_to_range(false).speed(field.speed);
    ui.add(drag).on_hover_text(field.hint).changed()
}

/// Hover text with the action's keyboard shortcut appended, if it has one.
fn hint_with_shortcut(ui: &egui::Ui, hint: &str, action: &Action) -> String {
    match shortcuts::shortcut_for(action) {
        Some(shortcut) => format!("{hint} ({})", ui.ctx().format_shortcut(&shortcut)),
        None => hint.to_string(),
    }
}

impl HomoKuzelApp {
    pub(super) fn toolbar(&mut self, ui: &mut egui::Ui) -> Vec<Action> {
        let mut actions = Vec::new();
        egui::Panel::top("toolbar").show(ui, |ui| {
            ui.add_space(ROW_SPACING);
            self.action_row(ui, &mut actions);
            row_separator(ui);
            self.tab_bar(ui, &mut actions);
            row_separator(ui);
            ui.label(RichText::new(&self.status.text).color(self.status.color()));
            actions.extend(self.task_bar(ui));
            ui.add_space(ROW_SPACING);
        });
        actions
    }

    fn action_row(&mut self, ui: &mut egui::Ui, actions: &mut Vec<Action>) {
        ui.horizontal_wrapped(|ui| {
            ui.label(RichText::new("HomoKuŽel").strong().color(theme::ACCENT));
            ui.separator();

            let buttons = [
                ("Open Image...", "Open a drone photo into the current tab", Action::OpenImage),
                ("Save Project...", "Save all tabs, points and alignments to JSON", Action::SaveProjectAs),
                ("Load Project...", "Load a saved calibration project (.json)", Action::LoadProject),
            ];
            for (label, hint, action) in buttons {
                if self.action_button(ui, label, hint, &action, true) {
                    actions.push(action);
                }
            }
            ui.separator();

            let settings = &mut self.settings;
            let mut changed = setting_field(ui, &PPM_FIELD, &mut settings.pixels_per_meter);
            changed |= setting_field(ui, &MARGIN_FIELD, &mut settings.margin_m);
            changed |= setting_field(ui, &RANGE_FIELD, &mut settings.max_range_m);
            if changed {
                actions.push(Action::SettingsChanged);
            }
            ui.separator();

            ui.checkbox(&mut self.prefs.show_view_grid, "View grid")
                .on_hover_text("Show a metric grid and cursor coordinates in the map views");

            ui.checkbox(&mut self.prefs.export_with_grid, "Export grid")
                .on_hover_text("Bake a 1 m grid and origin marker into exported PNGs");
            let (label, hint) = match self.active {
                ActiveTab::Image(_) => ("Export Birdseye...", "Export full-resolution rectified PNG of this image"),
                ActiveTab::Merge => ("Export Merged Map...", "Export full-resolution merged composite PNG"),
            };
            if self.action_button(ui, label, hint, &Action::Export, self.can_export()) {
                actions.push(Action::Export);
            }
            self.update_controls(ui);
        });
    }

    fn update_controls(&mut self, ui: &mut egui::Ui) {
        if self.can_auto_update {
            ui.separator();
            ui.checkbox(&mut self.prefs.auto_update, "Auto-update")
                .on_hover_text("Install the newest version from GitHub when the app starts");
        }
        if let AutoUpdate::Installed { commit } = &self.auto_update {
            let notice = format!("Updated to {commit} – restart to use it");
            ui.label(RichText::new(notice).color(theme::SUCCESS));
        }
    }

    /// A button for `action`, disabled unless `available` and the action
    /// needn't wait for the running task. Returns whether it was clicked.
    fn action_button(&self, ui: &mut egui::Ui, label: &str, hint: &str, action: &Action, available: bool) -> bool {
        let hint = hint_with_shortcut(ui, hint, action);
        let waits = !self.can_start(action);
        let disabled_hint = if waits { task::BUSY_HINT } else { hint.as_str() };
        ui.add_enabled(available && !waits, egui::Button::new(label))
            .on_hover_text(hint.as_str())
            .on_disabled_hover_text(disabled_hint)
            .clicked()
    }

    pub(super) fn can_export(&self) -> bool {
        match self.active {
            ActiveTab::Image(i) => self.tabs.get(i).is_some_and(|t| t.is_calibrated()),
            ActiveTab::Merge => enabled_calibrated_count(&self.tabs) > 0,
        }
    }

    fn tab_bar(&self, ui: &mut egui::Ui, actions: &mut Vec<Action>) {
        ui.horizontal(|ui| {
            for (i, tab) in self.tabs.iter().enumerate() {
                let hover =
                    format!("Image: {}\nPoints: {}\nCalibrated: {}", tab.name, tab.points.len(), tab.is_calibrated());
                if ui.selectable_label(self.active == ActiveTab::Image(i), tab.title(i)).on_hover_text(hover).clicked()
                {
                    actions.push(Action::Select(ActiveTab::Image(i)));
                }
                if self.tabs.len() > 1 && ui.small_button("x").on_hover_text("Close tab").clicked() {
                    actions.push(Action::CloseTab(i));
                }
            }
            let hint = "Add one or more drone photos to this project";
            if self.action_button(ui, "+ Add Images", hint, &Action::AddImageTab, true) {
                actions.push(Action::AddImageTab);
            }

            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                let label = format!("Merged Map ({}/{})", enabled_calibrated_count(&self.tabs), self.tabs.len());
                if ui.selectable_label(self.active == ActiveTab::Merge, RichText::new(label).strong()).clicked() {
                    actions.push(Action::Select(ActiveTab::Merge));
                }
            });
        });
    }
}

fn row_separator(ui: &mut egui::Ui) {
    ui.add_space(ROW_SPACING);
    ui.separator();
    ui.add_space(ROW_SPACING);
}
