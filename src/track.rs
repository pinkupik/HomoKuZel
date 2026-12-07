//! The track layout placed on the merged map (cones, car start pose,
//! start/finish lines) and its simulator JSON format.
//!
//! All positions are global world metres in the merged-map frame: +X right,
//! +Y up, headings counter-clockwise from +X in degrees. That matches the
//! simulator format (BROS reads `car_heading` in degrees) (a car at the origin with heading 0 faces +X, with blue
//! cones on its left at +Y and yellow cones on its right at -Y).

use std::path::Path;

use anyhow::Context as _;
use serde::{Deserialize, Serialize};

use crate::geometry::WorldExtent;

/// A 2D point as stored in JSON: `[x, y]` in metres.
pub type Point = [f64; 2];

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ConeKind {
    /// Right track boundary.
    Yellow,
    /// Left track boundary.
    Blue,
    Orange,
    /// Large orange cones (start/finish).
    Big,
}

impl ConeKind {
    pub const ALL: [Self; 4] = [Self::Yellow, Self::Blue, Self::Orange, Self::Big];

    pub fn label(self) -> &'static str {
        match self {
            Self::Yellow => "Yellow",
            Self::Blue => "Blue",
            Self::Orange => "Orange",
            Self::Big => "Big orange",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Cone {
    pub kind: ConeKind,
    pub position: Point,
}

/// Where the car starts and which way it faces.
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct Pose {
    pub position: Point,
    /// Counter-clockwise from +X, degrees (the unit of the map file).
    pub heading_deg: f64,
}

impl Pose {
    /// Unit vector the car faces.
    pub fn forward(&self) -> Point {
        let (sin, cos) = self.heading_deg.to_radians().sin_cos();
        [cos, sin]
    }
}

/// A line segment given by its two end points.
pub type Line = [Point; 2];

/// Which of the two timing lines.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TimingLine {
    Start,
    Finish,
}

impl TimingLine {
    pub fn label(self) -> &'static str {
        match self {
            Self::Start => "Start",
            Self::Finish => "Finish",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Default)]
pub struct TrackLayout {
    pub cones: Vec<Cone>,
    /// `None` until the user places the car.
    pub car: Option<Pose>,
    pub start_line: Option<Line>,
    pub finish_line: Option<Line>,
    /// Keys of an imported map this app doesn't know, kept so a round trip
    /// through the editor never loses them.
    pub extra: JsonFields,
}

/// Unknown top-level JSON keys, preserved verbatim.
pub type JsonFields = serde_json::Map<String, serde_json::Value>;

impl TrackLayout {
    pub fn line(&self, which: TimingLine) -> Option<Line> {
        match which {
            TimingLine::Start => self.start_line,
            TimingLine::Finish => self.finish_line,
        }
    }

    pub fn line_mut(&mut self, which: TimingLine) -> &mut Option<Line> {
        match which {
            TimingLine::Start => &mut self.start_line,
            TimingLine::Finish => &mut self.finish_line,
        }
    }

    pub fn count(&self, kind: ConeKind) -> usize {
        self.cones.iter().filter(|c| c.kind == kind).count()
    }

    pub fn is_empty(&self) -> bool {
        *self == Self::default()
    }

    /// Index of the cone nearest to `point` within `max_distance` metres.
    pub fn nearest_cone(&self, point: Point, max_distance: f64) -> Option<usize> {
        self.cones
            .iter()
            .enumerate()
            .map(|(i, c)| (i, distance(c.position, point)))
            .filter(|&(_, d)| d <= max_distance)
            .min_by(|a, b| a.1.total_cmp(&b.1))
            .map(|(i, _)| i)
    }

    /// Bounding box of everything placed, if anything is.
    pub fn bounds(&self) -> Option<WorldExtent> {
        let cones = self.cones.iter().map(|c| c.position);
        let car = self.car.iter().map(|c| c.position);
        let lines = [self.start_line, self.finish_line].into_iter().flatten().flatten();
        WorldExtent::from_points(cones.chain(car).chain(lines).map(|[x, y]| (x, y)))
    }

    /// Indices of the cones inside the axis-aligned box spanned by two corners.
    pub fn cones_in_box(&self, a: Point, b: Point) -> Vec<usize> {
        let area = WorldExtent::from_points([(a[0], a[1]), (b[0], b[1])]).expect("two corners");
        (0..self.cones.len())
            .filter(|&i| area.contains((self.cones[i].position[0], self.cones[i].position[1])))
            .collect()
    }

