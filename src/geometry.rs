//! Shared 2D projective geometry: point transforms, world-space bounding
//! boxes, and the world (metres) <-> canvas (pixels) mapping used by every
//! rendered map.

use nalgebra::{Matrix2, Matrix3, Vector3};

/// Points whose homogeneous depth is below this fraction of the reference
/// depth are treated as on (or beyond) the horizon: ~1e6x farther away than
/// the calibration data, i.e. numerically meaningless.
const MIN_RELATIVE_DEPTH: f64 = 1e-6;

/// Mean of a non-empty set of points.
pub fn centroid(points: impl ExactSizeIterator<Item = (f64, f64)>) -> (f64, f64) {
    let n = points.len() as f64;
    let (sx, sy) = points.fold((0.0, 0.0), |(ax, ay), (x, y)| (ax + x, ay + y));
    (sx / n, sy / n)
}

/// Applies a 3x3 projective transform to a 2D point (homogeneous divide included).
pub fn transform_point(m: &Matrix3<f64>, (x, y): (f64, f64)) -> (f64, f64) {
    let p = m * Vector3::new(x, y, 1.0);
    (p.x / p.z, p.y / p.z)
}

/// A homography restricted to the side of its vanishing line that contains
/// the calibration data ("in front of the camera").
///
/// A homography is only defined up to scale, including sign, so the
/// homogeneous depth `z` has no fixed sign. Points where `z` has the opposite
/// sign to the reference lie behind the camera / above the horizon and divide
/// out to mirrored, meaningless coordinates; [`Self::apply`] rejects them.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ForwardProjection {
    matrix: Matrix3<f64>,
    /// Sign that makes the reference depth positive.
    sign: f64,
    /// Smallest accepted signed depth.
    min_depth: f64,
}

impl ForwardProjection {
    /// `reference` must be a point known to be in front (e.g. the centroid of
    /// the calibration points in the source space of `matrix`).
    pub fn new(matrix: Matrix3<f64>, reference: (f64, f64)) -> Self {
        let depth = Self::depth_of(&matrix, reference);
        Self { matrix, sign: depth.signum(), min_depth: depth.abs() * MIN_RELATIVE_DEPTH }
    }

    fn depth_of(matrix: &Matrix3<f64>, (x, y): (f64, f64)) -> f64 {
        (matrix * Vector3::new(x, y, 1.0)).z
    }

    /// Signed depth of `p`: positive in front, zero on the horizon.
    pub fn depth(&self, p: (f64, f64)) -> f64 {
        Self::depth_of(&self.matrix, p) * self.sign - self.min_depth
    }

    /// Maps `p`, or `None` if it lies behind the camera / beyond the horizon.
    pub fn apply(&self, (x, y): (f64, f64)) -> Option<(f64, f64)> {
        let p = self.matrix * Vector3::new(x, y, 1.0);
        (p.z * self.sign >= self.min_depth).then(|| (p.x / p.z, p.y / p.z))
    }

    /// The Jacobian of the mapping at `p` (how a small step in the source
    /// space moves the result), or `None` where [`Self::apply`] is.
    pub fn jacobian(&self, p: (f64, f64)) -> Option<Matrix2<f64>> {
        let (u, v) = self.apply(p)?;
        let m = &self.matrix;
        let depth = Self::depth_of(m, p);
        // Quotient rule on u = p.x / p.z and v = p.y / p.z.
        #[rustfmt::skip]
        let jacobian = Matrix2::new(
            m[(0, 0)] - u * m[(2, 0)], m[(0, 1)] - u * m[(2, 1)],
            m[(1, 0)] - v * m[(2, 0)], m[(1, 1)] - v * m[(2, 1)],
        ) / depth;
        Some(jacobian)
    }

