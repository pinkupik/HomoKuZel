//! Homography estimation via normalized DLT (Direct Linear Transform).
//!
//! Given N >= 4 correspondences between pixel coordinates (u, v) and world
//! coordinates (X, Y) in metres, solves for the 3x3 homography H such that
//!     [X, Y, 1]^T ~ H * [u, v, 1]^T
//! (up to scale). With N > 4 this is an overdetermined system and the
//! solution is the algebraic least-squares fit: the eigenvector of AᵀA with
//! the smallest eigenvalue (equivalent to the smallest right singular vector
//! of A). This is the normalized-DLT approach cv2.findHomography uses
//! internally, minus the RANSAC outlier rejection.

use nalgebra::{Matrix3, SymmetricEigen};

use crate::geometry::{centroid, transform_point};

/// A homography has 8 degrees of freedom; each correspondence fixes 2.
pub const MIN_CORRESPONDENCES: usize = 4;

/// Relative size below which a singular value counts as zero. Applied in
/// Hartley-normalized coordinates, where a well-posed problem has singular
/// values of order one, so the threshold is independent of image size and
/// world units.
const DEGENERACY_TOLERANCE: f64 = 1e-6;

/// Magnitudes below this are treated as zero when rescaling (point spread
/// in normalization, H[2][2] in the final scale fix).
const SCALE_NORMALIZATION_EPS: f64 = 1e-12;

#[derive(Debug, Clone, Copy)]
pub struct Correspondence {
    pub pixel: (f64, f64),
    pub world: (f64, f64),
}

#[derive(Debug, Clone)]
pub struct HomographyResult {
    /// Maps homogeneous image pixel -> homogeneous world metres.
    pub h_img_to_world: Matrix3<f64>,
    /// Inverse: world metres -> image pixel. None if H was singular.
    pub h_world_to_img: Option<Matrix3<f64>>,
    /// Per-point reprojection error in metres (world space).
    pub reproj_errors: Vec<f64>,
    pub rms_error: f64,
    pub max_error: f64,
}

/// Computes the similarity transform that normalizes a point set to have
/// centroid at the origin and average distance sqrt(2) from it. Returns the
/// 3x3 transform matrix and the normalized points.
fn normalize_points(pts: &[(f64, f64)]) -> (Matrix3<f64>, Vec<(f64, f64)>) {
    let n = pts.len() as f64;
    let (cx, cy) = centroid(pts.iter().copied());

    let mean_dist: f64 = pts.iter().map(|p| (p.0 - cx).hypot(p.1 - cy)).sum::<f64>() / n;

    let scale = if mean_dist > SCALE_NORMALIZATION_EPS { (2.0_f64).sqrt() / mean_dist } else { 1.0 };

    let t = Matrix3::new(scale, 0.0, -scale * cx, 0.0, scale, -scale * cy, 0.0, 0.0, 1.0);

    let normalized = pts.iter().map(|p| (scale * (p.0 - cx), scale * (p.1 - cy))).collect();

    (t, normalized)
}

