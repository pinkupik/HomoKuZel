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

/// Uploads an RGBA image as a new texture.
pub fn upload_rgba(ctx: &egui::Context, name: impl Into<String>, image: &RgbaImage) -> TextureHandle {
    ctx.load_texture(name, color_image(image), TextureOptions::LINEAR)
}

/// Replaces a texture's contents (any size) without allocating a new texture.
pub fn replace_rgba(texture: &mut TextureHandle, image: &RgbaImage) {
    texture.set(color_image(image), TextureOptions::LINEAR);
}

fn color_image(image: &RgbaImage) -> ColorImage {
    let size = [image.width() as usize, image.height() as usize];
    ColorImage::from_rgba_unmultiplied(size, image.as_raw())
}
