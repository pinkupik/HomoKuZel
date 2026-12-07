//! Renders calibrated images onto a metric top-down canvas.
//!
//! Every output pixel is inverse-mapped (canvas -> global world -> layer-local
//! world -> source image) and bilinearly sampled. Where layers overlap, each
//! pixel shows mostly the layer with the finest ground resolution there, and
//! every layer fades out towards the edge of the ground it covers, so seams
//! blend instead of cutting hard. The result does not depend on tab order.
//! Rendering is parallelised over rows with rayon so the live preview keeps up
//! while points are being dragged.

use image::{Rgba, RgbaImage};
use nalgebra::{Matrix2, Matrix3};
use rayon::prelude::*;

use crate::calibration::{visible_ground_outline, Calibration};
use crate::geometry::{
    grid_multiples, grid_step, min_singular_value, transform_point, CanvasTransform, ConvexPolygon, ForwardProjection,
    WorldExtent,
};
use crate::project::{LayerAdjustment, RenderSettings};

/// Canvas size cap for interactive previews (keeps re-rendering responsive).
pub const PREVIEW_MAX_CANVAS_DIM: u32 = 3000;
/// Canvas size cap for exported PNGs.
pub const EXPORT_MAX_CANVAS_DIM: u32 = 8000;

/// Smallest scale a layer adjustment may apply (guards against a degenerate matrix).
const MIN_LAYER_SCALE: f64 = 0.001;

const RGBA_CHANNELS: usize = 4;
const TRANSPARENT: Rgba<u8> = Rgba([0, 0, 0, 0]);

/// Global world metres over which a layer fades out towards the edge of the
/// ground it covers, so where it ends on top of another layer there is no
/// hard seam.
const SEAM_FEATHER_M: f64 = 2.0;
/// Smallest feather: keeps a pixel on the very edge of every layer covering
/// it from going blank.
const MIN_FEATHER: f64 = 1e-6;
/// How decisively the finer of overlapping layers wins: a layer with `r`
/// times the ground resolution of another gets `r^N` times its weight. At 16
/// a 20 % finer layer contributes 95 %, so layers only mix where their
/// resolutions are close, such as where two oblique photos hand over.
const RESOLUTION_PREFERENCE: i32 = 16;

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
    pub src: &'a RgbaImage,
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
    src: &'a RgbaImage,
    /// Canvas pixel -> layer-local world metres (affine).
    canvas_to_local: Matrix3<f64>,
    /// Layer-local ground this layer may paint: the part of `visible_ground`
    /// within this range-limited extent.
    local_extent: WorldExtent,
    /// Outline of the ground the photo shows, in layer-local metres.
    visible_ground: ConvexPolygon,
    local_to_img: ForwardProjection,
    /// Global world metres per layer-local metre (the adjustment's scale).
    local_to_global_scale: f64,
    opacity: f64,
}

/// A canvas pixel that shows ground a layer covers.
struct LayerHit {
    color: Rgba<u8>,
    /// The pixel's position in layer-local metres.
    local: (f64, f64),
}

impl<'a> LayerSampler<'a> {
    fn new(layer: &MapLayer<'a>, canvas_to_world: &Matrix3<f64>) -> Self {
        let world_to_local =
            layer.adjustment_matrix().try_inverse().expect("a similarity with scale >= MIN_LAYER_SCALE is invertible");
        let calibration = layer.calibration;
        Self {
            src: layer.src,
            canvas_to_local: world_to_local * canvas_to_world,
            local_extent: calibration.image_extent,
            visible_ground: ConvexPolygon::new(&visible_ground_outline(
                layer.src.dimensions(),
                &calibration.img_to_world,
            )),
            local_to_img: calibration.world_to_img,
            local_to_global_scale: layer.adjustment.scale.max(MIN_LAYER_SCALE),
            opacity: f64::from(layer.adjustment.opacity.clamp(0.0, 1.0)),
        }
    }

    /// The layer's sample at a canvas pixel, if the pixel shows ground this
    /// layer covers (inside its range, in front of the camera, on the photo).
    fn sample(&self, canvas_px: (f64, f64)) -> Option<LayerHit> {
        let local = transform_point(&self.canvas_to_local, canvas_px);
        if !self.local_extent.contains(local) {
            return None;
        }
        let (u, v) = self.local_to_img.apply(local)?;
        let color = bilinear_sample(self.src, u, v)?;
        Some(LayerHit { color, local })
    }

    /// This layer's claim to `hit` among overlapping layers, from its ground
    /// resolution there (see [`RESOLUTION_PREFERENCE`]). Always positive.
    fn resolution_weight(&self, hit: &LayerHit) -> f64 {
        // Photo pixels per global metre in the direction the photo resolves
        // worst. The hit passed `apply`, so the Jacobian exists.
        let jacobian = self.local_to_img.jacobian(hit.local).unwrap_or_else(Matrix2::zeros);
        let resolution = min_singular_value(&jacobian) / self.local_to_global_scale;
        resolution.powi(RESOLUTION_PREFERENCE).max(f64::MIN_POSITIVE)
    }

