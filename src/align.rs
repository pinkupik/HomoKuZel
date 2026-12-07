//! Automatic alignment of the merged map's layers.
//!
//! 1. Every layer is rendered separately onto one shared world grid as a
//!    grayscale image with a validity mask ([`GrayImage`]).
//! 2. Each overlapping pair is registered with a similarity transform,
//!    coarse to fine on an image pyramid: a brute-force shift search by
//!    normalized cross-correlation at the coarsest level the overlap allows,
//!    then Levenberg-Marquardt refinement of all four parameters at every
//!    finer level on intensities
//!    normalized over the overlap, which makes the match insensitive to
//!    exposure differences between photos (the idea behind ECC).
//! 3. The pairwise results are made globally consistent by one linear
//!    least-squares solve: a similarity `[a -b; b a] x + t` is linear in
//!    `(a, b, tx, ty)`, so "layer j's correction = layer i's correction after
//!    the measured pair transform" is a linear equation per sample point.
//!    One anchor layer stays fixed.

use image::RgbaImage;
use nalgebra::{DMatrix, DVector, Matrix3, Matrix4, Vector4};
use rayon::prelude::*;

use crate::geometry::{transform_point, CanvasTransform, WorldExtent};
use crate::progress::{Cancelled, Progress};
use crate::project::LayerAdjustment;
use crate::warp::{self, MapLayer, RenderParams};

/// Progress stages: rendering the layers, then registering the pairs.
const PREPARE_STAGE: &str = "Preparing layers";
const MATCH_STAGE: &str = "Matching overlapping photos";

/// Working resolution cap for registration (finest pyramid level).
pub const ALIGN_MAX_CANVAS_DIM: u32 = 1536;
/// The coarsest pyramid level is the last one at least this large.
const COARSEST_MIN_DIM: usize = 64;
/// Shifts up to this far are found by the coarse search.
const SEARCH_RADIUS_M: f64 = 4.0;
/// Pairs correlating worse than this after refinement are not trusted.
pub const MIN_CORRELATION: f64 = 0.35;
/// Pairs overlapping in fewer finest-level pixels than this are skipped:
/// too small a patch to trust a match on.
const MIN_OVERLAP_PX: usize = 2_000;
/// Roughly this many samples per evaluation.
const TARGET_SAMPLES: usize = 40_000;
/// Fewer usable samples than this and an estimate is not trusted.
const MIN_SAMPLES: usize = 200;
/// A pyramid level is only used for a pair that overlaps in at least this
/// many of its pixels, so its estimates keep enough samples even when a
/// trial shift moves part of the overlap away.
const MIN_LEVEL_OVERLAP_PX: usize = 4 * MIN_SAMPLES;
const _: () = assert!(MIN_OVERLAP_PX >= MIN_LEVEL_OVERLAP_PX, "the finest level must always be usable");
/// In the coarse search, a shift only competes if it has at least this
/// fraction of the best-supported shift's samples: a sliver of overlap at
/// the edge of the search can correlate highly by chance. Low enough that
/// the true shift still competes when it leaves only about a quarter of the
/// best-supported shift's overlap.
const MIN_COARSE_SUPPORT: f64 = 0.25;
const MAX_ITERATIONS: usize = 30;
/// Stop iterating once the update moves the warp by less than this (pixels).
const CONVERGED_SHIFT_PX: f64 = 1e-3;
/// Levenberg-Marquardt damping: start nearly Gauss-Newton, multiply by the
/// factor after a step that didn't improve the match (divide after one that
/// did), and give up on improving once it exceeds the maximum.
const INITIAL_DAMPING: f64 = 1e-3;
const DAMPING_FACTOR: f64 = 10.0;
const MAX_DAMPING: f64 = 1e6;
/// A registered pair implying more than this relative scale change or
/// rotation is a false match: calibrations are assumed roughly right.
const MAX_SCALE_CHANGE: f64 = 0.1;
const MAX_ROTATION_DEG: f64 = 10.0;
/// After the global solve, a pair disagreeing with the others by more than
/// this (RMS over its overlap, in finest-level pixels) is a false match.
const MAX_CONSTRAINT_RESIDUAL_PX: f64 = 3.0;
/// Singular values below this fraction of the largest are treated as zero
/// in the global least-squares solve.
const SINGULAR_VALUE_TOLERANCE: f64 = 1e-12;
/// Only fully opaque pixels count as inside a layer (its edges are
/// blended with transparency and would bias the match).
const OPAQUE_ALPHA: u8 = u8::MAX;
/// Rec. 601 luma weights.
const LUMA: [f32; 3] = [0.299, 0.587, 0.114];

/// `x' = [a -b; b a] x + t`: rotation, uniform scale and shift.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Similarity {
    pub a: f64,
    pub b: f64,
    pub tx: f64,
    pub ty: f64,
}

impl Similarity {
    pub const IDENTITY: Self = Self { a: 1.0, b: 0.0, tx: 0.0, ty: 0.0 };

    pub fn translation(tx: f64, ty: f64) -> Self {
        Self { tx, ty, ..Self::IDENTITY }
    }

    pub fn apply(&self, (x, y): (f64, f64)) -> (f64, f64) {
        (self.a * x - self.b * y + self.tx, self.b * x + self.a * y + self.ty)
    }

    pub fn to_matrix(self) -> Matrix3<f64> {
        #[rustfmt::skip]
        let m = Matrix3::new(
            self.a, -self.b, self.tx,
            self.b, self.a, self.ty,
            0.0, 0.0, 1.0,
        );
        m
    }

    /// The similarity part of an affine matrix (its first column fixes
    /// rotation and scale; the matrix is assumed to be a similarity).
    pub fn from_matrix(m: &Matrix3<f64>) -> Self {
        Self { a: m[(0, 0)], b: m[(1, 0)], tx: m[(0, 2)], ty: m[(1, 2)] }
    }

    pub fn scale(&self) -> f64 {
        self.a.hypot(self.b)
    }

    pub fn rotation_deg(&self) -> f64 {
        self.b.atan2(self.a).to_degrees()
    }

    /// The same mapping on a grid `factor` times finer.
    fn rescaled(&self, factor: f64) -> Self {
        Self { tx: self.tx * factor, ty: self.ty * factor, ..*self }
    }
}

/// Grayscale image with a per-pixel validity mask. Pixel `k` spans
/// `[k, k+1)`; its centre is at `k + 0.5`.
#[derive(Debug, Clone)]
pub struct GrayImage {
    width: usize,
    height: usize,
    values: Vec<f32>,
    valid: Vec<bool>,
}

impl GrayImage {
    pub fn from_rgba(image: &RgbaImage) -> Self {
        let (width, height) = (image.width() as usize, image.height() as usize);
        let values = image
            .pixels()
            .map(|p| LUMA[0] * f32::from(p.0[0]) + LUMA[1] * f32::from(p.0[1]) + LUMA[2] * f32::from(p.0[2]))
            .collect();
        let valid = image.pixels().map(|p| p.0[3] == OPAQUE_ALPHA).collect();
        Self { width, height, values, valid }
    }

