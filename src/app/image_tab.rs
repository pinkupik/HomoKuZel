//! State of one photo tab: the image, its reference points, the solved
//! calibration and the live birdseye preview.

use std::path::{Path, PathBuf};
use std::sync::Arc;

use egui::{ColorImage, TextureHandle};
use image::metadata::Orientation;
use image::RgbaImage;

use super::assets;
use super::history::History;
use super::map_preview::{MapPreview, PreviewQuality};
use super::status::Status;
use super::units::format_cm;
use super::viewport::ImageViewport;
use super::RenderSettings;
use crate::calibration::{self, Calibration, CalibrationError};
use crate::photo;
use crate::progress::Progress;
use crate::project::{self, ImageTabRecord, LayerAdjustment, PixelFrame, PointRecord};
use crate::warp::{self, MapLayer, RenderParams, RenderedMap};

const POINT_LABEL_PREFIX: &str = "P";
const TITLE_MAX_CHARS: usize = 18;
const TITLE_ELLIPSIS: &str = "…";
const NO_IMAGE_HINT: &str = "Load an image to begin.";

/// A photo decoded, and its texture image prepared, on a worker thread: the
/// slow part of opening a photo. Uploading it is cheap.
pub struct DecodedPhoto {
    photo: photo::Photo,
    texture_image: ColorImage,
}

impl DecodedPhoto {
    pub fn load(path: &Path) -> anyhow::Result<Self> {
        let photo = photo::load(path)?;
        let texture_image = assets::color_image(&photo.pixels);
        Ok(Self { photo, texture_image })
    }
}

/// A photo as a loader found it: where it is, and its pixels or why they
/// could not be read.
pub struct PhotoLoad {
    pub path: PathBuf,
    pub decoded: anyhow::Result<DecodedPhoto>,
}

impl PhotoLoad {
    pub fn run(path: PathBuf) -> Self {
        let decoded = DecodedPhoto::load(&path);
        Self { path, decoded }
    }
}

/// Where the photo of a saved tab is, if it has one: its stored path
/// resolved against the project file.
pub fn record_photo_path(record: &ImageTabRecord, project_file: &Path) -> Option<PathBuf> {
    Some(project::resolve_image_path(project_file, record.image_path.as_deref()?))
}

pub struct LoadedImage {
    /// Shared with background renders, which may outlive a photo change.
    pub pixels: Arc<RgbaImage>,
    pub texture: TextureHandle,
}

/// A marker being dragged. The offset between the marker and the pointer at
/// the moment of grabbing is kept, so the marker moves *with* the pointer
/// instead of jumping onto it.
#[derive(Debug, Clone, Copy)]
pub struct MarkerDrag {
    pub index: usize,
    pub grab_offset: (f64, f64),
}

/// A clicked pixel waiting for the user to type its world coordinates.
pub struct PendingPoint {
    pub pixel: (f64, f64),
    pub x_text: String,
    pub y_text: String,
    pub request_focus: bool,
}

impl PendingPoint {
    pub fn new(pixel: (f64, f64)) -> Self {
        Self { pixel, x_text: String::new(), y_text: String::new(), request_focus: true }
    }

    /// Both coordinates, if both fields hold valid numbers.
    pub fn world(&self) -> Option<(f64, f64)> {
        Some((parse_coordinate(&self.x_text)?, parse_coordinate(&self.y_text)?))
    }
}

pub struct ImageTab {
    /// Unique for the session; keeps texture names distinct.
    pub id: usize,
    pub name: String,
    /// The photo this tab refers to. Kept even when it failed to load, so
    /// saving the project never drops the reference.
    pub image_path: Option<PathBuf>,
    pub image: Option<LoadedImage>,
    pub points: Vec<PointRecord>,
    /// The pixel grid `points` are in. `Stored` only survives for tabs
    /// restored from old projects whose photo needs no rotation or is missing.
    pixel_frame: PixelFrame,
    pub pending: Option<PendingPoint>,
    pub dragging: Option<MarkerDrag>,
    pub photo_view: ImageViewport,
    pub preview_view: ImageViewport,
    pub calibration: Option<Calibration>,
    pub preview: Option<MapPreview>,
    /// The preview no longer matches the calibration or render settings.
    preview_stale: bool,
    pub adjustment: LayerAdjustment,
    /// Points or settings changed; recalibrate at the end of the frame.
    pub dirty: bool,
    /// Outcome of the last recalibration, shown when the tab is selected.
    status: Status,
    point_history: History<Vec<PointRecord>>,
}

