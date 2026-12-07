//! Mip pyramids: a photo stored at successively halved resolutions, so that a
//! renderer shrinking it can read pixels about as large as its own.
//!
//! Point-sampling a full-resolution photo for a canvas pixel that covers many
//! photo pixels picks one of them more or less at random. Fine texture (gravel,
//! tarmac, painted lines) then aliases into noise that changes with every tiny
//! shift of the view or alignment: the preview "shimmers". [`MipPyramid::sample`]
//! instead blends the two levels whose pixel size brackets the canvas pixel's
//! footprint in the photo (trilinear filtering).
//!
//! Level `k` follows the corner convention of the base image, scaled by `2^k`:
//! its pixel `i` covers base coordinates `[i·2^k, (i+1)·2^k)`, so a base
//! coordinate `u` is `u / 2^k` on level `k`.

use image::{Rgba, RgbaImage};
use nalgebra::Matrix2;
use rayon::prelude::*;

const RGBA_CHANNELS: usize = 4;
const COLOR_CHANNELS: usize = 3;
const ALPHA: usize = 3;
/// Each level halves the previous one along both axes.
const LEVEL_SCALE: u32 = 2;

/// A photo and its downscaled copies, finest (the photo itself) first.
pub struct MipPyramid {
    levels: Vec<RgbaImage>,
}

impl MipPyramid {
    /// Builds every level down to a single pixel. Costs about a third of the
    /// photo's memory on top of the photo.
    pub fn new(base: RgbaImage) -> Self {
        let mut levels = vec![base];
        while let Some(next) = levels.last().and_then(downsample) {
            levels.push(next);
        }
        Self { levels }
    }

    /// The full-resolution photo.
    pub fn base(&self) -> &RgbaImage {
        &self.levels[0]
    }

    pub fn dimensions(&self) -> (u32, u32) {
        self.base().dimensions()
    }

    /// The photo's colour at base-image coordinates `(u, v)`, filtered over a
    /// neighbourhood `footprint` base pixels wide (see [`footprint`]), or
    /// `None` outside the photo.
    ///
    /// A footprint of up to one pixel is a plain bilinear sample of the photo,
    /// so magnified and 1:1 renders are unchanged; larger ones blend the two
    /// nearest levels.
    pub fn sample(&self, (u, v): (f64, f64), footprint: f64) -> Option<Rgba<u8>> {
        let (w, h) = self.dimensions();
        if !(0.0..f64::from(w)).contains(&u) || !(0.0..f64::from(h)).contains(&v) {
            return None;
        }
        let coarsest_level = (self.levels.len() - 1) as f64;
        let lod = level_of_detail(footprint).min(coarsest_level);
        let lower = lod.floor() as usize;
        let blend = lod - lod.floor();

        let mut color = self.bilinear_on_level(lower, (u, v));
        if blend > 0.0 {
            let upper = self.bilinear_on_level(lower + 1, (u, v));
            for (c, up) in color.iter_mut().zip(upper) {
                *c += (up - *c) * blend;
            }
        }
        Some(Rgba(color.map(|c| c.round() as u8)))
    }

    fn bilinear_on_level(&self, level: usize, (u, v): (f64, f64)) -> [f64; RGBA_CHANNELS] {
        let scale = 1.0 / f64::from(LEVEL_SCALE).powi(level as i32);
        bilinear(&self.levels[level], u * scale, v * scale)
    }
}

/// How many base-image pixels one destination pixel spans, given the
/// Jacobian of the destination → image mapping (columns: image displacement
/// per destination pixel along x and along y).
///
/// The longer of the two steps is used, so a footprint that is stretched in
/// one direction (oblique views) is filtered enough to never alias, at the
/// price of slight blur along the other direction.
pub fn footprint(jacobian: &Matrix2<f64>) -> f64 {
    jacobian.column(0).norm().max(jacobian.column(1).norm())
}

/// Continuous mip level for a footprint: `log2` of its size, and 0 when the
/// photo is magnified (a destination pixel never needs a level finer than the
/// photo itself).
pub fn level_of_detail(footprint: f64) -> f64 {
    if footprint > 1.0 {
        footprint.log2()
    } else {
        0.0
    }
}

