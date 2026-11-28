//! Loading photos upright. Cameras often store pixels in sensor order and
//! record the intended rotation in EXIF; the decoded image is rotated to match,
//! and reference points saved in the stored order are brought along.

use std::path::Path;

use image::metadata::Orientation;
use image::{DynamicImage, ImageDecoder, ImageReader, RgbaImage};

use crate::project::{PixelFrame, PointRecord};

/// A decoded photo, already turned upright.
pub struct Photo {
    pub pixels: RgbaImage,
    /// The EXIF orientation that was applied to the stored pixels.
    pub orientation: Orientation,
}

/// Decodes a photo and applies its EXIF orientation. Used by the GUI and the
/// CLI, so both see the same pixels.
pub fn load(path: &Path) -> anyhow::Result<Photo> {
    let mut decoder = ImageReader::open(path)?.with_guessed_format()?.into_decoder()?;
    let orientation = decoder.orientation()?;
    let mut image = DynamicImage::from_decoder(decoder)?;
    image.apply_orientation(orientation);
    Ok(Photo { pixels: image.into_rgba8(), orientation })
}

/// The points in the upright photo's pixel frame, or `None` if they already
/// are (upright already, or a photo with nothing to rotate).
pub fn upright_points(
    points: &[PointRecord],
    frame: PixelFrame,
    orientation: Orientation,
    upright_size: (u32, u32),
) -> Option<Vec<PointRecord>> {
    if frame == PixelFrame::Upright || orientation == Orientation::NoTransforms {
        return None;
    }
    let stored_size = stored_size(orientation, upright_size);
    let upright = |point: &PointRecord| {
        let (pixel_u, pixel_v) = upright_pixel(orientation, stored_size, (point.pixel_u, point.pixel_v));
        PointRecord { pixel_u, pixel_v, ..point.clone() }
    };
    Some(points.iter().map(upright).collect())
}

/// Size of the stored image, given the upright one.
fn stored_size(orientation: Orientation, (width, height): (u32, u32)) -> (u32, u32) {
    if swaps_axes(orientation) {
        (height, width)
    } else {
        (width, height)
    }
}

fn swaps_axes(orientation: Orientation) -> bool {
    matches!(
        orientation,
        Orientation::Rotate90 | Orientation::Rotate270 | Orientation::Rotate90FlipH | Orientation::Rotate270FlipH
    )
}

/// Where a stored-image position (corner convention) ends up after
/// `DynamicImage::apply_orientation`. Rotations are clockwise.
fn upright_pixel(orientation: Orientation, stored_size: (u32, u32), pixel: (f64, f64)) -> (f64, f64) {
    let size = (f64::from(stored_size.0), f64::from(stored_size.1));
    let steps: &[Step] = match orientation {
        Orientation::NoTransforms => &[],
        Orientation::Rotate90 => &[Step::Rotate90],
        Orientation::Rotate180 => &[Step::Rotate180],
        Orientation::Rotate270 => &[Step::Rotate270],
        Orientation::FlipHorizontal => &[Step::FlipHorizontal],
        Orientation::FlipVertical => &[Step::FlipVertical],
        Orientation::Rotate90FlipH => &[Step::Rotate90, Step::FlipHorizontal],
        Orientation::Rotate270FlipH => &[Step::Rotate270, Step::FlipHorizontal],
    };
    steps.iter().fold((pixel, size), |(p, s), step| step.apply(p, s)).0
}

#[derive(Clone, Copy)]
enum Step {
    Rotate90,
    Rotate180,
    Rotate270,
    FlipHorizontal,
    FlipVertical,
}

