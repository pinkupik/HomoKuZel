//! Panels of a photo tab: the clickable photo, the point-entry dialog, the
//! points table and the live birdseye preview.

use egui::{Align2, DragValue, FontId, Id, Pos2, RichText, TextureHandle, Vec2};

use super::image_tab::{ImageTab, PendingPoint};
use super::map_preview::PanWith;
use super::overlay;
use super::theme;
use super::units::format_cm;
use super::viewport::ViewFrame;
use super::Action;
use crate::calibration::MIN_POINTS;

const MARKER_RADIUS: f32 = 6.0;
const MARKER_STROKE: f32 = 2.0;
const MARKER_DOT_RADIUS: f32 = 2.0;
/// Clicks within this distance (screen points) of a marker grab it.
const MARKER_PICK_RADIUS: f32 = MARKER_RADIUS * 2.0;
const MARKER_LABEL_OFFSET: Vec2 = Vec2::new(8.0, -8.0);
const MARKER_LABEL_FONT_SIZE: f32 = 12.0;

const POINTS_TABLE_MAX_HEIGHT: f32 = 220.0;
const LABEL_FIELD_WIDTH: f32 = 40.0;
const COORD_FIELD_WIDTH: f32 = 100.0;
const WORLD_DRAG_SPEED: f64 = 0.02;
/// Column headers of the points table with their tooltips.
const POINTS_TABLE_COLUMNS: &[(&str, &str)] = &[
    ("Label", ""),
    ("Pixel u,v", ""),
    ("World X", ""),
    ("World Y", ""),
    ("Error", "Distance between the typed position and where the fit maps this pixel."),
    (
        "RMS w/o",
        "Fit error of the remaining points if this one is removed.\n\
         When one value is much lower than the others, that point is\n\
         probably mistyped or misclicked. Needs 6+ points.",
    ),
    ("", ""),
];

const EMPTY_LOGO_SIZE: f32 = 180.0;
const EMPTY_TITLE_SIZE: f32 = 26.0;
const EMPTY_BUTTON_TEXT_SIZE: f32 = 15.0;
const QUICK_START_WIDTH: f32 = 440.0;

/// Left panel: the photo with its reference-point markers, or a start
/// screen when no image is loaded.
pub fn photo_panel(ui: &mut egui::Ui, tab: &mut ImageTab, logo: Option<&TextureHandle>) -> Option<Action> {
    ui.horizontal(|ui| {
        ui.label("Left click: add point · Drag marker: move · Right click marker: delete · Scroll: zoom");
        if ui.button("Fit").clicked() {
            tab.photo_view.reset();
        }
    });

    let Some(image) = &tab.image else {
        return start_screen(ui, logo);
    };
    let frame = tab.photo_view.show(ui, &image.texture, theme::PHOTO_BACKGROUND);
    draw_markers(ui, tab, &frame);
    draw_photo_cursor_readout(ui, tab, &frame);
    handle_photo_input(tab, &frame);
    None
}

fn start_screen(ui: &mut egui::Ui, logo: Option<&TextureHandle>) -> Option<Action> {
    let mut action = None;
    ui.vertical_centered(|ui| {
        ui.add_space(20.0);
        if let Some(logo) = logo {
            ui.image((logo.id(), Vec2::splat(EMPTY_LOGO_SIZE)));
        }
        ui.add_space(10.0);
        ui.heading(RichText::new("HomoKuŽel").size(EMPTY_TITLE_SIZE).strong().color(theme::ACCENT));
        ui.add_space(16.0);

        ui.horizontal(|ui| {
            if ui.button(RichText::new("Open Image").size(EMPTY_BUTTON_TEXT_SIZE)).clicked() {
                action = Some(Action::OpenImage);
            }
            if ui.button(RichText::new("Load Project").size(EMPTY_BUTTON_TEXT_SIZE)).clicked() {
                action = Some(Action::LoadProject);
            }
        });

        ui.add_space(20.0);
        ui.group(|ui| {
            ui.set_max_width(QUICK_START_WIDTH);
            ui.label(RichText::new("Quick Start:").strong().color(theme::QUICK_START));
            ui.label("1. Drag & drop a drone photo here (or click Open).");
            ui.label(format!("2. Left-click {MIN_POINTS}+ points with known real-world positions."));
            ui.label("3. Type real-world coords in metres (Tab to move, Enter to add).");
            ui.label("4. Switch to Merged Map to combine multiple photos!");
        });
    });
    action
}