    pub fn translate_cones(&mut self, indices: &[usize], delta: Point) {
        for &i in indices {
            if let Some(cone) = self.cones.get_mut(i) {
                cone.position = [cone.position[0] + delta[0], cone.position[1] + delta[1]];
            }
        }
    }

    pub fn set_kind(&mut self, indices: &[usize], kind: ConeKind) {
        for &i in indices {
            if let Some(cone) = self.cones.get_mut(i) {
                cone.kind = kind;
            }
        }
    }

    /// Removes the given cones (any order, duplicates ignored).
    pub fn remove_cones(&mut self, indices: &[usize]) {
        let mut sorted = indices.to_vec();
        sorted.sort_unstable();
        sorted.dedup();
        sorted.retain(|&i| i < self.cones.len());
        for &i in sorted.iter().rev() {
            self.cones.remove(i);
        }
    }

    /// Reorders the yellow and blue cones so each boundary is listed in
    /// driving order, starting next to the car (see [`order_boundary`]).
    /// Other kinds keep their order.
    pub fn order_boundaries(&mut self) {
        let start = self.car.unwrap_or_default();
        for kind in BOUNDARY_KINDS {
            let slots: Vec<usize> = (0..self.cones.len()).filter(|&i| self.cones[i].kind == kind).collect();
            let points: Vec<Point> = slots.iter().map(|&i| self.cones[i].position).collect();
            let ordered: Vec<Cone> =
                order_boundary(&points, start).into_iter().map(|k| Cone { kind, position: points[k] }).collect();
            for (slot, cone) in slots.into_iter().zip(ordered) {
                self.cones[slot] = cone;
            }
        }
    }

    /// Things a simulator might reject or that are probably unfinished.
    pub fn export_warnings(&self) -> Vec<String> {
        let mut warnings = Vec::new();
        if self.car.is_none() {
            warnings.push("car start not placed (exported at the origin, heading 0)".to_string());
        }
        for kind in [ConeKind::Yellow, ConeKind::Blue] {
            if self.count(kind) == 0 {
                warnings.push(format!("no {} cones", kind.label().to_lowercase()));
            }
        }
        for which in [TimingLine::Start, TimingLine::Finish] {
            if self.line(which).is_none() {
                warnings.push(format!("no {} line (exported as [])", which.label().to_lowercase()));
            }
        }
        warnings
    }