/// Solves for H (mapping pixel -> world) using normalized DLT.
///
/// Fails unless the correspondences determine a unique, invertible
/// homography: at least [`MIN_CORRESPONDENCES`] distinct points, finite
/// coordinates, and no degenerate (collinear) configuration in either space.
pub fn solve_homography(correspondences: &[Correspondence]) -> anyhow::Result<HomographyResult> {
    let n = correspondences.len();
    if n < MIN_CORRESPONDENCES {
        anyhow::bail!("need at least {MIN_CORRESPONDENCES} correspondences, got {n}");
    }
    let is_finite = |(x, y): (f64, f64)| x.is_finite() && y.is_finite();
    if !correspondences.iter().all(|c| is_finite(c.pixel) && is_finite(c.world)) {
        anyhow::bail!("coordinates must be finite numbers");
    }

    let src_pts: Vec<(f64, f64)> = correspondences.iter().map(|c| c.pixel).collect();
    let dst_pts: Vec<(f64, f64)> = correspondences.iter().map(|c| c.world).collect();

    let (t_src, src_norm) = normalize_points(&src_pts);
    let (t_dst, dst_norm) = normalize_points(&dst_pts);

    // Build the 2n x 9 DLT matrix A such that A * h = 0, h = vec(H^T).
    let mut a = nalgebra::DMatrix::<f64>::zeros(2 * n, 9);
    for (i, (s, d)) in src_norm.iter().zip(dst_norm.iter()).enumerate() {
        let (u, v) = *s;
        let (x, y) = *d;
        // Row for x-equation
        a.set_row(2 * i, &nalgebra::RowDVector::from_vec(vec![-u, -v, -1.0, 0.0, 0.0, 0.0, x * u, x * v, x]));
        // Row for y-equation
        a.set_row(2 * i + 1, &nalgebra::RowDVector::from_vec(vec![0.0, 0.0, 0.0, -u, -v, -1.0, y * u, y * v, y]));
    }

    let h_norm = dlt_null_vector(&a)?;
    if is_near_singular(&h_norm) {
        anyhow::bail!(
            "degenerate point layout: three or more points are collinear (in the photo or in world coordinates)"
        );
    }

    let t_dst_inv = t_dst.try_inverse().ok_or_else(|| anyhow::anyhow!("normalization transform was singular"))?;

    let h = t_dst_inv * h_norm * t_src;
    // Normalize scale so H[2][2] == 1 where possible (purely cosmetic).
    let h = if h[(2, 2)].abs() > SCALE_NORMALIZATION_EPS { h / h[(2, 2)] } else { h };

    let reproj_errors: Vec<f64> = correspondences
        .iter()
        .map(|c| {
            let (x, y) = transform_point(&h, c.pixel);
            (x - c.world.0).hypot(y - c.world.1)
        })
        .collect();

    let rms_error = (reproj_errors.iter().map(|e| e * e).sum::<f64>() / n as f64).sqrt();
    let max_error = reproj_errors.iter().cloned().fold(0.0, f64::max);

    let h_world_to_img = h.try_inverse();

    Ok(HomographyResult { h_img_to_world: h, h_world_to_img, reproj_errors, rms_error, max_error })
}

/// The unit vector `h` minimising `|A h|`, reshaped into a 3x3 matrix: the
/// eigenvector of AᵀA with the smallest eigenvalue. Fails if that minimum is
/// not unique, i.e. the points do not pin down a single homography.
fn dlt_null_vector(a: &nalgebra::DMatrix<f64>) -> anyhow::Result<Matrix3<f64>> {
    let eig = SymmetricEigen::new(a.transpose() * a);
    let mut order: Vec<usize> = (0..eig.eigenvalues.len()).collect();
    order.sort_by(|&i, &j| eig.eigenvalues[i].total_cmp(&eig.eigenvalues[j]));

    // Eigenvalues of AᵀA are squared singular values of A.
    let singular_value = |rank: usize| eig.eigenvalues[order[rank]].max(0.0).sqrt();
    let largest = singular_value(order.len() - 1);
    if singular_value(1) <= DEGENERACY_TOLERANCE * largest {
        anyhow::bail!("points do not determine a unique homography (duplicates or fewer than 4 distinct points)");
    }

    let h = eig.eigenvectors.column(order[0]);
    Ok(Matrix3::new(h[0], h[1], h[2], h[3], h[4], h[5], h[6], h[7], h[8]))
}

/// Whether a (normalized-coordinate) homography is too close to singular to
/// be a real plane-to-plane mapping.
fn is_near_singular(h: &Matrix3<f64>) -> bool {
    let singular_values = h.singular_values();
    singular_values.min() <= DEGENERACY_TOLERANCE * singular_values.max()
}