impl ImageTab {
    pub fn new(id: usize) -> Self {
        Self {
            id,
            name: format!("Image {id}"),
            image_path: None,
            image: None,
            points: Vec::new(),
            pixel_frame: PixelFrame::Upright,
            pending: None,
            dragging: None,
            photo_view: ImageViewport::default(),
            preview_view: ImageViewport::default(),
            calibration: None,
            preview: None,
            preview_stale: false,
            adjustment: LayerAdjustment::default(),
            dirty: false,
            status: Status::info(NO_IMAGE_HINT),
            point_history: History::new(Vec::new()),
        }
    }

    /// Restores a saved tab, given its photo as loaded from
    /// [`record_photo_path`]. The image failing to
    /// load is not fatal: the tab keeps its points so the user can see what
    /// was lost, and the error is returned for reporting.
    pub fn from_record(
        ctx: &egui::Context,
        id: usize,
        record: ImageTabRecord,
        photo: Option<PhotoLoad>,
    ) -> (Self, Option<anyhow::Error>) {
        let mut tab = Self::new(id);
        if !record.name.is_empty() {
            tab.name = record.name;
        }
        tab.points = record.points;
        tab.pixel_frame = record.pixel_frame;
        tab.adjustment = record.adjustment;
        tab.dirty = true;

        let load_error = photo.and_then(|PhotoLoad { path, decoded }| match decoded {
            Ok(decoded) => {
                let orientation = tab.attach_image(ctx, &path, decoded);
                tab.bring_points_upright(orientation);
                None
            }
            Err(e) => {
                tab.image_path = Some(path);
                Some(e)
            }
        });
        tab.point_history.reset(tab.points.clone());
        (tab, load_error)
    }

    pub fn to_record(&self, project_file: &Path) -> ImageTabRecord {
        ImageTabRecord {
            name: self.name.clone(),
            image_path: self.image_path.as_deref().map(|path| project::portable_image_path(project_file, path)),
            points: self.points.clone(),
            adjustment: self.adjustment.clone(),
            pixel_frame: self.pixel_frame,
        }
    }

    /// Puts a new photo in this tab. Reference points belong to the previous
    /// photo's pixels, so they, the derived calibration and the views are reset.
    pub fn open_image(&mut self, ctx: &egui::Context, path: &Path, decoded: DecodedPhoto) {
        self.attach_image(ctx, path, decoded);
        self.name = file_name_or(path, &self.name);
        self.points.clear();
        self.pixel_frame = PixelFrame::Upright;
        self.point_history.reset(Vec::new());
        self.pending = None;
        self.dragging = None;
        self.calibration = None;
        self.preview = None;
        // The alignment (and its pivot) belonged to the previous photo.
        self.adjustment = LayerAdjustment { enabled: self.adjustment.enabled, ..LayerAdjustment::default() };
        self.photo_view.reset();
        self.preview_view.reset();
        self.status = Status::info(format!("Loaded {}. Click the photo to add reference points.", self.name));
    }

    /// Sets pixels (upright) and texture only; leaves points and settings
    /// untouched and returns the EXIF orientation that was applied.
    fn attach_image(&mut self, ctx: &egui::Context, path: &Path, decoded: DecodedPhoto) -> Orientation {
        let DecodedPhoto { photo: photo::Photo { pixels, orientation }, texture_image } = decoded;
        let texture = assets::upload(ctx, format!("src_image_{}", self.id), texture_image);
        self.image = Some(LoadedImage { pixels: Arc::new(pixels), texture });
        self.image_path = Some(path.to_path_buf());
        orientation
    }

    /// Converts points saved in the stored pixel order (older projects) to the
    /// upright photo the tab now shows. Saving then writes the converted points.
    fn bring_points_upright(&mut self, orientation: Orientation) {
        let Some(image) = &self.image else { return };
        if let Some(points) =
            photo::upright_points(&self.points, self.pixel_frame, orientation, image.pixels.dimensions())
        {
            self.points = points;
            self.pixel_frame = PixelFrame::Upright;
        }
    }

