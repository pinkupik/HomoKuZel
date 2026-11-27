//! Renders calibrated images onto a metric top-down canvas.
//!
//! Every output pixel is inverse-mapped (canvas -> global world -> layer-local
//! world -> source image) and bilinearly sampled; layers are blended with the
//! "over" operator in tab order. Rendering is parallelised over rows with rayon
//! so the live preview keeps up while points are being dragged.

use image::{Rgba, RgbaImage};
use nalgebra::Matrix3;
use rayon::prelude::*;

use crate::calibration::Calibration;
use crate::geometry::{transform_point, CanvasTransform, WorldExtent};
use crate::project::LayerAdjustment;

/// Canvas size cap for interactive previews (keeps re-rendering responsive).
pub const PREVIEW_MAX_CANVAS_DIM: u32 = 3000;
/// Canvas size cap for exported PNGs.
pub const EXPORT_MAX_CANVAS_DIM: u32 = 8000;

/// Smallest scale a layer adjustment may apply (guards against a degenerate matrix).
const MIN_LAYER_SCALE: f64 = 0.001;

const RGBA_CHANNELS: usize = 4;
const TRANSPARENT: Rgba<u8> = Rgba([0, 0, 0, 0]);

const GRID_SPACING_M: f64 = 1.0;
const GRID_COLOR: Rgba<u8> = Rgba([255, 255, 255, 90]);
const ORIGIN_MARKER_COLOR: Rgba<u8> = Rgba([230, 60, 60, 255]);
const ORIGIN_MARKER_HALF_LEN_PX: i64 = 10;

#[derive(Debug, Clone, Copy)]
pub struct RenderParams {
    pub pixels_per_meter: f64,
    pub margin_m: f64,
    pub max_canvas_dim: u32,
}

/// One calibrated image placed on the shared world canvas.
pub struct MapLayer<'a> {
    pub src: &'a RgbaImage,
    pub calibration: &'a Calibration,
    pub adjustment: LayerAdjustment,
}

pub struct RenderedMap {
    pub image: RgbaImage,
    pub canvas: CanvasTransform,
}

/// World-space bounding box of the whole image, found by projecting its four
/// corners through `h_img_to_world`.
pub fn compute_extent((width, height): (u32, u32), h_img_to_world: &Matrix3<f64>) -> WorldExtent {
    let image_rect = WorldExtent { x_min: 0.0, x_max: width as f64, y_min: 0.0, y_max: height as f64 };
    image_rect.transformed(h_img_to_world)
}

/// Similarity transform (layer-local world -> global world) for a layer's
/// manual alignment: scale and rotate about the centre of `extent`, then offset.
pub fn layer_adjustment_matrix(extent: &WorldExtent, adj: &LayerAdjustment) -> Matrix3<f64> {
    let (xc, yc) = extent.center();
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

/// Precomputed per-layer sampling state for the render loop.
struct LayerSampler<'a> {
    src: &'a RgbaImage,
    canvas_to_img: Matrix3<f64>,
    opacity: f64,
}

