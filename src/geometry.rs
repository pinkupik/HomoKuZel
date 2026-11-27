//! Shared 2D projective geometry: point transforms, world-space bounding
//! boxes, and the world (metres) <-> canvas (pixels) mapping used by every
//! rendered map.

use nalgebra::{Matrix3, Vector3};

/// Applies a 3x3 projective transform to a 2D point (homogeneous divide included).
pub fn transform_point(m: &Matrix3<f64>, (x, y): (f64, f64)) -> (f64, f64) {
    let p = m * Vector3::new(x, y, 1.0);
    (p.x / p.z, p.y / p.z)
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
    /// resolution uniformly so neither side exceeds `max_dim` pixels.
    pub fn fit(extent: WorldExtent, pixels_per_meter: f64, max_dim: u32) -> Self {
        let requested_w = extent.width() * pixels_per_meter;
        let requested_h = extent.height() * pixels_per_meter;
        let largest_side = requested_w.max(requested_h);

        let ppm = if largest_side > max_dim as f64 {
            pixels_per_meter * max_dim as f64 / largest_side
        } else {
            pixels_per_meter
        };

        Self {
            extent,
            pixels_per_meter: ppm,
            width: ((extent.width() * ppm).round() as u32).clamp(1, max_dim),
            height: ((extent.height() * ppm).round() as u32).clamp(1, max_dim),
        }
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
    fn extent_from_points_and_union() {
        let e = WorldExtent::from_points([(1.0, 2.0), (-3.0, 5.0), (0.0, -1.0)]).unwrap();
        assert_eq!(e, WorldExtent { x_min: -3.0, x_max: 1.0, y_min: -1.0, y_max: 5.0 });
        assert!(WorldExtent::from_points([]).is_none());
        let u = e.union(&WorldExtent { x_min: 0.0, x_max: 9.0, y_min: 0.0, y_max: 1.0 });
        assert_eq!(u, WorldExtent { x_min: -3.0, x_max: 9.0, y_min: -1.0, y_max: 5.0 });
    }
}
