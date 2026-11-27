//! Screen-space overlays drawn on top of map views: an adaptive metric grid,
//! the world axes, and a readout of the world coordinates under the cursor.
//! Painted every frame, never baked into textures.

use egui::{Align2, Color32, FontId, Painter, Pos2, Rect, Stroke};

use super::viewport::ViewFrame;
use crate::geometry::{grid_multiples, grid_step, CanvasTransform};

/// Screen-space distance (points) below which grid lines get coarser.
const MIN_GRID_SPACING_PX: f64 = 40.0;
/// The view grid may go down to the finest spacing of the 1-2-5 sequence.
const VIEW_GRID_MIN_STEP_M: f64 = 0.0;

/// Translucent white: premultiplied (60, 60, 60, 60) is what
/// `Color32::from_white_alpha(60)` produces (that fn is not `const`).
const GRID_STROKE: Stroke = Stroke { width: 1.0, color: Color32::from_rgba_premultiplied(60, 60, 60, 60) };
const X_AXIS_COLOR: Color32 = Color32::from_rgb(230, 70, 70);
const Y_AXIS_COLOR: Color32 = Color32::from_rgb(80, 200, 100);
const AXIS_WIDTH: f32 = 1.5;

const READOUT_FONT_SIZE: f32 = 13.0;
const READOUT_PADDING: f32 = 6.0;
const READOUT_BACKGROUND: Color32 = Color32::from_rgba_premultiplied(0, 0, 0, 170);
const READOUT_TEXT: Color32 = Color32::from_gray(230);

/// Maps between screen points and world metres for one map view.
pub struct WorldView<'a> {
    pub frame: &'a ViewFrame,
    pub canvas: &'a CanvasTransform,
}

impl WorldView<'_> {
    pub fn world_to_screen(&self, world: (f64, f64)) -> Pos2 {
        self.frame.texture_to_screen(self.canvas.world_to_canvas(world))
    }

    pub fn screen_to_world(&self, pos: Pos2) -> (f64, f64) {
        self.canvas.canvas_to_world(self.frame.screen_to_texture(pos))
    }

    /// Screen points per world metre.
    pub fn screen_scale(&self) -> f64 {
        f64::from(self.frame.scale) * self.canvas.pixels_per_meter
    }

    /// The part of the view where map content is drawn.
    fn content_rect(&self) -> Rect {
        self.frame.rect.intersect(self.frame.image_rect)
    }
}

/// Draws the grid, the axes and (when hovered) the cursor readout.
pub fn draw_map_overlay(ui: &egui::Ui, view: &WorldView<'_>) {
    let painter = ui.painter_at(view.frame.rect);
    let content = view.content_rect();
    if content.is_positive() {
        let step = grid_step(view.screen_scale(), MIN_GRID_SPACING_PX, VIEW_GRID_MIN_STEP_M);
        draw_grid(&painter, view, content, step);
        draw_axes(&painter, view, content);
        draw_label(&painter, view.frame.rect.right_top(), Align2::RIGHT_TOP, &format!("grid {}", format_metres(step)));
    }
    if let Some(pos) = view.frame.response.hover_pos() {
        draw_cursor_readout(&painter, view.frame.rect, view.screen_to_world(pos));
    }
}

/// Bottom-left label with world coordinates, for any view that knows them.
pub fn draw_cursor_readout(painter: &Painter, view_rect: Rect, (x, y): (f64, f64)) {
    draw_label(painter, view_rect.left_bottom(), Align2::LEFT_BOTTOM, &format!("X {x:.2} m   Y {y:.2} m"));
}

fn draw_grid(painter: &Painter, view: &WorldView<'_>, content: Rect, step: f64) {
    let top_left = view.screen_to_world(content.left_top());
    let bottom_right = view.screen_to_world(content.right_bottom());

    for x in grid_multiples(top_left.0, bottom_right.0, step) {
        let sx = view.world_to_screen((x, 0.0)).x;
        painter.vline(sx, content.y_range(), GRID_STROKE);
    }
    for y in grid_multiples(top_left.1, bottom_right.1, step) {
        let sy = view.world_to_screen((0.0, y)).y;
        painter.hline(content.x_range(), sy, GRID_STROKE);
    }
}

fn draw_axes(painter: &Painter, view: &WorldView<'_>, content: Rect) {
    let origin = view.world_to_screen((0.0, 0.0));
    if content.y_range().contains(origin.y) {
        painter.hline(content.x_range(), origin.y, Stroke::new(AXIS_WIDTH, X_AXIS_COLOR));
    }
    if content.x_range().contains(origin.x) {
        painter.vline(origin.x, content.y_range(), Stroke::new(AXIS_WIDTH, Y_AXIS_COLOR));
    }
}

fn draw_label(painter: &Painter, anchor: Pos2, align: Align2, text: &str) {
    let font = FontId::monospace(READOUT_FONT_SIZE);
    let galley = painter.layout_no_wrap(text.to_owned(), font, READOUT_TEXT);
    let size = galley.size() + egui::Vec2::splat(2.0 * READOUT_PADDING);
    let rect = align.anchor_size(anchor, size);
    painter.rect_filled(rect, 0.0, READOUT_BACKGROUND);
    painter.galley(rect.min + egui::Vec2::splat(READOUT_PADDING), galley, READOUT_TEXT);
}

fn format_metres(m: f64) -> String {
    if m < 1.0 {
        format!("{:.0} cm", m * 100.0)
    } else {
        format!("{m:.0} m")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn metres_formatting() {
        assert_eq!(format_metres(0.5), "50 cm");
        assert_eq!(format_metres(20.0), "20 m");
    }
}