    fn index(&self, x: usize, y: usize) -> usize {
        y * self.width + x
    }

    /// Bilinear sample at continuous coordinates; `None` unless all four
    /// neighbouring pixels are valid.
    fn sample(&self, x: f64, y: f64) -> Option<f32> {
        let (fx, fy) = (x - 0.5, y - 0.5);
        if fx < 0.0 || fy < 0.0 {
            return None;
        }
        let (x0, y0) = (fx.floor() as usize, fy.floor() as usize);
        if x0 + 1 >= self.width || y0 + 1 >= self.height {
            return None;
        }
        let corners = [self.index(x0, y0), self.index(x0 + 1, y0), self.index(x0, y0 + 1), self.index(x0 + 1, y0 + 1)];
        if !corners.iter().all(|&i| self.valid[i]) {
            return None;
        }
        let (tx, ty) = ((fx - x0 as f64) as f32, (fy - y0 as f64) as f32);
        let [v00, v10, v01, v11] = corners.map(|i| self.values[i]);
        let top = v00 + (v10 - v00) * tx;
        let bottom = v01 + (v11 - v01) * tx;
        Some(top + (bottom - top) * ty)
    }

    /// Value and central-difference gradient at continuous coordinates.
    fn sample_with_gradient(&self, x: f64, y: f64) -> Option<(f32, f32, f32)> {
        let value = self.sample(x, y)?;
        let gx = (self.sample(x + 1.0, y)? - self.sample(x - 1.0, y)?) * 0.5;
        let gy = (self.sample(x, y + 1.0)? - self.sample(x, y - 1.0)?) * 0.5;
        Some((value, gx, gy))
    }

    /// Half resolution: each output pixel averages a 2x2 block (all of which
    /// must be valid).
    fn downsampled(&self) -> Self {
        let (width, height) = (self.width / 2, self.height / 2);
        let mut values = Vec::with_capacity(width * height);
        let mut valid = Vec::with_capacity(width * height);
        for y in 0..height {
            for x in 0..width {
                let block = [
                    self.index(2 * x, 2 * y),
                    self.index(2 * x + 1, 2 * y),
                    self.index(2 * x, 2 * y + 1),
                    self.index(2 * x + 1, 2 * y + 1),
                ];
                valid.push(block.iter().all(|&i| self.valid[i]));
                values.push(block.iter().map(|&i| self.values[i]).sum::<f32>() / 4.0);
            }
        }
        Self { width, height, values, valid }
    }

    /// Finest level first, halving until a side would drop below
    /// [`COARSEST_MIN_DIM`].
    fn pyramid(&self) -> Vec<Self> {
        let mut levels = vec![self.clone()];
        while let Some(last) = levels.last() {
            if last.width.min(last.height) / 2 < COARSEST_MIN_DIM {
                break;
            }
            let next = last.downsampled();
            levels.push(next);
        }
        levels
    }

    /// Pixels valid in both images (same size required).
    fn overlap_with(&self, other: &Self) -> usize {
        debug_assert_eq!((self.width, self.height), (other.width, other.height));
        self.valid.iter().zip(&other.valid).filter(|(a, b)| **a && **b).count()
    }

    /// Bounding box (pixel centres) of the valid pixels.
    fn valid_bounds(&self) -> Option<PixelBox> {
        self.bounds_where(|i| self.valid[i])
    }

    /// Bounding box (pixel centres) of the pixels valid in both images.
    fn overlap_bounds(&self, other: &Self) -> Option<PixelBox> {
        debug_assert_eq!((self.width, self.height), (other.width, other.height));
        self.bounds_where(|i| self.valid[i] && other.valid[i])
    }

    /// Bounding box (pixel centres) of the pixels whose index satisfies
    /// `include`.
    fn bounds_where(&self, include: impl Fn(usize) -> bool) -> Option<PixelBox> {
        let mut bounds: Option<PixelBox> = None;
        for y in 0..self.height {
            let row = self.index(0, y)..self.index(0, y) + self.width;
            let Some(first) = row.clone().position(&include) else { continue };
            let last = row.clone().rposition(&include).expect("the row has an included pixel");
            let (y, first, last) = (y as f64 + 0.5, first as f64 + 0.5, last as f64 + 0.5);
            bounds = Some(match bounds {
                None => PixelBox { min: (first, y), max: (last, y) },
                Some(b) => PixelBox { min: (b.min.0.min(first), b.min.1), max: (b.max.0.max(last), y) },
            });
        }
        bounds
    }
}

/// Axis-aligned box in canvas pixel coordinates.
#[derive(Debug, Clone, Copy, PartialEq)]
struct PixelBox {
    min: (f64, f64),
    max: (f64, f64),
}

impl PixelBox {
    fn center(&self) -> (f64, f64) {
        ((self.min.0 + self.max.0) / 2.0, (self.min.1 + self.max.1) / 2.0)
    }

    fn intersection(&self, other: &Self) -> Option<Self> {
        let min = (self.min.0.max(other.min.0), self.min.1.max(other.min.1));
        let max = (self.max.0.min(other.max.0), self.max.1.min(other.max.1));
        (min.0 <= max.0 && min.1 <= max.1).then_some(Self { min, max })
    }

    /// Bounding box of this box mapped through `m`.
    fn mapped(&self, m: &Matrix3<f64>) -> Self {
        let corners = [self.min, (self.max.0, self.min.1), self.max, (self.min.0, self.max.1)];
        let mapped = corners.map(|p| transform_point(m, p));
        let fold = |pick: fn(&(f64, f64)) -> f64, f: fn(f64, f64) -> f64| mapped.iter().map(pick).reduce(f).unwrap();
        Self {
            min: (fold(|p| p.0, f64::min), fold(|p| p.1, f64::min)),
            max: (fold(|p| p.0, f64::max), fold(|p| p.1, f64::max)),
        }
    }

    fn to_world(self, canvas: &CanvasTransform) -> Option<WorldExtent> {
        WorldExtent::from_points([self.min, self.max].map(|p| canvas.canvas_to_world(p)))
    }
}

/// One registration sample: reference intensity, moving intensity at the
/// warped position, the moving image's gradient there, and the position.
struct Sample {
    reference: f64,
    moving: f64,
    gradient: (f64, f64),
    position: (f64, f64),
}

/// Mean and standard deviation.
fn stats(values: impl Iterator<Item = f64> + Clone) -> (f64, f64) {
    let n = values.clone().count() as f64;
    let mean = values.clone().sum::<f64>() / n;
    let variance = values.map(|v| (v - mean).powi(2)).sum::<f64>() / n;
    (mean, variance.sqrt())
}

/// Sampling stride giving about [`TARGET_SAMPLES`] samples over an overlap
/// of `overlap_px` pixels.
fn sample_stride(overlap_px: usize) -> usize {
    ((overlap_px as f64 / TARGET_SAMPLES as f64).sqrt().ceil() as usize).max(1)
}