    pub fn has_image(&self) -> bool {
        self.image.is_some()
    }

    pub fn is_calibrated(&self) -> bool {
        self.calibration.is_some()
    }

    pub fn image_dir(&self) -> Option<&Path> {
        self.image_path.as_deref().and_then(Path::parent)
    }

    /// Tab-bar label: 1-based position plus the name, shortened on a
    /// character boundary.
    pub fn title(&self, index: usize) -> String {
        format!("{}. {}", index + 1, truncate_chars(&self.name, TITLE_MAX_CHARS))
    }

    pub fn reprojection_error(&self, point_index: usize) -> Option<f64> {
        self.calibration.as_ref()?.fit.reproj_errors.get(point_index).copied()
    }

    /// Fit RMS of the other points if this one were removed.
    pub fn rms_without(&self, point_index: usize) -> Option<f64> {
        *self.calibration.as_ref()?.rms_without_each.get(point_index)?
    }

    /// World coordinates of an image pixel, if calibrated and the pixel shows
    /// ground in front of the camera.
    pub fn pixel_to_world(&self, pixel: (f64, f64)) -> Option<(f64, f64)> {
        self.calibration.as_ref()?.img_to_world.apply(pixel)
    }

    pub fn add_point(&mut self, pixel: (f64, f64), world: (f64, f64)) {
        self.points.push(PointRecord {
            label: format!("{POINT_LABEL_PREFIX}{}", next_point_number(&self.points)),
            pixel_u: pixel.0,
            pixel_v: pixel.1,
            world_x: world.0,
            world_y: world.1,
        });
        self.dirty = true;
    }

    /// Starts dragging marker `index`, grabbed at `pointer_pixel`.
    pub fn begin_marker_drag(&mut self, index: usize, pointer_pixel: (f64, f64)) {
        let p = &self.points[index];
        self.dragging =
            Some(MarkerDrag { index, grab_offset: (p.pixel_u - pointer_pixel.0, p.pixel_v - pointer_pixel.1) });
    }

    /// Moves the dragged marker to follow `pointer_pixel`, keeping it on the photo.
    pub fn drag_marker_to(&mut self, pointer_pixel: (f64, f64)) {
        let (Some(drag), Some(image)) = (self.dragging, &self.image) else { return };
        let (w, h) = image.pixels.dimensions();
        let point = &mut self.points[drag.index];
        point.pixel_u = (pointer_pixel.0 + drag.grab_offset.0).clamp(0.0, f64::from(w));
        point.pixel_v = (pointer_pixel.1 + drag.grab_offset.1).clamp(0.0, f64::from(h));
        self.dirty = true;
    }

    /// Records finished point edits as undo steps (see [`History::observe`]).
    pub fn observe_point_edits(&mut self, editing: bool) {
        self.point_history.observe(&self.points, editing);
    }

    /// Restores the previous points; `false` if there was nothing to undo.
    pub fn undo_points(&mut self) -> bool {
        let restored = self.point_history.undo(&self.points);
        self.restore_points(restored)
    }

    pub fn redo_points(&mut self) -> bool {
        let restored = self.point_history.redo(&self.points);
        self.restore_points(restored)
    }

    fn restore_points(&mut self, restored: Option<Vec<PointRecord>>) -> bool {
        let Some(points) = restored else { return false };
        self.points = points;
        self.dragging = None;
        self.dirty = true;
        true
    }

    pub fn remove_point(&mut self, index: usize) {
        self.points.remove(index);
        self.dragging = None;
        self.dirty = true;
    }

    pub fn clear_points(&mut self) {
        self.points.clear();
        self.dragging = None;
        self.dirty = true;
    }

    /// This tab as a merge layer, if it is calibrated.
    pub fn map_layer(&self) -> Option<MapLayer> {
        Some(MapLayer {
            src: Arc::clone(&self.image.as_ref()?.pixels),
            calibration: self.calibration.clone()?,
            adjustment: self.adjustment.clone(),
        })
    }

    /// Renders this tab alone, ignoring its merge adjustment.
    pub fn render(&self, settings: &RenderSettings, max_canvas_dim: u32) -> Option<RenderedMap> {
        let layer = self.birdseye_layer()?;
        let progress = Progress::new();
        warp::render_map(&[layer], &RenderParams::new(settings, max_canvas_dim), &progress).ok()?
    }