fn marker_color(tab: &ImageTab, index: usize) -> egui::Color32 {
    tab.reprojection_error(index).map_or(theme::UNCALIBRATED_POINT, theme::reprojection_error_color)
}

fn draw_markers(ui: &egui::Ui, tab: &ImageTab, frame: &ViewFrame) {
    let painter = ui.painter_at(frame.rect);
    for (i, p) in tab.points.iter().enumerate() {
        let center = frame.texture_to_screen((p.pixel_u, p.pixel_v));
        let color = marker_color(tab, i);
        painter.circle_stroke(center, MARKER_RADIUS, (MARKER_STROKE, color));
        painter.circle_filled(center, MARKER_DOT_RADIUS, color);
        painter.text(
            center + MARKER_LABEL_OFFSET,
            Align2::LEFT_BOTTOM,
            format!("{} ({:.2},{:.2})", p.label, p.world_x, p.world_y),
            FontId::proportional(MARKER_LABEL_FONT_SIZE),
            color,
        );
    }
}

/// Shows the world position under the cursor once the photo is calibrated.
fn draw_photo_cursor_readout(ui: &egui::Ui, tab: &ImageTab, frame: &ViewFrame) {
    let Some(pos) = frame.response.hover_pos() else { return };
    if let Some(world) = tab.pixel_to_world(frame.screen_to_texture(pos)) {
        overlay::draw_cursor_readout(&ui.painter_at(frame.rect), frame.rect, world);
    }
}

/// Index of the marker nearest to `pos`, if any lies within the pick radius.
fn marker_at(tab: &ImageTab, frame: &ViewFrame, pos: Pos2) -> Option<usize> {
    tab.points
        .iter()
        .enumerate()
        .map(|(i, p)| (i, frame.texture_to_screen((p.pixel_u, p.pixel_v)).distance(pos)))
        .filter(|&(_, d)| d <= MARKER_PICK_RADIUS)
        .min_by(|a, b| a.1.total_cmp(&b.1))
        .map(|(i, _)| i)
}

fn handle_photo_input(tab: &mut ImageTab, frame: &ViewFrame) {
    let response = &frame.response;
    let pointer = response.interact_pointer_pos();

    if response.drag_started() {
        // egui reports a drag only after the pointer has moved past a
        // threshold, so pick the marker where the button went *down*.
        let press_origin = response.ctx.input(|i| i.pointer.press_origin());
        if let Some(origin) = press_origin {
            if let Some(index) = marker_at(tab, frame, origin) {
                tab.begin_marker_drag(index, frame.screen_to_texture(origin));
            }
        }
    }
    if response.dragged() {
        match (tab.dragging, pointer) {
            (Some(_), Some(pos)) => tab.drag_marker_to(frame.screen_to_texture(pos)),
            (None, _) => tab.photo_view.pan_by(response.drag_delta()),
            (Some(_), None) => {}
        }
    }
    if response.drag_stopped() {
        tab.dragging = None;
    }

    let Some(pos) = pointer else { return };
    let hit = marker_at(tab, frame, pos);
    if response.clicked() && hit.is_none() && frame.image_rect.contains(pos) {
        tab.pending = Some(PendingPoint::new(frame.screen_to_texture(pos)));
    }
    if response.secondary_clicked() {
        if let Some(i) = hit {
            tab.remove_point(i);
        }
    }
}

