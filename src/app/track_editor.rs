//! Editing the track layout (cones, car pose, start/finish lines) on top of
//! the merged map. Everything is stored in global world metres via
//! [`WorldView`], so the layout is independent of render settings.

use egui::{Align2, Color32, FontId, Pos2, RichText, Stroke, Vec2};

use super::history::History;
use super::overlay::WorldView;
use super::{theme, Action};
use crate::track::{self, Cone, ConeKind, Point, Pose, TimingLine, TrackLayout, BOUNDARY_KINDS};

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

const SELECTION_RING_PX: f32 = 3.0;
const SELECTION_COLOR: Color32 = Color32::from_rgb(0, 230, 255);
const RUBBER_BAND_STROKE: Stroke = Stroke { width: 1.0, color: SELECTION_COLOR };
const RUBBER_BAND_FILL: Color32 = Color32::from_rgba_premultiplied(0, 40, 50, 40);
const MEASURE_COLOR: Color32 = Color32::from_rgb(255, 255, 120);
const MEASURE_END_RADIUS_PX: f32 = 3.0;
const MEASURE_LABEL_OFFSET: Vec2 = Vec2::new(8.0, -8.0);
const MEASURE_LABEL_BACKGROUND: Color32 = Color32::from_rgba_premultiplied(0, 0, 0, 180);
const MEASURE_LABEL_PADDING: f32 = 3.0;

const SWATCH_SIZE_PX: f32 = 10.0;
/// Below this pointer distance from the car (metres) no heading is set.
const MIN_AIM_DISTANCE_M: f64 = 1e-3;
const DELETE_KEYS: [egui::Key; 2] = [egui::Key::Delete, egui::Key::Backspace];
const POSITION_DRAG_SPEED: f64 = 0.05;
/// Ordering needs at least a triangle to form a loop.
const MIN_ORDERABLE_CONES: usize = 3;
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
    /// Click or drag a box to select cones; drag a selected cone to move them.
    Select,
    /// Drag to measure a distance (ends snap to cones).
    Measure,
}

impl TrackTool {
    fn label(self) -> String {
        match self {
            Self::Cone(kind) => format!("{} cone", kind.label()),
            Self::Car => "Car start".to_string(),
            Self::Line(which) => format!("{} line", which.label()),
            Self::Select => "Select".to_string(),
            Self::Measure => "Measure".to_string(),
        }
    }

