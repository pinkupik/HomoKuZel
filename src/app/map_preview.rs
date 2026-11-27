//! A rendered map uploaded to the GPU, together with the canvas transform
//! that relates its pixels to world metres.

use egui::TextureHandle;

use super::overlay::{self, WorldView};
use super::viewport::{ImageViewport, ViewFrame};
use super::{assets, theme};
use crate::geometry::CanvasTransform;
use crate::warp::RenderedMap;

pub struct MapPreview {
    pub texture: TextureHandle,
    pub canvas: CanvasTransform,
}

impl MapPreview {
    pub fn upload(ctx: &egui::Context, texture_name: impl Into<String>, map: &RenderedMap) -> Self {
        Self { texture: assets::upload_rgba(ctx, texture_name, &map.image), canvas: map.canvas }
    }

    /// Shows the map in a pannable, zoomable view, optionally with the
    /// metric grid and cursor coordinates on top.
    pub fn show(&self, ui: &mut egui::Ui, viewport: &mut ImageViewport, show_grid: bool) -> ViewFrame {
        let frame = viewport.show(ui, &self.texture, theme::MAP_BACKGROUND);
        if frame.response.dragged() {
            viewport.pan_by(frame.response.drag_delta());
        }
        if show_grid {
            overlay::draw_map_overlay(ui, &WorldView { frame: &frame, canvas: &self.canvas });
        }
        frame
    }

    /// Human-readable size summary, e.g. `"canvas 1200x800 @ 25.00 px/m"`.
    pub fn describe(&self) -> String {
        format!("canvas {}x{} @ {:.2} px/m", self.canvas.width, self.canvas.height, self.canvas.pixels_per_meter)
    }
}
