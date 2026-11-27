//! Editing the track layout (cones, car pose, start/finish lines) on top of
//! the merged map. Everything is stored in global world metres via
//! [`WorldView`], so the layout is independent of render settings.

use egui::{Align2, Color32, FontId, Pos2, RichText, Stroke, Vec2};

use super::history::History;
use super::overlay::WorldView;
use super::{theme, Action};
use crate::track::{self, Cone, ConeKind, Point, Pose, TimingLine, TrackLayout};

/// Clicks within this many screen points of a cone or line end hit it.
const PICK_RADIUS_PX: f32 = 10.0;
const CONE_RADIUS_PX: f32 = 5.0;
const BIG_CONE_RADIUS_PX: f32 = 7.0;
const CONE_OUTLINE: Stroke = Stroke { width: 1.0, color: Color32::BLACK };
const HOVER_RING_PX: f32 = 3.0;
const HOVER_COLOR: Color32 = Color32::WHITE;

const CAR_LENGTH_PX: f32 = 22.0;
const CAR_HALF_WIDTH_PX: f32 = 8.0;
const CAR_COLOR: Color32 = Color32::from_rgb(220, 40, 220);

const LINE_WIDTH_PX: f32 = 3.0;
const START_LINE_COLOR: Color32 = Color32::from_rgb(60, 230, 90);
const FINISH_LINE_COLOR: Color32 = Color32::from_rgb(240, 240, 240);
const LINE_LABEL_OFFSET: Vec2 = Vec2::new(6.0, -6.0);
const LABEL_FONT_SIZE: f32 = 12.0;

const SWATCH_SIZE_PX: f32 = 10.0;
/// Below this pointer distance from the car (metres) no heading is set.
const MIN_AIM_DISTANCE_M: f64 = 1e-3;
const DELETE_KEYS: [egui::Key; 2] = [egui::Key::Delete, egui::Key::Backspace];
const POSITION_DRAG_SPEED: f64 = 0.05;
const HEADING_DRAG_SPEED_DEG: f64 = 0.5;

fn cone_color(kind: ConeKind) -> Color32 {
    match kind {
        ConeKind::Yellow => Color32::from_rgb(255, 215, 0),
        ConeKind::Blue => Color32::from_rgb(40, 110, 255),
        ConeKind::Orange => Color32::from_rgb(255, 140, 0),
        ConeKind::Big => Color32::from_rgb(255, 80, 0),
    }
}

fn cone_radius(kind: ConeKind) -> f32 {
    match kind {
        ConeKind::Big => BIG_CONE_RADIUS_PX,
        _ => CONE_RADIUS_PX,
    }
}

fn line_color(which: TimingLine) -> Color32 {
    match which {
        TimingLine::Start => START_LINE_COLOR,
        TimingLine::Finish => FINISH_LINE_COLOR,
    }
}

/// What a primary click/drag on the map does.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TrackTool {
    /// Click places a cone of this kind; dragging a cone moves it.
    Cone(ConeKind),
    /// Press sets the car position, dragging sets its heading.
    Car,
    /// Drag from one end of the line to the other (ends snap to cones).
    Line(TimingLine),
}

impl TrackTool {
    fn label(self) -> String {
        match self {
            Self::Cone(kind) => format!("{} cone", kind.label()),
            Self::Car => "Car start".to_string(),
            Self::Line(which) => format!("{} line", which.label()),
        }
    }

    fn hint(self) -> &'static str {
        match self {
            Self::Cone(_) => {
                "Click: place cone (on a cone: change its colour) · Drag: move · Right click / Del: delete"
            }
            Self::Car => "Press: car position · Drag: heading",
            Self::Line(_) => "Drag from one end to the other (ends snap to cones)",
        }
    }

    const ALL: [Self; 7] = [
        Self::Cone(ConeKind::Yellow),
        Self::Cone(ConeKind::Blue),
        Self::Cone(ConeKind::Orange),
        Self::Cone(ConeKind::Big),
        Self::Car,
        Self::Line(TimingLine::Start),
        Self::Line(TimingLine::Finish),
    ];
}

/// A primary-button drag in progress.
#[derive(Debug, Clone, Copy)]
enum Gesture {
    /// Keeps the cone's offset from the pointer, so it doesn't jump on grab.
    MoveCone {
        index: usize,
        grab_offset: Point,
    },
    AimCar,
    DrawLine {
        which: TimingLine,
        from: Point,
    },
}

pub struct TrackEditor {
    /// Private: whole-layout replacement must go through [`Self::set_layout`]
    /// or [`Self::clear`] so history and gestures stay consistent.
    layout: TrackLayout,
    history: History<TrackLayout>,
    pub tool: TrackTool,
    gesture: Option<Gesture>,
    /// Export coordinates in the car's frame (car at the origin, heading 0).
    pub export_relative_to_car: bool,
}