    fn hint(self) -> &'static str {
        match self {
            Self::Cone(_) => {
                "Click: place cone (on a cone: change its colour) · Drag: move · Right click / Del: delete"
            }
            Self::Car => "Press: car position · Drag: heading",
            Self::Line(_) => "Drag from one end to the other (ends snap to cones)",
            Self::Select => "Click / drag a box: select (Shift adds) · Drag a selected cone: move all · Del: delete",
            Self::Measure => "Drag to measure (ends snap to cones) · Click: clear",
        }
    }

    const ALL: [Self; 9] = [
        Self::Select,
        Self::Measure,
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
    /// Rubber-band selection from `from`; `additive` keeps the old selection.
    SelectBox {
        from: Point,
        additive: bool,
    },
    /// Moving the selection; `last` is the previous pointer position.
    MoveSelection {
        last: Point,
    },
    Measure {
        from: Point,
    },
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
    /// Private: changing it goes through [`Self::set_tool`], which drops a
    /// selection that only the Select tool shows and acts on.
    tool: TrackTool,
    gesture: Option<Gesture>,
    /// Selected cone indices, sorted. Cleared whenever cones are removed or
    /// reordered, so they never point at the wrong cones.
    selection: Vec<usize>,
    /// Current selection rectangle while dragging one.
    rubber_band: Option<[Point; 2]>,
    /// Last measured segment (not part of the track).
    measurement: Option<[Point; 2]>,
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
            selection: Vec::new(),
            rubber_band: None,
            measurement: None,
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
        self.forget_indices();
    }

    /// Replaces the layout (load/import), forgetting undo history.
    pub fn set_layout(&mut self, layout: TrackLayout) {
        self.history.reset(layout.clone());
        self.layout = layout;
        self.forget_indices();
    }

    /// Puts each boundary's cones in driving order (one undoable step).
    pub fn order_boundaries(&mut self) {
        self.layout.order_boundaries();
        self.forget_indices();
    }

    pub fn set_tool(&mut self, tool: TrackTool) {
        if tool == self.tool {
            return;
        }
        self.tool = tool;
        self.gesture = None;
        self.rubber_band = None;
        if tool != TrackTool::Select {
            self.selection.clear();
        }
    }

    /// Drops everything holding cone indices (selection, gestures); call
    /// after any change that removes or reorders cones.
    fn forget_indices(&mut self) {
        self.gesture = None;
        self.selection.clear();
        self.rubber_band = None;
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
        self.forget_indices();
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
            self.finish_gesture();
        }

        let delete_pressed = !response.ctx.text_edit_focused()
            && response.ctx.input(|i| DELETE_KEYS.iter().any(|&key| i.key_pressed(key)));
        if delete_pressed {
            self.delete_targeted(view);
        }

        let Some(pos) = pointer else { return };
        if response.clicked() {
            let additive = response.ctx.input(|i| i.modifiers.shift);
            self.click(view, pos, additive);
        }
        if response.secondary_clicked() {
            if let Some(i) = self.cone_at(view, pos) {
                self.remove_cone(i);
            }
        }
    }

    /// Removes a cone and drops every stored index, which could now point
    /// at a different cone.
    fn remove_cone(&mut self, index: usize) {
        self.layout.cones.remove(index);
        self.forget_indices();
    }

    /// Delete key: the selection if there is one (while the map is hovered),
    /// otherwise the hovered cone.
    fn delete_targeted(&mut self, view: &WorldView<'_>) {
        let Some(pos) = view.frame.response.hover_pos() else { return };
        if self.selection.is_empty() {
            if let Some(i) = self.cone_at(view, pos) {
                self.remove_cone(i);
            }
        } else {
            self.delete_selection();
        }
    }

    fn delete_selection(&mut self) {
        let selected = std::mem::take(&mut self.selection);
        self.layout.remove_cones(&selected);
        self.forget_indices();
    }

    fn finish_gesture(&mut self) {
        if let Some(Gesture::SelectBox { additive, .. }) = self.gesture {
            if let Some([a, b]) = self.rubber_band.take() {
                let boxed = self.layout.cones_in_box(a, b);
                if !additive {
                    self.selection.clear();
                }
                self.selection.extend(boxed);
                self.selection.sort_unstable();
                self.selection.dedup();
            }
        }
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
            TrackTool::Select => {
                let grabbed = world(view, origin);
                let additive = view.frame.response.ctx.input(|i| i.modifiers.shift);
                match self.cone_at(view, origin) {
                    Some(i) => {
                        self.select_for_move(i, additive);
                        Some(Gesture::MoveSelection { last: grabbed })
                    }
                    None => {
                        self.rubber_band = Some([grabbed, grabbed]);
                        Some(Gesture::SelectBox { from: grabbed, additive })
                    }
                }
            }
            TrackTool::Measure => Some(Gesture::Measure { from: self.snapped(view, origin) }),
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
            Gesture::SelectBox { from, .. } => self.rubber_band = Some([from, world(view, pos)]),
            Gesture::MoveSelection { last } => {
                let now = world(view, pos);
                self.layout.translate_cones(&self.selection, [now[0] - last[0], now[1] - last[1]]);
                self.gesture = Some(Gesture::MoveSelection { last: now });
            }
            Gesture::Measure { from } => self.measurement = Some([from, self.snapped(view, pos)]),
        }
    }

    /// A click on empty ground places a cone; a click on an existing cone
    /// gives it the tool's kind (fixing a mis-coloured cone in place).
    fn click(&mut self, view: &WorldView<'_>, pos: Pos2, additive: bool) {
        match self.tool {
            TrackTool::Cone(kind) => match self.cone_at(view, pos) {
                Some(i) => self.layout.cones[i].kind = kind,
                None => self.layout.cones.push(Cone { kind, position: world(view, pos) }),
            },
            TrackTool::Car => self.place_car(world(view, pos)),
            TrackTool::Line(_) => {}
            TrackTool::Select => self.click_select(self.cone_at(view, pos), additive),
            TrackTool::Measure => self.measurement = None,
        }
    }

    /// Pressing cone `index` to drag: a selected cone moves the whole
    /// selection; an unselected one joins it with Shift, else replaces it.
    fn select_for_move(&mut self, index: usize, additive: bool) {
        match (self.selection.binary_search(&index), additive) {
            (Ok(_), _) => {}
            (Err(at), true) => self.selection.insert(at, index),
            (Err(_), false) => self.selection = vec![index],
        }
    }

    /// Click selects one cone (Shift toggles it); clicking empty ground
    /// clears the selection (unless Shift is held).
    fn click_select(&mut self, hit: Option<usize>, additive: bool) {
        match (hit, additive) {
            (Some(i), true) => match self.selection.binary_search(&i) {
                Ok(at) => {
                    self.selection.remove(at);
                }
                Err(at) => self.selection.insert(at, i),
            },
            (Some(i), false) => self.selection = vec![i],
            (None, false) => self.selection.clear(),
            (None, true) => {}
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
            if self.selection.binary_search(&i).is_ok() {
                painter.circle_filled(center, radius + SELECTION_RING_PX, SELECTION_COLOR);
            } else if hovered == Some(i) {
                painter.circle_filled(center, radius + HOVER_RING_PX, HOVER_COLOR);
            }
            painter.circle(center, radius, cone_color(cone.kind), CONE_OUTLINE);
        }

        if let Some([a, b]) = self.rubber_band {
            let rect = egui::Rect::from_two_pos(screen(a), screen(b));
            painter.rect(rect, 0.0, RUBBER_BAND_FILL, RUBBER_BAND_STROKE, egui::StrokeKind::Inside);
        }
        if let Some([a, b]) = self.measurement {
            draw_measurement(&painter, screen(a), screen(b), a, b);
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
                TrackTool::Select => SELECTION_COLOR,
                TrackTool::Measure => MEASURE_COLOR,
            };
            ui.horizontal(|ui| {
                color_swatch(ui, swatch);
                if ui.radio(self.tool == tool, tool.label()).clicked() {
                    self.set_tool(tool);
                }
            });
        }
        ui.weak(self.tool.hint());
        ui.weak("Middle drag: pan · Scroll: zoom");
        if self.tool == TrackTool::Select {
            self.selection_panel(ui);
        }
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

    fn selection_panel(&mut self, ui: &mut egui::Ui) {
        if self.selection.is_empty() {
            ui.weak("Nothing selected");
            return;
        }
        ui.label(format!("{} cones selected", self.selection.len()));
        ui.horizontal_wrapped(|ui| {
            ui.label("Make:");
            for kind in ConeKind::ALL {
                if ui.button(kind.label()).clicked() {
                    self.layout.set_kind(&self.selection, kind);
                }
            }
        });
        if ui.button("Delete selected").clicked() {
            self.delete_selection();
        }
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
        let orderable = BOUNDARY_KINDS.iter().any(|&k| self.layout.count(k) >= MIN_ORDERABLE_CONES);
        let order = ui.add_enabled(orderable, egui::Button::new("Order cones along track")).on_hover_text(
            "Sort each boundary's cones into driving order, starting next to the car. Each boundary is treated \
             as a closed loop (shortest one), so an unfinished boundary's two ends are joined.",
        );
        if order.clicked() {
            self.order_boundaries();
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

/// The measured segment with its length and bearing.
fn draw_measurement(painter: &egui::Painter, from: Pos2, to: Pos2, a: Point, b: Point) {
    painter.line_segment([from, to], Stroke::new(LINE_WIDTH_PX, MEASURE_COLOR));
    painter.circle_filled(from, MEASURE_END_RADIUS_PX, MEASURE_COLOR);
    painter.circle_filled(to, MEASURE_END_RADIUS_PX, MEASURE_COLOR);
    let bearing = (b[1] - a[1]).atan2(b[0] - a[0]).to_degrees();
    let text = format!("{:.2} m  {bearing:.1}°", track::distance(a, b));
    let galley = painter.layout_no_wrap(text, FontId::monospace(LABEL_FONT_SIZE), MEASURE_COLOR);
    let rect = Align2::LEFT_BOTTOM.anchor_size(to + MEASURE_LABEL_OFFSET, galley.size()).expand(MEASURE_LABEL_PADDING);
    painter.rect_filled(rect, 0.0, MEASURE_LABEL_BACKGROUND);
    painter.galley(rect.min + Vec2::splat(MEASURE_LABEL_PADDING), galley, MEASURE_COLOR);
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
    fn click_selection_and_shift_toggling() {
        let mut editor = TrackEditor::default();
        editor.click_select(Some(3), false);
        editor.click_select(Some(1), true);
        editor.click_select(Some(5), true);
        assert_eq!(editor.selection, vec![1, 3, 5], "kept sorted");
        editor.click_select(Some(3), true);
        assert_eq!(editor.selection, vec![1, 5], "shift-click toggles off");
        editor.click_select(None, true);
        assert_eq!(editor.selection, vec![1, 5], "shift-click on empty ground keeps it");
        editor.click_select(None, false);
        assert!(editor.selection.is_empty());
    }

    #[test]
    fn pressing_a_cone_to_drag_extends_the_selection_with_shift() {
        let mut editor = TrackEditor { selection: vec![2, 4], ..TrackEditor::default() };
        editor.select_for_move(4, false);
        assert_eq!(editor.selection, vec![2, 4], "a selected cone drags the whole selection");
        editor.select_for_move(3, true);
        assert_eq!(editor.selection, vec![2, 3, 4], "shift adds, kept sorted");
        editor.select_for_move(7, false);
        assert_eq!(editor.selection, vec![7], "plain press on another cone replaces");
    }

    #[test]
    fn leaving_the_select_tool_drops_the_selection() {
        let mut editor = TrackEditor::default();
        editor.set_tool(TrackTool::Select);
        editor.selection = vec![0, 1];
        editor.set_tool(TrackTool::Select);
        assert_eq!(editor.selection, vec![0, 1], "re-picking the same tool keeps it");
        editor.set_tool(TrackTool::Measure);
        assert!(editor.selection.is_empty(), "Delete under another tool can't remove hidden picks");
    }

    #[test]
    fn index_changing_operations_drop_the_selection() {
        let mut editor = TrackEditor::default();
        editor.set_layout(TrackLayout { cones: vec![cone(1.0), cone(2.0), cone(3.0)], ..TrackLayout::default() });
        editor.selection = vec![0, 2];
        editor.delete_selection();
        assert_eq!(editor.layout.cones, vec![cone(2.0)]);
        assert!(editor.selection.is_empty());

        editor.observe_edits(false);
        editor.selection = vec![0];
        assert!(editor.undo());
        assert!(editor.selection.is_empty(), "undo can reorder cones");
        editor.selection = vec![1];
        editor.order_boundaries();
        assert!(editor.selection.is_empty());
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
