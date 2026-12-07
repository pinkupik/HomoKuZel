//! Renders calibrated images onto a metric top-down canvas.
//!
//! Every output pixel is inverse-mapped (canvas -> global world -> layer-local
//! world -> source image) and sampled from the photo's mip pyramid at the
//! pixel's local scale (bilinear when magnifying, trilinear when shrinking, so
//! fine texture doesn't alias); layers are blended with the
//! "over" operator in tab order. Rendering is parallelised over rows with rayon
//! so the live preview keeps up while points are being dragged.

use image::{Rgba, RgbaImage};
use nalgebra::{Matrix2, Matrix3};
use rayon::prelude::*;

use crate::calibration::Calibration;
use crate::geometry::{grid_multiples, grid_step, transform_point, CanvasTransform, ForwardProjection, WorldExtent};
use crate::mipmap::{self, MipPyramid};
use crate::project::{LayerAdjustment, RenderSettings};

/// Canvas size cap for interactive previews (keeps re-rendering responsive).
pub const PREVIEW_MAX_CANVAS_DIM: u32 = 3000;
/// Canvas size cap for exported PNGs.
pub const EXPORT_MAX_CANVAS_DIM: u32 = 8000;

/// Smallest scale a layer adjustment may apply (guards against a degenerate matrix).
const MIN_LAYER_SCALE: f64 = 0.001;

const RGBA_CHANNELS: usize = 4;
const TRANSPARENT: Rgba<u8> = Rgba([0, 0, 0, 0]);

/// Finest grid spacing baked into exports.
const EXPORT_GRID_MIN_STEP_M: f64 = 1.0;
/// Exported grid lines are never closer than this many pixels.
const EXPORT_GRID_MIN_SPACING_PX: f64 = 4.0;
const GRID_COLOR: Rgba<u8> = Rgba([255, 255, 255, 90]);
const ORIGIN_MARKER_COLOR: Rgba<u8> = Rgba([230, 60, 60, 255]);
const ORIGIN_MARKER_HALF_LEN_PX: i64 = 10;

#[derive(Debug, Clone, Copy)]
pub struct RenderParams {
    pub pixels_per_meter: f64,
    pub margin_m: f64,
    pub max_canvas_dim: u32,
}

impl RenderParams {
    pub fn new(settings: &RenderSettings, max_canvas_dim: u32) -> Self {
        Self { pixels_per_meter: settings.pixels_per_meter, margin_m: settings.margin_m, max_canvas_dim }
    }
}

/// One calibrated image placed on the shared world canvas.
pub struct MapLayer<'a> {
    pub src: &'a MipPyramid,
    pub calibration: &'a Calibration,
    pub adjustment: LayerAdjustment,
}

impl MapLayer<'_> {
    /// The stored pivot, or the extent centre for layers without one.
    pub fn pivot(&self) -> (f64, f64) {
        self.adjustment.pivot_or(self.calibration.image_extent.center())
    }

    /// Layer-local world -> global world.
    pub fn adjustment_matrix(&self) -> Matrix3<f64> {
        layer_adjustment_matrix(self.pivot(), &self.adjustment)
    }
}

pub struct RenderedMap {
    pub image: RgbaImage,
    pub canvas: CanvasTransform,
}

/// Similarity transform (layer-local world -> global world) for a layer's
/// manual alignment: scale and rotate about `pivot`, then offset.
pub fn layer_adjustment_matrix(pivot: (f64, f64), adj: &LayerAdjustment) -> Matrix3<f64> {
    let (xc, yc) = pivot;
    let (sin_t, cos_t) = adj.rotation_deg.to_radians().sin_cos();
    let s = adj.scale.max(MIN_LAYER_SCALE);

    let tx = xc + adj.offset_x - s * (xc * cos_t - yc * sin_t);
    let ty = yc + adj.offset_y - s * (xc * sin_t + yc * cos_t);

    #[rustfmt::skip]
    let m = Matrix3::new(
        s * cos_t, -s * sin_t, tx,
        s * sin_t,  s * cos_t, ty,
        0.0,        0.0,       1.0,
    );
    m
}