impl Step {
    /// Maps a position and the image size through one step.
    fn apply(self, (u, v): (f64, f64), (w, h): (f64, f64)) -> ((f64, f64), (f64, f64)) {
        match self {
            Step::Rotate90 => ((h - v, u), (h, w)),
            Step::Rotate180 => ((w - u, h - v), (w, h)),
            Step::Rotate270 => ((v, w - u), (h, w)),
            Step::FlipHorizontal => ((w - u, v), (w, h)),
            Step::FlipVertical => ((u, h - v), (w, h)),
        }
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    const ALL: [Orientation; 8] = [
        Orientation::NoTransforms,
        Orientation::Rotate90,
        Orientation::Rotate180,
        Orientation::Rotate270,
        Orientation::FlipHorizontal,
        Orientation::FlipVertical,
        Orientation::Rotate90FlipH,
        Orientation::Rotate270FlipH,
    ];

    /// Every pixel of a 3×2 image has its own colour, so the pixel a stored
    /// position lands on identifies the mapping exactly.
    fn distinct_pixels() -> RgbaImage {
        RgbaImage::from_fn(3, 2, |x, y| image::Rgba([x as u8, y as u8, 0, 255]))
    }

    #[test]
    fn point_mapping_matches_how_the_image_crate_rotates_pixels() {
        let stored = distinct_pixels();
        for orientation in ALL {
            let mut upright = DynamicImage::ImageRgba8(stored.clone());
            upright.apply_orientation(orientation);
            let upright = upright.into_rgba8();
            assert_eq!(stored_size(orientation, upright.dimensions()), stored.dimensions(), "{orientation:?}");
            for (x, y, colour) in stored.enumerate_pixels() {
                let centre = (f64::from(x) + 0.5, f64::from(y) + 0.5);
                let (u, v) = upright_pixel(orientation, stored.dimensions(), centre);
                assert_eq!(upright.get_pixel(u as u32, v as u32), colour, "{orientation:?} at ({x}, {y})");
            }
        }
    }

    fn point(pixel_u: f64, pixel_v: f64) -> PointRecord {
        PointRecord { label: "P1".into(), pixel_u, pixel_v, world_x: 1.0, world_y: 2.0 }
    }

    #[test]
    fn only_stored_frame_points_of_a_rotated_photo_are_converted() {
        let points = [point(10.0, 20.0)];
        let upright_size = (50, 100); // stored as 100×50
        let converted = upright_points(&points, PixelFrame::Stored, Orientation::Rotate90, upright_size).unwrap();
        assert_eq!((converted[0].pixel_u, converted[0].pixel_v), (30.0, 10.0));
        assert_eq!((converted[0].world_x, converted[0].world_y), (1.0, 2.0), "world coordinates are untouched");
        assert!(upright_points(&points, PixelFrame::Upright, Orientation::Rotate90, upright_size).is_none());
        assert!(upright_points(&points, PixelFrame::Stored, Orientation::NoTransforms, upright_size).is_none());
    }

    /// A JPEG whose EXIF says "rotate 90° clockwise" (orientation 6).
    pub(crate) fn jpeg_rotated_90(width: u32, height: u32) -> Vec<u8> {
        let mut jpeg = Vec::new();
        image::RgbImage::new(width, height)
            .write_to(&mut std::io::Cursor::new(&mut jpeg), image::ImageFormat::Jpeg)
            .unwrap();
        // Little-endian TIFF with one IFD entry: Orientation (0x0112), SHORT, 1, value 6.
        let mut exif = b"Exif\0\0II*\0\x08\0\0\0\x01\0".to_vec();
        exif.extend_from_slice(&[0x12, 0x01, 3, 0, 1, 0, 0, 0, 6, 0, 0, 0, 0, 0, 0, 0]);
        let segment_len = u16::try_from(exif.len() + 2).unwrap().to_be_bytes();
        let mut app1 = vec![0xFF, 0xE1, segment_len[0], segment_len[1]];
        app1.extend_from_slice(&exif);
        jpeg.splice(2..2, app1); // right after the SOI marker
        jpeg
    }

    #[test]
    fn loading_applies_the_exif_orientation() {
        let dir = std::env::temp_dir().join(format!("homokuzel_exif_{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("rotated.jpg");
        std::fs::write(&path, jpeg_rotated_90(16, 8)).unwrap();
        let photo = load(&path).unwrap();
        assert_eq!(photo.orientation, Orientation::Rotate90);
        assert_eq!(photo.pixels.dimensions(), (8, 16), "stored 16×8, shown upright as 8×16");
        std::fs::remove_dir_all(dir).ok();
    }
}