/// The next coarser level: each pixel averages the up to 2×2 pixels it
/// covers. `None` once the image is a single pixel.
///
/// Colour is averaged weighted by alpha (straight alpha is stored), so
/// transparent pixels don't darken their neighbours. A trailing odd row or
/// column becomes pixels averaging only what exists.
fn downsample(src: &RgbaImage) -> Option<RgbaImage> {
    let (w, h) = src.dimensions();
    if w == 1 && h == 1 {
        return None;
    }
    let (out_w, out_h) = (w.div_ceil(LEVEL_SCALE), h.div_ceil(LEVEL_SCALE));
    let mut out = RgbaImage::new(out_w, out_h);
    let row_len = out_w as usize * RGBA_CHANNELS;
    out.par_chunks_mut(row_len).enumerate().for_each(|(oy, row)| {
        let (pixels, _) = row.as_chunks_mut::<RGBA_CHANNELS>();
        let ys = covered(oy as u32, h);
        for (ox, pixel) in pixels.iter_mut().enumerate() {
            let xs = covered(ox as u32, w);
            let sources = ys.clone().flat_map(|y| xs.clone().map(move |x| src.get_pixel(x, y).0));
            *pixel = alpha_weighted_mean(sources);
        }
    });
    Some(out)
}

/// The source indices (along one axis of length `len`) covered by the
/// coarser pixel `index`.
fn covered(index: u32, len: u32) -> std::ops::Range<u32> {
    let start = index * LEVEL_SCALE;
    start..(start + LEVEL_SCALE).min(len)
}

fn alpha_weighted_mean(pixels: impl Iterator<Item = [u8; RGBA_CHANNELS]>) -> [u8; RGBA_CHANNELS] {
    let mut weighted = [0.0f64; COLOR_CHANNELS];
    let (mut alpha_sum, mut count) = (0.0f64, 0.0f64);
    for p in pixels {
        let alpha = f64::from(p[ALPHA]);
        for (acc, c) in weighted.iter_mut().zip(p) {
            *acc += f64::from(c) * alpha;
        }
        alpha_sum += alpha;
        count += 1.0;
    }
    let mut out = [0u8; RGBA_CHANNELS];
    if alpha_sum > 0.0 {
        for (o, acc) in out.iter_mut().zip(weighted) {
            *o = (acc / alpha_sum).round() as u8;
        }
    }
    out[ALPHA] = (alpha_sum / count).round() as u8;
    out
}

