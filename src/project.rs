//! Project file: every image tab (source photo path, correspondence points,
//! merge alignment) plus global render settings, so a calibration session can
//! be saved and reopened or fed to the headless CLI export.

use anyhow::Context as _;
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};

use crate::homography::Correspondence;
use crate::track::SimulatorMap;

pub const DEFAULT_PIXELS_PER_METER: f64 = 25.0;
pub const DEFAULT_MARGIN_M: f64 = 4.0;
/// How far beyond its reference points a photo is rendered by default.
pub const DEFAULT_MAX_RANGE_M: f64 = 100.0;
/// Format written by this build. Version 2 stores `track.car_heading` in
/// degrees, the unit BROS reads.
pub const PROJECT_FORMAT_VERSION: u32 = 2;
/// Files without a `format_version`: `track.car_heading` is in radians.
const RADIAN_HEADING_FORMAT_VERSION: u32 = 1;

fn unversioned_format() -> u32 {
    RADIAN_HEADING_FORMAT_VERSION
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PointRecord {
    pub label: String,
    pub pixel_u: f64,
    pub pixel_v: f64,
    pub world_x: f64,
    pub world_y: f64,
}

impl PointRecord {
    pub fn correspondence(&self) -> Correspondence {
        Correspondence { pixel: (self.pixel_u, self.pixel_v), world: (self.world_x, self.world_y) }
    }
}

/// Manual alignment of one layer in the merged map: a similarity transform
/// (scale and rotation about `pivot`, then offset) from layer-local to global
/// world metres. Missing fields take their [`Default`] values.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct LayerAdjustment {
    pub enabled: bool,
    pub offset_x: f64,
    pub offset_y: f64,
    pub rotation_deg: f64,
    pub scale: f64,
    pub opacity: f32,
    /// Layer-local world point (metres) that rotation and scale act about.
    /// Pinned as soon as the layer is aligned (non-identity) and calibrated,
    /// so later edits to its points or the range never move it.
    /// `None` (older projects, uncalibrated tabs) means "centre of the
    /// layer's ground extent", the behaviour before the pivot was stored.
    pub pivot: Option<[f64; 2]>,
}

impl Default for LayerAdjustment {
    fn default() -> Self {
        Self { enabled: true, offset_x: 0.0, offset_y: 0.0, rotation_deg: 0.0, scale: 1.0, opacity: 1.0, pivot: None }
    }
}

impl LayerAdjustment {
    pub fn pivot_or(&self, fallback: (f64, f64)) -> (f64, f64) {
        self.pivot.map_or(fallback, |[x, y]| (x, y))
    }

    /// No offset, rotation or scaling (opacity and enabled state don't move
    /// the layer).
    pub fn is_identity_alignment(&self) -> bool {
        let neutral = Self::default();
        self.offset_x == neutral.offset_x
            && self.offset_y == neutral.offset_y
            && self.rotation_deg == neutral.rotation_deg
            && self.scale == neutral.scale
    }

    /// Back to no offset, rotation or scaling and full opacity, keeping the
    /// layer's enabled state and its pivot.
    pub fn reset_alignment(&mut self) {
        *self = Self { enabled: self.enabled, pivot: self.pivot, ..Self::default() };
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ImageTabRecord {
    /// Display name; empty means "derive one" (see the GUI's tab restore).
    #[serde(default)]
    pub name: String,
    #[serde(default)]
    pub image_path: Option<PathBuf>,
    #[serde(default)]
    pub points: Vec<PointRecord>,
    #[serde(default)]
    pub adjustment: LayerAdjustment,
    /// Which pixel grid `points` refer to. Missing means `Stored`: projects
    /// written before EXIF orientation was applied.
    #[serde(default)]
    pub pixel_frame: PixelFrame,
}

/// The pixel grid a tab's `pixel_u`/`pixel_v` are measured in.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PixelFrame {
    /// The order the pixels are stored in the file, ignoring EXIF orientation.
    #[default]
    Stored,
    /// The photo as shown: EXIF orientation applied (see `photo::load`).
    Upright,
}

/// Render settings shared by every tab, the merged map and exports.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct RenderSettings {
    pub pixels_per_meter: f64,
    pub margin_m: f64,
    /// Each photo is rendered at most this far (metres) beyond the bounding
    /// box of its reference points.
    pub max_range_m: f64,
}