    /// Maps the visible part of a convex polygon: clips it to the in-front
    /// half-plane, then projects the remaining vertices.
    ///
    /// Clipped vertices lie exactly on the clip line, where the depth equals
    /// `min_depth` (far above rounding noise and of the right sign), so they
    /// are projected directly. Re-testing them with [`Self::apply`] would put
    /// the same threshold on both sides of a rounding error and drop about
    /// half of them, losing the far side of the visible ground.
    pub fn project_visible(&self, polygon: &[(f64, f64)]) -> Vec<(f64, f64)> {
        self.clip_to_front(polygon).into_iter().map(|p| transform_point(&self.matrix, p)).collect()
    }

    /// Clips a convex polygon (in source space) to the in-front half-plane
    /// (Sutherland–Hodgman against the single line `depth == 0`).
    fn clip_to_front(&self, polygon: &[(f64, f64)]) -> Vec<(f64, f64)> {
        let mut clipped = Vec::with_capacity(polygon.len() + 1);
        for (i, &current) in polygon.iter().enumerate() {
            let next = polygon[(i + 1) % polygon.len()];
            let (d_cur, d_next) = (self.depth(current), self.depth(next));
            if d_cur >= 0.0 {
                clipped.push(current);
            }
            if (d_cur >= 0.0) != (d_next >= 0.0) {
                let t = d_cur / (d_cur - d_next);
                clipped.push((current.0 + t * (next.0 - current.0), current.1 + t * (next.1 - current.1)));
            }
        }
        clipped
    }
}

/// Smallest singular value of a 2x2 matrix: the least it stretches any
/// direction. Computed as `|det| / σ_max`, which avoids the cancellation of
/// the direct formula when the matrix is nearly singular.
pub fn min_singular_value(m: &Matrix2<f64>) -> f64 {
    let squared_sum = m.norm_squared();
    let det = m.determinant();
    let max_squared = 0.5 * (squared_sum + (squared_sum * squared_sum - 4.0 * det * det).max(0.0).sqrt());
    if max_squared <= 0.0 {
        return 0.0;
    }
    det.abs() / max_squared.sqrt()
}

/// A convex polygon, prepared for distance queries from points inside it.
#[derive(Debug, Clone, PartialEq)]
pub struct ConvexPolygon {
    /// Per edge with non-zero length: a point on it and its unit normal.
    edges: Vec<((f64, f64), (f64, f64))>,
}

impl ConvexPolygon {
    /// `vertices` in order (either orientation). Repeated vertices are allowed.
    pub fn new(vertices: &[(f64, f64)]) -> Self {
        let edges = vertices
            .iter()
            .zip(vertices.iter().cycle().skip(1))
            .filter_map(|(&a, &b)| {
                let (dx, dy) = (b.0 - a.0, b.1 - a.1);
                let len = dx.hypot(dy);
                (len > 0.0 && len.is_finite()).then(|| (a, (-dy / len, dx / len)))
            })
            .collect();
        Self { edges }
    }

    /// Distance from a point inside the polygon to its boundary. Inside a
    /// convex polygon that is the distance to the nearest edge's line.
    pub fn distance_to_boundary(&self, (x, y): (f64, f64)) -> f64 {
        self.edges
            .iter()
            .map(|&((ax, ay), (nx, ny))| ((x - ax) * nx + (y - ay) * ny).abs())
            .fold(f64::INFINITY, f64::min)
    }
}

/// Grid spacings (metres) in a 1-2-5 sequence.
const GRID_STEPS_M: &[f64] = &[0.1, 0.2, 0.5, 1.0, 2.0, 5.0, 10.0, 20.0, 50.0, 100.0, 200.0, 500.0, 1000.0];

/// Finest 1-2-5 grid spacing that is at least `min_step_m` and keeps lines at
/// least `min_spacing` apart at `units_per_metre` (pixels or screen points).
/// Falls back to the coarsest step.
pub fn grid_step(units_per_metre: f64, min_spacing: f64, min_step_m: f64) -> f64 {
    GRID_STEPS_M
        .iter()
        .copied()
        .filter(|&step| step >= min_step_m)
        .find(|&step| step * units_per_metre >= min_spacing)
        .unwrap_or(GRID_STEPS_M[GRID_STEPS_M.len() - 1])
}

