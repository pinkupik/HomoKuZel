//! Colours and thresholds shared across the GUI.

use egui::Color32;

pub const ACCENT: Color32 = Color32::from_rgb(80, 160, 255);
pub const HIGHLIGHT: Color32 = Color32::from_rgb(180, 220, 255);
pub const QUICK_START: Color32 = Color32::from_rgb(255, 200, 80);
pub const SUCCESS: Color32 = Color32::from_rgb(80, 220, 100);
pub const WARNING: Color32 = Color32::from_rgb(230, 200, 60);
pub const ERROR: Color32 = Color32::from_rgb(230, 70, 70);
pub const NEUTRAL_TEXT: Color32 = Color32::from_gray(200);
pub const UNCALIBRATED_POINT: Color32 = Color32::from_rgb(90, 160, 230);
pub const PHOTO_BACKGROUND: Color32 = Color32::from_gray(30);
pub const MAP_BACKGROUND: Color32 = Color32::from_gray(20);

/// Reprojection error (metres) below which a point counts as accurate.
pub const GOOD_ERROR_M: f64 = 0.05;
/// Reprojection error (metres) below which a point is acceptable but suspect.
pub const FAIR_ERROR_M: f64 = 0.20;

pub fn reprojection_error_color(error_m: f64) -> Color32 {
    if error_m < GOOD_ERROR_M {
        SUCCESS
    } else if error_m < FAIR_ERROR_M {
        WARNING
    } else {
        ERROR
    }
}

/// Vertical gap between blocks inside dialogs.
pub const DIALOG_SPACING: f32 = 8.0;