/// Indices `k` (multiples of `stride`, so the grid doesn't depend on the
/// range) whose pixel centre `k + 0.5` lies in `[min_center, max_center]`.
fn grid_indices(min_center: f64, max_center: f64, stride: usize) -> impl Iterator<Item = usize> + Clone {
    let first = ((min_center - 0.5).ceil().max(0.0) as usize).div_ceil(stride) * stride;
    let end = ((max_center - 0.5).floor() + 1.0).max(0.0) as usize;
    (first..end.max(first)).step_by(stride)
}

/// Sample positions on a regular sub-grid of the reference's valid pixels
/// inside `region`.
fn sample_positions(reference: &GrayImage, stride: usize, region: PixelBox) -> impl Iterator<Item = (f64, f64)> + '_ {
    let columns = grid_indices(region.min.0, region.max.0, stride);
    grid_indices(region.min.1, region.max.1, stride).flat_map(move |y| {
        columns
            .clone()
            .filter(move |&x| reference.valid[reference.index(x, y)])
            .map(move |x| (x as f64 + 0.5, y as f64 + 0.5))
    })
}

/// One level of one pair: the two images, the sampling stride for their
/// overlap, and the bounds of each image's valid pixels.
struct LevelPair<'a> {
    reference: &'a GrayImage,
    moving: &'a GrayImage,
    stride: usize,
    reference_bounds: Option<PixelBox>,
    moving_bounds: Option<PixelBox>,
}

impl<'a> LevelPair<'a> {
    fn new(reference: &'a GrayImage, moving: &'a GrayImage) -> Self {
        Self {
            reference,
            moving,
            stride: sample_stride(reference.overlap_with(moving)),
            reference_bounds: reference.valid_bounds(),
            moving_bounds: moving.valid_bounds(),
        }
    }

    /// Where samples can exist under `warp`: reference pixels that `warp`
    /// maps into the moving image's valid bounds. Walking only this keeps
    /// the cost proportional to the overlap, not to the layers' size.
    fn sampling_region(&self, warp: &Similarity) -> Option<PixelBox> {
        let to_reference = warp.to_matrix().try_inverse()?;
        self.moving_bounds?.mapped(&to_reference).intersection(&self.reference_bounds?)
    }

    fn samples(&self, warp: &Similarity, with_gradient: bool) -> Vec<Sample> {
        let Some(region) = self.sampling_region(warp) else { return Vec::new() };
        sample_positions(self.reference, self.stride, region)
            .filter_map(|position| {
                let r = self.reference.sample(position.0, position.1)?;
                let (x, y) = warp.apply(position);
                let (m, gx, gy) = if with_gradient {
                    self.moving.sample_with_gradient(x, y)?
                } else {
                    (self.moving.sample(x, y)?, 0.0, 0.0)
                };
                Some(Sample {
                    reference: f64::from(r),
                    moving: f64::from(m),
                    gradient: (f64::from(gx), f64::from(gy)),
                    position,
                })
            })
            .collect()
    }

    fn correlation(&self, warp: &Similarity) -> Option<f64> {
        correlation(&self.samples(warp, false))
    }
}

/// Mean and standard deviation of the reference and the moving intensities,
/// or `None` if either is (nearly) constant: nothing to match on.
fn intensity_stats(samples: &[Sample]) -> Option<((f64, f64), (f64, f64))> {
    let reference = stats(samples.iter().map(|s| s.reference));
    let moving = stats(samples.iter().map(|s| s.moving));
    (reference.1 > f64::EPSILON && moving.1 > f64::EPSILON).then_some((reference, moving))
}

/// Zero-normalized cross-correlation of the samples, in [-1, 1].
fn correlation(samples: &[Sample]) -> Option<f64> {
    if samples.len() < MIN_SAMPLES {
        return None;
    }
    let ((mr, sr), (mm, sm)) = intensity_stats(samples)?;
    let covariance = samples.iter().map(|s| (s.reference - mr) * (s.moving - mm)).sum::<f64>() / samples.len() as f64;
    Some(covariance / (sr * sm))
}

/// Best integer shift within `radius` pixels, by normalized correlation,
/// among the shifts that keep enough of the overlap (see
/// [`MIN_COARSE_SUPPORT`]).
fn coarse_shift(level: &LevelPair<'_>, radius: i64) -> Option<Similarity> {
    let shifts: Vec<(i64, i64)> =
        (-radius..=radius).flat_map(|dy| (-radius..=radius).map(move |dx| (dx, dy))).collect();
    let scored: Vec<(f64, usize, Similarity)> = shifts
        .par_iter()
        .filter_map(|&(dx, dy)| {
            let warp = Similarity::translation(dx as f64, dy as f64);
            let samples = level.samples(&warp, false);
            correlation(&samples).map(|ncc| (ncc, samples.len(), warp))
        })
        .collect();
    let best_support = scored.iter().map(|&(_, support, _)| support).max()?;
    let min_support = best_support as f64 * MIN_COARSE_SUPPORT;
    scored
        .into_iter()
        .filter(|&(_, support, _)| support as f64 >= min_support)
        .max_by(|a, b| a.0.total_cmp(&b.0))
        .map(|(_, _, warp)| warp)
}

/// Gauss-Newton normal equations for the similarity's centred parameters
/// `(a, b, tx, ty)` on zero-mean, unit-variance intensities.
fn normal_equations(samples: &[Sample], center: (f64, f64), scale: f64) -> Option<(Matrix4<f64>, Vector4<f64>)> {
    if samples.len() < MIN_SAMPLES {
        return None;
    }
    let ((mr, sr), (mm, sm)) = intensity_stats(samples)?;
    let mut hessian = Matrix4::<f64>::zeros();
    let mut gradient = Vector4::<f64>::zeros();
    for s in samples {
        let error = (s.reference - mr) / sr - (s.moving - mm) / sm;
        let (gx, gy) = (s.gradient.0 / sm, s.gradient.1 / sm);
        let (x, y) = ((s.position.0 - center.0) / scale, (s.position.1 - center.1) / scale);
        // d warp / d(a, b, tx, ty), with a and b acting about the centre.
        let jacobian = Vector4::new(gx * x + gy * y, -gx * y + gy * x, gx, gy);
        hessian += jacobian * jacobian.transpose();
        gradient += jacobian * error;
    }
    Some((hessian, gradient))
}

/// Indices of [`normal_equations`]' parameters.
const PARAM_A: usize = 0;
const PARAM_B: usize = 1;
const PARAM_TX: usize = 2;
const PARAM_TY: usize = 3;

/// Applies a step in the centred parametrization W(x) = S (x - c) + W(c).
fn stepped(warp: &Similarity, step: &Vector4<f64>, center: (f64, f64), scale: f64) -> Similarity {
    let pivot = warp.apply(center);
    let a = warp.a + step[PARAM_A] / scale;
    let b = warp.b + step[PARAM_B] / scale;
    let pivot = (pivot.0 + step[PARAM_TX], pivot.1 + step[PARAM_TY]);
    Similarity { a, b, tx: pivot.0 - (a * center.0 - b * center.1), ty: pivot.1 - (b * center.0 + a * center.1) }
}