/// Multiples of `step` within `[a, b]` (in either order).
pub fn grid_multiples(a: f64, b: f64, step: f64) -> impl Iterator<Item = f64> {
    let (lo, hi) = (a.min(b), a.max(b));
    ((lo / step).ceil() as i64..=(hi / step).floor() as i64).map(move |k| k as f64 * step)
}

/// Axis-aligned bounding box in world metres.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct WorldExtent {
    pub x_min: f64,
    pub x_max: f64,
    pub y_min: f64,
    pub y_max: f64,
}

impl WorldExtent {
    /// Smallest extent containing every point, or `None` for an empty iterator.
    pub fn from_points(points: impl IntoIterator<Item = (f64, f64)>) -> Option<Self> {
        points.into_iter().fold(None, |acc, (x, y)| {
            Some(match acc {
                None => Self { x_min: x, x_max: x, y_min: y, y_max: y },
                Some(e) => {
                    Self { x_min: e.x_min.min(x), x_max: e.x_max.max(x), y_min: e.y_min.min(y), y_max: e.y_max.max(y) }
                }
            })
        })
    }

    pub fn corners(&self) -> [(f64, f64); 4] {
        [(self.x_min, self.y_min), (self.x_max, self.y_min), (self.x_max, self.y_max), (self.x_min, self.y_max)]
    }

    pub fn contains(&self, (x, y): (f64, f64)) -> bool {
        (self.x_min..=self.x_max).contains(&x) && (self.y_min..=self.y_max).contains(&y)
    }

    pub fn center(&self) -> (f64, f64) {
        ((self.x_min + self.x_max) * 0.5, (self.y_min + self.y_max) * 0.5)
    }

    pub fn width(&self) -> f64 {
        self.x_max - self.x_min
    }

    pub fn height(&self) -> f64 {
        self.y_max - self.y_min
    }

    pub fn expanded(&self, margin: f64) -> Self {
        Self {
            x_min: self.x_min - margin,
            x_max: self.x_max + margin,
            y_min: self.y_min - margin,
            y_max: self.y_max + margin,
        }
    }

    pub fn union(&self, other: &Self) -> Self {
        Self {
            x_min: self.x_min.min(other.x_min),
            x_max: self.x_max.max(other.x_max),
            y_min: self.y_min.min(other.y_min),
            y_max: self.y_max.max(other.y_max),
        }
    }

    /// Distance from a point inside the extent to its nearest side.
    pub fn distance_to_boundary(&self, (x, y): (f64, f64)) -> f64 {
        (x - self.x_min).min(self.x_max - x).min(y - self.y_min).min(self.y_max - y)
    }

    /// Overlap of two extents, or `None` if they are disjoint.
    pub fn intersect(&self, other: &Self) -> Option<Self> {
        let overlap = Self {
            x_min: self.x_min.max(other.x_min),
            x_max: self.x_max.min(other.x_max),
            y_min: self.y_min.max(other.y_min),
            y_max: self.y_max.min(other.y_max),
        };
        (overlap.x_min <= overlap.x_max && overlap.y_min <= overlap.y_max).then_some(overlap)
    }

    /// Bounding box of this extent after a (possibly rotating) transform.
    pub fn transformed(&self, m: &Matrix3<f64>) -> Self {
        Self::from_points(self.corners().map(|c| transform_point(m, c))).expect("an extent always has four corners")
    }
}

/// Maps a world extent onto a raster canvas. Canvas X grows right with world
/// X; canvas Y grows *down* while world Y grows up, so the Y axis is flipped.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct CanvasTransform {
    /// World area covered by the canvas, margin included.
    pub extent: WorldExtent,
    /// Effective resolution; may be lower than requested if the canvas was clamped.
    pub pixels_per_meter: f64,
    pub width: u32,
    pub height: u32,
}