    /// The same layout expressed in the car's frame: the car ends up at the
    /// origin facing +X, everything else is moved and rotated with it. An
    /// unplaced car is treated as already being at the origin.
    pub fn relative_to_car(&self) -> Self {
        let car = self.car.unwrap_or_default();
        let to_car = |p: Point| rotate(sub(p, car.position), -car.heading_deg.to_radians());
        Self {
            cones: self.cones.iter().map(|c| Cone { kind: c.kind, position: to_car(c.position) }).collect(),
            car: self.car.map(|_| Pose::default()),
            start_line: self.start_line.map(|line| line.map(to_car)),
            finish_line: self.finish_line.map(|line| line.map(to_car)),
            extra: self.extra.clone(),
        }
    }
}

/// Cone kinds that form the track's two boundaries.
pub const BOUNDARY_KINDS: [ConeKind; 2] = [ConeKind::Yellow, ConeKind::Blue];

/// Order in which to visit `points` as one closed boundary: the shortest
/// loop found by nearest-neighbour construction plus 2-opt improvement
/// (reversing any segment that shortens the loop, until none does), then
/// rotated to start at the point nearest the car and oriented so it
/// proceeds in the car's heading direction.
pub fn order_boundary(points: &[Point], car: Pose) -> Vec<usize> {
    if points.len() < 3 {
        return (0..points.len()).collect();
    }
    let start = nearest_index(points, car.position);
    let mut tour = nearest_neighbour_tour(points, start);
    improve_with_two_opt(points, &mut tour);

    let offset = tour.iter().position(|&i| i == start).expect("tour visits every point");
    tour.rotate_left(offset);
    let heading = car.forward();
    let along = |i: usize| {
        let d = sub(points[i], points[start]);
        d[0] * heading[0] + d[1] * heading[1]
    };
    // Of the two neighbours of the start, the one further ahead comes next.
    if along(tour[tour.len() - 1]) > along(tour[1]) {
        tour[1..].reverse();
    }
    tour
}

fn nearest_index(points: &[Point], target: Point) -> usize {
    (0..points.len()).min_by(|&a, &b| distance(points[a], target).total_cmp(&distance(points[b], target))).unwrap_or(0)
}

fn nearest_neighbour_tour(points: &[Point], start: usize) -> Vec<usize> {
    let mut visited = vec![false; points.len()];
    let mut tour = Vec::with_capacity(points.len());
    let mut current = start;
    loop {
        visited[current] = true;
        tour.push(current);
        let next = (0..points.len())
            .filter(|&i| !visited[i])
            .min_by(|&a, &b| distance(points[current], points[a]).total_cmp(&distance(points[current], points[b])));
        match next {
            Some(i) => current = i,
            None => return tour,
        }
    }
}

/// Smallest length gain worth another 2-opt pass (metres); guards against
/// looping on floating-point noise.
const TWO_OPT_MIN_GAIN_M: f64 = 1e-9;

fn improve_with_two_opt(points: &[Point], tour: &mut [usize]) {
    let n = tour.len();
    let mut improved = true;
    while improved {
        improved = false;
        for i in 0..n - 1 {
            for j in i + 2..n {
                let d = |a: usize, b: usize| distance(points[tour_at(tour, a)], points[tour_at(tour, b)]);
                // Replace edges (i, i+1) and (j, j+1) with (i, j) and (i+1, j+1).
                let gain = d(i, i + 1) + d(j, j + 1) - d(i, j) - d(i + 1, j + 1);
                if gain > TWO_OPT_MIN_GAIN_M {
                    tour[i + 1..=j].reverse();
                    improved = true;
                }
            }
        }
    }
}

fn tour_at(tour: &[usize], position: usize) -> usize {
    tour[position % tour.len()]
}

pub fn distance(a: Point, b: Point) -> f64 {
    (a[0] - b[0]).hypot(a[1] - b[1])
}

fn sub(a: Point, b: Point) -> Point {
    [a[0] - b[0], a[1] - b[1]]
}

fn rotate(p: Point, angle_rad: f64) -> Point {
    let (sin, cos) = angle_rad.sin_cos();
    [p[0] * cos - p[1] * sin, p[0] * sin + p[1] * cos]
}

/// The simulator's map JSON, field for field. Also used to store the track
/// in project files, so there is a single track format. Missing fields are
/// tolerated on import.
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct SimulatorMap {
    /// Absent only in project files whose car was never placed; exported
    /// maps always have it (see [`SimulatorMap::for_export`]).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub car_position: Option<Point>,
    /// Degrees, counter-clockwise from +X.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub car_heading: Option<f64>,
    pub yellow_cones: Vec<Point>,
    pub blue_cones: Vec<Point>,
    pub orange_cones: Vec<Point>,
    pub big_cones: Vec<Point>,
    /// Two points, or empty when not set.
    pub start_line: Vec<Point>,
    pub finish_line: Vec<Point>,
    #[serde(flatten)]
    pub extra: JsonFields,
}

impl SimulatorMap {
    /// The map as written for the simulator: every field present, an
    /// unplaced car at the origin.
    pub fn for_export(layout: &TrackLayout) -> Self {
        let mut map = Self::from(layout);
        let default_car = Pose::default();
        map.car_position.get_or_insert(default_car.position);
        map.car_heading.get_or_insert(default_car.heading_deg);
        map
    }

    fn cones_mut(&mut self, kind: ConeKind) -> &mut Vec<Point> {
        match kind {
            ConeKind::Yellow => &mut self.yellow_cones,
            ConeKind::Blue => &mut self.blue_cones,
            ConeKind::Orange => &mut self.orange_cones,
            ConeKind::Big => &mut self.big_cones,
        }
    }