/// How far a step moves the warp, in pixels (rotation and scale measured
/// at the centred scale's distance from the centre).
fn step_size(step: &Vector4<f64>) -> f64 {
    step[PARAM_TX].hypot(step[PARAM_TY]) + step[PARAM_A].hypot(step[PARAM_B])
}

/// Levenberg-Marquardt refinement of `warp` (reference pixel -> moving
/// pixel): a step is only taken if it raises the correlation, so the
/// result never ends up worse than the start.
fn refine(level: &LevelPair<'_>, warp: Similarity) -> Option<PairFit> {
    let (width, height) = (level.reference.width as f64, level.reference.height as f64);
    let center = (width / 2.0, height / 2.0);
    // Positions enter the Jacobian relative to the centre and divided by
    // this, so all four parameters have comparable magnitude.
    let scale = (width.max(height) / 2.0).max(1.0);

    let mut fit = PairFit { warp, correlation: level.correlation(&warp)? };
    let mut damping = INITIAL_DAMPING;
    for _ in 0..MAX_ITERATIONS {
        let (hessian, gradient) = normal_equations(&level.samples(&fit.warp, true), center, scale)?;
        let improved = loop {
            let damped = hessian + Matrix4::from_diagonal(&hessian.diagonal()) * damping;
            let Some(step) = damped.try_inverse().map(|inverse| inverse * gradient) else { break None };
            if step_size(&step) < CONVERGED_SHIFT_PX {
                break None;
            }
            let candidate = stepped(&fit.warp, &step, center, scale);
            match level.correlation(&candidate) {
                Some(correlation) if correlation > fit.correlation => {
                    damping = (damping / DAMPING_FACTOR).max(f64::EPSILON);
                    break Some(PairFit { warp: candidate, correlation });
                }
                _ if damping < MAX_DAMPING => damping *= DAMPING_FACTOR,
                _ => break None,
            }
        };
        match improved {
            Some(better) => fit = better,
            None => break,
        }
    }
    Some(fit)
}

/// Number of pyramid levels (finest first) on which the pair overlaps
/// enough to estimate on; the overlap shrinks fourfold per level.
fn usable_levels(reference: &[GrayImage], moving: &[GrayImage]) -> usize {
    reference.iter().zip(moving).take_while(|(r, m)| r.overlap_with(m) >= MIN_LEVEL_OVERLAP_PX).count()
}

/// A false match: a scale or rotation change beyond what roughly right
/// calibrations allow, or a shift (at the overlap's centre) beyond what the
/// coarse search could have found.
fn is_plausible(warp: &Similarity, overlap_center: (f64, f64), max_shift_px: f64) -> bool {
    let moved = warp.apply(overlap_center);
    let shift = (moved.0 - overlap_center.0).hypot(moved.1 - overlap_center.1);
    (warp.scale() - 1.0).abs() <= MAX_SCALE_CHANGE
        && warp.rotation_deg().abs() <= MAX_ROTATION_DEG
        && shift <= max_shift_px
}

/// A registered pair: `warp` maps reference pixels to the moving image's
/// pixels on the finest level.
#[derive(Debug, Clone, Copy)]
pub struct PairFit {
    pub warp: Similarity,
    pub correlation: f64,
}

/// Why [`register_pair`] found no fit.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Rejection {
    /// Too little texture, or overlap left after shifting, to match on.
    NoTexture,
    /// The best fit implies a scale, rotation or shift that roughly right
    /// calibrations rule out: a false match.
    Implausible,
}

/// Registers `moving` onto `reference`, given as pyramids (finest level
/// first) on the same grid.
pub fn register_pair(
    reference: &[GrayImage],
    moving: &[GrayImage],
    search_radius_px: f64,
) -> Result<PairFit, Rejection> {
    let coarsest = usable_levels(reference, moving).checked_sub(1).ok_or(Rejection::NoTexture)?;
    let fit = estimate_pair(reference, moving, coarsest, search_radius_px).ok_or(Rejection::NoTexture)?;
    let max_shift_px = coarse_reach_px(search_radius_px, coarsest);
    let center = reference[0].overlap_bounds(&moving[0]).ok_or(Rejection::NoTexture)?.center();
    if is_plausible(&fit.warp, center, max_shift_px) {
        Ok(fit)
    } else {
        Err(Rejection::Implausible)
    }
}

/// Coarse search radius (whole pixels of level `coarsest`) for a radius in
/// finest-level pixels.
fn coarse_radius(search_radius_px: f64, coarsest: usize) -> f64 {
    (search_radius_px / level_cell_px(coarsest)).ceil()
}

/// Size of one pixel of pyramid level `level`, in finest-level pixels.
fn level_cell_px(level: usize) -> f64 {
    f64::powi(2.0, level as i32)
}

/// How far (finest-level pixels) a fit can legitimately be shifted: the
/// coarse search's radius plus up to one coarse cell of refinement.
fn coarse_reach_px(search_radius_px: f64, coarsest: usize) -> f64 {
    (coarse_radius(search_radius_px, coarsest) + 1.0) * level_cell_px(coarsest)
}

/// Coarse shift search on level `coarsest`, then refinement on every finer
/// level.
fn estimate_pair(
    reference: &[GrayImage],
    moving: &[GrayImage],
    coarsest: usize,
    search_radius_px: f64,
) -> Option<PairFit> {
    let radius = coarse_radius(search_radius_px, coarsest) as i64;
    let mut warp = coarse_shift(&LevelPair::new(&reference[coarsest], &moving[coarsest]), radius)?;
    let mut fit = None;
    for level in (0..=coarsest).rev() {
        if level != coarsest {
            warp = warp.rescaled(2.0);
        }
        let refined = refine(&LevelPair::new(&reference[level], &moving[level]), warp)?;
        warp = refined.warp;
        fit = Some(refined);
    }
    fit
}

/// A measured relation between two layers: moving `moving` by `correction`
/// (global world metres) lines it up with `reference`.
#[derive(Debug, Clone)]
pub struct PairConstraint {
    pub reference: usize,
    pub moving: usize,
    pub correction: Matrix3<f64>,
    /// World points in the overlap where the relation is enforced.
    pub points: Vec<(f64, f64)>,
    pub weight: f64,
}

