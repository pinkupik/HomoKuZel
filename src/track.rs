//! The track layout placed on the merged map (cones, car start pose,
//! start/finish lines) and its simulator JSON format.
//!
//! All positions are global world metres in the merged-map frame: +X right,
//! +Y up, headings counter-clockwise from +X in radians. That matches the
//! simulator format (a car at the origin with heading 0 faces +X, with blue
//! cones on its left at +Y and yellow cones on its right at -Y).

use std::path::Path;

use anyhow::Context as _;
use serde::{Deserialize, Serialize};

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
    /// Counter-clockwise from +X, radians.
    pub heading_rad: f64,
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
    pub car: Pose,
    pub start_line: Option<Line>,
    pub finish_line: Option<Line>,
}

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

    /// Things a simulator might reject or that are probably unfinished.
    pub fn export_warnings(&self) -> Vec<String> {
        let mut warnings = Vec::new();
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
    /// origin facing +X, everything else is moved and rotated with it.
    pub fn relative_to_car(&self) -> Self {
        let to_car = |p: Point| rotate(sub(p, self.car.position), -self.car.heading_rad);
        Self {
            cones: self.cones.iter().map(|c| Cone { kind: c.kind, position: to_car(c.position) }).collect(),
            car: Pose::default(),
            start_line: self.start_line.map(|line| line.map(to_car)),
            finish_line: self.finish_line.map(|line| line.map(to_car)),
        }
    }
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
    pub car_position: Point,
    /// Radians, counter-clockwise from +X.
    pub car_heading: f64,
    pub yellow_cones: Vec<Point>,
    pub blue_cones: Vec<Point>,
    pub orange_cones: Vec<Point>,
    pub big_cones: Vec<Point>,
    /// Two points, or empty when not set.
    pub start_line: Vec<Point>,
    pub finish_line: Vec<Point>,
}

impl SimulatorMap {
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
            car_position: layout.car.position,
            car_heading: layout.car.heading_rad,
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
            car: Pose { position: map.car_position, heading_rad: map.car_heading },
            start_line,
            finish_line,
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
    let json = serde_json::to_vec_pretty(&SimulatorMap::from(layout))?;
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

    #[test]
    fn missing_fields_default_and_bad_lines_are_dropped_with_a_warning() {
        let partial: SimulatorMap = serde_json::from_str(r#"{"blue_cones": [[1, 2]]}"#).unwrap();
        let layout = TrackLayout::from_map(partial).layout;
        assert_eq!(layout.cones, vec![Cone { kind: ConeKind::Blue, position: [1.0, 2.0] }]);
        assert_eq!(layout.start_line, None);

        let bad: SimulatorMap =
            serde_json::from_str(r#"{"start_line": [[0, 0]], "blue_cones": [[1, 2]], "finish_line": [[0, 0], [1, 1]]}"#)
                .unwrap();
        let imported = TrackLayout::from_map(bad);
        assert_eq!(imported.layout.start_line, None, "malformed line dropped");
        assert_eq!(imported.layout.count(ConeKind::Blue), 1, "everything valid is kept");
        assert!(imported.layout.finish_line.is_some());
        assert_eq!(imported.warnings.len(), 1);
    }

    #[test]
    fn unset_lines_export_as_empty_arrays_with_warnings() {
        let layout = TrackLayout::default();
        let map = SimulatorMap::from(&layout);
        assert!(map.start_line.is_empty() && map.finish_line.is_empty());
        assert_eq!(layout.export_warnings().len(), 4);
    }

    #[test]
    fn relative_to_car_puts_the_car_at_the_origin_facing_x() {
        let layout = TrackLayout {
            cones: vec![
                Cone { kind: ConeKind::Blue, position: [10.0, 21.0] }, // 1 m left of the car
                Cone { kind: ConeKind::Yellow, position: [10.0, 22.0] }, // 2 m ahead
            ],
            car: Pose { position: [11.0, 20.0], heading_rad: std::f64::consts::FRAC_PI_2 },
            start_line: Some([[11.0, 25.0], [12.0, 25.0]]),
            finish_line: None,
        };
        let local = layout.relative_to_car();
        assert_eq!(local.car, Pose::default());
        // Facing +Y in the map, so "ahead" is +Y and "left" is -X there.
        assert!(close(local.cones[1].position, [2.0, 1.0]), "{:?}", local.cones[1].position);
        assert!(close(local.cones[0].position, [1.0, 1.0]), "{:?}", local.cones[0].position);
        let start = local.start_line.unwrap();
        assert!(close(start[0], [5.0, 0.0]) && close(start[1], [5.0, -1.0]), "{start:?}");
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