/// For each correspondence: the RMS error (metres) of a fit made from all the
/// *other* correspondences, or `None` when that fit would not be
/// overdetermined (its residuals would be trivially zero) or fails.
///
/// A single bad point is the one whose removal leaves the others fitting
/// well. This is more reliable than each point's own held-out error, which
/// is inflated at high-leverage points (e.g. image corners) whenever the bad
/// point is still part of the fit that has to extrapolate to them.
pub fn rms_without_each(correspondences: &[Correspondence]) -> Vec<Option<f64>> {
    let overdetermined = correspondences.len() > MIN_CORRESPONDENCES + 1;
    (0..correspondences.len())
        .map(|removed| {
            if !overdetermined {
                return None;
            }
            let others: Vec<Correspondence> =
                correspondences.iter().enumerate().filter_map(|(i, c)| (i != removed).then_some(*c)).collect();
            solve_homography(&others).ok().map(|fit| fit.rms_error).filter(|e| e.is_finite())
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn recovers_exact_homography_from_4_points() {
        let correspondences = vec![
            Correspondence { pixel: (150.0, 480.0), world: (-5.0, -3.0) },
            Correspondence { pixel: (650.0, 480.0), world: (5.0, -3.0) },
            Correspondence { pixel: (720.0, 120.0), world: (5.0, 3.0) },
            Correspondence { pixel: (80.0, 120.0), world: (-5.0, 3.0) },
        ];
        let result = solve_homography(&correspondences).expect("solve failed");
        assert!(result.rms_error < 1e-6, "RMS error too high: {}", result.rms_error);
    }

    fn corr(u: f64, v: f64, x: f64, y: f64) -> Correspondence {
        Correspondence { pixel: (u, v), world: (x, y) }
    }

    #[test]
    fn rejects_degenerate_layouts() {
        let cases = [
            (
                "collinear pixels",
                [corr(0., 0., 0., 0.), corr(100., 0., 10., 0.), corr(200., 0., 10., 10.), corr(300., 0., 0., 10.)],
            ),
            (
                "collinear world",
                [corr(0., 0., 0., 0.), corr(100., 0., 1., 0.), corr(100., 100., 2., 0.), corr(0., 100., 3., 0.)],
            ),
            (
                "three of four collinear",
                [corr(0., 0., 0., 0.), corr(100., 0., 10., 0.), corr(200., 0., 20., 0.), corr(0., 100., 0., 10.)],
            ),
            (
                "duplicate point",
                [corr(0., 0., 0., 0.), corr(0., 0., 0., 0.), corr(100., 100., 10., 10.), corr(0., 100., 0., 10.)],
            ),
            (
                "non-finite",
                [
                    corr(0., 0., f64::NAN, 0.),
                    corr(100., 0., 10., 0.),
                    corr(100., 100., 10., 10.),
                    corr(0., 100., 0., 10.),
                ],
            ),
        ];
        for (name, correspondences) in cases {
            assert!(solve_homography(&correspondences).is_err(), "{name} must be rejected");
        }
    }

    #[test]
    fn accepts_a_strongly_oblique_but_valid_layout() {
        // Ground trapezoid seen at a grazing angle: far edge is only 40 px wide.
        let correspondences =
            [corr(0., 470., 0., 0.), corr(640., 470., 10., 0.), corr(340., 210., 10., 50.), corr(300., 210., 0., 50.)];
        let result = solve_homography(&correspondences).expect("valid perspective must be accepted");
        assert!(result.rms_error < 1e-6);
    }

    #[test]
    fn recovers_exact_homography_from_8_points() {
        // Same ground-plane rectangle as above, but with 8 correspondences
        // (over-determined) generated from a *known* homography rather than
        // hand-picked pixels, so we can check both near-zero residual AND
        // that clicking extra points doesn't destabilize the fit.
        let h_true = Matrix3::new(0.0125, 0.0006, -6.25, 0.0002, -0.0128, 7.68, 0.00001, 0.00002, 1.0);
        let pixels = [
            (150.0, 480.0),
            (650.0, 480.0),
            (720.0, 120.0),
            (80.0, 120.0),
            (400.0, 500.0),
            (400.0, 100.0),
            (100.0, 300.0),
            (700.0, 300.0),
        ];
        let correspondences: Vec<Correspondence> = pixels
            .iter()
            .map(|&(u, v)| {
                let p = h_true * nalgebra::Vector3::new(u, v, 1.0);
                Correspondence { pixel: (u, v), world: (p.x / p.z, p.y / p.z) }
            })
            .collect();

        let result = solve_homography(&correspondences).expect("solve failed");
        assert!(result.rms_error < 1e-6, "RMS error too high: {}", result.rms_error);
    }
}