impl CanvasTransform {
    /// Sizes a canvas for `extent` at `pixels_per_meter`, shrinking the
    /// resolution uniformly so neither side exceeds `max_dim` pixels. The
    /// resulting `extent` is what the whole-pixel canvas actually covers,
    /// anchored at the requested top-left corner.
    pub fn fit(extent: WorldExtent, pixels_per_meter: f64, max_dim: u32) -> Self {
        let requested_w = extent.width() * pixels_per_meter;
        let requested_h = extent.height() * pixels_per_meter;
        let largest_side = requested_w.max(requested_h);

        let ppm = if largest_side > max_dim as f64 {
            pixels_per_meter * max_dim as f64 / largest_side
        } else {
            pixels_per_meter
        };

        let width = ((extent.width() * ppm).round() as u32).clamp(1, max_dim);
        let height = ((extent.height() * ppm).round() as u32).clamp(1, max_dim);
        let covered = WorldExtent {
            x_min: extent.x_min,
            x_max: extent.x_min + f64::from(width) / ppm,
            y_min: extent.y_max - f64::from(height) / ppm,
            y_max: extent.y_max,
        };
        Self { extent: covered, pixels_per_meter: ppm, width, height }
    }

    /// Canvas pixels -> world metres.
    pub fn canvas_to_world_matrix(&self) -> Matrix3<f64> {
        let ppm = self.pixels_per_meter;
        #[rustfmt::skip]
        let m = Matrix3::new(
            1.0 / ppm, 0.0, self.extent.x_min,
            0.0, -1.0 / ppm, self.extent.y_max,
            0.0, 0.0, 1.0,
        );
        m
    }

    pub fn world_to_canvas(&self, (x, y): (f64, f64)) -> (f64, f64) {
        ((x - self.extent.x_min) * self.pixels_per_meter, (self.extent.y_max - y) * self.pixels_per_meter)
    }