    /// How fully the layer shows at `hit`: 1 inside, falling smoothly
    /// towards [`MIN_FEATHER`] over the last [`SEAM_FEATHER_M`] before the
    /// edge of the ground it paints.
    fn feather(&self, hit: &LayerHit) -> f64 {
        let edge_distance_m = self.edge_distance(hit.local) * self.local_to_global_scale;
        smoothstep((edge_distance_m / SEAM_FEATHER_M).clamp(0.0, 1.0)).max(MIN_FEATHER)
    }

    /// Layer-local metres from `local` to the nearest edge of the ground
    /// this layer paints.
    fn edge_distance(&self, local: (f64, f64)) -> f64 {
        self.visible_ground.distance_to_boundary(local).min(self.local_extent.distance_to_boundary(local))
    }
}

/// Cubic ease from 0 to 1 on `[0, 1]` with zero slope at both ends, so the
/// feather has no visible kink where it starts.
fn smoothstep(t: f64) -> f64 {
    t * t * (3.0 - 2.0 * t)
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
        .map(|l| LayerSampler::new(l, &canvas_to_world))
        .collect();

    let mut image = RgbaImage::new(canvas.width, canvas.height);
    let row_len = canvas.width as usize * RGBA_CHANNELS;
    image.par_chunks_mut(row_len).enumerate().for_each(|(cy, row)| {
        let (pixels, _) = row.as_chunks_mut::<RGBA_CHANNELS>();
        let mut overlap = Vec::with_capacity(samplers.len());
        for (cx, pixel) in pixels.iter_mut().enumerate() {
            let canvas_px = (cx as f64 + 0.5, cy as f64 + 0.5);
            *pixel = composite_pixel(&samplers, canvas_px, &mut overlap).0;
        }
    });
    image
}

/// One of several layers covering the pixel being composited.
struct Covering<'s> {
    sampler: &'s LayerSampler<'s>,
    hit: LayerHit,
    resolution_weight: f64,
    feather: f64,
}

impl<'s> Covering<'s> {
    fn new((sampler, hit): (&'s LayerSampler<'s>, LayerHit)) -> Self {
        Self { resolution_weight: sampler.resolution_weight(&hit), feather: sampler.feather(&hit), sampler, hit }
    }
}

/// Composites the layers covering one canvas pixel. Most pixels are covered
/// by at most one layer (every single-photo preview, most of a merged map),
/// which is painted directly; the blend weights are only computed where
/// layers overlap. (A plain loop: chained iterators measured ~30 % slower.)
///
/// `overlap` is scratch space, reused across pixels to avoid allocating.
fn composite_pixel<'s>(
    samplers: &'s [LayerSampler<'s>],
    canvas_px: (f64, f64),
    overlap: &mut Vec<Covering<'s>>,
) -> Rgba<u8> {
    let mut alone = None;
    for (index, sampler) in samplers.iter().enumerate() {
        let Some(hit) = sampler.sample(canvas_px) else {
            continue;
        };
        match alone.take() {
            None => alone = Some((sampler, hit)),
            Some(first) => {
                let rest = samplers[index + 1..].iter().filter_map(|other| Some((other, other.sample(canvas_px)?)));
                overlap.clear();
                overlap.extend([first, (sampler, hit)].into_iter().chain(rest).map(Covering::new));
                return blend_overlap(overlap);
            }
        }
    }
    alone.map_or(TRANSPARENT, |(sampler, hit)| {
        let mut color = Blend::TRANSPARENT;
        color.over(hit.color, sampler.opacity);
        color.to_rgba()
    })
}