    /// This tab alone, as its birdseye view shows it: without its merge
    /// adjustment. `None` unless calibrated.
    pub fn birdseye_layer(&self) -> Option<MapLayer> {
        Some(MapLayer { adjustment: LayerAdjustment::default(), ..self.map_layer()? })
    }

    /// Fixes the alignment pivot at the current extent centre once the layer
    /// is actually aligned, so later changes to the extent can't move it.
    /// An unaligned layer needs no pivot, and pinning one would change the
    /// project as a side effect of merely calibrating (which undo can't revert).
    pub fn pin_pivot_if_aligned(&mut self) {
        let Some(calibration) = &self.calibration else { return };
        if self.adjustment.pivot.is_none() && !self.adjustment.is_identity_alignment() {
            let (x, y) = calibration.image_extent.center();
            self.adjustment.pivot = Some([x, y]);
        }
    }

    /// Outcome of the last recalibration.
    pub fn status(&self) -> &Status {
        &self.status
    }

    /// Recalibrates from the current points (cheap; needed by the merged map
    /// even when this tab is hidden), marks the preview for re-rendering,
    /// and returns (and remembers) the outcome.
    pub fn recompute(&mut self, settings: &RenderSettings) -> Status {
        self.dirty = false;
        self.preview_stale = true;
        self.status = self.recalibrate(settings);
        self.status.clone()
    }

    /// Re-renders the birdseye preview if it is stale or a draft that should
    /// now be full quality. Only worth calling for the visible tab.
    pub fn refresh_preview(&mut self, ctx: &egui::Context, settings: &RenderSettings, quality: PreviewQuality) {
        let needs_upgrade = self.preview.as_ref().is_some_and(|p| p.needs_upgrade(quality));
        if !self.preview_stale && !needs_upgrade {
            return;
        }
        self.preview_stale = false;
        match self.render(settings, quality.max_canvas_dim()) {
            Some(map) => MapPreview::store(&mut self.preview, ctx, format!("birdseye_{}", self.id), &map, quality),
            None => self.preview = None,
        }
    }

    fn recalibrate(&mut self, settings: &RenderSettings) -> Status {
        self.calibration = None;

        let Some(image) = &self.image else {
            return Status::info(NO_IMAGE_HINT);
        };
        match calibration::calibrate(&self.points, image.pixels.dimensions(), settings.max_range_m) {
            Ok(calibration) => {
                self.calibration = Some(calibration);
                self.pin_pivot_if_aligned();
            }
            Err(e @ CalibrationError::NotEnoughPoints { .. }) => return Status::warning(e.to_string()),
            Err(e) => return Status::error(e.to_string()),
        }

        let fit = &self.calibration.as_ref().expect("calibrated above").fit;
        Status::metric(format!("RMS error: {} (max {})", format_cm(fit.rms_error), format_cm(fit.max_error)))
    }
}

/// Parses a typed coordinate, accepting a decimal comma.
pub fn parse_coordinate(text: &str) -> Option<f64> {
    text.trim().replace(',', ".").parse::<f64>().ok().filter(|v| v.is_finite())
}

/// One past the highest `P<n>` label, so a new label never repeats an
/// existing one even after deletions or reloads.
fn next_point_number(points: &[PointRecord]) -> usize {
    points
        .iter()
        .filter_map(|p| p.label.strip_prefix(POINT_LABEL_PREFIX)?.parse::<usize>().ok())
        .max()
        .map_or(1, |n| n + 1)
}

fn truncate_chars(text: &str, max_chars: usize) -> String {
    if text.chars().count() <= max_chars {
        return text.to_string();
    }
    let keep = max_chars.saturating_sub(TITLE_ELLIPSIS.chars().count());
    text.chars().take(keep).chain(TITLE_ELLIPSIS.chars()).collect()
}

