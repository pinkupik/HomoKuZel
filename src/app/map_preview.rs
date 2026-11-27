//! A rendered map uploaded to the GPU, together with the canvas transform
//! that relates its pixels to world metres.

use egui::TextureHandle;

use super::overlay::{self, WorldView};
use super::viewport::{ImageViewport, ViewFrame};
use super::{assets, theme};
use crate::geometry::CanvasTransform;
use crate::warp::{self, RenderedMap};

/// Canvas size cap while the user is dragging something: enough to judge the
/// result in a side panel, a fraction of the full preview's per-frame cost.
const DRAFT_PREVIEW_MAX_CANVAS_DIM: u32 = 1024;

/// Which mouse button drags the view around.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PanWith {
    /// Any button: the view has no other use for dragging.
    AnyButton,
    /// Middle button only: primary drags edit things drawn on the map.
    MiddleButton,
}

/// Resolution of a live preview.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PreviewQuality {
    /// Cheap render while a mouse button is held (dragging markers or values).
    Draft,
    Full,
}

impl PreviewQuality {
    /// Draft while any pointer button is down, full otherwise.
    pub fn for_current_input(ctx: &egui::Context) -> Self {
        if ctx.input(|i| i.pointer.any_down()) {
            Self::Draft
        } else {
            Self::Full
        }
    }

    pub fn max_canvas_dim(self) -> u32 {
        match self {
            Self::Draft => DRAFT_PREVIEW_MAX_CANVAS_DIM,
            Self::Full => warp::PREVIEW_MAX_CANVAS_DIM,
        }
    }
}

pub struct MapPreview {
    pub texture: TextureHandle,
    pub canvas: CanvasTransform,
    pub quality: PreviewQuality,
}

impl MapPreview {
    /// Stores a rendered map in `slot`, reusing the existing GPU texture
    /// (one allocation per preview, not per frame).
    pub fn store(
        slot: &mut Option<Self>,
        ctx: &egui::Context,
        texture_name: impl Into<String>,
        map: &RenderedMap,
        quality: PreviewQuality,
    ) {
        match slot {
            Some(preview) => {
                assets::replace_rgba(&mut preview.texture, &map.image);
                preview.canvas = map.canvas;
                preview.quality = quality;
            }
            None => {
                let texture = assets::upload_rgba(ctx, texture_name, &map.image);
                *slot = Some(Self { texture, canvas: map.canvas, quality });
            }
        }
    }

    /// A draft that should be re-rendered now that full quality is wanted.
    pub fn needs_upgrade(&self, wanted: PreviewQuality) -> bool {
        self.quality == PreviewQuality::Draft && wanted == PreviewQuality::Full
    }

    /// Shows the map in a pannable, zoomable view, optionally with the
    /// metric grid and cursor coordinates on top.
    pub fn show(&self, ui: &mut egui::Ui, viewport: &mut ImageViewport, show_grid: bool, pan: PanWith) -> ViewFrame {
        let frame = viewport.show(ui, &self.texture, theme::MAP_BACKGROUND);
        let panning = match pan {
            PanWith::AnyButton => frame.response.dragged(),
            PanWith::MiddleButton => frame.response.dragged_by(egui::PointerButton::Middle),
        };
        if panning {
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