impl Default for TrackEditor {
    fn default() -> Self {
        Self {
            layout: TrackLayout::default(),
            history: History::new(TrackLayout::default()),
            tool: TrackTool::Cone(ConeKind::Yellow),
            gesture: None,
            export_relative_to_car: false,
        }
    }
}

impl TrackEditor {
    pub fn layout(&self) -> &TrackLayout {
        &self.layout
    }

    /// Removes everything placed, as one undoable step.
    pub fn clear(&mut self) {
        self.layout = TrackLayout::default();
        self.gesture = None;
    }

    /// Replaces the layout (load/import), forgetting undo history.
    pub fn set_layout(&mut self, layout: TrackLayout) {
        self.history.reset(layout.clone());
        self.layout = layout;
        self.gesture = None;
    }

    pub fn observe_edits(&mut self, editing: bool) {
        self.history.observe(&self.layout, editing);
    }

    pub fn undo(&mut self) -> bool {
        let restored = self.history.undo(&self.layout);
        self.restore(restored)
    }

    pub fn redo(&mut self) -> bool {
        let restored = self.history.redo(&self.layout);
        self.restore(restored)
    }

    fn restore(&mut self, restored: Option<TrackLayout>) -> bool {
        let Some(layout) = restored else { return false };
        self.layout = layout;
        self.gesture = None;
        true
    }

    /// The layout as it should be written to the simulator file.
    pub fn export_layout(&self) -> TrackLayout {
        if self.export_relative_to_car {
            self.layout.relative_to_car()
        } else {
            self.layout.clone()
        }
    }

    /// Handles clicks and drags on the map and draws the layout on top.
    pub fn interact_and_draw(&mut self, ui: &egui::Ui, view: &WorldView<'_>) {
        self.handle_input(view);
        self.draw(ui, view);
    }

    fn pick_radius_m(view: &WorldView<'_>) -> f64 {
        f64::from(PICK_RADIUS_PX) / view.screen_scale()
    }

    fn cone_at(&self, view: &WorldView<'_>, pos: Pos2) -> Option<usize> {
        self.layout.nearest_cone(world(view, pos), Self::pick_radius_m(view))
    }

    /// `pos` in world metres, snapped onto a cone if one is within reach.
    fn snapped(&self, view: &WorldView<'_>, pos: Pos2) -> Point {
        self.cone_at(view, pos).map_or_else(|| world(view, pos), |i| self.layout.cones[i].position)
    }

    fn handle_input(&mut self, view: &WorldView<'_>) {
        let response = &view.frame.response;
        let pointer = response.interact_pointer_pos();

        if response.drag_started_by(egui::PointerButton::Primary) {
            let origin = response.ctx.input(|i| i.pointer.press_origin());
            self.gesture = origin.and_then(|o| self.begin_gesture(view, o));
        }
        if response.dragged_by(egui::PointerButton::Primary) {
            if let (Some(gesture), Some(pos)) = (self.gesture, pointer) {
                self.continue_gesture(view, gesture, pos);
            }
        }
        if response.drag_stopped() {
            self.gesture = None;
        }

        if let Some(pos) = response.hover_pos() {
            let delete_pressed = !response.ctx.text_edit_focused()
                && response.ctx.input(|i| DELETE_KEYS.iter().any(|&key| i.key_pressed(key)));
            if delete_pressed {
                if let Some(i) = self.cone_at(view, pos) {
                    self.remove_cone(i);
                }
            }
        }

        let Some(pos) = pointer else { return };
        if response.clicked() {
            self.click(view, pos);
        }
        if response.secondary_clicked() {
            if let Some(i) = self.cone_at(view, pos) {
                self.remove_cone(i);
            }
        }
    }

    /// Removes a cone and cancels any gesture, whose stored index could now
    /// point at a different cone.
    fn remove_cone(&mut self, index: usize) {
        self.layout.cones.remove(index);
        self.gesture = None;
    }

    fn begin_gesture(&mut self, view: &WorldView<'_>, origin: Pos2) -> Option<Gesture> {
        match self.tool {
            TrackTool::Cone(_) => self.cone_at(view, origin).map(|index| {
                let grabbed = world(view, origin);
                let cone = self.layout.cones[index].position;
                Gesture::MoveCone { index, grab_offset: [cone[0] - grabbed[0], cone[1] - grabbed[1]] }
            }),
            TrackTool::Car => {
                self.place_car(world(view, origin));
                Some(Gesture::AimCar)
            }
            TrackTool::Line(which) => Some(Gesture::DrawLine { which, from: self.snapped(view, origin) }),
        }
    }

