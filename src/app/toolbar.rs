//! Top panel: file actions, render settings, the tab bar and the status line.

use egui::{DragValue, RichText};

use super::merge_view::enabled_calibrated_count;
use super::{theme, Action, ActiveTab, HomoKuzelApp};

const ROW_SPACING: f32 = 2.0;
const PPM_RANGE: std::ops::RangeInclusive<f64> = 1.0..=500.0;
const PPM_DRAG_SPEED: f64 = 1.0;
const MARGIN_RANGE_M: std::ops::RangeInclusive<f64> = 0.0..=50.0;
const MARGIN_DRAG_SPEED: f64 = 0.1;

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
            ui.add_space(ROW_SPACING);
        });
        actions
    }

    fn action_row(&mut self, ui: &mut egui::Ui, actions: &mut Vec<Action>) {
        ui.horizontal_wrapped(|ui| {
            ui.label(RichText::new("HomoKuŽel").strong().color(theme::ACCENT));
            ui.separator();

            if ui.button("Open Image...").on_hover_text("Open a drone photo into the current tab").clicked() {
                actions.push(Action::OpenImage);
            }
            ui.separator();
            if ui
                .button("Save Project...")
                .on_hover_text("Save all tabs, points, and alignment adjustments to JSON")
                .clicked()
            {
                actions.push(Action::SaveProject);
            }
            if ui.button("Load Project...").on_hover_text("Load a saved calibration project (.json)").clicked() {
                actions.push(Action::LoadProject);
            }
            ui.separator();

            ui.label("px/m:");
            let ppm = DragValue::new(&mut self.settings.pixels_per_meter).range(PPM_RANGE).speed(PPM_DRAG_SPEED);
            let ppm_changed = ui.add(ppm).on_hover_text("Resolution (pixels per metre)").changed();
            ui.label("margin (m):");
            let margin = DragValue::new(&mut self.settings.margin_m).range(MARGIN_RANGE_M).speed(MARGIN_DRAG_SPEED);
            let margin_changed = ui.add(margin).on_hover_text("Border padding around the area in metres").changed();
            if ppm_changed || margin_changed {
                actions.push(Action::SettingsChanged);
            }
            ui.separator();

            ui.checkbox(&mut self.export_with_grid, "1m grid")
                .on_hover_text("Bake a 1 m grid and origin marker into exported PNGs");
            let (label, hint) = match self.active {
                ActiveTab::Image(_) => ("Export Birdseye...", "Export full-resolution rectified PNG of this image"),
                ActiveTab::Merge => ("Export Merged Map...", "Export full-resolution merged composite PNG"),
            };
            if ui.add_enabled(self.can_export(), egui::Button::new(label)).on_hover_text(hint).clicked() {
                actions.push(Action::Export);
            }
        });
    }

    fn can_export(&self) -> bool {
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
            if ui.button("+ Add Image").on_hover_text("Add another drone photo to this project").clicked() {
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