fn file_name_or(path: &Path, fallback: &str) -> String {
    path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_else(|| fallback.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn restore(ctx: &egui::Context, record: ImageTabRecord, project_file: &Path) -> (ImageTab, Option<anyhow::Error>) {
        let photo = record_photo_path(&record, project_file).map(PhotoLoad::run);
        ImageTab::from_record(ctx, 1, record, photo)
    }

    fn point(label: &str) -> PointRecord {
        PointRecord { label: label.into(), pixel_u: 0.0, pixel_v: 0.0, world_x: 0.0, world_y: 0.0 }
    }

    #[test]
    fn truncation_respects_multibyte_characters() {
        let name = "Žluťoučký_kůň_úpěl_ďábelské_ódy.jpg";
        let title = truncate_chars(name, TITLE_MAX_CHARS);
        assert_eq!(title.chars().count(), TITLE_MAX_CHARS);
        assert!(title.ends_with(TITLE_ELLIPSIS));
        assert_eq!(truncate_chars("short.jpg", TITLE_MAX_CHARS), "short.jpg");
    }

    #[test]
    fn next_label_skips_past_highest_existing() {
        assert_eq!(next_point_number(&[]), 1);
        assert_eq!(next_point_number(&[point("P1"), point("P3")]), 4);
        assert_eq!(next_point_number(&[point("corner"), point("P2")]), 3);
    }

    #[test]
    fn coordinates_accept_decimal_comma_and_reject_garbage() {
        assert_eq!(parse_coordinate(" -3,25 "), Some(-3.25));
        assert_eq!(parse_coordinate("12.5"), Some(12.5));
        assert_eq!(parse_coordinate(""), None);
        assert_eq!(parse_coordinate("abc"), None);
        assert_eq!(parse_coordinate("inf"), None);
    }

    #[test]
    fn restoring_a_tab_keeps_its_points_even_if_the_image_is_missing() {
        let ctx = egui::Context::default();
        let record = ImageTabRecord {
            name: "a.jpg".into(),
            image_path: Some(PathBuf::from("does/not/exist.jpg")),
            points: vec![point("P1"), point("P2")],
            adjustment: LayerAdjustment::default(),
            pixel_frame: PixelFrame::Stored,
        };
        let (tab, error) = restore(&ctx, record, Path::new("project.json"));
        assert!(error.is_some());
        assert_eq!(tab.points.len(), 2);

        // Saving must not drop the reference to the photo that is missing.
        let saved = tab.to_record(Path::new("project.json"));
        assert_eq!(saved.image_path.as_deref(), Some(Path::new("does/not/exist.jpg")));
    }

    /// Editing points changes the ground extent; an aligned layer must not
    /// move because of it.
    #[test]
    fn alignment_pivot_survives_point_edits() {
        let dir = std::env::temp_dir().join(format!("homokuzel_pivot_{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        RgbaImage::new(200, 100).save(dir.join("photo.png")).unwrap();
        let at = |u: f64, v: f64| PointRecord {
            label: String::new(),
            pixel_u: u,
            pixel_v: v,
            world_x: u / 10.0,
            world_y: -v / 10.0,
        };
        let record = ImageTabRecord {
            name: "photo.png".into(),
            image_path: Some(PathBuf::from("photo.png")),
            points: vec![at(10.0, 10.0), at(60.0, 10.0), at(60.0, 60.0), at(10.0, 60.0)],
            adjustment: LayerAdjustment { rotation_deg: 5.0, ..LayerAdjustment::default() },
            pixel_frame: PixelFrame::Stored,
        };
        let ctx = egui::Context::default();
        let settings = RenderSettings { max_range_m: 2.0, ..RenderSettings::default() };
        let (mut tab, _) = restore(&ctx, record, &dir.join("project.json"));
        tab.recompute(&settings);
        let pinned = tab.adjustment.pivot.expect("pivot pinned on first calibration");

        tab.add_point((190.0, 90.0), (19.0, -9.0)); // grows the range-limited extent
        tab.recompute(&settings);
        assert_ne!(tab.calibration.as_ref().unwrap().image_extent.center(), (pinned[0], pinned[1]));
        assert_eq!(tab.adjustment.pivot, Some(pinned));
        std::fs::remove_dir_all(dir).ok();
    }

    #[test]
    fn point_edits_can_be_undone_and_redone() {
        let mut tab = ImageTab::new(1);
        tab.add_point((1.0, 1.0), (0.0, 0.0));
        tab.observe_point_edits(false);
        tab.add_point((2.0, 2.0), (1.0, 1.0));
        tab.observe_point_edits(false);

        assert!(tab.undo_points());
        assert_eq!(tab.points.len(), 1);
        assert!(tab.undo_points());
        assert!(tab.points.is_empty());
        assert!(!tab.undo_points(), "nothing left to undo");
        assert!(tab.redo_points());
        assert_eq!(tab.points.len(), 1);
        assert!(tab.dirty, "restored points must be recalibrated");
    }

    /// Calibrating an unaligned layer must not change the project, or undoing
    /// back to the saved points would still leave it "modified".
    #[test]
    fn calibrating_an_unaligned_layer_pins_nothing() {
        let dir = std::env::temp_dir().join(format!("homokuzel_nopin_{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        RgbaImage::new(200, 100).save(dir.join("photo.png")).unwrap();
        let at = |u: f64, v: f64| PointRecord { label: String::new(), pixel_u: u, pixel_v: v, world_x: u, world_y: -v };
        let record = ImageTabRecord {
            name: "photo.png".into(),
            image_path: Some(PathBuf::from("photo.png")),
            points: vec![at(10.0, 10.0), at(60.0, 10.0), at(60.0, 60.0), at(10.0, 60.0)],
            adjustment: LayerAdjustment::default(),
            pixel_frame: PixelFrame::Stored,
        };
        let ctx = egui::Context::default();
        let (mut tab, _) = restore(&ctx, record, &dir.join("project.json"));
        tab.recompute(&RenderSettings::default());
        assert!(tab.is_calibrated());
        assert_eq!(tab.adjustment.pivot, None);

        tab.adjustment.rotation_deg = 2.0;
        tab.pin_pivot_if_aligned();
        assert!(tab.adjustment.pivot.is_some(), "aligning pins it");

        let photo = dir.join("photo.png");
        tab.open_image(&ctx, &photo, DecodedPhoto::load(&photo).unwrap());
        assert_eq!(tab.adjustment, LayerAdjustment::default(), "a new photo starts unaligned");
        std::fs::remove_dir_all(dir).ok();
    }

    /// Old projects stored points in the photo's stored pixel order; they must
    /// follow the photo when it is now shown upright.
    #[test]
    fn restoring_an_old_tab_with_a_rotated_photo_converts_its_points() {
        let dir = std::env::temp_dir().join(format!("homokuzel_tab_exif_{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("rotated.jpg"), crate::photo::tests::jpeg_rotated_90(16, 8)).unwrap();
        let record = ImageTabRecord {
            name: "rotated.jpg".into(),
            image_path: Some(PathBuf::from("rotated.jpg")),
            points: vec![PointRecord { pixel_u: 2.0, pixel_v: 1.0, ..point("P1") }],
            adjustment: LayerAdjustment::default(),
            pixel_frame: PixelFrame::Stored,
        };
        let ctx = egui::Context::default();
        let (mut tab, error) = restore(&ctx, record, &dir.join("project.json"));
        assert!(error.is_none(), "{error:?}");
        assert_eq!((tab.points[0].pixel_u, tab.points[0].pixel_v), (7.0, 2.0));
        assert_eq!(tab.to_record(&dir.join("project.json")).pixel_frame, PixelFrame::Upright);
        assert!(!tab.undo_points(), "the conversion is the starting state, not an undoable edit");
        std::fs::remove_dir_all(dir).ok();
    }

    #[test]
    fn restoring_a_tab_with_an_image_keeps_its_points() {
        let dir = std::env::temp_dir().join(format!("homokuzel_tab_{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let image_path = dir.join("photo.png");
        RgbaImage::new(8, 8).save(&image_path).unwrap();

        let ctx = egui::Context::default();
        let record = ImageTabRecord {
            name: "photo.png".into(),
            image_path: Some(PathBuf::from("photo.png")),
            points: vec![point("P1"), point("P2"), point("P3")],
            adjustment: LayerAdjustment::default(),
            pixel_frame: PixelFrame::Stored,
        };
        let (tab, error) = restore(&ctx, record, &dir.join("project.json"));
        assert!(error.is_none(), "{error:?}");
        assert!(tab.has_image());
        assert_eq!(tab.points.len(), 3);
        std::fs::remove_dir_all(dir).ok();
    }
}