    fn continue_gesture(&mut self, view: &WorldView<'_>, gesture: Gesture, pos: Pos2) {
        match gesture {
            Gesture::MoveCone { index, grab_offset } => {
                let pointer = world(view, pos);
                if let Some(cone) = self.layout.cones.get_mut(index) {
                    cone.position = [pointer[0] + grab_offset[0], pointer[1] + grab_offset[1]];
                }
            }
            Gesture::AimCar => {
                let target = world(view, pos);
                if let Some(car) = &mut self.layout.car {
                    // Aiming needs a direction; ignore the pointer sitting on the car.
                    if track::distance(target, car.position) > MIN_AIM_DISTANCE_M {
                        car.heading_rad = (target[1] - car.position[1]).atan2(target[0] - car.position[0]);
                    }
                }
            }
            Gesture::DrawLine { which, from } => {
                let to = self.snapped(view, pos);
                if from != to {
                    *self.layout.line_mut(which) = Some([from, to]);
                }
            }
        }
    }

    /// A click on empty ground places a cone; a click on an existing cone
    /// gives it the tool's kind (fixing a mis-coloured cone in place).
    fn click(&mut self, view: &WorldView<'_>, pos: Pos2) {
        match self.tool {
            TrackTool::Cone(kind) => match self.cone_at(view, pos) {
                Some(i) => self.layout.cones[i].kind = kind,
                None => self.layout.cones.push(Cone { kind, position: world(view, pos) }),
            },
            TrackTool::Car => self.place_car(world(view, pos)),
            TrackTool::Line(_) => {}
        }
    }

    /// Moves the car, keeping its heading (heading 0 when first placed).
    fn place_car(&mut self, position: Point) {
        let heading_rad = self.layout.car.map_or(0.0, |car| car.heading_rad);
        self.layout.car = Some(Pose { position, heading_rad });
    }

    fn draw(&self, ui: &egui::Ui, view: &WorldView<'_>) {
        let painter = ui.painter_at(view.frame.rect);
        let screen = |p: Point| view.world_to_screen((p[0], p[1]));

        for which in [TimingLine::Start, TimingLine::Finish] {
            if let Some([a, b]) = self.layout.line(which) {
                let color = line_color(which);
                painter.line_segment([screen(a), screen(b)], Stroke::new(LINE_WIDTH_PX, color));
                // Label opposite ends: start and finish lines often coincide.
                let label_end = match which {
                    TimingLine::Start => a,
                    TimingLine::Finish => b,
                };
                let label_at = screen(label_end) + LINE_LABEL_OFFSET;
                painter.text(
                    label_at,
                    Align2::LEFT_BOTTOM,
                    which.label(),
                    FontId::proportional(LABEL_FONT_SIZE),
                    color,
                );
            }
        }

        let hovered = view.frame.response.hover_pos().and_then(|pos| self.cone_at(view, pos));
        for (i, cone) in self.layout.cones.iter().enumerate() {
            let center = screen(cone.position);
            let radius = cone_radius(cone.kind);
            if hovered == Some(i) {
                painter.circle_filled(center, radius + HOVER_RING_PX, HOVER_COLOR);
            }
            painter.circle(center, radius, cone_color(cone.kind), CONE_OUTLINE);
        }

        if let Some(car) = self.layout.car {
            draw_car(&painter, screen(car.position), car.heading_rad);
        }
    }

    /// Side panel: tools, car pose, counts, import/export.
    pub fn panel(&mut self, ui: &mut egui::Ui) -> Option<Action> {
        let mut action = None;
        ui.label(RichText::new("Tool").strong());
        for tool in TrackTool::ALL {
            let swatch = match tool {
                TrackTool::Cone(kind) => cone_color(kind),
                TrackTool::Car => CAR_COLOR,
                TrackTool::Line(which) => line_color(which),
            };
            ui.horizontal(|ui| {
                color_swatch(ui, swatch);
                ui.radio_value(&mut self.tool, tool, tool.label());
            });
        }
        ui.weak(self.tool.hint());
        ui.weak("Middle drag: pan · Scroll: zoom");
        ui.add_space(theme::DIALOG_SPACING);
        ui.separator();

        self.car_editor(ui);
        ui.separator();
        self.summary(ui);
        ui.separator();

        ui.checkbox(&mut self.export_relative_to_car, "Export relative to car")
            .on_hover_text("Write coordinates in the car's frame: car at (0, 0) facing +X");
        ui.horizontal(|ui| {
            if ui.button("Import map JSON...").clicked() {
                action = Some(Action::ImportTrack);
            }
            if ui.button("Export map JSON...").clicked() {
                action = Some(Action::ExportTrack);
            }
        });
        if !self.layout.is_empty() && ui.button("Clear track...").clicked() {
            action = Some(Action::ClearTrack);
        }
        action
    }