    pub fn canvas_to_world(&self, (cx, cy): (f64, f64)) -> (f64, f64) {
        (self.extent.x_min + cx / self.pixels_per_meter, self.extent.y_max - cy / self.pixels_per_meter)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const EPS: f64 = 1e-9;

    fn extent() -> WorldExtent {
        WorldExtent { x_min: -10.0, x_max: 30.0, y_min: -5.0, y_max: 15.0 }
    }

    #[test]
    fn canvas_matrix_inverts_world_to_canvas() {
        let canvas = CanvasTransform::fit(extent(), 25.0, 10_000);
        let world = (12.3, -4.2);
        let back = transform_point(&canvas.canvas_to_world_matrix(), canvas.world_to_canvas(world));
        assert!((back.0 - world.0).abs() < EPS && (back.1 - world.1).abs() < EPS);
    }

    #[test]
    fn canvas_flips_y_axis() {
        let canvas = CanvasTransform::fit(extent(), 10.0, 10_000);
        assert_eq!(canvas.world_to_canvas((-10.0, 15.0)), (0.0, 0.0));
        assert_eq!(canvas.world_to_canvas((30.0, -5.0)), (400.0, 200.0));
    }

    #[test]
    fn canvas_fit_clamps_resolution_to_max_dim() {
        let canvas = CanvasTransform::fit(extent(), 100.0, 1000);
        assert_eq!(canvas.width, 1000);
        assert_eq!(canvas.height, 500);
        assert!((canvas.pixels_per_meter - 25.0).abs() < EPS);
    }

    #[test]
    fn canvas_point_roundtrip() {
        let canvas = CanvasTransform::fit(extent(), 25.0, 10_000);
        let world = (-3.3, 7.1);
        let back = canvas.canvas_to_world(canvas.world_to_canvas(world));
        assert!((back.0 - world.0).abs() < EPS && (back.1 - world.1).abs() < EPS);
    }

    /// Horizon at v = 300: depth `3 - 0.01 v` is negative below it, where the
    /// reference point lives, so "front" is v > 300.
    fn horizon_projection() -> ForwardProjection {
        #[rustfmt::skip]
        let m = Matrix3::new(
            1.0, 0.0, 0.0,
            0.0, 1.0, 0.0,
            0.0, -0.01, 3.0,
        );
        ForwardProjection::new(m, (320.0, 450.0))
    }

    #[test]
    fn forward_projection_rejects_points_beyond_the_horizon() {
        let proj = horizon_projection();
        assert!(proj.apply((320.0, 450.0)).is_some());
        assert!(proj.apply((320.0, 100.0)).is_none());
        assert!(proj.apply((320.0, 300.0)).is_none());
    }

    #[test]
    fn clipping_keeps_only_the_front_part_of_the_image() {
        let proj = horizon_projection();
        let image = [(0.0, 0.0), (640.0, 0.0), (640.0, 480.0), (0.0, 480.0)];
        let clipped = proj.clip_to_front(&image);
        assert_eq!(clipped.len(), 4);
        for p in &clipped {
            assert!(p.1 >= 300.0 - 1e-6, "vertex {p:?} beyond horizon");
        }
        let projected = proj.project_visible(&image);
        assert_eq!(projected.len(), clipped.len(), "every clipped vertex must be projected");
        assert!(projected.iter().all(|(x, y)| x.is_finite() && y.is_finite()));
        // Entirely in front: unchanged.
        let lower = [(0.0, 400.0), (640.0, 400.0), (640.0, 480.0), (0.0, 480.0)];
        assert_eq!(proj.clip_to_front(&lower), lower.to_vec());
    }

    #[test]
    fn extent_intersection() {
        let a = WorldExtent { x_min: 0.0, x_max: 10.0, y_min: 0.0, y_max: 10.0 };
        let b = WorldExtent { x_min: 5.0, x_max: 20.0, y_min: -5.0, y_max: 5.0 };
        assert_eq!(a.intersect(&b), Some(WorldExtent { x_min: 5.0, x_max: 10.0, y_min: 0.0, y_max: 5.0 }));
        let far = WorldExtent { x_min: 50.0, x_max: 60.0, y_min: 0.0, y_max: 1.0 };
        assert_eq!(a.intersect(&far), None);
    }

    #[test]
    fn canvas_extent_matches_whole_pixels() {
        // 10.03 m at 10 px/m rounds to 100 px, which covers exactly 10 m.
        let canvas = CanvasTransform::fit(WorldExtent { x_min: 0.0, x_max: 10.03, y_min: 0.0, y_max: 5.0 }, 10.0, 1000);
        assert_eq!(canvas.width, 100);
        assert!((canvas.extent.x_max - 10.0).abs() < EPS);
        assert_eq!(canvas.world_to_canvas((canvas.extent.x_max, canvas.extent.y_min)), (100.0, 50.0));
    }

    #[test]
    fn grid_step_is_the_finest_readable_spacing() {
        assert_eq!(grid_step(1000.0, 40.0, 0.0), 0.1);
        assert_eq!(grid_step(40.0, 40.0, 0.0), 1.0);
        assert_eq!(grid_step(40.0 / 3.0, 40.0, 0.0), 5.0);
        assert_eq!(grid_step(1000.0, 40.0, 1.0), 1.0, "minimum step respected");
        assert_eq!(grid_step(1e-9, 40.0, 0.0), 1000.0, "falls back to the coarsest step");
    }

    #[test]
    fn grid_multiples_cover_range_in_either_order() {
        let forward: Vec<f64> = grid_multiples(-1.2, 3.1, 1.0).collect();
        assert_eq!(forward, vec![-1.0, 0.0, 1.0, 2.0, 3.0]);
        assert_eq!(grid_multiples(3.1, -1.2, 1.0).collect::<Vec<_>>(), forward);
    }

    #[test]
    fn extent_from_points_and_union() {
        let e = WorldExtent::from_points([(1.0, 2.0), (-3.0, 5.0), (0.0, -1.0)]).unwrap();
        assert_eq!(e, WorldExtent { x_min: -3.0, x_max: 1.0, y_min: -1.0, y_max: 5.0 });
        assert!(WorldExtent::from_points([]).is_none());
        let u = e.union(&WorldExtent { x_min: 0.0, x_max: 9.0, y_min: 0.0, y_max: 1.0 });
        assert_eq!(u, WorldExtent { x_min: -3.0, x_max: 9.0, y_min: -1.0, y_max: 5.0 });
    }

    #[test]
    fn jacobian_matches_finite_differences() {
        let proj = horizon_projection();
        let p = (250.0, 420.0);
        let jacobian = proj.jacobian(p).unwrap();
        let step = 1e-4;
        for (col, (dx, dy)) in [(step, 0.0), (0.0, step)].into_iter().enumerate() {
            let ahead = proj.apply((p.0 + dx, p.1 + dy)).unwrap();
            let behind = proj.apply((p.0 - dx, p.1 - dy)).unwrap();
            let numeric = [(ahead.0 - behind.0) / (2.0 * step), (ahead.1 - behind.1) / (2.0 * step)];
            for (row, expected) in numeric.into_iter().enumerate() {
                assert!((jacobian[(row, col)] - expected).abs() < 1e-6, "J[{row},{col}]");
            }
        }
        assert!(proj.jacobian((320.0, 100.0)).is_none(), "beyond the horizon");
    }

    #[test]
    fn min_singular_value_is_the_weakest_stretch() {
        assert!((min_singular_value(&Matrix2::new(2.0, 0.0, 0.0, 3.0)) - 2.0).abs() < EPS);
        let (sin, cos) = 0.7f64.sin_cos();
        let rotated = Matrix2::new(cos, -sin, sin, cos) * Matrix2::new(4.0, 0.0, 0.0, 0.5);
        assert!((min_singular_value(&rotated) - 0.5).abs() < EPS);
        assert_eq!(min_singular_value(&Matrix2::new(1.0, 2.0, 2.0, 4.0)), 0.0);
        assert_eq!(min_singular_value(&Matrix2::zeros()), 0.0);
    }

    #[test]
    fn distance_to_boundary_of_a_convex_polygon() {
        // A 10 x 4 rectangle with a repeated vertex, in both orientations.
        let outline = [(0.0, 0.0), (10.0, 0.0), (10.0, 0.0), (10.0, 4.0), (0.0, 4.0)];
        let reversed: Vec<_> = outline.iter().rev().copied().collect();
        for polygon in [ConvexPolygon::new(&outline), ConvexPolygon::new(&reversed)] {
            assert!((polygon.distance_to_boundary((1.0, 2.0)) - 1.0).abs() < EPS);
            assert!((polygon.distance_to_boundary((5.0, 3.5)) - 0.5).abs() < EPS);
        }
        let triangle = ConvexPolygon::new(&[(0.0, 0.0), (4.0, 0.0), (0.0, 4.0)]);
        // Nearest to the hypotenuse x + y = 4.
        assert!((triangle.distance_to_boundary((1.5, 1.5)) - 0.5_f64.hypot(0.5)).abs() < EPS);
    }

    #[test]
    fn distance_to_boundary_of_an_extent() {
        let e = WorldExtent { x_min: 0.0, x_max: 10.0, y_min: -2.0, y_max: 2.0 };
        assert!((e.distance_to_boundary((9.0, 0.0)) - 1.0).abs() < EPS);
        assert!((e.distance_to_boundary((5.0, -1.5)) - 0.5).abs() < EPS);
    }
}
