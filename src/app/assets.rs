//! Embedded assets and GPU texture upload.

use egui::{ColorImage, TextureHandle, TextureOptions};
use image::RgbaImage;

/// The window icon: 256 px, the largest size in assets/icon.ico.
const ICON_BYTES: &[u8] = include_bytes!("../../assets/icon.png");
const LOGO_BYTES: &[u8] = include_bytes!("../../assets/app_logo.jpg");

fn decode(bytes: &[u8]) -> Option<RgbaImage> {
    image::load_from_memory(bytes).ok().map(|img| img.into_rgba8())
}

pub fn window_icon() -> Option<egui::IconData> {
    let icon = decode(ICON_BYTES)?;
    let (width, height) = icon.dimensions();
    Some(egui::IconData { rgba: icon.into_raw(), width, height })
}

pub fn logo_texture(ctx: &egui::Context) -> Option<TextureHandle> {
    decode(LOGO_BYTES).map(|logo| upload_rgba(ctx, "app_logo", &logo))
}

/// Uploads an RGBA image as a new texture.
pub fn upload_rgba(ctx: &egui::Context, name: impl Into<String>, image: &RgbaImage) -> TextureHandle {
    upload(ctx, name, color_image(image))
}

/// Uploads an image already converted with [`color_image`] (which can be
/// done on a worker thread) as a new texture.
pub fn upload(ctx: &egui::Context, name: impl Into<String>, image: ColorImage) -> TextureHandle {
    ctx.load_texture(name, image, TextureOptions::LINEAR)
}

/// Replaces a texture's contents (any size) without allocating a new texture.
pub fn replace_rgba(texture: &mut TextureHandle, image: &RgbaImage) {
    texture.set(color_image(image), TextureOptions::LINEAR);
}

/// An RGBA image in the form textures are made from.
pub fn color_image(image: &RgbaImage) -> ColorImage {
    let size = [image.width() as usize, image.height() as usize];
    ColorImage::from_rgba_unmultiplied(size, image.as_raw())
}
