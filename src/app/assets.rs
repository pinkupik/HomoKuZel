//! Embedded assets and GPU texture upload.

use egui::{Color32, ColorImage, TextureHandle, TextureId, TextureOptions, Vec2};
use image::imageops;
use image::RgbaImage;

/// The window icon: 256 px, the largest size in assets/icon.ico.
const ICON_BYTES: &[u8] = include_bytes!("../../assets/icon.png");
const LOGO_BYTES: &[u8] = include_bytes!("../../assets/app_logo.jpg");
const TEXTURE_OPTIONS: TextureOptions = TextureOptions::LINEAR;

fn decode(bytes: &[u8]) -> Option<RgbaImage> {
    image::load_from_memory(bytes).ok().map(|img| img.into_rgba8())
}

pub fn window_icon() -> Option<egui::IconData> {
    let icon = decode(ICON_BYTES)?;
    let (width, height) = icon.dimensions();
    Some(egui::IconData { rgba: icon.into_raw(), width, height })
}

pub fn logo_texture(ctx: &egui::Context) -> Option<DisplayTexture> {
    decode(LOGO_BYTES).map(|logo| DisplayTexture::upload(ctx, "app_logo", &logo))
}

/// An image shown on the GPU. The GPU rejects textures with a side above its
/// limit (egui's renderer panics on them), so a larger image is uploaded as a
/// downscaled copy. [`Self::image_size`] stays the original's size, so views
/// stretch the texture over it and everything drawn on top keeps using the
/// original's pixel coordinates.
pub struct DisplayTexture {
    handle: TextureHandle,
    image_size: Vec2,
}

impl DisplayTexture {
    pub fn upload(ctx: &egui::Context, name: impl Into<String>, image: &RgbaImage) -> Self {
        let handle = ctx.load_texture(name, color_image(image, max_texture_side(ctx)), TEXTURE_OPTIONS);
        Self { handle, image_size: size_of(image) }
    }

    /// Replaces the contents (any size) without allocating a new texture.
    pub fn replace(&mut self, ctx: &egui::Context, image: &RgbaImage) {
        self.handle.set(color_image(image, max_texture_side(ctx)), TEXTURE_OPTIONS);
        self.image_size = size_of(image);
    }

    pub fn id(&self) -> TextureId {
        self.handle.id()
    }

    /// Size of the image this texture shows, in that image's pixels (not the
    /// texture's, which may be smaller).
    pub fn image_size(&self) -> Vec2 {
        self.image_size
    }
}

/// The largest texture side the GPU accepts, as reported by the renderer.
fn max_texture_side(ctx: &egui::Context) -> u32 {
    ctx.input(|i| u32::try_from(i.max_texture_side).unwrap_or(u32::MAX))
}

fn size_of(image: &RgbaImage) -> Vec2 {
    Vec2::new(image.width() as f32, image.height() as f32)
}

/// The image as egui texture data, downscaled to fit `max_side` if needed.
fn color_image(image: &RgbaImage, max_side: u32) -> ColorImage {
    match fitted_size(image.dimensions(), max_side) {
        None => {
            let size = [image.width() as usize, image.height() as usize];
            ColorImage::from_rgba_unmultiplied(size, image.as_raw())
        }
        // Averaged premultiplied, so transparent pixels don't darken their
        // neighbours' colours.
        Some((width, height)) => {
            let small = imageops::thumbnail(&premultiplied(image), width, height);
            ColorImage::from_rgba_premultiplied([width as usize, height as usize], small.as_raw())
        }
    }
}

/// The size, keeping the aspect ratio, at which neither side of an image of
/// `(width, height)` exceeds `max_side`. `None` if it already fits.
fn fitted_size((width, height): (u32, u32), max_side: u32) -> Option<(u32, u32)> {
    let longest = width.max(height);
    if longest <= max_side {
        return None;
    }
    let scale = f64::from(max_side) / f64::from(longest);
    let shrink = |side: u32| ((f64::from(side) * scale).round() as u32).clamp(1, max_side);
    Some((shrink(width), shrink(height)))
}

/// The image with colour premultiplied by alpha, the way egui stores textures.
fn premultiplied(image: &RgbaImage) -> RgbaImage {
    let mut out = image.clone();
    for pixel in out.pixels_mut() {
        let [r, g, b, a] = pixel.0;
        pixel.0 = Color32::from_rgba_unmultiplied(r, g, b, a).to_array();
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use image::Rgba;

    #[test]
    fn images_within_the_limit_keep_their_size() {
        assert_eq!(fitted_size((4000, 3000), 4000), None);
        assert_eq!(fitted_size((1, 1), 1), None);
    }

    #[test]
    fn larger_images_shrink_to_the_limit_keeping_aspect() {
        assert_eq!(fitted_size((8000, 6000), 4096), Some((4096, 3072)));
        assert_eq!(fitted_size((3000, 9000), 2048), Some((683, 2048)));
    }

    #[test]
    fn extreme_aspect_never_shrinks_a_side_to_zero() {
        assert_eq!(fitted_size((100_000, 2), 1000), Some((1000, 1)));
    }

    #[test]
    fn oversized_upload_fits_the_gpu_but_reports_the_original_size() {
        let ctx = egui::Context::default();
        let max_side = max_texture_side(&ctx);
        let image = RgbaImage::from_pixel(max_side + 1, 2, Rgba([10, 20, 30, 255]));
        let texture = DisplayTexture::upload(&ctx, "oversized", &image);
        let [width, height] = texture.handle.size();
        assert!(width <= max_side as usize && height <= max_side as usize);
        assert_eq!(texture.image_size(), Vec2::new((max_side + 1) as f32, 2.0));
    }

    #[test]
    fn downscaling_ignores_the_colour_of_transparent_pixels() {
        // Each output pixel averages one opaque grey and one transparent black.
        let image = RgbaImage::from_fn(4, 1, |x, _| match x % 2 {
            0 => Rgba([200, 200, 200, 255]),
            _ => Rgba([0, 0, 0, 0]),
        });
        let shown = color_image(&image, 2);
        let [r, g, b, a] = shown.pixels[0].to_srgba_unmultiplied();
        assert!(a.abs_diff(128) <= 1, "alpha {a}");
        for channel in [r, g, b] {
            assert!(channel.abs_diff(200) <= 2, "colour darkened to {channel}");
        }
    }
}