    fn cones(&self, kind: ConeKind) -> &[Point] {
        match kind {
            ConeKind::Yellow => &self.yellow_cones,
            ConeKind::Blue => &self.blue_cones,
            ConeKind::Orange => &self.orange_cones,
            ConeKind::Big => &self.big_cones,
        }
    }
}

impl From<&TrackLayout> for SimulatorMap {
    fn from(layout: &TrackLayout) -> Self {
        let mut map = Self {
            car_position: layout.car.map(|c| c.position),
            car_heading: layout.car.map(|c| c.heading_deg),
            extra: layout.extra.clone(),
            start_line: layout.start_line.map(Vec::from).unwrap_or_default(),
            finish_line: layout.finish_line.map(Vec::from).unwrap_or_default(),
            ..Self::default()
        };
        for cone in &layout.cones {
            map.cones_mut(cone.kind).push(cone.position);
        }
        map
    }
}

/// A layout read from a map, plus what had to be dropped to read it.
#[derive(Debug)]
pub struct ImportedLayout {
    pub layout: TrackLayout,
    pub warnings: Vec<String>,
}

impl TrackLayout {
    /// Converts a map, keeping everything that is valid: one malformed line
    /// must not cost the user hundreds of cones.
    pub fn from_map(map: SimulatorMap) -> ImportedLayout {
        let mut warnings = Vec::new();
        let mut line = |which: TimingLine, points: &[Point]| match points {
            [] => None,
            [a, b] => Some([*a, *b]),
            _ => {
                warnings.push(format!(
                    "{} line ignored: it needs 2 points, found {}",
                    which.label().to_lowercase(),
                    points.len()
                ));
                None
            }
        };
        let start_line = line(TimingLine::Start, &map.start_line);
        let finish_line = line(TimingLine::Finish, &map.finish_line);
        let cones = ConeKind::ALL
            .iter()
            .flat_map(|&kind| map.cones(kind).iter().map(move |&position| Cone { kind, position }))
            .collect();
        let layout = Self {
            cones,
            car: map.car_position.map(|position| Pose { position, heading_deg: map.car_heading.unwrap_or_default() }),
            start_line,
            finish_line,
            extra: map.extra,
        };
        ImportedLayout { layout, warnings }
    }
}

/// Top-level keys that identify a simulator map.
const MAP_KEYS: &[&str] = &["car_position", "yellow_cones", "blue_cones", "orange_cones", "big_cones"];

/// Whether a JSON document looks like a simulator map.
pub fn looks_like_map(value: &serde_json::Value) -> bool {
    MAP_KEYS.iter().any(|key| value.get(key).is_some())
}

/// Reads a simulator map file.
pub fn load_map(path: &Path) -> anyhow::Result<ImportedLayout> {
    let file = std::fs::File::open(path).with_context(|| format!("opening {}", path.display()))?;
    let map: SimulatorMap = serde_json::from_reader(file).with_context(|| format!("parsing {}", path.display()))?;
    Ok(TrackLayout::from_map(map))
}

/// Writes a simulator map file.
pub fn save_map(layout: &TrackLayout, path: &Path) -> anyhow::Result<()> {
    let json = serde_json::to_vec_pretty(&SimulatorMap::for_export(layout))?;
    std::fs::write(path, json).with_context(|| format!("writing {}", path.display()))
}

#[cfg(test)]
mod tests {
    use super::*;

    const SAMPLE: &str = include_str!("../tests/fixtures/sample_map.json");
    const EPS: f64 = 1e-9;

    fn sample() -> SimulatorMap {
        serde_json::from_str(SAMPLE).expect("sample parses")
    }

    fn close(a: Point, b: Point) -> bool {
        distance(a, b) < EPS
    }

    #[test]
    fn sample_map_imports_with_every_cone() {
        let layout = TrackLayout::from_map(sample()).layout;
        assert_eq!(layout.count(ConeKind::Yellow), 99);
        assert_eq!(layout.count(ConeKind::Blue), 97);
        assert_eq!(layout.count(ConeKind::Orange), 9);
        assert_eq!(layout.count(ConeKind::Big), 6);
        assert!(layout.start_line.is_some() && layout.finish_line.is_some());
        assert!(layout.export_warnings().is_empty());
    }

    #[test]
    fn sample_map_roundtrips_exactly() {
        let original = sample();
        let layout = TrackLayout::from_map(original.clone()).layout;
        assert_eq!(SimulatorMap::from(&layout), original, "cone order within each kind is preserved");
        let json = serde_json::to_value(SimulatorMap::from(&layout)).unwrap();
        let expected: serde_json::Value = serde_json::from_str(SAMPLE).unwrap();
        assert_eq!(json, expected, "same keys and values as the simulator file");
    }