/// Bilinear sample at continuous coordinates `(u, v)` (pixel `k` covers
/// `[k, k+1)`, centre `k + 0.5`). Within half a pixel of the border, and
/// beyond it, the nearest edge pixels are used.
#[inline]
fn bilinear(src: &RgbaImage, u: f64, v: f64) -> [f64; RGBA_CHANNELS] {
    let (w, h) = src.dimensions();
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

    std::array::from_fn(|c| {
        let top = f64::from(p00[c]) * (1.0 - fx) + f64::from(p10[c]) * fx;
        let bot = f64::from(p01[c]) * (1.0 - fx) + f64::from(p11[c]) * fx;
        top * (1.0 - fy) + bot * fy
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    const EPS: f64 = 1e-12;
    const BLACK: Rgba<u8> = Rgba([0, 0, 0, 255]);
    const WHITE: Rgba<u8> = Rgba([255, 255, 255, 255]);

    /// Alternating black and white pixels: the worst case for aliasing.
    fn checkerboard(w: u32, h: u32) -> RgbaImage {
        RgbaImage::from_fn(w, h, |x, y| if (x + y) % 2 == 0 { BLACK } else { WHITE })
    }

    #[test]
    fn levels_halve_down_to_one_pixel_rounding_up() {
        let pyramid = MipPyramid::new(RgbaImage::new(5, 3));
        let sizes: Vec<_> = pyramid.levels.iter().map(RgbaImage::dimensions).collect();
        assert_eq!(sizes, [(5, 3), (3, 2), (2, 1), (1, 1)]);
    }

    #[test]
    fn downsampling_averages_covered_pixels() {
        let src = RgbaImage::from_fn(3, 2, |x, y| Rgba([(x * 60 + y * 20) as u8, 10, 200, 255]));
        let level = downsample(&src).unwrap();
        // Full 2x2 block: mean of 0, 60, 20, 80.
        assert_eq!(level.get_pixel(0, 0).0, [40, 10, 200, 255]);
        // Trailing odd column: only (2,0) and (2,1) exist.
        assert_eq!(level.get_pixel(1, 0).0, [130, 10, 200, 255]);
    }

    #[test]
    fn transparent_pixels_do_not_darken_the_average() {
        let src = RgbaImage::from_fn(2, 1, |x, _| if x == 0 { Rgba([0, 0, 0, 0]) } else { Rgba([200, 100, 50, 255]) });
        let level = downsample(&src).unwrap();
        assert_eq!(level.get_pixel(0, 0).0, [200, 100, 50, 128]);
    }

    #[test]
    fn level_of_detail_is_log2_of_minification() {
        assert_eq!(level_of_detail(0.25), 0.0, "magnified: the photo itself");
        assert_eq!(level_of_detail(1.0), 0.0);
        assert!((level_of_detail(2.0) - 1.0).abs() < EPS);
        assert!((level_of_detail(8.0) - 3.0).abs() < EPS);
        assert!((level_of_detail(3.0) - 3f64.log2()).abs() < EPS, "between levels 1 and 2");
    }

    #[test]
    fn footprint_is_the_longer_step_of_the_jacobian() {
        let (sin, cos) = 0.7f64.sin_cos();
        let rotated_and_scaled = Matrix2::new(cos, -sin, sin, cos) * 3.0;
        assert!((footprint(&rotated_and_scaled) - 3.0).abs() < EPS);
        let oblique = Matrix2::new(1.5, 0.0, 0.0, 4.0);
        assert!((footprint(&oblique) - 4.0).abs() < EPS);
    }

    #[test]
    fn unit_footprint_is_a_plain_bilinear_sample() {
        let src = RgbaImage::from_fn(4, 4, |x, y| Rgba([(x * 50) as u8, (y * 60) as u8, 9, 255]));
        let pyramid = MipPyramid::new(src.clone());
        assert_eq!(pyramid.sample((2.5, 1.5), 1.0), Some(*src.get_pixel(2, 1)));
        assert_eq!(pyramid.sample((2.5, 1.5), 0.1), Some(*src.get_pixel(2, 1)));
    }

    #[test]
    fn minified_samples_average_fine_detail_instead_of_picking_one_pixel() {
        let pyramid = MipPyramid::new(checkerboard(16, 16));
        assert!(matches!(pyramid.sample((4.5, 4.5), 1.0), Some(BLACK | WHITE)));
        // Any position, footprint 2 or 4: the checkerboard's mean, not one of its pixels.
        for footprint in [2.0, 4.0] {
            for &(u, v) in &[(4.5, 4.5), (5.0, 4.0), (7.3, 1.9)] {
                let [r, g, b, a] = pyramid.sample((u, v), footprint).unwrap().0;
                assert!((127..=128).contains(&r) && r == g && g == b && a == 255, "{footprint} at {u},{v}: {r}");
            }
        }
    }

    #[test]
    fn huge_footprints_use_the_coarsest_level() {
        let src = RgbaImage::from_fn(6, 3, |x, _| Rgba([(x * 40) as u8, 0, 0, 255]));
        let pyramid = MipPyramid::new(src);
        let coarsest = *pyramid.levels.last().unwrap().get_pixel(0, 0);
        assert_eq!(pyramid.sample((1.0, 1.0), 1e6), Some(coarsest));
    }

    #[test]
    fn samples_outside_the_photo_are_none() {
        let pyramid = MipPyramid::new(RgbaImage::new(4, 3));
        assert!(pyramid.sample((4.0, 1.0), 1.0).is_none());
        assert!(pyramid.sample((1.0, -0.1), 8.0).is_none());
        assert!(pyramid.sample((3.99, 2.99), 8.0).is_some());
    }
}
