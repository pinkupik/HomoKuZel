//! The Merged Map tab: all calibrated photos composited onto one world
//! canvas, with per-layer alignment controls.

use egui::{DragValue, RichText, Slider};

use super::image_tab::ImageTab;
use super::map_preview::{MapPreview, PanWith, PreviewQuality};
use super::status::Status;
use super::theme;
use super::viewport::ImageViewport;
use super::viewport::ViewFrame;
use super::Action;
use super::RenderSettings;
use crate::calibration::MIN_POINTS;
use crate::geometry::WorldExtent;
use crate::progress::Progress;
use crate::project::LayerAdjustment;
use crate::warp::{self, MapLayer, RenderParams, RenderedMap};

const MERGED_TEXTURE_NAME: &str = "merged_map";
/// World area shown when there is neither a calibrated photo nor a track.
const EMPTY_WORLD_EXTENT: WorldExtent = WorldExtent { x_min: -50.0, x_max: 50.0, y_min: -50.0, y_max: 50.0 };
const LAYER_LIST_MAX_HEIGHT: f32 = 180.0;
const BUSY_HINT: &str = super::task::BUSY_HINT;

// Ranges limit dragging only; values outside them (e.g. from a hand-edited
// project) are kept as they are rather than silently clamped.
const OFFSET_RANGE_M: std::ops::RangeInclusive<f64> = -1000.0..=1000.0;
const OFFSET_DRAG_SPEED: f64 = 0.02;
const ROTATION_RANGE_DEG: std::ops::RangeInclusive<f64> = -180.0..=180.0;
const ROTATION_DRAG_SPEED: f64 = 0.1;
const SCALE_RANGE: std::ops::RangeInclusive<f64> = 0.1..=10.0;
const SCALE_DRAG_SPEED: f64 = 0.002;

/// What the Merged Map view is being used for.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum MergeMode {
    /// Align the photo layers to each other.
    #[default]
    Align,
    /// Place cones, the car and timing lines on the merged map.
    Track,
}

#[derive(Default)]
pub struct MergedMap {
    pub mode: MergeMode,
    pub preview: Option<MapPreview>,
    pub viewport: ImageViewport,
    /// A layer or setting changed; recomposite next time the tab is shown.
    pub dirty: bool,
    pub selected_layer: usize,
}

impl MergedMap {
    /// Whether the composite must be re-rendered to show `quality`.
    pub fn needs_refresh(&self, quality: PreviewQuality) -> bool {
        self.dirty || self.preview.as_ref().is_some_and(|p| p.needs_upgrade(quality))
    }

    /// Re-renders the composite. Without any calibrated layer an empty
    /// world around `track_bounds` is shown, so a track can still be edited.
    pub fn recompute(
        &mut self,
        ctx: &egui::Context,
        tabs: &[ImageTab],
        settings: &RenderSettings,
        quality: PreviewQuality,
        track_bounds: Option<WorldExtent>,
    ) -> Status {
        self.dirty = false;
        let max_dim = quality.max_canvas_dim();
        let map = render_layers(tabs, settings, max_dim).unwrap_or_else(|| {
            let extent = track_bounds.unwrap_or(EMPTY_WORLD_EXTENT);
            warp::empty_map(extent, &RenderParams::new(settings, max_dim))
        });
        MapPreview::store(&mut self.preview, ctx, MERGED_TEXTURE_NAME, &map, quality);
        self.summary(tabs)
    }

    pub fn summary(&self, tabs: &[ImageTab]) -> Status {
        match (&self.preview, enabled_calibrated_count(tabs)) {
            (_, 0) => Status::info(
                "No enabled, calibrated photos yet: showing an empty world (the track can still be edited).",
            ),
            (Some(preview), layers) => Status::metric(format!("Merged {layers} layers | {}", preview.describe())),
            (None, _) => Status::info("Merged map not rendered yet."),
        }
    }
}

/// Every calibrated tab as a merge layer (disabled ones included: the
/// renderer skips them).
pub fn layers(tabs: &[ImageTab]) -> Vec<MapLayer> {
    tabs.iter().filter_map(ImageTab::map_layer).collect()
}

/// Composites every enabled, calibrated tab.
pub fn render_layers(tabs: &[ImageTab], settings: &RenderSettings, max_canvas_dim: u32) -> Option<RenderedMap> {
    warp::render_map(&layers(tabs), &RenderParams::new(settings, max_canvas_dim), &Progress::new()).ok()?
}

pub fn enabled_calibrated_count(tabs: &[ImageTab]) -> usize {
    tabs.iter().filter(|t| t.is_calibrated() && t.adjustment.enabled).count()
}