    /// Coordinates must survive import/export digit for digit, including
    /// through `serde_json::Value` (how projects are read). Comparing two
    /// values parsed the same lossy way would not catch this.
    #[test]
    fn coordinates_roundtrip_exactly_through_json_values() {
        let text = "-18.247887402320302";
        let via_value: serde_json::Value = serde_json::from_str(&format!("[{text}]")).unwrap();
        let parsed: Vec<f64> = serde_json::from_value(via_value).unwrap();
        assert_eq!(parsed[0].to_string(), text);
        assert_eq!(serde_json::to_string(&parsed).unwrap(), format!("[{text}]"));
    }

    #[test]
    fn missing_fields_default_and_bad_lines_are_dropped_with_a_warning() {
        let partial: SimulatorMap = serde_json::from_str(r#"{"blue_cones": [[1, 2]]}"#).unwrap();
        let layout = TrackLayout::from_map(partial).layout;
        assert_eq!(layout.cones, vec![Cone { kind: ConeKind::Blue, position: [1.0, 2.0] }]);
        assert_eq!(layout.start_line, None);

        let bad: SimulatorMap = serde_json::from_str(
            r#"{"start_line": [[0, 0]], "blue_cones": [[1, 2]], "finish_line": [[0, 0], [1, 1]]}"#,
        )
        .unwrap();
        let imported = TrackLayout::from_map(bad);
        assert_eq!(imported.layout.start_line, None, "malformed line dropped");
        assert_eq!(imported.layout.count(ConeKind::Blue), 1, "everything valid is kept");
        assert!(imported.layout.finish_line.is_some());
        assert_eq!(imported.warnings.len(), 1);
    }

    #[test]
    fn unset_parts_export_with_defaults_and_warnings() {
        let layout = TrackLayout::default();
        let map = SimulatorMap::for_export(&layout);
        assert!(map.start_line.is_empty() && map.finish_line.is_empty());
        assert_eq!((map.car_position, map.car_heading), (Some([0.0, 0.0]), Some(0.0)), "simulator needs a car");
        assert_eq!(layout.export_warnings().len(), 5, "{:?}", layout.export_warnings());
        // Project storage keeps "not placed" as absence.
        let stored = serde_json::to_value(SimulatorMap::from(&layout)).unwrap();
        assert!(stored.get("car_position").is_none());
        assert_eq!(TrackLayout::from_map(serde_json::from_value(stored).unwrap()).layout.car, None);
    }

    #[test]
    fn unknown_keys_survive_a_round_trip() {
        let map: SimulatorMap = serde_json::from_str(r#"{"blue_cones": [], "track_name": "FSG", "laps": 3}"#).unwrap();
        let layout = TrackLayout::from_map(map).layout;
        let json = serde_json::to_value(SimulatorMap::for_export(&layout)).unwrap();
        assert_eq!(json["track_name"], "FSG");
        assert_eq!(json["laps"], 3);
    }

    #[test]
    fn bounds_cover_everything_placed() {
        let mut layout = TrackLayout::from_map(sample()).layout;
        let b = layout.bounds().unwrap();
        assert!(b.x_min < -22.0 && b.x_max > 72.0 && b.y_min < -31.0 && b.y_max > 53.0, "{b:?}");
        layout = TrackLayout::default();
        assert!(layout.bounds().is_none());
    }

    #[test]
    fn relative_to_car_puts_the_car_at_the_origin_facing_x() {
        let layout = TrackLayout {
            cones: vec![
                Cone { kind: ConeKind::Blue, position: [10.0, 21.0] }, // 1 m left of the car
                Cone { kind: ConeKind::Yellow, position: [10.0, 22.0] }, // 2 m ahead
            ],
            car: Some(Pose { position: [11.0, 20.0], heading_deg: 90.0 }),
            start_line: Some([[11.0, 25.0], [12.0, 25.0]]),
            finish_line: None,
            extra: JsonFields::new(),
        };
        let local = layout.relative_to_car();
        assert_eq!(local.car, Some(Pose::default()));
        // Facing +Y in the map, so "ahead" is +Y and "left" is -X there.
        assert!(close(local.cones[1].position, [2.0, 1.0]), "{:?}", local.cones[1].position);
        assert!(close(local.cones[0].position, [1.0, 1.0]), "{:?}", local.cones[0].position);
        let start = local.start_line.unwrap();
        assert!(close(start[0], [5.0, 0.0]) && close(start[1], [5.0, -1.0]), "{start:?}");
    }

    #[test]
    fn car_heading_is_stored_in_degrees() {
        let map: SimulatorMap =
            serde_json::from_str(r#"{"car_position": [1.0, 2.0], "car_heading": -90.0, "blue_cones": [[3.0, 0.0]]}"#)
                .unwrap();
        let layout = TrackLayout::from_map(map).layout;
        assert_eq!(layout.car.map(|c| c.heading_deg), Some(-90.0));
        // Facing -Y, a cone 2 m further down in Y and 2 m along +X is 2 m ahead and 2 m to the left.
        assert!(close(layout.relative_to_car().cones[0].position, [2.0, 2.0]));
        let json = serde_json::to_value(SimulatorMap::for_export(&layout)).unwrap();
        assert_eq!(json["car_heading"], -90.0);
    }

    fn loop_length(points: &[Point], order: &[usize]) -> f64 {
        (0..order.len()).map(|k| distance(points[order[k]], points[order[(k + 1) % order.len()]])).sum()
    }

    #[test]
    fn shuffled_ring_is_ordered_in_driving_direction() {
        // 24 cones on a circle around the origin; the car sits next to the
        // one at angle 0 and drives counter-clockwise (+Y).
        let ring: Vec<Point> = (0..24)
            .map(|k| {
                let angle = f64::from(k) * std::f64::consts::TAU / 24.0;
                [10.0 * angle.cos(), 10.0 * angle.sin()]
            })
            .collect();
        let shuffled_order = [7, 19, 0, 13, 4, 22, 9, 1, 16, 11, 3, 20, 6, 14, 23, 2, 18, 8, 12, 5, 21, 15, 10, 17];
        let shuffled: Vec<Point> = shuffled_order.iter().map(|&k| ring[k]).collect();
        let car = Pose { position: [10.5, 0.0], heading_deg: 90.0 };

        let order = order_boundary(&shuffled, car);
        let visited: Vec<usize> = order.iter().map(|&i| shuffled_order[i]).collect();
        assert_eq!(visited, (0..24).collect::<Vec<_>>(), "starts at the car, counter-clockwise");
    }

    #[test]
    fn ordering_the_sample_track_never_lengthens_its_boundaries() {
        let mut layout = TrackLayout::from_map(sample()).layout;
        let boundary = |layout: &TrackLayout, kind: ConeKind| -> Vec<Point> {
            layout.cones.iter().filter(|c| c.kind == kind).map(|c| c.position).collect()
        };
        let before: Vec<f64> = BOUNDARY_KINDS
            .iter()
            .map(|&k| {
                let p = boundary(&layout, k);
                loop_length(&p, &(0..p.len()).collect::<Vec<_>>())
            })
            .collect();
        layout.order_boundaries();
        for (k, &kind) in BOUNDARY_KINDS.iter().enumerate() {
            let p = boundary(&layout, kind);
            let after = loop_length(&p, &(0..p.len()).collect::<Vec<_>>());
            assert!(after <= before[k] + 1e-9, "{kind:?}: {after} > {}", before[k]);
        }
        assert_eq!(layout.count(ConeKind::Orange), 9, "other kinds untouched");
    }

    #[test]
    fn selection_operations_act_on_exactly_the_given_cones() {
        let cone = |x: f64| Cone { kind: ConeKind::Blue, position: [x, 0.0] };
        let mut layout = TrackLayout { cones: (0..5).map(|i| cone(f64::from(i))).collect(), ..TrackLayout::default() };
        let picked = layout.cones_in_box([3.5, 1.0], [0.5, -1.0]);
        assert_eq!(picked, vec![1, 2, 3], "corners in any order");

        layout.translate_cones(&picked, [0.0, 2.0]);
        layout.set_kind(&picked, ConeKind::Orange);
        assert_eq!(layout.cones[2], Cone { kind: ConeKind::Orange, position: [2.0, 2.0] });
        assert_eq!(layout.cones[0], cone(0.0), "unselected cones untouched");

        layout.remove_cones(&[3, 1, 3, 99]);
        let xs: Vec<f64> = layout.cones.iter().map(|c| c.position[0]).collect();
        assert_eq!(xs, vec![0.0, 2.0, 4.0]);
    }

    #[test]
    fn nearest_cone_respects_the_pick_distance() {
        let layout = TrackLayout::from_map(sample()).layout;
        let target = layout.cones[3].position;
        let hit = layout.nearest_cone([target[0] + 0.05, target[1]], 0.3).unwrap();
        assert_eq!(layout.cones[hit].position, target);
        assert!(layout.nearest_cone([1000.0, 1000.0], 0.3).is_none());
    }
}