impl Default for RenderSettings {
    fn default() -> Self {
        Self {
            pixels_per_meter: DEFAULT_PIXELS_PER_METER,
            margin_m: DEFAULT_MARGIN_M,
            max_range_m: DEFAULT_MAX_RANGE_M,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Project {
    /// See [`PROJECT_FORMAT_VERSION`]; loaded projects are migrated to it.
    #[serde(default = "unversioned_format")]
    pub format_version: u32,
    #[serde(default)]
    pub tabs: Vec<ImageTabRecord>,
    /// Stored as top-level `pixels_per_meter`, `margin_m`, `max_range_m`.
    #[serde(flatten)]
    pub settings: RenderSettings,
    /// Cones, car pose and timing lines, in the simulator's map format.
    #[serde(default)]
    pub track: SimulatorMap,

    // Legacy single-image fields: read for migration, never written.
    #[serde(default, skip_serializing)]
    pub image_path: Option<PathBuf>,
    #[serde(default, skip_serializing)]
    pub points: Option<Vec<PointRecord>>,
}

impl Default for Project {
    fn default() -> Self {
        Self {
            format_version: PROJECT_FORMAT_VERSION,
            tabs: Vec::new(),
            settings: RenderSettings::default(),
            track: SimulatorMap::default(),
            image_path: None,
            points: None,
        }
    }
}

impl Project {
    /// Writes the project atomically: to a temporary file next to `path`,
    /// then renamed over it, so a failed save never destroys the previous file.
    pub fn save(&self, path: &Path) -> anyhow::Result<()> {
        let json = serde_json::to_vec_pretty(self)?;
        let mut temp_name = path.as_os_str().to_owned();
        temp_name.push(".tmp");
        let temp = PathBuf::from(temp_name);
        std::fs::write(&temp, json).with_context(|| format!("writing {}", temp.display()))?;
        std::fs::rename(&temp, path).with_context(|| format!("replacing {}", path.display())).inspect_err(|_| {
            // Best effort: the original is intact; don't leave the temp file around.
            let _ = std::fs::remove_file(&temp);
        })
    }

    /// Loads a project file. Every field has a default, so any JSON object
    /// would parse; files without project content are rejected instead of
    /// silently becoming an empty project.
    pub fn load(path: &Path) -> anyhow::Result<Self> {
        let value = read_json(path)?;
        if !looks_like_project(&value) {
            anyhow::bail!("{} is not a HomoKuŽel project (no \"tabs\")", path.display());
        }
        let mut project: Project =
            serde_json::from_value(value).with_context(|| format!("parsing {}", path.display()))?;
        if project.tabs.is_empty() {
            if let Some(img_path) = project.image_path.take() {
                let points = project.points.take().unwrap_or_default();
                let name = img_path
                    .file_name()
                    .map(|n| n.to_string_lossy().to_string())
                    .unwrap_or_else(|| "Image 1".to_string());
                project.tabs.push(ImageTabRecord {
                    name,
                    image_path: Some(img_path),
                    points,
                    adjustment: LayerAdjustment::default(),
                    pixel_frame: PixelFrame::Stored,
                });
            }
        }
        project.migrate_to_current_format();
        Ok(project)
    }

    fn migrate_to_current_format(&mut self) {
        if self.format_version <= RADIAN_HEADING_FORMAT_VERSION {
            self.track.car_heading = self.track.car_heading.map(f64::to_degrees);
        }
        self.format_version = PROJECT_FORMAT_VERSION;
    }
}

/// What kind of document a `.json` file holds; both share the extension.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum JsonDocument {
    Project,
    TrackMap,
}

/// Top-level keys of a project (current `tabs`, or the legacy single-image format).
const PROJECT_KEYS: &[&str] = &["tabs", "image_path"];

fn read_json(path: &Path) -> anyhow::Result<serde_json::Value> {
    let file = std::fs::File::open(path).with_context(|| format!("opening {}", path.display()))?;
    serde_json::from_reader(file).with_context(|| format!("parsing {}", path.display()))
}

fn looks_like_project(value: &serde_json::Value) -> bool {
    PROJECT_KEYS.iter().any(|key| value.get(key).is_some())
}

/// Tells a project from a simulator track map by content.
pub fn classify_json(path: &Path) -> anyhow::Result<JsonDocument> {
    let value = read_json(path)?;
    if looks_like_project(&value) {
        Ok(JsonDocument::Project)
    } else if crate::track::looks_like_map(&value) {
        Ok(JsonDocument::TrackMap)
    } else {
        anyhow::bail!("{} is neither a HomoKuŽel project nor a track map", path.display())
    }
}

/// Resolves an image path stored in a project file. Absolute paths are used
/// as-is; relative paths are tried against the project's directory first and
/// then the current working directory (for projects written by older versions,
/// which stored paths verbatim).
pub fn resolve_image_path(project_file: &Path, image_path: &Path) -> PathBuf {
    if image_path.is_absolute() {
        return image_path.to_path_buf();
    }
    project_file
        .parent()
        .map(|dir| dir.join(image_path))
        .filter(|candidate| candidate.exists())
        .unwrap_or_else(|| image_path.to_path_buf())
}

/// Path to store in a project file: relative to the project's directory when
/// the image lives inside it (so the folder can be moved or shared), otherwise
/// unchanged.
pub fn portable_image_path(project_file: &Path, image_path: &Path) -> PathBuf {
    project_file
        .parent()
        .and_then(|dir| image_path.strip_prefix(dir).ok())
        .filter(|rel| !rel.as_os_str().is_empty())
        .map(Path::to_path_buf)
        .unwrap_or_else(|| image_path.to_path_buf())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_dir(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("homokuzel_test_{name}_{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn legacy_single_image_project_migrates_to_one_tab() {
        let dir = temp_dir("legacy");
        let file = dir.join("legacy.json");
        std::fs::write(
            &file,
            r#"{"image_path":"photo.jpg","points":[{"label":"P1","pixel_u":1,"pixel_v":2,"world_x":3,"world_y":4}]}"#,
        )
        .unwrap();

        let project = Project::load(&file).unwrap();
        assert_eq!(project.tabs.len(), 1);
        assert_eq!(project.tabs[0].name, "photo.jpg");
        assert_eq!(project.tabs[0].points.len(), 1);
        assert_eq!(project.settings, RenderSettings::default());
        assert!(project.tabs[0].adjustment.enabled);
        std::fs::remove_dir_all(dir).ok();
    }

    #[test]
    fn save_load_roundtrip_keeps_settings_and_leaves_no_temp_file() {
        let dir = temp_dir("roundtrip");
        let file = dir.join("p.json");
        let project = Project {
            tabs: vec![ImageTabRecord {
                name: "a".into(),
                image_path: Some(PathBuf::from("a.jpg")),
                points: vec![],
                adjustment: LayerAdjustment { rotation_deg: 120.0, ..LayerAdjustment::default() },
                pixel_frame: PixelFrame::Upright,
            }],
            settings: RenderSettings { pixels_per_meter: 12.0, margin_m: 1.5, max_range_m: 3000.0 },
            track: serde_json::from_str(include_str!("../tests/fixtures/sample_map.json")).unwrap(),
            ..Project::default()
        };
        project.save(&file).unwrap();
        let loaded = Project::load(&file).unwrap();
        assert_eq!(loaded, project, "save/load must round-trip exactly");
        let json = std::fs::read_to_string(&file).unwrap();
        assert!(json.contains("\"max_range_m\"") && !json.contains("\"points\": null"), "{json}");
        assert_eq!(loaded.tabs[0].adjustment.rotation_deg, 120.0);
        assert_eq!(std::fs::read_dir(&dir).unwrap().count(), 1, "temporary file must be renamed away");
        std::fs::remove_dir_all(dir).ok();
    }

    #[test]
    fn unversioned_project_heading_is_migrated_from_radians_to_degrees() {
        let dir = temp_dir("heading");
        let file = dir.join("old.json");
        let old_track = r#"{"car_position": [1.0, 2.0], "car_heading": -1.5707963267948966}"#;
        std::fs::write(&file, format!(r#"{{"tabs": [], "track": {old_track}}}"#)).unwrap();

        let project = Project::load(&file).unwrap();
        assert_eq!(project.format_version, PROJECT_FORMAT_VERSION);
        assert!((project.track.car_heading.unwrap() + 90.0).abs() < 1e-9, "{:?}", project.track.car_heading);

        project.save(&file).unwrap();
        let reloaded = Project::load(&file).unwrap();
        assert_eq!(reloaded.track.car_heading, project.track.car_heading, "a saved project is not migrated again");
        std::fs::remove_dir_all(dir).ok();
    }

    #[test]
    fn a_simulator_map_is_not_a_project() {
        let map = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/sample_map.json");
        let error = Project::load(&map).expect_err("must not load as an (empty) project");
        assert!(format!("{error:#}").contains("not a HomoKuŽel project"), "{error:#}");
        assert_eq!(classify_json(&map).unwrap(), JsonDocument::TrackMap);
    }

    #[test]
    fn image_paths_are_stored_relative_and_resolved_against_project_dir() {
        let dir = temp_dir("paths");
        let project_file = dir.join("track.json");
        let image = dir.join("photos").join("a.jpg");
        std::fs::create_dir_all(image.parent().unwrap()).unwrap();
        std::fs::write(&image, b"").unwrap();

        let stored = portable_image_path(&project_file, &image);
        assert_eq!(stored, Path::new("photos").join("a.jpg"));
        assert_eq!(resolve_image_path(&project_file, &stored), image);

        let outside = Path::new("/elsewhere/b.jpg");
        assert_eq!(portable_image_path(&project_file, outside), outside);
        std::fs::remove_dir_all(dir).ok();
    }
}