/// Shows the merged map. Returns the view mapping, for drawing and
/// interacting on top of it, when there is a map to show.
pub fn map_view<'a>(
    ui: &mut egui::Ui,
    merged: &'a mut MergedMap,
    show_grid: bool,
) -> Option<(ViewFrame, &'a MapPreview)> {
    let pan = match merged.mode {
        MergeMode::Align => PanWith::AnyButton,
        MergeMode::Track => PanWith::MiddleButton,
    };
    ui.horizontal(|ui| {
        ui.label(RichText::new("Merged Map").strong());
        if let Some(preview) = &merged.preview {
            let extent = preview.canvas.extent;
            ui.label(format!(
                "Dimensions: {:.1}m x {:.1}m @ {:.1} px/m",
                extent.width(),
                extent.height(),
                preview.canvas.pixels_per_meter
            ));
        }
        if ui.button("Fit").clicked() {
            merged.viewport.reset();
        }
        ui.label(match pan {
            PanWith::AnyButton => "(scroll to zoom, drag to pan)",
            PanWith::MiddleButton => "(scroll to zoom, middle drag to pan)",
        });
    });

    let Some(preview) = &merged.preview else {
        ui.centered_and_justified(|ui| {
            ui.label(format!("Rendering… (photos need at least {MIN_POINTS} reference points to appear here)."));
        });
        return None;
    };
    let frame = preview.show(ui, &mut merged.viewport, show_grid, pan);
    Some((frame, preview))
}

/// Mode switch at the top of the side panel.
pub fn mode_selector(ui: &mut egui::Ui, mode: &mut MergeMode) {
    ui.horizontal(|ui| {
        ui.selectable_value(mode, MergeMode::Align, RichText::new("Align layers").strong());
        ui.selectable_value(mode, MergeMode::Track, RichText::new("Edit track").strong());
    });
    ui.separator();
}

/// "Auto-align layers"; disabled while a background task runs (its progress
/// shows in the toolbar).
pub fn auto_align_button(ui: &mut egui::Ui, busy: bool) -> Option<Action> {
    let button = ui
        .add_enabled(!busy, egui::Button::new("Auto-align layers"))
        .on_hover_text(
            "Match overlapping photos by their image content and adjust offset, rotation and scale so they line \
             up. The selected layer stays fixed. Undo with Ctrl+Z.",
        )
        .on_disabled_hover_text(BUSY_HINT);
    ui.separator();
    button.clicked().then_some(Action::AutoAlign)
}

/// Side panel: layer list and alignment of the selected layer. Returns
/// whether anything affecting the composite changed.
pub fn layer_controls(ui: &mut egui::Ui, tabs: &mut [ImageTab], selected: &mut usize) -> bool {
    ui.heading("Merge Adjustments");
    ui.add_space(4.0);

    let mut changed = layer_list(ui, tabs, selected);

    ui.add_space(theme::DIALOG_SPACING);
    ui.separator();
    ui.add_space(4.0);

    if let Some(tab) = tabs.get_mut(*selected) {
        ui.label(
            RichText::new(format!("Adjust Layer {}: {}", *selected + 1, tab.name)).strong().color(theme::HIGHLIGHT),
        );
        if adjustment_editor(ui, &mut tab.adjustment) {
            tab.pin_pivot_if_aligned();
            changed = true;
        }
    }
    changed
}

fn layer_list(ui: &mut egui::Ui, tabs: &mut [ImageTab], selected: &mut usize) -> bool {
    ui.label(RichText::new("Layers in merge:").strong());
    let mut changed = false;
    egui::ScrollArea::vertical().max_height(LAYER_LIST_MAX_HEIGHT).show(ui, |ui| {
        for (i, tab) in tabs.iter_mut().enumerate() {
            ui.horizontal(|ui| {
                changed |= ui
                    .checkbox(&mut tab.adjustment.enabled, "")
                    .on_hover_text("Enable/disable this layer in the merge")
                    .changed();
                if ui.selectable_label(*selected == i, tab.title(i)).clicked() {
                    *selected = i;
                }
                if !tab.is_calibrated() {
                    ui.weak("(uncalibrated)");
                }
            });
        }
    });
    changed
}

fn adjustment_editor(ui: &mut egui::Ui, adj: &mut LayerAdjustment) -> bool {
    let mut changed = false;
    let mut drag_row = |ui: &mut egui::Ui, label: &str, value: &mut f64, speed: f64, range| {
        ui.horizontal(|ui| {
            ui.label(label);
            changed |= ui.add(DragValue::new(value).speed(speed).range(range).clamp_existing_to_range(false)).changed();
        });
    };
    drag_row(ui, "Offset X (m):", &mut adj.offset_x, OFFSET_DRAG_SPEED, OFFSET_RANGE_M);
    drag_row(ui, "Offset Y (m):", &mut adj.offset_y, OFFSET_DRAG_SPEED, OFFSET_RANGE_M);
    drag_row(ui, "Rotation (deg):", &mut adj.rotation_deg, ROTATION_DRAG_SPEED, ROTATION_RANGE_DEG);
    drag_row(ui, "Scale:", &mut adj.scale, SCALE_DRAG_SPEED, SCALE_RANGE);

    ui.horizontal(|ui| {
        ui.label("Opacity:");
        changed |= ui.add(Slider::new(&mut adj.opacity, 0.0..=1.0)).changed();
    });

    if ui
        .button("Reset Alignment")
        .on_hover_text("Reset translation, rotation, scale and opacity for this layer")
        .clicked()
    {
        adj.reset_alignment();
        changed = true;
    }
    changed
}