    fn car_editor(&mut self, ui: &mut egui::Ui) {
        ui.label(RichText::new("Car start").strong());
        let Some(car) = &mut self.layout.car else {
            ui.horizontal(|ui| {
                ui.weak("Not placed (use the Car start tool)");
                if ui.small_button("Place at origin").clicked() {
                    self.layout.car = Some(Pose::default());
                }
            });
            return;
        };
        egui::Grid::new("car_pose").num_columns(2).show(ui, |ui| {
            ui.label("X (m):");
            ui.add(egui::DragValue::new(&mut car.position[0]).speed(POSITION_DRAG_SPEED));
            ui.end_row();
            ui.label("Y (m):");
            ui.add(egui::DragValue::new(&mut car.position[1]).speed(POSITION_DRAG_SPEED));
            ui.end_row();
            ui.label("Heading (°):");
            let mut degrees = car.heading_rad.to_degrees();
            let heading = egui::DragValue::new(&mut degrees).speed(HEADING_DRAG_SPEED_DEG);
            if ui.add(heading).on_hover_text("Counter-clockwise from +X; exported in radians").changed() {
                car.heading_rad = degrees.to_radians();
            }
            ui.end_row();
        });
    }

    fn summary(&mut self, ui: &mut egui::Ui) {
        for kind in ConeKind::ALL {
            ui.horizontal(|ui| {
                color_swatch(ui, cone_color(kind));
                ui.label(format!("{}: {}", kind.label(), self.layout.count(kind)));
            });
        }
        for which in [TimingLine::Start, TimingLine::Finish] {
            ui.horizontal(|ui| {
                let line = self.layout.line_mut(which);
                ui.label(format!("{} line: {}", which.label(), if line.is_some() { "set" } else { "not set" }));
                if line.is_some() && ui.small_button("Clear").clicked() {
                    *line = None;
                }
            });
        }
    }
}

/// A small filled circle in the text flow. Painted rather than typed as a
/// glyph, because egui's bundled fonts have no "●".
fn color_swatch(ui: &mut egui::Ui, color: Color32) {
    let (rect, _) = ui.allocate_exact_size(Vec2::splat(SWATCH_SIZE_PX), egui::Sense::hover());
    ui.painter().circle(rect.center(), SWATCH_SIZE_PX / 2.0, color, CONE_OUTLINE);
}

fn world(view: &WorldView<'_>, pos: Pos2) -> Point {
    let (x, y) = view.screen_to_world(pos);
    [x, y]
}

/// An arrowhead at the car position pointing along its heading. World +Y is
/// screen up, so the screen angle is the negated heading.
fn draw_car(painter: &egui::Painter, center: Pos2, heading_rad: f64) {
    let forward = Vec2::angled(-heading_rad as f32);
    let side = forward.rot90();
    let tip = center + forward * CAR_LENGTH_PX;
    let left = center + side * CAR_HALF_WIDTH_PX;
    let right = center - side * CAR_HALF_WIDTH_PX;
    painter.add(egui::Shape::convex_polygon(vec![tip, left, right], CAR_COLOR, CONE_OUTLINE));
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::track::Pose;

    fn cone(x: f64) -> Cone {
        Cone { kind: ConeKind::Blue, position: [x, 0.0] }
    }

    #[test]
    fn track_edits_undo_as_gestures() {
        let mut editor = TrackEditor::default();
        editor.layout.cones.push(cone(1.0));
        editor.observe_edits(false);
        editor.layout.cones[0].position = [2.0, 0.0]; // mid-drag
        editor.observe_edits(true);
        editor.layout.cones[0].position = [3.0, 0.0];
        editor.observe_edits(false);

        assert!(editor.undo());
        assert_eq!(editor.layout.cones, vec![cone(1.0)], "the whole drag is one step");
        assert!(editor.undo());
        assert!(editor.layout.cones.is_empty());
        assert!(editor.redo());
        assert_eq!(editor.layout.cones, vec![cone(1.0)]);
    }

    #[test]
    fn loading_a_layout_starts_a_fresh_history() {
        let mut editor = TrackEditor::default();
        editor.layout.cones.push(cone(1.0));
        editor.observe_edits(false);
        editor.set_layout(TrackLayout { cones: vec![cone(5.0)], ..TrackLayout::default() });
        assert!(!editor.undo(), "undo must not resurrect the previous track");
    }

    #[test]
    fn export_can_be_relative_to_the_car() {
        let mut editor = TrackEditor::default();
        editor.layout.car = Some(Pose { position: [10.0, 0.0], heading_rad: 0.0 });
        editor.layout.cones.push(cone(12.0));
        assert_eq!(editor.export_layout().cones[0].position, [12.0, 0.0]);
        editor.export_relative_to_car = true;
        assert_eq!(editor.export_layout().cones[0].position, [2.0, 0.0]);
    }
}
