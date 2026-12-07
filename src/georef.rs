//! Georeference sidecars for exported map PNGs, so other tools know where
//! every pixel lies in world metres.
//!
//! - `<stem>.pgw`: an ESRI world file (the GIS standard): pixel size and the
//!   world position of the top-left pixel's centre.
//! - `<stem>.georef.json`: the same, self-describing, for simulators/scripts.

use std::path::{Path, PathBuf};

use anyhow::Context as _;
use serde::Serialize;

use crate::geometry::CanvasTransform;
use crate::progress::{Cancelled, Progress};
use crate::project::RenderSettings;
use crate::warp::{self, MapLayer, RenderParams, RenderedMap};

const WORLD_FILE_EXTENSION: &str = "pgw";
const JSON_SUFFIX: &str = "georef.json";
/// Progress stage while the PNG is encoded and written (not countable).
const WRITE_STAGE: &str = "Writing PNG";
const AXES_DESCRIPTION: &str = "metres; +x right (east of image), +y up (north of image); pixel rows go down";

#[derive(Debug, Serialize)]
struct GeorefJson {
    width_px: u32,
    height_px: u32,
    pixels_per_meter: f64,
    /// World coordinates (metres) of the image's top-left corner.
    top_left: [f64; 2],
    /// World area covered by the whole image.
    extent: Extent,
    axes: &'static str,
}

#[derive(Debug, Serialize)]
struct Extent {
    x_min: f64,
    x_max: f64,
    y_min: f64,
    y_max: f64,
}

/// The six lines of an ESRI world file for `canvas`.
pub fn world_file(canvas: &CanvasTransform) -> String {
    let pixel = 1.0 / canvas.pixels_per_meter;
    // Centre of the top-left pixel.
    let (x, y) = canvas.canvas_to_world((0.5, 0.5));
    format!("{pixel}\n0\n0\n{}\n{x}\n{y}\n", -pixel)
}

fn georef_json(canvas: &CanvasTransform) -> GeorefJson {
    let e = canvas.extent;
    GeorefJson {
        width_px: canvas.width,
        height_px: canvas.height,
        pixels_per_meter: canvas.pixels_per_meter,
        top_left: [e.x_min, e.y_max],
        extent: Extent { x_min: e.x_min, x_max: e.x_max, y_min: e.y_min, y_max: e.y_max },
        axes: AXES_DESCRIPTION,
    }
}

/// Sidecar paths for an exported image, e.g. `map.png` -> `map.pgw`,
/// `map.georef.json`.
pub fn sidecar_paths(image: &Path) -> [PathBuf; 2] {
    [image.with_extension(WORLD_FILE_EXTENSION), image.with_extension(JSON_SUFFIX)]
}

/// Writes both sidecars next to `image`.
pub fn write_sidecars(image: &Path, canvas: &CanvasTransform) -> anyhow::Result<()> {
    let [world_path, json_path] = sidecar_paths(image);
    std::fs::write(&world_path, world_file(canvas)).with_context(|| format!("writing {}", world_path.display()))?;
    let json = serde_json::to_vec_pretty(&georef_json(canvas))?;
    std::fs::write(&json_path, json).with_context(|| format!("writing {}", json_path.display()))
}

/// Renders the enabled `layers` at export resolution, optionally with the
/// metric grid baked in, and saves them as a georeferenced PNG: the export of
/// the GUI and the CLI alike. Returns the canvas actually used, or `None`
/// without enabled layers. Once `progress` is cancelled it stops with
/// `Err(Cancelled)`; that is only possible before anything is written.
pub fn export_map(
    layers: &[MapLayer],
    settings: &RenderSettings,
    with_grid: bool,
    path: &Path,
    progress: &Progress,
) -> Result<anyhow::Result<Option<CanvasTransform>>, Cancelled> {
    let params = RenderParams::new(settings, warp::EXPORT_MAX_CANVAS_DIM);
    let Some(mut map) = warp::render_map(layers, &params, progress)? else { return Ok(Ok(None)) };
    if with_grid {
        warp::draw_grid_overlay(&mut map.image, &map.canvas);
    }
    progress.begin(WRITE_STAGE, 0);
    Ok(save_georeferenced_png(&map, path).map(|()| Some(map.canvas)))
}

/// Saves a rendered map as PNG (whatever the file name says) plus both
/// georeference sidecars.
fn save_georeferenced_png(map: &RenderedMap, path: &Path) -> anyhow::Result<()> {
    map.image.save_with_format(path, image::ImageFormat::Png).with_context(|| format!("writing {}", path.display()))?;
    write_sidecars(path, &map.canvas)
}

/// A note when the canvas cap lowered the resolution below what was asked.
pub fn resolution_note(canvas: &CanvasTransform, requested_ppm: f64) -> Option<String> {
    (canvas.pixels_per_meter < requested_ppm).then(|| {
        format!(
            "resolution reduced from {requested_ppm:.2} to {:.2} px/m to stay within {}x{} px",
            canvas.pixels_per_meter, canvas.width, canvas.height
        )
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::geometry::WorldExtent;

    fn canvas() -> CanvasTransform {
        CanvasTransform::fit(WorldExtent { x_min: -10.0, x_max: 30.0, y_min: -5.0, y_max: 15.0 }, 10.0, 10_000)
    }

    #[test]
    fn world_file_places_pixel_centres() {
        let lines: Vec<f64> = world_file(&canvas()).lines().map(|l| l.parse().unwrap()).collect();
        assert_eq!(lines, vec![0.1, 0.0, 0.0, -0.1, -9.95, 14.95]);
    }

    #[test]
    fn sidecars_sit_next_to_the_image() {
        let [world, json] = sidecar_paths(Path::new("out/map.png"));
        assert_eq!(world, Path::new("out/map.pgw"));
        assert_eq!(json, Path::new("out/map.georef.json"));
    }

    #[test]
    fn json_describes_the_canvas() {
        let value = serde_json::to_value(georef_json(&canvas())).unwrap();
        assert_eq!(value["width_px"], 400);
        assert_eq!(value["height_px"], 200);
        assert_eq!(value["top_left"], serde_json::json!([-10.0, 15.0]));
    }

    #[test]
    fn notes_only_reduced_resolution() {
        assert!(resolution_note(&canvas(), 10.0).is_none());
        let capped = CanvasTransform::fit(canvas().extent, 100.0, 1000);
        assert!(resolution_note(&capped, 100.0).unwrap().contains("25.00 px/m"));
    }
}