/// A transparent canvas covering `extent` plus the margin: the backdrop for
/// working in world coordinates before any photo is calibrated.
pub fn empty_map(extent: WorldExtent, params: &RenderParams) -> RenderedMap {
    let canvas = CanvasTransform::fit(extent.expanded(params.margin_m), params.pixels_per_meter, params.max_canvas_dim);
    RenderedMap { image: RgbaImage::new(canvas.width, canvas.height), canvas }
}

/// The alignment that applies `correction` (global world metres) after
/// `adjustment`, expressed again as offset/rotation/scale about the same
/// pivot. Both are similarities, so the composition is one too.
pub fn corrected_adjustment(
    pivot: (f64, f64),
    adjustment: &LayerAdjustment,
    correction: &Matrix3<f64>,
) -> LayerAdjustment {
    let m = correction * layer_adjustment_matrix(pivot, adjustment);
    let (a, b) = (m[(0, 0)], m[(1, 0)]);
    // m(p) = pivot + offset + s·R·(p - pivot), so m(pivot) = pivot + offset.
    let (px, py) = pivot;
    let (mx, my) = transform_point(&m, pivot);
    LayerAdjustment {
        offset_x: mx - px,
        offset_y: my - py,
        rotation_deg: b.atan2(a).to_degrees(),
        scale: a.hypot(b),
        pivot: Some([px, py]),
        ..adjustment.clone()
    }
}

/// Precomputed per-layer sampling state for the render loop.
struct LayerSampler<'a> {
    src: &'a MipPyramid,
    /// Canvas pixel -> layer-local world metres (affine).
    canvas_to_local: Matrix3<f64>,
    /// Linear part of `canvas_to_local`: metres per canvas pixel step.
    canvas_to_local_linear: Matrix2<f64>,
    /// Layer-local ground this layer may paint: its range-limited extent.
    local_extent: WorldExtent,
    local_to_img: ForwardProjection,
    opacity: f64,
}

impl LayerSampler<'_> {
    /// The layer's colour at a canvas pixel, if the pixel shows ground this
    /// layer covers (inside its range, in front of the camera, on the photo).
    fn sample(&self, canvas_px: (f64, f64)) -> Option<Rgba<u8>> {
        let local = transform_point(&self.canvas_to_local, canvas_px);
        if !self.local_extent.contains(local) {
            return None;
        }
        let (img, local_to_img_jacobian) = self.local_to_img.apply_with_jacobian(local)?;
        let footprint = mipmap::footprint(&(local_to_img_jacobian * self.canvas_to_local_linear));
        self.src.sample(img, footprint)
    }
}

