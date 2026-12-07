//! Sessions for tests of the GUI logic.

use std::sync::Arc;

use image::{Rgba, RgbaImage};

use super::image_tab::LoadedImage;
use super::preferences::Preferences;
use super::{assets, HomoKuzelApp};

const IMAGE_SIZE: u32 = 64;

/// A session with `count` calibrated tabs (a 1 px = 1 cm square each).
pub fn app_with_calibrated_tabs(count: usize) -> HomoKuzelApp {
    let ctx = egui::Context::default();
    let mut app = HomoKuzelApp::with_preferences(&ctx, Preferences::default());
    while app.tabs.len() < count {
        app.push_tab();
    }
    let pixels = RgbaImage::from_pixel(IMAGE_SIZE, IMAGE_SIZE, Rgba([128, 128, 128, 255]));
    for tab in &mut app.tabs {
        let texture = assets::upload_rgba(&ctx, format!("test_{}", tab.id), &pixels);
        tab.image = Some(LoadedImage { pixels: Arc::new(pixels.clone()), texture });
        let size = f64::from(IMAGE_SIZE);
        for (u, v) in [(0.0, 0.0), (size, 0.0), (size, size), (0.0, size)] {
            tab.add_point((u, v), (u / 100.0, -v / 100.0));
        }
        tab.recompute(&app.settings);
        assert!(tab.is_calibrated());
    }
    app
}
