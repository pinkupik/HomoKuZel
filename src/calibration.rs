//! Turns one image's reference points into everything needed to render it on
//! the ground plane. Shared by the GUI and the headless export so both
//! calibrate identically.

use std::fmt;

use nalgebra::Matrix3;

use crate::geometry::WorldExtent;
use crate::homography::{self, HomographyResult};
use crate::project::PointRecord;
use crate::warp;

/// A homography needs at least four non-collinear correspondences.
pub const MIN_POINTS: usize = 4;

#[derive(Debug, Clone)]
pub struct Calibration {
    pub fit: HomographyResult,
    /// World metres -> image pixels (the direction the inverse-mapped warp needs).
    pub h_world_to_img: Matrix3<f64>,
    /// Ground-plane area covered by the image, without render margin.
    pub image_extent: WorldExtent,
}

#[derive(Debug)]
pub enum CalibrationError {
    NotEnoughPoints {
        have: usize,
    },
    SolverFailed(anyhow::Error),
    /// The fitted homography cannot be inverted (collinear or duplicate points).
    Singular,
}

impl fmt::Display for CalibrationError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::NotEnoughPoints { have } => {
                write!(f, "Need at least {MIN_POINTS} points ({have} so far).")
            }
            Self::SolverFailed(e) => write!(f, "Homography failed: {e}"),
            Self::Singular => {
                write!(f, "Homography is singular (points may be collinear or duplicated).")
            }
        }
    }
}

impl std::error::Error for CalibrationError {}

pub fn calibrate(points: &[PointRecord], image_size: (u32, u32)) -> Result<Calibration, CalibrationError> {
    if points.len() < MIN_POINTS {
        return Err(CalibrationError::NotEnoughPoints { have: points.len() });
    }

    let correspondences: Vec<_> = points.iter().map(PointRecord::correspondence).collect();
    let fit = homography::solve_homography(&correspondences).map_err(CalibrationError::SolverFailed)?;
    let h_world_to_img = fit.h_world_to_img.ok_or(CalibrationError::Singular)?;
    let image_extent = warp::compute_extent(image_size, &fit.h_img_to_world);

    Ok(Calibration { fit, h_world_to_img, image_extent })
}
