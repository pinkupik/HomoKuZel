//! A zoomable, pannable view of one image, plus the screen <-> image pixel
//! coordinate mapping for whatever is drawn on top of it.

use egui::{Color32, Pos2, Rect, Response, Sense, Vec2};

use super::assets::DisplayTexture;

const MIN_ZOOM: f32 = 0.05;
const MAX_ZOOM: f32 = 40.0;
/// Zoom factor per scrolled point: `zoom *= exp(scroll * SENSITIVITY)`.
const SCROLL_ZOOM_SENSITIVITY: f32 = 0.0015;
/// Never magnify past this when fitting a small image to the view.
const MAX_FIT_SCALE: f32 = 2.0;
const FULL_UV: Rect = Rect::from_min_max(Pos2::ZERO, Pos2::new(1.0, 1.0));

/// Persistent zoom/pan state. `zoom == 1` means "fit to view"; `pan` is the
/// offset of the image centre from the view centre, in screen points.
#[derive(Debug, Clone, Copy)]
pub struct ImageViewport {
    zoom: f32,
    pan: Vec2,
}

impl Default for ImageViewport {
    fn default() -> Self {
        Self { zoom: 1.0, pan: Vec2::ZERO }
    }
}

/// Where the image landed on screen this frame. Coordinates are in the shown
/// image's own pixels (photo or canvas), whatever resolution its texture has.
pub struct ViewFrame {
    pub response: Response,
    /// The whole view area.
    pub rect: Rect,
    /// Screen rectangle occupied by the image.
    pub image_rect: Rect,
    /// Screen points per image pixel.
    pub scale: f32,
}

impl ViewFrame {
    pub fn image_to_screen(&self, (u, v): (f64, f64)) -> Pos2 {
        self.image_rect.min + Vec2::new(u as f32, v as f32) * self.scale
    }

    pub fn screen_to_image(&self, pos: Pos2) -> (f64, f64) {
        let local = (pos - self.image_rect.min) / self.scale;
        (f64::from(local.x), f64::from(local.y))
    }
}

impl ImageViewport {
    pub fn reset(&mut self) {
        *self = Self::default();
    }

    pub fn pan_by(&mut self, delta: Vec2) {
        self.pan += delta;
    }

    /// Allocates all available space, applies scroll/pinch zoom around the
    /// pointer, and paints `background` plus the image. Panning is left to
    /// the caller (via [`Self::pan_by`]) because some views use drags for
    /// other things, such as moving markers.
    pub fn show(&mut self, ui: &mut egui::Ui, texture: &DisplayTexture, background: Color32) -> ViewFrame {
        let (rect, response) = ui.allocate_exact_size(ui.available_size(), Sense::click_and_drag());
        let image_size = texture.image_size();
        let fit_scale = (rect.width() / image_size.x).min(rect.height() / image_size.y).min(MAX_FIT_SCALE);

        if let Some(pointer) = response.hover_pos() {
            let factor = ui.input(|i| i.zoom_delta() * (i.smooth_scroll_delta().y * SCROLL_ZOOM_SENSITIVITY).exp());
            self.zoom_about(pointer - rect.center(), factor);
        }

        let scale = fit_scale * self.zoom;
        let image_rect = Rect::from_center_size(rect.center() + self.pan, image_size * scale);

        let painter = ui.painter_at(rect);
        painter.rect_filled(rect, 0.0, background);
        painter.image(texture.id(), image_rect, FULL_UV, Color32::WHITE);

        ViewFrame { response, rect, image_rect, scale }
    }

    /// Zooms by `factor`, keeping the point under `anchor` (relative to the
    /// view centre) fixed on screen.
    fn zoom_about(&mut self, anchor: Vec2, factor: f32) {
        let new_zoom = (self.zoom * factor).clamp(MIN_ZOOM, MAX_ZOOM);
        let applied = new_zoom / self.zoom;
        if applied == 1.0 {
            return;
        }
        self.pan = anchor - (anchor - self.pan) * applied;
        self.zoom = new_zoom;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn zoom_keeps_anchor_point_fixed() {
        let mut view = ImageViewport { zoom: 1.0, pan: Vec2::new(10.0, -5.0) };
        let anchor = Vec2::new(40.0, 25.0);
        let offset_before = (anchor - view.pan) / view.zoom;
        view.zoom_about(anchor, 2.0);
        let offset_after = (anchor - view.pan) / view.zoom;
        assert!((offset_before - offset_after).length() < 1e-4);
        assert_eq!(view.zoom, 2.0);
    }

    #[test]
    fn zoom_is_clamped() {
        let mut view = ImageViewport::default();
        view.zoom_about(Vec2::ZERO, 1e6);
        assert_eq!(view.zoom, MAX_ZOOM);
    }
}
