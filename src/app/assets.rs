//! Embedded assets and GPU texture upload.

use egui::{ColorImage, TextureHandle, TextureOptions};
use image::RgbaImage;

const LOGO_BYTES: &[u8] = include_bytes!("../../assets/app_logo.jpg");

fn decode_logo() -> Option<RgbaImage> {
    image::load_from_memory(LOGO_BYTES).ok().map(|img| img.into_rgba8())
}

pub fn window_icon() -> Option<egui::IconData> {
    let logo = decode_logo()?;
    let (width, height) = logo.dimensions();
    Some(egui::IconData { rgba: logo.into_raw(), width, height })
}

pub fn logo_texture(ctx: &egui::Context) -> Option<TextureHandle> {
    decode_logo().map(|logo| upload_rgba(ctx, "app_logo", &logo))
}

/// Uploads (or replaces, when `name` is reused) an RGBA image as a texture.
pub fn upload_rgba(ctx: &egui::Context, name: impl Into<String>, image: &RgbaImage) -> TextureHandle {
    let size = [image.width() as usize, image.height() as usize];
    let color_image = ColorImage::from_rgba_unmultiplied(size, image.as_raw());
    ctx.load_texture(name, color_image, TextureOptions::LINEAR)
}