/// Per-layer world corrections making all constraints agree as well as
/// possible, with `anchor` fixed. Layers not connected to the anchor by
/// constraints get `None`.
pub fn solve_corrections(layers: usize, anchor: usize, constraints: &[PairConstraint]) -> Vec<Option<Matrix3<f64>>> {
    let connected = connected_to(layers, anchor, constraints);
    // Column block per connected, non-anchor layer.
    let mut column = vec![None; layers];
    let mut unknowns = 0;
    for layer in (0..layers).filter(|&l| connected[l] && l != anchor) {
        column[layer] = Some(unknowns);
        unknowns += 4;
    }
    let mut results: Vec<Option<Matrix3<f64>>> = vec![None; layers];
    results[anchor] = Some(Matrix3::identity());
    if unknowns == 0 {
        return results;
    }

    let rows: usize = constraints.iter().filter(|c| connected[c.reference]).map(|c| 2 * c.points.len()).sum();
    let mut a = DMatrix::<f64>::zeros(rows, unknowns);
    let mut rhs = DVector::<f64>::zeros(rows);
    let mut row = 0;
    for c in constraints.iter().filter(|c| connected[c.reference]) {
        let w = c.weight.sqrt();
        for &p in &c.points {
            // X_moving(p) - X_reference(correction(p)) = 0, both linear in
            // their (a, b, tx, ty); the anchor's X is the identity.
            let q = transform_point(&c.correction, p);
            add_similarity_terms(&mut a, &mut rhs, row, column[c.moving], p, w, c.moving == anchor);
            add_similarity_terms(&mut a, &mut rhs, row, column[c.reference], q, -w, c.reference == anchor);
            row += 2;
        }
    }
    let svd = a.svd(true, true);
    let tolerance = svd.singular_values.max() * SINGULAR_VALUE_TOLERANCE;
    // Fails only without U and V, or for a negative tolerance (a NaN one,
    // from non-finite input, passes and yields non-finite results).
    let solution = svd.solve(&rhs, tolerance).expect("U and V computed, tolerance not negative");
    for layer in 0..layers {
        if let Some(col) = column[layer] {
            let s = Similarity { a: solution[col], b: solution[col + 1], tx: solution[col + 2], ty: solution[col + 3] };
            // A non-finite correction would wreck the layer: leave it alone.
            results[layer] = Some(s.to_matrix()).filter(|m| m.iter().all(|v| v.is_finite()));
        }
    }
    results
}

/// RMS disagreement (metres) between a constraint and the corrections:
/// how far apart `X_moving(p)` and `X_reference(correction(p))` end up over
/// its points. `None` if either layer has no correction.
fn constraint_residual(constraint: &PairConstraint, corrections: &[Option<Matrix3<f64>>]) -> Option<f64> {
    let moving = corrections[constraint.moving]?;
    let reference = corrections[constraint.reference]?;
    let squared: f64 = constraint
        .points
        .iter()
        .map(|&p| {
            let (mx, my) = transform_point(&moving, p);
            let (rx, ry) = transform_point(&reference, transform_point(&constraint.correction, p));
            (mx - rx).powi(2) + (my - ry).powi(2)
        })
        .sum();
    Some((squared / constraint.points.len().max(1) as f64).sqrt())
}

/// [`solve_corrections`], dropping false matches: while the constraint that
/// disagrees most with the solution exceeds `max_residual_m`, it is removed
/// and the rest re-solved. Only redundant constraints (closing a loop) can
/// disagree, so this never disconnects a layer that a lone pair ties in.
/// Within a single loop the misfit is shared, the lower-weighted pairs
/// taking more of it; pairs in several loops are outvoted by the others.
/// Returns the corrections and the dropped constraints.
pub fn solve_consistent(
    layers: usize,
    anchor: usize,
    mut constraints: Vec<PairConstraint>,
    max_residual_m: f64,
) -> (Vec<Option<Matrix3<f64>>>, Vec<PairConstraint>) {
    let mut dropped = Vec::new();
    loop {
        let corrections = solve_corrections(layers, anchor, &constraints);
        let worst = constraints
            .iter()
            .enumerate()
            .filter_map(|(k, c)| Some((k, constraint_residual(c, &corrections)?)))
            .max_by(|a, b| a.1.total_cmp(&b.1));
        match worst {
            Some((k, residual)) if residual > max_residual_m => dropped.push(constraints.swap_remove(k)),
            _ => return (corrections, dropped),
        }
    }
}

/// Adds `sign * X(point)` for one layer to rows `row` (x) and `row + 1` (y):
/// as unknowns, or (for the fixed anchor) as known values moved to the RHS.
fn add_similarity_terms(
    a: &mut DMatrix<f64>,
    rhs: &mut DVector<f64>,
    row: usize,
    column: Option<usize>,
    (x, y): (f64, f64),
    sign: f64,
    is_anchor: bool,
) {
    if is_anchor {
        rhs[row] -= sign * x;
        rhs[row + 1] -= sign * y;
    } else if let Some(c) = column {
        // x' = a x - b y + tx ; y' = b x + a y + ty
        a[(row, c)] += sign * x;
        a[(row, c + 1)] -= sign * y;
        a[(row, c + 2)] += sign;
        a[(row + 1, c)] += sign * y;
        a[(row + 1, c + 1)] += sign * x;
        a[(row + 1, c + 3)] += sign;
    }
}

fn connected_to(layers: usize, anchor: usize, constraints: &[PairConstraint]) -> Vec<bool> {
    let mut connected = vec![false; layers];
    connected[anchor] = true;
    let mut changed = true;
    while changed {
        changed = false;
        for c in constraints {
            if connected[c.reference] != connected[c.moving] {
                connected[c.reference] = true;
                connected[c.moving] = true;
                changed = true;
            }
        }
    }
    connected
}

/// Renders each layer separately onto the layers' common canvas (at most
/// [`ALIGN_MAX_CANVAS_DIM`] pixels) so they can be compared pixel for pixel.
/// Layers are rendered at full opacity regardless of their display opacity.
/// Returns `Ok(None)` without enabled layers.
pub fn prepare(
    layers: &[MapLayer],
    anchor: usize,
    pixels_per_meter: f64,
    progress: &Progress,
) -> Result<Option<AlignInput>, Cancelled> {
    let params = RenderParams { pixels_per_meter, margin_m: 0.0, max_canvas_dim: ALIGN_MAX_CANVAS_DIM };
    let Some(canvas) = warp::map_canvas(layers, &params) else { return Ok(None) };
    progress.begin(PREPARE_STAGE, u64::from(canvas.height) * layers.len() as u64);
    let grays = layers
        .iter()
        .map(|layer| {
            let opaque = MapLayer {
                adjustment: LayerAdjustment { enabled: true, opacity: 1.0, ..layer.adjustment.clone() },
                ..layer.clone()
            };
            Ok(GrayImage::from_rgba(&warp::render_on(&canvas, &[opaque], progress)?))
        })
        .collect::<Result<_, Cancelled>>()?;
    Ok(Some(AlignInput { layers: grays, canvas, anchor }))
}

/// Everything the alignment compares: the layers rendered onto one grid.
pub struct AlignInput {
    pub layers: Vec<GrayImage>,
    pub canvas: CanvasTransform,
    pub anchor: usize,
}

/// What became of an overlapping pair of layers.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum PairOutcome {
    /// Matched and used for the alignment.
    Used {
        correlation: f64,
    },
    Rejected(Rejection),
    /// Correlating below [`MIN_CORRELATION`]: not trusted.
    Weak {
        correlation: f64,
    },
    /// Matched, but disagreeing with the other pairs (see [`solve_consistent`]).
    Inconsistent {
        correlation: f64,
    },
}

