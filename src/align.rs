//! Automatic alignment of the merged map's layers.
//!
//! 1. Every layer is rendered separately onto one shared world grid as a
//!    grayscale image with a validity mask ([`GrayImage`]).
//! 2. Each overlapping pair is registered with a similarity transform,
//!    coarse to fine on an image pyramid: a brute-force shift search by
//!    normalized cross-correlation at the coarsest level, then Gauss-Newton
//!    refinement of all four parameters at every level on intensities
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
use crate::project::LayerAdjustment;
use crate::warp::{self, MapLayer, RenderParams};

/// Working resolution cap for registration (finest pyramid level).
pub const ALIGN_MAX_CANVAS_DIM: u32 = 1536;
/// The coarsest pyramid level is the last one at least this large.
const COARSEST_MIN_DIM: usize = 64;
/// Shifts up to this far are found by the coarse search.
const SEARCH_RADIUS_M: f64 = 4.0;
/// Pairs correlating worse than this after refinement are not trusted.
const MIN_CORRELATION: f64 = 0.35;
/// Pairs overlapping in fewer finest-level pixels than this are skipped.
const MIN_OVERLAP_PX: usize = 2_000;
/// Roughly this many samples per Gauss-Newton evaluation.
const TARGET_SAMPLES: usize = 40_000;
/// Fewer usable samples than this and a level's estimate is not trusted.
const MIN_SAMPLES: usize = 200;
const MAX_ITERATIONS: usize = 30;
/// Stop iterating once the update moves the warp by less than this (pixels).
const CONVERGED_SHIFT_PX: f64 = 1e-3;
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

    fn valid_count(&self) -> usize {
        self.valid.iter().filter(|&&v| v).count()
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
    fn pyramid(self) -> Vec<Self> {
        let mut levels = vec![self];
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
        self.valid.iter().zip(&other.valid).filter(|(a, b)| **a && **b).count()
    }

    /// World bounding box of the pixels valid in both images.
    fn overlap_extent(&self, other: &Self, canvas: &CanvasTransform) -> Option<WorldExtent> {
        let pixels = (0..self.height).flat_map(|y| (0..self.width).map(move |x| (x, y)));
        let both = pixels.filter(|&(x, y)| {
            let i = self.index(x, y);
            self.valid[i] && other.valid[i]
        });
        WorldExtent::from_points(both.map(|(x, y)| canvas.canvas_to_world((x as f64 + 0.5, y as f64 + 0.5))))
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

/// Sample positions on a regular sub-grid of the reference's valid pixels.
fn sample_positions(reference: &GrayImage) -> impl Iterator<Item = (f64, f64)> + '_ {
    let stride = ((reference.valid_count() as f64 / TARGET_SAMPLES as f64).sqrt().ceil() as usize).max(1);
    (0..reference.height).step_by(stride).flat_map(move |y| {
        (0..reference.width)
            .step_by(stride)
            .filter(move |&x| reference.valid[reference.index(x, y)])
            .map(move |x| (x as f64 + 0.5, y as f64 + 0.5))
    })
}

fn collect_samples(reference: &GrayImage, moving: &GrayImage, warp: &Similarity, with_gradient: bool) -> Vec<Sample> {
    sample_positions(reference)
        .filter_map(|position| {
            let r = reference.sample(position.0, position.1)?;
            let (x, y) = warp.apply(position);
            let (m, gx, gy) =
                if with_gradient { moving.sample_with_gradient(x, y)? } else { (moving.sample(x, y)?, 0.0, 0.0) };
            Some(Sample {
                reference: f64::from(r),
                moving: f64::from(m),
                gradient: (f64::from(gx), f64::from(gy)),
                position,
            })
        })
        .collect()
}

/// Zero-normalized cross-correlation of the samples, in [-1, 1].
fn correlation(samples: &[Sample]) -> Option<f64> {
    if samples.len() < MIN_SAMPLES {
        return None;
    }
    let (mr, sr) = stats(samples.iter().map(|s| s.reference));
    let (mm, sm) = stats(samples.iter().map(|s| s.moving));
    if sr <= f64::EPSILON || sm <= f64::EPSILON {
        return None;
    }
    let covariance = samples.iter().map(|s| (s.reference - mr) * (s.moving - mm)).sum::<f64>() / samples.len() as f64;
    Some(covariance / (sr * sm))
}

/// Best integer shift within `radius` pixels, by normalized correlation.
fn coarse_shift(reference: &GrayImage, moving: &GrayImage, radius: i64) -> Option<Similarity> {
    let shifts: Vec<(i64, i64)> =
        (-radius..=radius).flat_map(|dy| (-radius..=radius).map(move |dx| (dx, dy))).collect();
    shifts
        .par_iter()
        .filter_map(|&(dx, dy)| {
            let warp = Similarity::translation(dx as f64, dy as f64);
            correlation(&collect_samples(reference, moving, &warp, false)).map(|ncc| (ncc, warp))
        })
        .max_by(|a, b| a.0.total_cmp(&b.0))
        .map(|(_, warp)| warp)
}

/// Gauss-Newton refinement of `warp` (reference pixel -> moving pixel) on
/// zero-mean, unit-variance intensities. Returns the warp and its correlation.
fn refine(reference: &GrayImage, moving: &GrayImage, mut warp: Similarity) -> Option<(Similarity, f64)> {
    let center = (reference.width as f64 / 2.0, reference.height as f64 / 2.0);
    // Positions enter the Jacobian relative to the centre and divided by
    // this, so all four parameters have comparable magnitude.
    let scale = (reference.width.max(reference.height) as f64 / 2.0).max(1.0);

    for _ in 0..MAX_ITERATIONS {
        let samples = collect_samples(reference, moving, &warp, true);
        if samples.len() < MIN_SAMPLES {
            return None;
        }
        let (mr, sr) = stats(samples.iter().map(|s| s.reference));
        let (mm, sm) = stats(samples.iter().map(|s| s.moving));
        if sr <= f64::EPSILON || sm <= f64::EPSILON {
            return None;
        }

        let mut hessian = Matrix4::<f64>::zeros();
        let mut gradient = Vector4::<f64>::zeros();
        for s in &samples {
            let error = (s.reference - mr) / sr - (s.moving - mm) / sm;
            let (gx, gy) = (s.gradient.0 / sm, s.gradient.1 / sm);
            let (x, y) = ((s.position.0 - center.0) / scale, (s.position.1 - center.1) / scale);
            // d warp / d(a, b, tx, ty), with a and b acting about the centre.
            let jacobian = Vector4::new(gx * x + gy * y, -gx * y + gy * x, gx, gy);
            hessian += jacobian * jacobian.transpose();
            gradient += jacobian * error;
        }
        let step = hessian.try_inverse()? * gradient;

        // Apply the step to the centred parametrization W(x) = S (x - c) + W(c).
        let pivot = warp.apply(center);
        let a = warp.a + step[0] / scale;
        let b = warp.b + step[1] / scale;
        let pivot = (pivot.0 + step[2], pivot.1 + step[3]);
        warp = Similarity {
            a,
            b,
            tx: pivot.0 - (a * center.0 - b * center.1),
            ty: pivot.1 - (b * center.0 + a * center.1),
        };
        let shift = step[2].hypot(step[3]) + (step[0].hypot(step[1]));
        if shift < CONVERGED_SHIFT_PX {
            break;
        }
    }
    let ncc = correlation(&collect_samples(reference, moving, &warp, false))?;
    Some((warp, ncc))
}

/// A registered pair: `warp` maps reference pixels to the moving image's
/// pixels on the finest level.
#[derive(Debug, Clone, Copy)]
pub struct PairFit {
    pub warp: Similarity,
    pub correlation: f64,
}

/// Registers `moving` onto `reference` (both on the same grid).
pub fn register_pair(reference: &GrayImage, moving: &GrayImage, search_radius_px: f64) -> Option<PairFit> {
    let reference_levels = reference.clone().pyramid();
    let moving_levels = moving.clone().pyramid();
    let levels = reference_levels.len().min(moving_levels.len());
    let coarsest = levels - 1;
    let coarse_radius = (search_radius_px / f64::powi(2.0, coarsest as i32)).ceil() as i64;

    let mut warp = coarse_shift(&reference_levels[coarsest], &moving_levels[coarsest], coarse_radius)?;
    for level in (0..levels).rev() {
        if level != coarsest {
            warp = warp.rescaled(2.0);
        }
        warp = refine(&reference_levels[level], &moving_levels[level], warp)?.0;
    }
    let (warp, correlation) = refine(&reference_levels[0], &moving_levels[0], warp)?;
    Some(PairFit { warp, correlation })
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
    let Ok(solution) = a.svd(true, true).solve(&rhs, f64::EPSILON) else { return results };
    for layer in 0..layers {
        if let Some(col) = column[layer] {
            let s = Similarity { a: solution[col], b: solution[col + 1], tx: solution[col + 2], ty: solution[col + 3] };
            results[layer] = Some(s.to_matrix());
        }
    }
    results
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
pub fn prepare(layers: &[MapLayer<'_>], anchor: usize, pixels_per_meter: f64) -> Option<AlignInput> {
    let params = RenderParams { pixels_per_meter, margin_m: 0.0, max_canvas_dim: ALIGN_MAX_CANVAS_DIM };
    let canvas = warp::map_canvas(layers, &params)?;
    let grays = layers
        .iter()
        .map(|layer| {
            let opaque = MapLayer {
                adjustment: LayerAdjustment { enabled: true, opacity: 1.0, ..layer.adjustment.clone() },
                ..*layer
            };
            GrayImage::from_rgba(&warp::render_on(&canvas, &[opaque]))
        })
        .collect();
    Some(AlignInput { layers: grays, canvas, anchor })
}

/// Everything the background alignment needs, prepared on the UI thread.
pub struct AlignInput {
    pub layers: Vec<GrayImage>,
    pub canvas: CanvasTransform,
    pub anchor: usize,
}

#[derive(Debug, Clone)]
pub struct PairReport {
    pub reference: usize,
    pub moving: usize,
    pub correlation: Option<f64>,
    pub accepted: bool,
}

#[derive(Debug, Clone)]
pub struct AlignReport {
    /// World correction per layer (to apply after its current alignment),
    /// or `None` if it couldn't be tied to the anchor.
    pub corrections: Vec<Option<Matrix3<f64>>>,
    pub pairs: Vec<PairReport>,
}

/// Registers every overlapping pair and solves for consistent corrections.
pub fn align(input: &AlignInput) -> AlignReport {
    let n = input.layers.len();
    let candidates: Vec<(usize, usize)> = (0..n)
        .flat_map(|i| (i + 1..n).map(move |j| (i, j)))
        .filter(|&(i, j)| input.layers[i].overlap_with(&input.layers[j]) >= MIN_OVERLAP_PX)
        .collect();

    let search_radius_px = SEARCH_RADIUS_M * input.canvas.pixels_per_meter;
    let fits: Vec<(usize, usize, Option<PairFit>)> = candidates
        .par_iter()
        .map(|&(i, j)| (i, j, register_pair(&input.layers[i], &input.layers[j], search_radius_px)))
        .collect();

    let canvas_to_world = input.canvas.canvas_to_world_matrix();
    let world_to_canvas = canvas_to_world.try_inverse().expect("canvas transform is invertible");
    let mut constraints = Vec::new();
    let mut pairs = Vec::new();
    for (i, j, fit) in fits {
        let accepted = fit.is_some_and(|f| f.correlation >= MIN_CORRELATION);
        pairs.push(PairReport { reference: i, moving: j, correlation: fit.map(|f| f.correlation), accepted });
        let (Some(fit), true) = (fit, accepted) else { continue };
        let Some(overlap) = input.layers[i].overlap_extent(&input.layers[j], &input.canvas) else { continue };
        // Content of j at warp(x) belongs at x: move j by warp⁻¹, in world units.
        let Some(inverse) = fit.warp.to_matrix().try_inverse() else { continue };
        constraints.push(PairConstraint {
            reference: i,
            moving: j,
            correction: canvas_to_world * inverse * world_to_canvas,
            points: overlap.corners().to_vec(),
            weight: fit.correlation,
        });
    }
    AlignReport { corrections: solve_corrections(n, input.anchor, &constraints), pairs }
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

        let fit = register_pair(&reference, &moving, 12.0).expect("pair registers");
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
            MapLayer { src: &photo_a, calibration: &cal_a, adjustment: LayerAdjustment::default() },
            MapLayer { src: &photo_b, calibration: &cal_b, adjustment: wrong.clone() },
        ];

        let input = prepare(&layers, 0, PX_PER_M).unwrap();
        let report = align(&input);
        assert!(report.pairs.iter().all(|p| p.accepted), "{:?}", report.pairs);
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
    fn featureless_overlap_is_rejected() {
        let flat =
            GrayImage { width: SIZE, height: SIZE, values: vec![100.0; SIZE * SIZE], valid: vec![true; SIZE * SIZE] };
        assert!(register_pair(&flat, &flat.clone(), 8.0).is_none());
    }
}
