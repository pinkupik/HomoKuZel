//! Turns one image's reference points into everything needed to render it on
//! the ground plane. Shared by the GUI and the headless export so both
//! calibrate identically.

use std::fmt;

use crate::geometry::{centroid, ForwardProjection, WorldExtent};
use crate::homography::{self, Correspondence, HomographyResult};
use crate::project::PointRecord;

/// A homography needs at least four non-collinear correspondences.
pub const MIN_POINTS: usize = homography::MIN_CORRESPONDENCES;

#[derive(Debug, Clone)]
pub struct Calibration {
    pub fit: HomographyResult,
    /// Image pixels -> world metres, restricted to ground in front of the camera.
    pub img_to_world: ForwardProjection,
    /// World metres -> image pixels, restricted to ground in front of the
    /// camera (the direction the inverse-mapped renderer needs).
    pub world_to_img: ForwardProjection,
    /// Ground-plane area covered by the image, without render margin.
    pub image_extent: WorldExtent,
    /// Per point: RMS error (metres) of the remaining points' fit if this
    /// one is removed (see [`homography::rms_without_each`]). A value far
    /// below the others marks the likely bad point.
    pub rms_without_each: Vec<Option<f64>>,
}

#[derive(Debug)]
pub enum CalibrationError {
    NotEnoughPoints {
        have: usize,
    },
    SolverFailed(anyhow::Error),
    /// The fitted homography cannot be inverted (collinear or duplicate points).
    Singular,
    /// No part of the photo maps to ground within range of the reference points.
    NoVisibleGround,
}

impl fmt::Display for CalibrationError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::NotEnoughPoints { have } => write!(f, "Need at least {MIN_POINTS} points ({have} so far)."),
            Self::SolverFailed(e) => write!(f, "Homography failed: {e}"),
            Self::Singular => write!(f, "Homography is singular (points may be collinear or duplicated)."),
            Self::NoVisibleGround => {
                write!(f, "No ground in front of the camera within range (check the reference points).")
            }
        }
    }
}

impl std::error::Error for CalibrationError {}

/// Fits the image -> world homography and determines which ground it covers.
///
/// `max_range_m` bounds the covered area to the reference points' bounding
/// box grown by that many metres: near the horizon one pixel spans huge,
/// badly extrapolated distances that would otherwise dominate the canvas.
pub fn calibrate(
    points: &[PointRecord],
    image_size: (u32, u32),
    max_range_m: f64,
) -> Result<Calibration, CalibrationError> {
    if points.len() < MIN_POINTS {
        return Err(CalibrationError::NotEnoughPoints { have: points.len() });
    }

    let correspondences: Vec<Correspondence> = points.iter().map(PointRecord::correspondence).collect();
    let fit = homography::solve_homography(&correspondences).map_err(CalibrationError::SolverFailed)?;
    let h_world_to_img = fit.h_world_to_img.ok_or(CalibrationError::Singular)?;

    let pixel_centroid = centroid(correspondences.iter().map(|c| c.pixel));
    let world_centroid = centroid(correspondences.iter().map(|c| c.world));
    let img_to_world = ForwardProjection::new(fit.h_img_to_world, pixel_centroid);
    let world_to_img = ForwardProjection::new(h_world_to_img, world_centroid);

    let reference_extent =
        WorldExtent::from_points(correspondences.iter().map(|c| c.world)).expect("at least MIN_POINTS points");
    let image_extent = visible_ground_extent(image_size, &img_to_world)
        .and_then(|visible| visible.intersect(&reference_extent.expanded(max_range_m)))
        .ok_or(CalibrationError::NoVisibleGround)?;

    Ok(Calibration {
        rms_without_each: homography::rms_without_each(&correspondences),
        fit,
        img_to_world,
        world_to_img,
        image_extent,
    })
}

/// World bounding box of the part of the image that shows ground in front of
/// the camera.
pub fn visible_ground_extent(image_size: (u32, u32), img_to_world: &ForwardProjection) -> Option<WorldExtent> {
    WorldExtent::from_points(visible_ground_outline(image_size, img_to_world))
}