impl PairOutcome {
    /// Whether the pair went into the alignment.
    pub fn is_used(&self) -> bool {
        matches!(self, Self::Used { .. })
    }
}

#[derive(Debug, Clone)]
pub struct PairReport {
    pub reference: usize,
    pub moving: usize,
    pub outcome: PairOutcome,
}

#[derive(Debug, Clone)]
pub struct AlignReport {
    /// World correction per layer (to apply after its current alignment),
    /// or `None` if it couldn't be tied to the anchor.
    pub corrections: Vec<Option<Matrix3<f64>>>,
    pub pairs: Vec<PairReport>,
    /// The layer that stayed fixed.
    pub anchor: usize,
}

/// Registers every overlapping pair and solves for consistent corrections.
/// Advances `progress` per registered pair; once it is cancelled, the pairs
/// not yet started are skipped and `Err(Cancelled)` is returned.
pub fn align(input: &AlignInput, progress: &Progress) -> Result<AlignReport, Cancelled> {
    let n = input.layers.len();
    let pyramids: Vec<Vec<GrayImage>> = input.layers.par_iter().map(GrayImage::pyramid).collect();
    let candidates: Vec<(usize, usize)> = (0..n)
        .flat_map(|i| (i + 1..n).map(move |j| (i, j)))
        .filter(|&(i, j)| input.layers[i].overlap_with(&input.layers[j]) >= MIN_OVERLAP_PX)
        .collect();

    let pixels_per_meter = input.canvas.pixels_per_meter;
    let search_radius_px = SEARCH_RADIUS_M * pixels_per_meter;
    progress.begin(MATCH_STAGE, candidates.len() as u64);
    let fits: Vec<(usize, usize, Result<PairFit, Rejection>)> = candidates
        .par_iter()
        .map(|&(i, j)| {
            progress.check()?;
            let fit = register_pair(&pyramids[i], &pyramids[j], search_radius_px);
            progress.advance();
            Ok((i, j, fit))
        })
        .collect::<Result<_, Cancelled>>()?;

    let mut pairs = Vec::new();
    let mut constraints = Vec::new();
    for (i, j, fit) in fits {
        let outcome = pair_outcome(&fit);
        pairs.push(PairReport { reference: i, moving: j, outcome });
        if let (Ok(fit), true) = (fit, outcome.is_used()) {
            constraints.extend(pair_constraint(input, i, j, &fit));
        }
    }
    let max_residual_m = MAX_CONSTRAINT_RESIDUAL_PX / pixels_per_meter;
    let (corrections, dropped) = solve_consistent(n, input.anchor, constraints, max_residual_m);
    mark_inconsistent(&mut pairs, &dropped);
    Ok(AlignReport { corrections, pairs, anchor: input.anchor })
}

fn pair_outcome(fit: &Result<PairFit, Rejection>) -> PairOutcome {
    match *fit {
        Err(rejection) => PairOutcome::Rejected(rejection),
        Ok(fit) if fit.correlation < MIN_CORRELATION => PairOutcome::Weak { correlation: fit.correlation },
        Ok(fit) => PairOutcome::Used { correlation: fit.correlation },
    }
}

/// The world-space relation a registered pair `(i, j)` measured, enforced
/// at the corners of their overlap.
fn pair_constraint(input: &AlignInput, i: usize, j: usize, fit: &PairFit) -> Option<PairConstraint> {
    let overlap = input.layers[i].overlap_bounds(&input.layers[j])?.to_world(&input.canvas)?;
    let canvas_to_world = input.canvas.canvas_to_world_matrix();
    let world_to_canvas = canvas_to_world.try_inverse().expect("canvas transform is invertible");
    // Content of j at warp(x) belongs at x: move j by warp⁻¹, in world units.
    let inverse = fit.warp.to_matrix().try_inverse()?;
    Some(PairConstraint {
        reference: i,
        moving: j,
        correction: canvas_to_world * inverse * world_to_canvas,
        points: overlap.corners().to_vec(),
        weight: fit.correlation,
    })
}