/// Renders all enabled layers onto one canvas covering their adjusted extents
/// plus `params.margin_m`. Returns `None` when no layer is enabled.
pub fn render_map(layers: &[MapLayer<'_>], params: &RenderParams) -> Option<RenderedMap> {
    let active: Vec<_> = layers.iter().filter(|l| l.adjustment.enabled).collect();

    let adjustments: Vec<Matrix3<f64>> =
        active.iter().map(|l| layer_adjustment_matrix(&l.calibration.image_extent, &l.adjustment)).collect();

    let content_extent = active
        .iter()
        .zip(&adjustments)
        .map(|(l, m)| l.calibration.image_extent.transformed(m))
        .reduce(|a, b| a.union(&b))?;

    let canvas =
        CanvasTransform::fit(content_extent.expanded(params.margin_m), params.pixels_per_meter, params.max_canvas_dim);
    let canvas_to_world = canvas.canvas_to_world_matrix();

    let samplers: Vec<LayerSampler> = active
        .iter()
        .zip(&adjustments)
        .filter(|(l, _)| l.adjustment.opacity > 0.0)
        .map(|(l, adjustment)| {
            let world_to_local = adjustment.try_inverse().unwrap_or_else(Matrix3::identity);
            LayerSampler {
                src: l.src,
                canvas_to_img: l.calibration.h_world_to_img * world_to_local * canvas_to_world,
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

    Some(RenderedMap { image, canvas })
}

/// Blends every layer's sample at one canvas pixel, back to front.
fn composite_pixel(samplers: &[LayerSampler<'_>], canvas_px: (f64, f64)) -> Rgba<u8> {
    let mut dst = [0.0f64; 3];
    let mut dst_a = 0.0f64;

    for sampler in samplers {
        let (u, v) = transform_point(&sampler.canvas_to_img, canvas_px);
        let Some(color) = bilinear_sample(sampler.src, u, v) else { continue };
        let src_a = f64::from(color.0[3]) / 255.0 * sampler.opacity;
        if src_a <= 0.0 {
            continue;
        }

        let out_a = src_a + dst_a * (1.0 - src_a);
        for (c, d) in dst.iter_mut().enumerate() {
            *d = (f64::from(color.0[c]) * src_a + *d * dst_a * (1.0 - src_a)) / out_a;
        }
        dst_a = out_a;
    }

    if dst_a <= 0.0 {
        return TRANSPARENT;
    }
    let to_u8 = |v: f64| v.round().clamp(0.0, 255.0) as u8;
    Rgba([to_u8(dst[0]), to_u8(dst[1]), to_u8(dst[2]), to_u8(dst_a * 255.0)])
}

/// Bilinear sample at sub-pixel `(u, v)`, or `None` outside the image.
#[inline]
fn bilinear_sample(src: &RgbaImage, u: f64, v: f64) -> Option<Rgba<u8>> {
    let (w, h) = src.dimensions();
    if u < 0.0 || v < 0.0 || u >= w as f64 - 1.0 || v >= h as f64 - 1.0 {
        return None;
    }
    let x0 = u.floor() as u32;
    let y0 = v.floor() as u32;
    let fx = u - x0 as f64;
    let fy = v - y0 as f64;

    let p00 = src.get_pixel(x0, y0).0;
    let p10 = src.get_pixel(x0 + 1, y0).0;
    let p01 = src.get_pixel(x0, y0 + 1).0;
    let p11 = src.get_pixel(x0 + 1, y0 + 1).0;

    let mut out = [0u8; RGBA_CHANNELS];
    for c in 0..RGBA_CHANNELS {
        let top = f64::from(p00[c]) * (1.0 - fx) + f64::from(p10[c]) * fx;
        let bot = f64::from(p01[c]) * (1.0 - fx) + f64::from(p11[c]) * fx;
        out[c] = (top * (1.0 - fy) + bot * fy).round() as u8;
    }
    Some(Rgba(out))
}

/// Bakes a 1 m grid and an origin cross into an exported canvas. Because the
/// canvas is an axis-aligned scale of world space, grid lines fall on whole
/// pixel rows/columns.
pub fn draw_grid_overlay(image: &mut RgbaImage, canvas: &CanvasTransform) {
    let (w, h) = image.dimensions();
    let column_of = |x: f64| canvas.world_to_canvas((x, 0.0)).0.round() as i64;
    let row_of = |y: f64| canvas.world_to_canvas((0.0, y)).1.round() as i64;
    let extent = &canvas.extent;

    for x in grid_lines(extent.x_min, extent.x_max) {
        if let Ok(col) = u32::try_from(column_of(x)) {
            if col < w {
                (0..h).for_each(|row| blend_pixel(image, col, row, GRID_COLOR));
            }
        }
    }
    for y in grid_lines(extent.y_min, extent.y_max) {
        if let Ok(row) = u32::try_from(row_of(y)) {
            if row < h {
                (0..w).for_each(|col| blend_pixel(image, col, row, GRID_COLOR));
            }
        }
    }

    let (ox, oy) = (column_of(0.0), row_of(0.0));
    for d in -ORIGIN_MARKER_HALF_LEN_PX..=ORIGIN_MARKER_HALF_LEN_PX {
        blend_pixel_checked(image, ox + d, oy, ORIGIN_MARKER_COLOR);
        blend_pixel_checked(image, ox, oy + d, ORIGIN_MARKER_COLOR);
    }
}

/// World coordinates of grid lines strictly inside `[min, max)`.
fn grid_lines(min: f64, max: f64) -> impl Iterator<Item = f64> {
    let first = (min / GRID_SPACING_M).ceil() as i64;
    let last = (max / GRID_SPACING_M).ceil() as i64;
    (first..last).map(|i| i as f64 * GRID_SPACING_M)
}

fn blend_pixel_checked(image: &mut RgbaImage, x: i64, y: i64, color: Rgba<u8>) {
    if let (Ok(x), Ok(y)) = (u32::try_from(x), u32::try_from(y)) {
        if x < image.width() && y < image.height() {
            blend_pixel(image, x, y, color);
        }
    }
}

/// Alpha-blends `color` over the pixel and makes the result opaque.
fn blend_pixel(image: &mut RgbaImage, x: u32, y: u32, color: Rgba<u8>) {
    let bg = image.get_pixel(x, y).0;
    let a = f64::from(color.0[3]) / 255.0;
    let mix = |c: usize| (f64::from(color.0[c]) * a + f64::from(bg[c]) * (1.0 - a)).round() as u8;
    image.put_pixel(x, y, Rgba([mix(0), mix(1), mix(2), 255]));
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::calibration::calibrate;
    use crate::project::PointRecord;

    const EPS: f64 = 1e-6;

    fn extent() -> WorldExtent {
        WorldExtent { x_min: 0.0, x_max: 10.0, y_min: 0.0, y_max: 20.0 }
    }

    #[test]
    fn layer_adjustment_identity() {
        let m = layer_adjustment_matrix(&extent(), &LayerAdjustment::default());
        assert!((m - Matrix3::identity()).norm() < EPS);
        assert_eq!(extent().transformed(&m), extent());
    }

    #[test]
    fn layer_adjustment_translation() {
        let adj = LayerAdjustment { offset_x: 5.0, offset_y: -3.0, ..LayerAdjustment::default() };
        let moved = extent().transformed(&layer_adjustment_matrix(&extent(), &adj));
        let expected = WorldExtent { x_min: 5.0, x_max: 15.0, y_min: -3.0, y_max: 17.0 };
        for (a, b) in moved.corners().iter().zip(expected.corners()) {
            assert!((a.0 - b.0).abs() < EPS && (a.1 - b.1).abs() < EPS);
        }
    }

    #[test]
    fn layer_adjustment_rotates_about_extent_center() {
        let adj = LayerAdjustment { rotation_deg: 90.0, ..LayerAdjustment::default() };
        let m = layer_adjustment_matrix(&extent(), &adj);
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
        let calibration = calibrate(&points, src.dimensions()).unwrap();
        let layer = MapLayer { src: &src, calibration: &calibration, adjustment: LayerAdjustment::default() };
        let params = RenderParams { pixels_per_meter: 1.0, margin_m: 0.0, max_canvas_dim: 100 };

        let map = render_map(&[layer], &params).unwrap();
        assert_eq!((map.canvas.width, map.canvas.height), (20, 10));
        // Canvas pixel centres sit half a pixel into the source, so compare a
        // blend of the four neighbours away from the border.
        let px = map.image.get_pixel(5, 5).0;
        assert_eq!(px[3], 255);
        assert!((i32::from(px[0]) - 55).abs() <= 1, "red {}", px[0]);
        assert!((i32::from(px[1]) - 110).abs() <= 1, "green {}", px[1]);
    }

    #[test]
    fn render_map_skips_disabled_layers() {
        let src = RgbaImage::new(4, 4);
        let points: Vec<_> = [(0.0, 0.0), (3.0, 0.0), (3.0, 3.0), (0.0, 3.0)]
            .iter()
            .map(|&(u, v)| PointRecord { label: String::new(), pixel_u: u, pixel_v: v, world_x: u, world_y: v })
            .collect();
        let calibration = calibrate(&points, src.dimensions()).unwrap();
        let adjustment = LayerAdjustment { enabled: false, ..LayerAdjustment::default() };
        let layer = MapLayer { src: &src, calibration: &calibration, adjustment };
        let params = RenderParams { pixels_per_meter: 1.0, margin_m: 0.0, max_canvas_dim: 100 };
        assert!(render_map(&[layer], &params).is_none());
    }
}