/// Blends several layers covering the same pixel.
///
/// The layers are painted with "over" from the coarsest to the finest, each
/// with its alpha scaled by its feather and by its share of the resolution
/// weight painted so far. With opaque, unfeathered layers that is exactly
/// the resolution-weighted average, so the finest layer dominates. Near its
/// edge a layer fades out over whatever lies beneath, and a layer's opacity
/// below 1 lets the layers beneath show through, as the opacity slider
/// promises. The colour is then normalised by what was painted, so feathers
/// never leave holes, and the alpha is the layers' combined coverage. The
/// result does not depend on tab order, except between layers of exactly
/// equal resolution.
fn blend_overlap(overlap: &mut [Covering<'_>]) -> Rgba<u8> {
    overlap.sort_by(|a, b| a.resolution_weight.total_cmp(&b.resolution_weight));
    let mut color = Blend::TRANSPARENT;
    let mut transparency = 1.0;
    let mut weight_so_far = 0.0;
    for layer in overlap.iter() {
        weight_so_far += layer.resolution_weight;
        let share = layer.resolution_weight / weight_so_far;
        let opacity = layer.sampler.opacity;
        color.over(layer.hit.color, opacity * layer.feather * share);
        transparency *= 1.0 - opacity * f64::from(layer.hit.color.0[3]) / 255.0;
    }
    color.with_alpha(1.0 - transparency).to_rgba()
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

    /// The same colour with another alpha; transparent stays transparent.
    fn with_alpha(self, alpha: f64) -> Self {
        if self.alpha <= 0.0 {
            return Self::TRANSPARENT;
        }
        Self { alpha, ..self }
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

/// Bilinear sample at continuous image coordinates `(u, v)`, or `None`
/// outside the image.
///
/// Uses the same convention as clicked points and image extents: pixel `k`
/// covers `[k, k+1)` with its centre at `k + 0.5`. Within half a pixel of the
/// border the nearest edge pixels are used, so the whole image is rendered.
#[inline]
fn bilinear_sample(src: &RgbaImage, u: f64, v: f64) -> Option<Rgba<u8>> {
    let (w, h) = src.dimensions();
    if !(0.0..f64::from(w)).contains(&u) || !(0.0..f64::from(h)).contains(&v) {
        return None;
    }
    // Shift to pixel-centre coordinates, where integer values hit centres.
    let x = (u - 0.5).clamp(0.0, f64::from(w - 1));
    let y = (v - 0.5).clamp(0.0, f64::from(h - 1));
    let (x0, y0) = (x.floor() as u32, y.floor() as u32);
    let (x1, y1) = ((x0 + 1).min(w - 1), (y0 + 1).min(h - 1));
    let (fx, fy) = (x - f64::from(x0), y - f64::from(y0));

    let p00 = src.get_pixel(x0, y0).0;
    let p10 = src.get_pixel(x1, y0).0;
    let p01 = src.get_pixel(x0, y1).0;
    let p11 = src.get_pixel(x1, y1).0;

    let mut out = [0u8; RGBA_CHANNELS];
    for c in 0..RGBA_CHANNELS {
        let top = f64::from(p00[c]) * (1.0 - fx) + f64::from(p10[c]) * fx;
        let bot = f64::from(p01[c]) * (1.0 - fx) + f64::from(p11[c]) * fx;
        out[c] = (top * (1.0 - fy) + bot * fy).round() as u8;
    }
    Some(Rgba(out))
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
        let src = RgbaImage::from_fn(20, 10, |x, y| Rgba([(x * 10) as u8, (y * 20) as u8, 7, 255]));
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
        assert_eq!(map.image.get_pixel(5, 5).0, src.get_pixel(5, 5).0);
        assert_eq!(map.image.get_pixel(19, 9).0, src.get_pixel(19, 9).0);
        assert_eq!(map.image.get_pixel(0, 0).0, src.get_pixel(0, 0).0);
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
        let src = RgbaImage::from_pixel(640, 480, Rgba([200, 100, 50, 255]));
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
        let src = RgbaImage::new(4, 4);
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

    const RED: Rgba<u8> = Rgba([255, 0, 0, 255]);
    const BLUE: Rgba<u8> = Rgba([0, 0, 255, 255]);

    /// A uniform top-down photo of a `size_m` square whose lower-left corner
    /// is at `origin`, with `px_per_m` photo pixels per metre.
    fn top_down_photo(color: Rgba<u8>, origin: (f64, f64), size_m: f64, px_per_m: f64) -> (RgbaImage, Calibration) {
        let size_px = size_m * px_per_m;
        let point = |u: f64, v: f64| PointRecord {
            label: String::new(),
            pixel_u: u,
            pixel_v: v,
            world_x: origin.0 + u / px_per_m,
            world_y: origin.1 + size_m - v / px_per_m,
        };
        let points = [point(0.0, 0.0), point(size_px, 0.0), point(size_px, size_px), point(0.0, size_px)];
        let src = RgbaImage::from_pixel(size_px as u32, size_px as u32, color);
        let calibration = calibrate(&points, src.dimensions(), NO_RANGE_LIMIT).unwrap();
        (src, calibration)
    }

    fn layer<'a>((src, calibration): &'a (RgbaImage, Calibration)) -> MapLayer<'a> {
        MapLayer { src, calibration, adjustment: LayerAdjustment::default() }
    }

    fn pixel_at(map: &RenderedMap, world: (f64, f64)) -> Rgba<u8> {
        let (cx, cy) = map.canvas.world_to_canvas(world);
        *map.image.get_pixel(cx as u32, cy as u32)
    }

    /// The map's colours along the world row `y`, from `x_from` to `x_to`.
    fn row_colors(map: &RenderedMap, y: f64, x_from: f64, x_to: f64) -> Vec<Rgba<u8>> {
        let (c_from, row) = map.canvas.world_to_canvas((x_from, y));
        let (c_to, _) = map.canvas.world_to_canvas((x_to, y));
        (c_from as u32..c_to as u32).map(|col| *map.image.get_pixel(col, row as u32)).collect()
    }

    /// Largest change of the blue channel between neighbouring pixels.
    fn largest_blue_step(colors: &[Rgba<u8>]) -> u8 {
        colors.windows(2).map(|w| w[0].0[2].abs_diff(w[1].0[2])).max().unwrap()
    }

    /// A coarse photo (5 px/m) of 0..40 m and, inside it, a finer one
    /// (10 px/m) of 10..30 m.
    fn coarse_and_fine() -> [(RgbaImage, Calibration); 2] {
        [top_down_photo(RED, (0.0, 0.0), 40.0, 5.0), top_down_photo(BLUE, (10.0, 10.0), 20.0, 10.0)]
    }

    #[test]
    fn finer_layer_wins_where_layers_overlap_whatever_the_tab_order() {
        let [coarse, fine] = coarse_and_fine();
        let params = RenderParams { pixels_per_meter: 4.0, margin_m: 0.0, max_canvas_dim: 1000 };
        let fine_last = render_map(&[layer(&coarse), layer(&fine)], &params).unwrap();
        let fine_first = render_map(&[layer(&fine), layer(&coarse)], &params).unwrap();
        assert_eq!(pixel_at(&fine_last, (20.0, 20.0)), BLUE);
        assert_eq!(pixel_at(&fine_last, (5.0, 5.0)), RED, "only the coarse photo covers this");
        assert!(fine_last.image == fine_first.image, "tab order must not matter");
    }

    #[test]
    fn finer_layer_fades_in_at_its_edge_instead_of_cutting() {
        let [coarse, fine] = coarse_and_fine();
        let params = RenderParams { pixels_per_meter: 20.0, margin_m: 0.0, max_canvas_dim: 2000 };
        let map = render_map(&[layer(&coarse), layer(&fine)], &params).unwrap();
        // Across the fine photo's left edge at x = 10 m.
        let across_edge = row_colors(&map, 20.0, 9.0, 10.0 + SEAM_FEATHER_M + 0.5);
        assert_eq!(across_edge.first(), Some(&RED));
        assert_eq!(across_edge.last(), Some(&BLUE));
        assert!(across_edge.windows(2).all(|w| w[0].0[2] <= w[1].0[2]), "the fade must be monotonic");
        assert!(largest_blue_step(&across_edge) < 64, "hard seam: {across_edge:?}");
        // The fade spans the whole feather width: halfway through, half blue.
        let halfway = pixel_at(&map, (10.0 + SEAM_FEATHER_M / 2.0, 20.0));
        assert!(halfway.0[2].abs_diff(128) < 16, "{halfway:?}");
    }

    #[test]
    fn equal_resolution_layers_cross_fade_across_their_overlap() {
        let left = top_down_photo(RED, (0.0, 0.0), 20.0, 5.0);
        let right = top_down_photo(BLUE, (15.0, 0.0), 20.0, 5.0);
        let params = RenderParams { pixels_per_meter: 20.0, margin_m: 0.0, max_canvas_dim: 2000 };
        let map = render_map(&[layer(&left), layer(&right)], &params).unwrap();
        // The overlap is 15..20 m; its middle is far enough from both edges.
        let middle = pixel_at(&map, (17.5, 10.0));
        assert!(middle.0[0].abs_diff(middle.0[2]) <= 1, "{middle:?} should be an even mix");
        let across_overlap = row_colors(&map, 10.0, 14.0, 21.0);
        assert_eq!((across_overlap.first(), across_overlap.last()), (Some(&RED), Some(&BLUE)));
        assert!(largest_blue_step(&across_overlap) < 64, "hard seam: {across_overlap:?}");
        assert!(across_overlap.iter().all(|c| c.0[3] == 255), "feathering must not leave holes");
    }

    /// Lowering a layer's opacity shows what lies beneath it, even when it
    /// is the preferred layer.
    #[test]
    fn opacity_lets_the_layers_beneath_show_through() {
        let [coarse, fine] = coarse_and_fine();
        let mut translucent = layer(&fine);
        translucent.adjustment.opacity = 0.5;
        let params = RenderParams { pixels_per_meter: 4.0, margin_m: 0.0, max_canvas_dim: 1000 };
        let map = render_map(&[translucent, layer(&coarse)], &params).unwrap();
        let [r, g, b, a] = pixel_at(&map, (20.0, 20.0)).0;
        assert!(r.abs_diff(128) <= 1 && b.abs_diff(128) <= 1 && g == 0, "{:?}", [r, g, b]);
        assert_eq!(a, 255);
    }
}