/// Marks the used pairs whose constraints [`solve_consistent`] dropped.
fn mark_inconsistent(pairs: &mut [PairReport], dropped: &[PairConstraint]) {
    for pair in pairs {
        let PairOutcome::Used { correlation } = pair.outcome else { continue };
        if dropped.iter().any(|c| (c.reference, c.moving) == (pair.reference, pair.moving)) {
            pair.outcome = PairOutcome::Inconsistent { correlation };
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const SIZE: usize = 400;

    /// Smooth random texture: sums of a few sinusoids (deterministic).
    fn texture(x: f64, y: f64) -> f32 {
        let waves = [(0.031, 0.017, 0.0), (-0.013, 0.043, 1.3), (0.057, -0.029, 2.1), (0.007, 0.011, 0.4)];
        let v: f64 = waves.iter().map(|(kx, ky, phase)| (kx * x + ky * y + phase).sin()).sum();
        (128.0 + 30.0 * v) as f32
    }

    /// `moving(p) = texture(warp⁻¹(p))`, valid inside `valid`, with a
    /// brightness change to check exposure invariance.
    fn image(warp: &Similarity, valid: impl Fn(f64, f64) -> bool, gain: f32, offset: f32) -> GrayImage {
        let inverse = warp.to_matrix().try_inverse().unwrap();
        let mut values = Vec::new();
        let mut mask = Vec::new();
        for y in 0..SIZE {
            for x in 0..SIZE {
                let p = (x as f64 + 0.5, y as f64 + 0.5);
                let (u, v) = transform_point(&inverse, p);
                values.push(texture(u, v) * gain + offset);
                mask.push(valid(p.0, p.1));
            }
        }
        GrayImage { width: SIZE, height: SIZE, values, valid: mask }
    }

    fn rotation_scale(degrees: f64, scale: f64, tx: f64, ty: f64) -> Similarity {
        let (sin, cos) = degrees.to_radians().sin_cos();
        Similarity { a: scale * cos, b: scale * sin, tx, ty }
    }

    #[test]
    fn registers_a_shifted_rotated_scaled_and_relit_pair() {
        let reference = image(&Similarity::IDENTITY, |x, _| x < 300.0, 1.0, 0.0);
        let truth = rotation_scale(1.5, 1.02, 6.0, -4.0);
        let moving = image(&truth, |x, _| x > 100.0, 0.7, 40.0);

        let fit = register_pair(&reference.pyramid(), &moving.pyramid(), 12.0).expect("pair registers");
        // The fit maps reference pixels to where that content sits in `moving`.
        for p in [(150.0, 150.0), (250.0, 50.0), (200.0, 350.0)] {
            let expected = truth.apply(p);
            let got = fit.warp.apply(p);
            assert!((got.0 - expected.0).hypot(got.1 - expected.1) < 0.2, "{p:?}: {got:?} vs {expected:?}");
        }
        assert!(fit.correlation > 0.99, "correlation {}", fit.correlation);
    }

    #[test]
    fn global_solve_recovers_consistent_corrections() {
        // Layer k is currently off by `truth[k]`; constraints are the exact
        // relative corrections; layer 0 is the anchor.
        let truth = [Similarity::IDENTITY, rotation_scale(2.0, 1.01, 1.5, -0.5), rotation_scale(-1.0, 0.99, -2.0, 1.0)];
        let fix = |k: usize| truth[k].to_matrix().try_inverse().unwrap();
        let constraint = |reference: usize, moving: usize| PairConstraint {
            reference,
            moving,
            // Moving `moving` by this lines it up with `reference` as it is now.
            correction: truth[reference].to_matrix() * fix(moving),
            points: vec![(0.0, 0.0), (10.0, 0.0), (10.0, 10.0), (0.0, 10.0)],
            weight: 1.0,
        };
        let corrections = solve_corrections(3, 0, &[constraint(0, 1), constraint(1, 2)]);
        for (k, correction) in corrections.iter().enumerate().skip(1) {
            let got = correction.unwrap();
            assert!((got - fix(k)).norm() < 1e-9, "layer {k}: {got} vs {}", fix(k));
        }
    }

    #[test]
    fn layers_not_tied_to_the_anchor_are_left_alone() {
        let constraint = PairConstraint {
            reference: 1,
            moving: 2,
            correction: Matrix3::identity(),
            points: vec![(0.0, 0.0), (1.0, 1.0)],
            weight: 1.0,
        };
        let corrections = solve_corrections(3, 0, &[constraint]);
        assert_eq!(corrections[0], Some(Matrix3::identity()));
        assert!(corrections[1].is_none() && corrections[2].is_none());
    }

    /// Two photos cut from one synthetic orthophoto; the second is placed
    /// 1.2 m and 1.5° off. Alignment must put it back.
    #[test]
    fn end_to_end_alignment_undoes_a_known_misplacement() {
        use crate::calibration::calibrate;
        use crate::project::PointRecord;
        use image::Rgba;
        use std::sync::Arc;

        const PX_PER_M: f64 = 10.0;
        let ortho = |u: f64, v: f64| {
            let t = texture(u, v) as u8;
            Rgba([t, t.wrapping_mul(3), 255 - t, 255])
        };
        let photo = |u0: u32| RgbaImage::from_fn(350, 300, |u, v| ortho(f64::from(u + u0), f64::from(v)));
        let points_for = |u0: f64| -> Vec<PointRecord> {
            [(10.0, 10.0), (340.0, 10.0), (340.0, 290.0), (10.0, 290.0)]
                .iter()
                .map(|&(u, v)| PointRecord {
                    label: String::new(),
                    pixel_u: u,
                    pixel_v: v,
                    world_x: (u + u0) / PX_PER_M,
                    world_y: -v / PX_PER_M,
                })
                .collect()
        };
        let (photo_a, photo_b) = (photo(0), photo(250));
        let cal_a = calibrate(&points_for(0.0), photo_a.dimensions(), 100.0).unwrap();
        let cal_b = calibrate(&points_for(250.0), photo_b.dimensions(), 100.0).unwrap();
        let wrong = LayerAdjustment { offset_x: 1.2, offset_y: -0.4, rotation_deg: 1.5, ..LayerAdjustment::default() };
        let layers = [
            MapLayer { src: Arc::new(photo_a), calibration: cal_a, adjustment: LayerAdjustment::default() },
            MapLayer { src: Arc::new(photo_b), calibration: cal_b.clone(), adjustment: wrong.clone() },
        ];

        let progress = Progress::new();
        let input = prepare(&layers, 0, PX_PER_M, &progress).unwrap().unwrap();
        let report = align(&input, &progress).unwrap();
        assert!(report.pairs.iter().all(|p| p.outcome.is_used()), "{:?}", report.pairs);
        let fixed = warp::corrected_adjustment(layers[1].pivot(), &wrong, &report.corrections[1].unwrap());
        let residual = warp::layer_adjustment_matrix(layers[1].pivot(), &fixed);
        // Back to (almost) the identity: within 5 cm and 0.1°.
        for corner in cal_b.image_extent.corners() {
            let moved = transform_point(&residual, corner);
            assert!((moved.0 - corner.0).hypot(moved.1 - corner.1) < 0.05, "{corner:?} -> {moved:?}");
        }
        assert!(fixed.rotation_deg.abs() < 0.1, "rotation {}", fixed.rotation_deg);
    }

    #[test]
    fn registers_a_narrow_overlap() {
        // A 14 px wide strip of a 400 px canvas: 5600 overlap pixels, well
        // above MIN_OVERLAP_PX, but only ~350 on the coarsest level.
        let reference = image(&Similarity::IDENTITY, |x, _| x < 200.0, 1.0, 0.0);
        let truth = Similarity::translation(3.0, -2.0);
        let moving = image(&truth, |x, _| x > 186.0, 1.0, 0.0);
        let fit = register_pair(&reference.pyramid(), &moving.pyramid(), 8.0).expect("narrow pair registers");
        let (got, expected) = (fit.warp.apply((193.0, 200.0)), truth.apply((193.0, 200.0)));
        assert!((got.0 - expected.0).hypot(got.1 - expected.1) < 0.2, "{got:?} vs {expected:?}");
    }

    /// Deterministic pseudo-random noise in [-amplitude, amplitude].
    fn add_noise(image: &mut GrayImage, amplitude: f32, seed: u64) {
        let mut state = seed;
        for value in &mut image.values {
            state = state.wrapping_mul(6_364_136_223_846_793_005).wrapping_add(1_442_695_040_888_963_407);
            let unit = (state >> 40) as f32 / (1u64 << 24) as f32;
            *value += (2.0 * unit - 1.0) * amplitude;
        }
    }

    #[test]
    fn registers_a_noisy_pair() {
        let mut reference = image(&Similarity::IDENTITY, |x, _| x < 300.0, 1.0, 0.0);
        let truth = rotation_scale(-1.0, 0.99, -5.0, 3.0);
        let mut moving = image(&truth, |x, _| x > 100.0, 1.0, 0.0);
        add_noise(&mut reference, 25.0, 1);
        add_noise(&mut moving, 25.0, 2);

        let fit = register_pair(&reference.pyramid(), &moving.pyramid(), 12.0).expect("noisy pair registers");
        // The optimizer reaches the optimum: nothing worse than the truth.
        // Where that optimum lies is limited by the noise itself.
        let truth_correlation = LevelPair::new(&reference, &moving).correlation(&truth).unwrap();
        assert!(fit.correlation >= truth_correlation, "{} < {truth_correlation}", fit.correlation);
        for p in [(150.0, 150.0), (250.0, 50.0), (200.0, 350.0)] {
            let (got, expected) = (fit.warp.apply(p), truth.apply(p));
            assert!((got.0 - expected.0).hypot(got.1 - expected.1) < 1.0, "{p:?}: {got:?} vs {expected:?}");
        }
    }

    #[test]
    fn a_rotation_beyond_rough_calibration_is_not_matched() {
        let reference = image(&Similarity::IDENTITY, |x, _| x < 300.0, 1.0, 0.0);
        let moving = image(&rotation_scale(25.0, 1.0, 0.0, 0.0), |x, _| x > 100.0, 1.0, 0.0);
        assert!(register_pair(&reference.pyramid(), &moving.pyramid(), 12.0).is_err());
    }

    #[test]
    fn plausibility_bounds_scale_rotation_and_shift() {
        let center = (100.0, 100.0);
        assert!(is_plausible(&rotation_scale(5.0, 1.05, 0.0, 0.0), (0.0, 0.0), 1.0));
        assert!(!is_plausible(&rotation_scale(0.0, 1.0 + 2.0 * MAX_SCALE_CHANGE, 0.0, 0.0), (0.0, 0.0), 1.0));
        assert!(!is_plausible(&rotation_scale(2.0 * MAX_ROTATION_DEG, 1.0, 0.0, 0.0), (0.0, 0.0), 1.0));
        assert!(is_plausible(&Similarity::translation(6.0, 8.0), center, 10.0));
        assert!(!is_plausible(&Similarity::translation(6.0, 8.1), center, 10.0));
    }

    #[test]
    fn overlap_bounds_cover_exactly_the_shared_pixels() {
        let a = image(&Similarity::IDENTITY, |x, y| x < 300.0 && y > 50.0, 1.0, 0.0);
        let b = image(&Similarity::IDENTITY, |x, y| x > 120.0 && (x - y).abs() < 100.0, 1.0, 0.0);
        let shared: Vec<(f64, f64)> = (0..SIZE * SIZE)
            .filter(|&i| a.valid[i] && b.valid[i])
            .map(|i| ((i % SIZE) as f64 + 0.5, (i / SIZE) as f64 + 0.5))
            .collect();
        let fold = |f: fn(f64, f64) -> f64, pick: fn(&(f64, f64)) -> f64| shared.iter().map(pick).reduce(f).unwrap();
        let expected = PixelBox {
            min: (fold(f64::min, |p| p.0), fold(f64::min, |p| p.1)),
            max: (fold(f64::max, |p| p.0), fold(f64::max, |p| p.1)),
        };
        assert_eq!(a.overlap_bounds(&b), Some(expected));
    }

    /// Exact constraints between `truth`'s layers (layer k is off by
    /// `truth[k]`), except `(1, 2)`, which is shifted 2 m and weighted
    /// `wrong_weight`; solved and checked for dropping exactly that one.
    fn assert_false_match_dropped(truth: &[Similarity], pairs: &[(usize, usize)], wrong_weight: f64) {
        let fix = |k: usize| truth[k].to_matrix().try_inverse().unwrap();
        let constraints = pairs
            .iter()
            .map(|&(reference, moving)| {
                let mut correction = truth[reference].to_matrix() * fix(moving);
                let mut weight = 0.9;
                if (reference, moving) == (1, 2) {
                    correction = Similarity::translation(2.0, 0.0).to_matrix() * correction;
                    weight = wrong_weight;
                }
                let points = vec![(0.0, 0.0), (10.0, 0.0), (10.0, 10.0), (0.0, 10.0)];
                PairConstraint { reference, moving, correction, points, weight }
            })
            .collect();

        let (corrections, dropped) = solve_consistent(truth.len(), 0, constraints, 0.1);
        assert_eq!(dropped.iter().map(|c| (c.reference, c.moving)).collect::<Vec<_>>(), [(1, 2)]);
        for (k, correction) in corrections.iter().enumerate().skip(1) {
            assert!((correction.unwrap() - fix(k)).norm() < 1e-9, "layer {k}");
        }
    }

    #[test]
    fn a_false_match_among_redundant_pairs_is_dropped() {
        let truth = [
            Similarity::IDENTITY,
            rotation_scale(1.0, 1.0, 1.0, 0.0),
            rotation_scale(-1.0, 1.0, 0.0, 1.0),
            rotation_scale(0.5, 1.01, -1.0, -1.0),
        ];
        // Every pair overlaps; the false match is outvoted even at full weight.
        let pairs = [(0, 1), (0, 2), (0, 3), (1, 2), (1, 3), (2, 3)];
        assert_false_match_dropped(&truth, &pairs, 0.9);
    }

    #[test]
    fn in_a_single_loop_the_less_trusted_pair_is_dropped() {
        // One loop shares its misfit among its pairs; the weakest-correlated
        // pair absorbs most of it, as a false match typically would.
        let truth = [Similarity::IDENTITY, rotation_scale(1.0, 1.0, 1.0, 0.0), rotation_scale(-1.0, 1.0, 0.0, 1.0)];
        assert_false_match_dropped(&truth, &[(0, 1), (1, 2), (0, 2)], 0.4);
    }

    #[test]
    fn grid_indices_cover_the_centres_in_range_on_a_fixed_grid() {
        let collect = |min, max, stride| grid_indices(min, max, stride).collect::<Vec<_>>();
        assert_eq!(collect(0.5, 4.5, 1), [0, 1, 2, 3, 4]);
        assert_eq!(collect(1.2, 9.9, 3), [3, 6, 9], "multiples of the stride, whatever the range");
        assert_eq!(collect(-5.0, 1.5, 2), [0]);
        assert!(collect(3.6, 3.9, 1).is_empty(), "no centre in range");
        assert!(collect(-9.0, -2.0, 1).is_empty());
    }

    #[test]
    fn region_limited_sampling_finds_every_sample_a_full_scan_finds() {
        let reference = image(&Similarity::IDENTITY, |x, y| x < 260.0 && y > 30.0, 1.0, 0.0);
        let moving = image(&Similarity::IDENTITY, |x, y| x > 140.0 && (x - y).abs() < 150.0, 1.0, 0.0);
        let level = LevelPair::new(&reference, &moving);
        let everywhere = PixelBox { min: (0.0, 0.0), max: (SIZE as f64, SIZE as f64) };
        for warp in [Similarity::translation(-7.0, 12.0), rotation_scale(4.0, 1.03, 9.0, -20.0)] {
            let full: Vec<(f64, f64)> = sample_positions(&reference, level.stride, everywhere)
                .filter(|&p| {
                    let (x, y) = warp.apply(p);
                    reference.sample(p.0, p.1).is_some() && moving.sample(x, y).is_some()
                })
                .collect();
            let limited: Vec<(f64, f64)> = level.samples(&warp, false).iter().map(|s| s.position).collect();
            assert!(!full.is_empty());
            assert!(limited == full, "{warp:?}: {} limited vs {} full samples", limited.len(), full.len());
        }
    }

    #[test]
    fn featureless_overlap_is_rejected() {
        let flat =
            GrayImage { width: SIZE, height: SIZE, values: vec![100.0; SIZE * SIZE], valid: vec![true; SIZE * SIZE] };
        assert_eq!(register_pair(&flat.pyramid(), &flat.pyramid(), 8.0).unwrap_err(), Rejection::NoTexture);
    }
}
