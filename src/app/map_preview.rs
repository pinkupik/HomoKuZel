//! A rendered map uploaded to the GPU, together with the canvas transform
//! that relates its pixels to world metres.

use egui::TextureHandle;

use super::assets;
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

    /// Human-readable size summary, e.g. `"canvas 1200x800 @ 25.00 px/m"`.
    pub fn describe(&self) -> String {
        format!("canvas {}x{} @ {:.2} px/m", self.canvas.width, self.canvas.height, self.canvas.pixels_per_meter)
    }
}