/// Renders all enabled layers onto one canvas covering their adjusted extents
/// plus `params.margin_m`. Returns `None` when no layer is enabled.
pub fn render_map(layers: &[MapLayer<'_>], params: &RenderParams) -> Option<RenderedMap> {
    let canvas = map_canvas(layers, params)?;
    Some(RenderedMap { image: render_on(&canvas, layers), canvas })
}

/// The canvas [`render_map`] would use: the enabled layers' adjusted
/// extents plus the margin. `None` when no layer is enabled.
pub fn map_canvas(layers: &[MapLayer<'_>], params: &RenderParams) -> Option<CanvasTransform> {
    let content_extent = layers
        .iter()
        .filter(|l| l.adjustment.enabled)
        .map(|l| l.calibration.image_extent.transformed(&l.adjustment_matrix()))
        .reduce(|a, b| a.union(&b))?;
    Some(CanvasTransform::fit(content_extent.expanded(params.margin_m), params.pixels_per_meter, params.max_canvas_dim))
}

/// Renders the enabled layers onto a given canvas (which need not cover
/// them all), e.g. several layers separately onto one shared grid.
pub fn render_on(canvas: &CanvasTransform, layers: &[MapLayer<'_>]) -> RgbaImage {
    let canvas_to_world = canvas.canvas_to_world_matrix();
    let samplers: Vec<LayerSampler> = layers
        .iter()
        .filter(|l| l.adjustment.enabled && l.adjustment.opacity > 0.0)
        .map(|l| {
            let world_to_local =
                l.adjustment_matrix().try_inverse().expect("a similarity with scale >= MIN_LAYER_SCALE is invertible");
            let canvas_to_local = world_to_local * canvas_to_world;
            LayerSampler {
                src: l.src,
                canvas_to_local,
                canvas_to_local_linear: canvas_to_local.fixed_view::<2, 2>(0, 0).into_owned(),
                local_extent: l.calibration.image_extent,
                local_to_img: l.calibration.world_to_img,
                opacity: f64::from(l.adjustment.opacity.clamp(0.0, 1.0)),
            }
        })
        .collect();

    let mut image = RgbaImage::new(canvas.width, canvas.height);
    let row_len = canvas.width as usize * RGBA_CHANNELS;
    image.par_chunks_mut(row_len).enumerate().for_each(|(cy, row)| {
        let (pixels, _) = row.as_chunks_mut::<RGBA_CHANNELS>();
        for (cx, pixel) in pixels.iter_mut().enumerate() {
            let canvas_px = (cx as f64 + 0.5, cy as f64 + 0.5);
            *pixel = composite_pixel(&samplers, canvas_px).0;
        }
    });
    image
}

/// Blends every layer's sample at one canvas pixel, back to front.
fn composite_pixel(samplers: &[LayerSampler<'_>], canvas_px: (f64, f64)) -> Rgba<u8> {
    let mut acc = Blend::TRANSPARENT;
    for sampler in samplers {
        if let Some(color) = sampler.sample(canvas_px) {
            acc.over(color, sampler.opacity);
        }
    }
    acc.to_rgba()
}

/// Straight (non-premultiplied) colour accumulated in f64 so that several
/// layers can be blended without intermediate rounding.
#[derive(Clone, Copy)]
struct Blend {
    rgb: [f64; 3],
    alpha: f64,
}

impl Blend {
    const TRANSPARENT: Self = Self { rgb: [0.0; 3], alpha: 0.0 };

    fn from_rgba(color: Rgba<u8>) -> Self {
        let [r, g, b, a] = color.0.map(f64::from);
        Self { rgb: [r, g, b], alpha: a / 255.0 }
    }

    /// Porter-Duff "over": paints `color`, scaled by `opacity`, on top.
    fn over(&mut self, color: Rgba<u8>, opacity: f64) {
        let src = Self::from_rgba(color);
        let src_a = src.alpha * opacity;
        if src_a <= 0.0 {
            return;
        }
        let out_a = src_a + self.alpha * (1.0 - src_a);
        for (dst, s) in self.rgb.iter_mut().zip(src.rgb) {
            *dst = (s * src_a + *dst * self.alpha * (1.0 - src_a)) / out_a;
        }
        self.alpha = out_a;
    }

    fn to_rgba(self) -> Rgba<u8> {
        if self.alpha <= 0.0 {
            return TRANSPARENT;
        }
        let to_u8 = |v: f64| v.round().clamp(0.0, 255.0) as u8;
        let [r, g, b] = self.rgb.map(to_u8);
        Rgba([r, g, b, to_u8(self.alpha * 255.0)])
    }
}

/// Bakes a metric grid and an origin cross into an exported canvas. Lines are
/// [`EXPORT_GRID_MIN_STEP_M`] apart, coarsened (1-2-5 steps) whenever they
/// would be closer than [`EXPORT_GRID_MIN_SPACING_PX`]; that also bounds the
/// work for huge extents. Because the canvas is an axis-aligned scale of world
/// space, grid lines fall on whole pixel rows/columns.
pub fn draw_grid_overlay(image: &mut RgbaImage, canvas: &CanvasTransform) {
    let (w, h) = image.dimensions();
    let (columns, rows) = export_grid_lines(canvas);
    for &col in &columns {
        (0..h).for_each(|row| blend_pixel(image, col, row, GRID_COLOR));
    }
    for &row in &rows {
        (0..w).for_each(|col| blend_pixel(image, col, row, GRID_COLOR));
    }

    let (ox, oy) = (canvas_column(canvas, 0.0), canvas_row(canvas, 0.0));
    for d in -ORIGIN_MARKER_HALF_LEN_PX..=ORIGIN_MARKER_HALF_LEN_PX {
        if let (Some(x), Some(y)) = (index_in(ox + d, w), index_in(oy, h)) {
            blend_pixel(image, x, y, ORIGIN_MARKER_COLOR);
        }
        if let (Some(x), Some(y)) = (index_in(ox, w), index_in(oy + d, h)) {
            blend_pixel(image, x, y, ORIGIN_MARKER_COLOR);
        }
    }
}

/// Pixel columns and rows of the exported grid lines.
fn export_grid_lines(canvas: &CanvasTransform) -> (Vec<u32>, Vec<u32>) {
    let step = grid_step(canvas.pixels_per_meter, EXPORT_GRID_MIN_SPACING_PX, EXPORT_GRID_MIN_STEP_M);
    let extent = &canvas.extent;
    let columns = grid_multiples(extent.x_min, extent.x_max, step)
        .filter_map(|x| index_in(canvas_column(canvas, x), canvas.width))
        .collect();
    let rows = grid_multiples(extent.y_min, extent.y_max, step)
        .filter_map(|y| index_in(canvas_row(canvas, y), canvas.height))
        .collect();
    (columns, rows)
}

/// Pixel column containing world `x` (a line at continuous canvas
/// coordinate `c` is drawn in the pixel that contains it).
fn canvas_column(canvas: &CanvasTransform, x: f64) -> i64 {
    canvas.world_to_canvas((x, 0.0)).0.floor() as i64
}

fn canvas_row(canvas: &CanvasTransform, y: f64) -> i64 {
    canvas.world_to_canvas((0.0, y)).1.floor() as i64
}

/// `index` as a pixel index if it lies in `0..len`.
fn index_in(index: i64, len: u32) -> Option<u32> {
    u32::try_from(index).ok().filter(|&i| i < len)
}

/// Paints `color` over the pixel with proper alpha compositing, so lines
/// over transparent areas stay translucent.
fn blend_pixel(image: &mut RgbaImage, x: u32, y: u32, color: Rgba<u8>) {
    let mut blend = Blend::from_rgba(*image.get_pixel(x, y));
    blend.over(color, 1.0);
    image.put_pixel(x, y, blend.to_rgba());
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::calibration::calibrate;
    use crate::project::PointRecord;

    const EPS: f64 = 1e-6;
    const NO_RANGE_LIMIT: f64 = f64::INFINITY;

    fn extent() -> WorldExtent {
        WorldExtent { x_min: 0.0, x_max: 10.0, y_min: 0.0, y_max: 20.0 }
    }

    #[test]
    fn layer_adjustment_identity() {
        let m = layer_adjustment_matrix(extent().center(), &LayerAdjustment::default());
        assert!((m - Matrix3::identity()).norm() < EPS);
        assert_eq!(extent().transformed(&m), extent());
    }

    #[test]
    fn layer_adjustment_translation() {
        let adj = LayerAdjustment { offset_x: 5.0, offset_y: -3.0, ..LayerAdjustment::default() };
        let moved = extent().transformed(&layer_adjustment_matrix(extent().center(), &adj));
        let expected = WorldExtent { x_min: 5.0, x_max: 15.0, y_min: -3.0, y_max: 17.0 };
        for (a, b) in moved.corners().iter().zip(expected.corners()) {
            assert!((a.0 - b.0).abs() < EPS && (a.1 - b.1).abs() < EPS);
        }
    }

    #[test]
    fn corrected_adjustment_composes_exactly() {
        let pivot = (12.0, -3.0);
        let adjustment = LayerAdjustment {
            offset_x: 1.0,
            offset_y: 2.0,
            rotation_deg: 3.0,
            scale: 1.05,
            ..LayerAdjustment::default()
        };
        let (sin, cos) = 0.4f64.sin_cos();
        #[rustfmt::skip]
        let correction = Matrix3::new(
            0.98 * cos, -0.98 * sin, 4.0,
            0.98 * sin, 0.98 * cos, -1.5,
            0.0, 0.0, 1.0,
        );
        let corrected = corrected_adjustment(pivot, &adjustment, &correction);
        let expected = correction * layer_adjustment_matrix(pivot, &adjustment);
        assert!((layer_adjustment_matrix(pivot, &corrected) - expected).norm() < 1e-9);
        assert_eq!(corrected.pivot, Some([12.0, -3.0]));
    }

    #[test]
    fn layer_adjustment_rotates_about_extent_center() {
        let adj = LayerAdjustment { rotation_deg: 90.0, ..LayerAdjustment::default() };
        let m = layer_adjustment_matrix(extent().center(), &adj);
        let center = extent().center();
        let rotated_center = transform_point(&m, center);
        assert!((rotated_center.0 - center.0).abs() < EPS && (rotated_center.1 - center.1).abs() < EPS);
    }

    /// A top-down photo where 1 image pixel == 1 world metre maps every
    /// rendered pixel back onto the matching source pixel.
    #[test]
    fn render_map_reproduces_an_orthographic_image() {
        let photo = RgbaImage::from_fn(20, 10, |x, y| Rgba([(x * 10) as u8, (y * 20) as u8, 7, 255]));
        let src = MipPyramid::new(photo.clone());
        let point =
            |u: f64, v: f64| PointRecord { label: String::new(), pixel_u: u, pixel_v: v, world_x: u, world_y: -v };
        let points = [point(0.0, 0.0), point(19.0, 0.0), point(19.0, 9.0), point(0.0, 9.0)];
        let calibration = calibrate(&points, src.dimensions(), NO_RANGE_LIMIT).unwrap();
        let layer = MapLayer { src: &src, calibration: &calibration, adjustment: LayerAdjustment::default() };
        let params = RenderParams { pixels_per_meter: 1.0, margin_m: 0.0, max_canvas_dim: 100 };

        let map = render_map(&[layer], &params).unwrap();
        assert_eq!((map.canvas.width, map.canvas.height), (20, 10));
        // Pixel centres map onto pixel centres, so samples are exact copies,
        // including the last row and column.
        assert_eq!(map.image.get_pixel(5, 5).0, photo.get_pixel(5, 5).0);
        assert_eq!(map.image.get_pixel(19, 9).0, photo.get_pixel(19, 9).0);
        assert_eq!(map.image.get_pixel(0, 0).0, photo.get_pixel(0, 0).0);
    }

    /// Shrinking a photo of 1 px black/white checks (4 photo pixels per
    /// canvas pixel) gives their mean everywhere. Point sampling would give
    /// black or white depending on sub-pixel position: shimmer.
    #[test]
    fn shrunk_render_filters_fine_detail() {
        const PHOTO_PX_PER_M: f64 = 4.0;
        let photo = RgbaImage::from_fn(64, 64, |x, y| {
            let v = if (x + y) % 2 == 0 { 0 } else { 255 };
            Rgba([v, v, v, 255])
        });
        let point = |u: f64, v: f64| PointRecord {
            label: String::new(),
            pixel_u: u,
            pixel_v: v,
            world_x: u / PHOTO_PX_PER_M,
            world_y: -v / PHOTO_PX_PER_M,
        };
        let points = [point(0.0, 0.0), point(64.0, 0.0), point(64.0, 64.0), point(0.0, 64.0)];
        let calibration = calibrate(&points, photo.dimensions(), NO_RANGE_LIMIT).unwrap();
        let src = MipPyramid::new(photo);
        // A slight rotation: canvas pixels fall at arbitrary sub-pixel positions.
        let adjustment = LayerAdjustment { rotation_deg: 7.0, ..LayerAdjustment::default() };
        let layer = MapLayer { src: &src, calibration: &calibration, adjustment };
        let params = RenderParams { pixels_per_meter: 1.0, margin_m: 0.0, max_canvas_dim: 100 };

        let map = render_map(&[layer], &params).unwrap();
        let (w, h) = map.image.dimensions();
        let interior = (w / 4..3 * w / 4).flat_map(|x| (h / 4..3 * h / 4).map(move |y| (x, y)));
        for (x, y) in interior {
            let [r, g, b, a] = map.image.get_pixel(x, y).0;
            assert!(a == 255 && r == g && g == b && (126..=129).contains(&r), "({x},{y}): {r}");
        }
    }

    #[test]
    fn grid_over_transparent_canvas_stays_translucent() {
        let canvas = CanvasTransform::fit(WorldExtent { x_min: -2.0, x_max: 2.0, y_min: -2.0, y_max: 2.0 }, 10.0, 1000);
        let mut image = RgbaImage::new(canvas.width, canvas.height);
        draw_grid_overlay(&mut image, &canvas);
        let (col, _) = canvas.world_to_canvas((1.0, 0.0));
        let on_line = image.get_pixel(col as u32, 5).0;
        assert_eq!(on_line[3], GRID_COLOR.0[3], "grid alpha must not become opaque");
        assert_eq!(&on_line[..3], &GRID_COLOR.0[..3]);
    }

    #[test]
    fn export_grid_coarsens_instead_of_flooding_huge_canvases() {
        // 2000 km wide at 0.004 px/m: a 1 m grid would mean millions of lines.
        let extent = WorldExtent { x_min: -1e6, x_max: 1e6, y_min: -1e6, y_max: 1e6 };
        let canvas = CanvasTransform::fit(extent, 25.0, 8000);
        let (columns, rows) = export_grid_lines(&canvas);
        let max_lines = |pixels: u32| (f64::from(pixels) / EXPORT_GRID_MIN_SPACING_PX) as usize + 1;
        assert!(columns.len() <= max_lines(canvas.width), "{} columns", columns.len());
        assert!(rows.len() <= max_lines(canvas.height), "{} rows", rows.len());
    }

    /// Ground beyond a layer's range must not be painted, even where the
    /// canvas extends past it (margin, or other layers).
    #[test]
    fn layers_are_not_drawn_beyond_their_range() {
        #[rustfmt::skip]
        let h_true = Matrix3::new(
            0.02, 0.0, -6.4,
            0.0, 0.01, -4.0,
            0.0, -0.01, 3.0,
        );
        let points: Vec<PointRecord> = [(100.0, 470.0), (540.0, 470.0), (500.0, 380.0), (140.0, 380.0)]
            .iter()
            .map(|&(u, v)| {
                let (x, y) = transform_point(&h_true, (u, v));
                PointRecord { label: String::new(), pixel_u: u, pixel_v: v, world_x: x, world_y: y }
            })
            .collect();
        let src = MipPyramid::new(RgbaImage::from_pixel(640, 480, Rgba([200, 100, 50, 255])));
        let range = 2.0;
        let calibration = calibrate(&points, src.dimensions(), range).unwrap();
        let layer = MapLayer { src: &src, calibration: &calibration, adjustment: LayerAdjustment::default() };
        let params = RenderParams { pixels_per_meter: 20.0, margin_m: 10.0, max_canvas_dim: 2000 };

        let map = render_map(&[layer], &params).unwrap();
        let allowed = calibration.image_extent;
        let painted_outside = map
            .image
            .enumerate_pixels()
            .filter(|(_, _, px)| px.0[3] > 0)
            .map(|(x, y, _)| map.canvas.canvas_to_world((f64::from(x) + 0.5, f64::from(y) + 0.5)))
            .filter(|&w| !allowed.contains(w))
            .count();
        assert_eq!(painted_outside, 0, "pixels painted beyond the layer's range");
    }

    #[test]
    fn render_map_skips_disabled_layers() {
        let src = MipPyramid::new(RgbaImage::new(4, 4));
        let points: Vec<_> = [(0.0, 0.0), (3.0, 0.0), (3.0, 3.0), (0.0, 3.0)]
            .iter()
            .map(|&(u, v)| PointRecord { label: String::new(), pixel_u: u, pixel_v: v, world_x: u, world_y: v })
            .collect();
        let calibration = calibrate(&points, src.dimensions(), NO_RANGE_LIMIT).unwrap();
        let adjustment = LayerAdjustment { enabled: false, ..LayerAdjustment::default() };
        let layer = MapLayer { src: &src, calibration: &calibration, adjustment };
        let params = RenderParams { pixels_per_meter: 1.0, margin_m: 0.0, max_canvas_dim: 100 };
        assert!(render_map(&[layer], &params).is_none());
    }
}