/// Modal asking for the world coordinates of a freshly clicked pixel.
pub fn point_entry_modal(ctx: &egui::Context, tab: &mut ImageTab) {
    let Some(pending) = &mut tab.pending else { return };
    let mut confirmed = false;
    let mut cancelled = false;

    let modal = egui::Modal::new(Id::unique(("point_entry", tab.id))).show(ctx, |ui| {
        ui.heading("New reference point");
        ui.label(format!("Pixel: ({:.1}, {:.1})", pending.pixel.0, pending.pixel.1));
        ui.add_space(4.0);

        egui::Grid::new("point_entry_fields").num_columns(2).show(ui, |ui| {
            ui.label("World X (m):");
            let x_field = ui
                .add(egui::TextEdit::singleline(&mut pending.x_text).hint_text("0.0").desired_width(COORD_FIELD_WIDTH));
            if std::mem::take(&mut pending.request_focus) {
                x_field.request_focus();
            }
            ui.end_row();

            ui.label("World Y (m):");
            ui.add(egui::TextEdit::singleline(&mut pending.y_text).hint_text("0.0").desired_width(COORD_FIELD_WIDTH));
            ui.end_row();
        });

        let valid = pending.world().is_some();
        ui.add_space(4.0);
        ui.horizontal(|ui| {
            confirmed |= ui.add_enabled(valid, egui::Button::new("Add point [Enter]")).clicked();
            cancelled |= ui.button("Cancel [Esc]").clicked();
        });
        if !valid && !(pending.x_text.is_empty() && pending.y_text.is_empty()) {
            ui.colored_label(theme::WARNING, "Enter two numbers (metres).");
        }
        confirmed |= valid && ui.input(|i| i.key_pressed(egui::Key::Enter));
    });

    if confirmed {
        if let Some(world) = pending.world() {
            let pixel = pending.pixel;
            tab.pending = None;
            tab.add_point(pixel, world);
        }
    } else if cancelled || modal.should_close() {
        tab.pending = None;
    }
}

/// Editable table of the tab's reference points with per-point error.
pub fn points_table(ui: &mut egui::Ui, tab: &mut ImageTab, tab_index: usize) -> Option<Action> {
    let mut action = None;
    ui.horizontal(|ui| {
        ui.label(format!("{} reference points", tab.points.len()));
        if !tab.points.is_empty()
            && ui.button("Clear all").on_hover_text("Delete all reference points for this tab").clicked()
        {
            action = Some(Action::ClearPoints(tab_index));
        }
    });

    let errors: Vec<(Option<f64>, Option<f64>)> =
        (0..tab.points.len()).map(|i| (tab.reprojection_error(i), tab.rms_without(i))).collect();
    let mut changed = false;
    let mut to_delete = None;

    egui::ScrollArea::vertical().max_height(POINTS_TABLE_MAX_HEIGHT).show(ui, |ui| {
        egui::Grid::new("points_table").striped(true).num_columns(POINTS_TABLE_COLUMNS.len()).show(ui, |ui| {
            for (header, hint) in POINTS_TABLE_COLUMNS {
                let label = ui.strong(*header);
                if !hint.is_empty() {
                    label.on_hover_text(*hint);
                }
            }
            ui.end_row();

            for (i, p) in tab.points.iter_mut().enumerate() {
                ui.add(egui::TextEdit::singleline(&mut p.label).desired_width(LABEL_FIELD_WIDTH));
                ui.label(format!("{:.1}, {:.1}", p.pixel_u, p.pixel_v));
                changed |= ui.add(DragValue::new(&mut p.world_x).speed(WORLD_DRAG_SPEED)).changed();
                changed |= ui.add(DragValue::new(&mut p.world_y).speed(WORLD_DRAG_SPEED)).changed();
                let (fit_error, rms_without) = errors[i];
                error_cell(ui, fit_error);
                error_cell(ui, rms_without);
                if ui.small_button("Delete").clicked() {
                    to_delete = Some(i);
                }
                ui.end_row();
            }
        });
    });

    if changed {
        tab.dirty = true;
    }
    if let Some(i) = to_delete {
        tab.remove_point(i);
    }
    action
}

fn error_cell(ui: &mut egui::Ui, error_m: Option<f64>) {
    match error_m {
        Some(e) => ui.colored_label(theme::reprojection_error_color(e), format_cm(e)),
        None => ui.label("—"),
    };
}

/// The tab's rectified output.
pub fn preview_panel(ui: &mut egui::Ui, tab: &mut ImageTab, show_grid: bool) {
    ui.horizontal(|ui| {
        ui.label("Live birdseye preview (scroll to zoom, drag to pan)");
        if let Some(preview) = tab.preview.shown() {
            ui.weak(preview.describe());
        }
        if ui.button("Fit").clicked() {
            tab.preview_view.reset();
        }
        tab.preview.rendering_indicator(ui);
    });

    let Some(preview) = tab.preview.shown() else {
        let status = tab.status();
        ui.centered_and_justified(|ui| ui.label(RichText::new(&status.text).color(status.color())));
        return;
    };
    preview.show(ui, &mut tab.preview_view, show_grid, PanWith::AnyButton);
}