/// World outline of the ground the image shows in front of the camera: the
/// image rectangle clipped at the horizon, then projected. A convex polygon,
/// because the clipped rectangle lies on one side of the vanishing line.
pub fn visible_ground_outline((width, height): (u32, u32), img_to_world: &ForwardProjection) -> Vec<(f64, f64)> {
    let (w, h) = (f64::from(width), f64::from(height));
    let image_outline = [(0.0, 0.0), (w, 0.0), (w, h), (0.0, h)];
    img_to_world.project_visible(&image_outline)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::geometry::transform_point;
    use nalgebra::Matrix3;

    const NO_RANGE_LIMIT: f64 = f64::INFINITY;

    /// A tilted camera: depth `3 - 0.01 v` puts the horizon at v = 300 of a
    /// 640x480 photo, so the top part of the frame is sky.
    fn oblique_points() -> Vec<PointRecord> {
        #[rustfmt::skip]
        let h_true = Matrix3::new(
            0.02, 0.0, -6.4,
            0.0, 0.01, -4.0,
            0.0, -0.01, 3.0,
        );
        [(100.0, 470.0), (540.0, 470.0), (500.0, 380.0), (140.0, 380.0), (320.0, 420.0)]
            .iter()
            .enumerate()
            .map(|(i, &(u, v))| {
                let (x, y) = transform_point(&h_true, (u, v));
                PointRecord { label: format!("P{i}"), pixel_u: u, pixel_v: v, world_x: x, world_y: y }
            })
            .collect()
    }

    /// Reference points below a horizon at row `horizon_v` of a 640x480
    /// photo (depth `horizon_v - v` scaled by `tilt`).
    fn points_below_horizon(horizon_v: f64, tilt: f64) -> Vec<PointRecord> {
        #[rustfmt::skip]
        let h = Matrix3::new(
            0.02, 0.0, -6.4,
            0.0, 0.01, -4.0,
            0.0, -tilt, tilt * horizon_v,
        );
        let near = 470.0;
        let far = horizon_v + (near - horizon_v) * 0.4;
        [(100.0, near), (540.0, near), (500.0, far), (140.0, far), (320.0, (near + far) / 2.0)]
            .iter()
            .map(|&(u, v)| {
                let (x, y) = transform_point(&h, (u, v));
                PointRecord { label: String::new(), pixel_u: u, pixel_v: v, world_x: x, world_y: y }
            })
            .collect()
    }

    /// When the horizon is inside the frame the visible ground is unbounded,
    /// so the range limit must be reached on at least one side.
    #[test]
    fn extent_reaches_range_limit_whenever_horizon_is_in_frame() {
        let range = 50.0;
        let mut failures = Vec::new();
        for horizon_v in (20..=440).step_by(7).map(f64::from) {
            for tilt in [0.001, 0.01, 0.37] {
                let points = points_below_horizon(horizon_v, tilt);
                let cal = calibrate(&points, (640, 480), range).unwrap();
                let reference = WorldExtent::from_points(points.iter().map(|p| (p.world_x, p.world_y))).unwrap();
                let e = cal.image_extent;
                let reach = [
                    e.x_max - reference.x_max,
                    reference.x_min - e.x_min,
                    e.y_max - reference.y_max,
                    reference.y_min - e.y_min,
                ]
                .into_iter()
                .fold(f64::MIN, f64::max);
                if (reach - range).abs() > 1e-6 {
                    failures.push((horizon_v, tilt, reach));
                }
            }
        }
        assert!(
            failures.is_empty(),
            "{} cases stop short of the range: {:?}",
            failures.len(),
            &failures[..failures.len().min(5)]
        );
    }

    #[test]
    fn oblique_photo_extent_excludes_sky() {
        let cal = calibrate(&oblique_points(), (640, 480), NO_RANGE_LIMIT).unwrap();
        let e = cal.image_extent;
        assert!([e.x_min, e.x_max, e.y_min, e.y_max].iter().all(|v| v.is_finite()), "{e:?}");
        // Every reference point must be inside the visible extent.
        for p in oblique_points() {
            assert!(p.world_x >= e.x_min && p.world_x <= e.x_max, "{p:?} outside {e:?}");
            assert!(p.world_y >= e.y_min && p.world_y <= e.y_max, "{p:?} outside {e:?}");
        }
    }

    #[test]
    fn range_limit_bounds_extent_around_reference_points() {
        let range = 10.0;
        let cal = calibrate(&oblique_points(), (640, 480), range).unwrap();
        let reference = WorldExtent::from_points(oblique_points().iter().map(|p| (p.world_x, p.world_y))).unwrap();
        let limit = reference.expanded(range);
        let e = cal.image_extent;
        assert!(e.x_min >= limit.x_min && e.x_max <= limit.x_max && e.y_min >= limit.y_min && e.y_max <= limit.y_max);
    }

    #[test]
    fn ground_behind_the_camera_is_not_sampled() {
        let cal = calibrate(&oblique_points(), (640, 480), NO_RANGE_LIMIT).unwrap();
        let p = &oblique_points()[0];
        assert!(cal.world_to_img.apply((p.world_x, p.world_y)).is_some());
        // Mirror the point through the horizon's world preimage: far "behind".
        let behind = (p.world_x, -1e6);
        let ahead = (p.world_x, 1e6);
        let rejected = [behind, ahead].iter().filter(|w| cal.world_to_img.apply(**w).is_none()).count();
        assert_eq!(rejected, 1, "exactly one direction lies behind the camera");
    }

    #[test]
    fn removing_the_bad_point_leaves_a_consistent_fit() {
        let mut points = oblique_points();
        points.push(PointRecord { label: "P5".into(), pixel_u: 320.0, pixel_v: 450.0, world_x: 0.0, world_y: 0.0 });
        let exact_y = {
            let cal = calibrate(&points[..5], (640, 480), NO_RANGE_LIMIT).unwrap();
            transform_point(&cal.fit.h_img_to_world, (320.0, 450.0)).1
        };
        points[5].world_y = exact_y + 1.0; // one point typed 1 m off
        let cal = calibrate(&points, (640, 480), NO_RANGE_LIMIT).unwrap();

        let rms = |i: usize| cal.rms_without_each[i].expect("6 points: every 5-point subset is overdetermined");
        let culprit = (0..points.len()).min_by(|&a, &b| rms(a).total_cmp(&rms(b)));
        assert_eq!(culprit, Some(5));
        assert!(rms(5) < 1e-6, "the five correct points fit exactly");
        assert!((0..5).all(|i| rms(i) > 0.01), "with the bad point kept the fit is visibly off");
    }

    #[test]
    fn removal_rms_needs_an_overdetermined_remainder() {
        let cal = calibrate(&oblique_points(), (640, 480), NO_RANGE_LIMIT).unwrap();
        assert!(cal.rms_without_each.iter().all(Option::is_none), "5 points leave exactly-determined subsets");
    }
}
