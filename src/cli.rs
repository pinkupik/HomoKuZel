//! Command-line parsing and the headless `export` subcommand.

use std::path::{Path, PathBuf};

use anyhow::Context;
use image::RgbaImage;

use crate::calibration::{self, Calibration};
use crate::project::{self, ImageTabRecord, Project};
use crate::warp::{self, MapLayer, RenderParams};

const DEFAULT_EXPORT_FILE: &str = "homokuzel_output.png";
const GRID_FLAG: &str = "--grid";
const HELP_FLAGS: &[&str] = &["-h", "--help"];

pub const USAGE: &str = "\
HomoKuŽel - interactive drone-photo -> metric birdseye rectifier

USAGE:
    homokuzel [image.jpg | project.json]
        Launch the GUI, optionally pre-loading an image or project.

    homokuzel export <project.json> [output.png] [--grid]
        Headless mode: recompute every tab's homography from a saved project
        and write the merged birdseye PNG. No window is opened. Pass --grid to
        bake in the 1 m grid + origin marker, same as the GUI's export checkbox.
";

pub enum Command {
    Gui { initial_file: Option<PathBuf> },
    Export { project: PathBuf, output: PathBuf, with_grid: bool },
    Help,
}

/// Parses process arguments (without the program name). Unknown flags and
/// surplus arguments are errors rather than being mistaken for file names.
pub fn parse_args(args: impl IntoIterator<Item = String>) -> anyhow::Result<Command> {
    let args: Vec<String> = args.into_iter().collect();
    if args.iter().any(|a| HELP_FLAGS.contains(&a.as_str())) {
        return Ok(Command::Help);
    }
    let with_grid = args.iter().any(|a| a == GRID_FLAG);
    let positional: Vec<&str> = args.iter().map(String::as_str).filter(|a| *a != GRID_FLAG).collect();
    if let Some(flag) = positional.iter().find(|a| a.starts_with('-')) {
        anyhow::bail!("unknown option {flag}");
    }

    match positional.as_slice() {
        ["export", project] => {
            Ok(Command::Export { project: project.into(), output: DEFAULT_EXPORT_FILE.into(), with_grid })
        }
        ["export", project, output] => {
            Ok(Command::Export { project: project.into(), output: output.into(), with_grid })
        }
        ["export"] => anyhow::bail!("export needs a project file"),
        ["export", ..] => anyhow::bail!("export takes a project file and an optional output file"),
        _ if with_grid => anyhow::bail!("{GRID_FLAG} only applies to export"),
        [] => Ok(Command::Gui { initial_file: None }),
        [file] => Ok(Command::Gui { initial_file: Some(file.into()) }),
        _ => anyhow::bail!("the GUI takes at most one file"),
    }
}

/// A tab whose image loaded and whose points produced a valid homography.
struct CalibratedTab<'a> {
    record: &'a ImageTabRecord,
    image: RgbaImage,
    calibration: Calibration,
}

pub fn run_export(project_file: &Path, output: &Path, with_grid: bool) -> anyhow::Result<()> {
    let project = Project::load(project_file).with_context(|| format!("loading project {}", project_file.display()))?;
    if project.tabs.is_empty() {
        anyhow::bail!("Project has no image tabs");
    }

    let tabs: Vec<CalibratedTab> = project
        .tabs
        .iter()
        .filter_map(|record| match calibrate_tab(project_file, record, project.max_range_m) {
            Ok(tab) => Some(tab),
            Err(e) => {
                eprintln!("Skipping tab '{}': {e:#}", record.name);
                None
            }
        })
        .collect();

    let layers: Vec<MapLayer> = tabs
        .iter()
        .map(|t| MapLayer { src: &t.image, calibration: &t.calibration, adjustment: t.record.adjustment.clone() })
        .collect();

    let params = RenderParams {
        pixels_per_meter: project.pixels_per_meter,
        margin_m: project.margin_m,
        max_canvas_dim: warp::EXPORT_MAX_CANVAS_DIM,
    };
    let mut map = warp::render_map(&layers, &params)
        .context("No enabled, calibrated layers to export (each needs an image and >= 4 points)")?;
    if with_grid {
        warp::draw_grid_overlay(&mut map.image, &map.canvas);
    }
    map.image.save(output).with_context(|| format!("writing {}", output.display()))?;

    println!(
        "Wrote {} ({}x{} px @ {:.2} px/m) from {} layers",
        output.display(),
        map.canvas.width,
        map.canvas.height,
        map.canvas.pixels_per_meter,
        layers.iter().filter(|l| l.adjustment.enabled).count(),
    );
    Ok(())
}

fn calibrate_tab<'a>(
    project_file: &Path,
    record: &'a ImageTabRecord,
    max_range_m: f64,
) -> anyhow::Result<CalibratedTab<'a>> {
    let stored_path = record.image_path.as_deref().context("tab has no image")?;
    let path = project::resolve_image_path(project_file, stored_path);
    let image = image::open(&path).with_context(|| format!("opening {}", path.display()))?.into_rgba8();
    let calibration = calibration::calibrate(&record.points, image.dimensions(), max_range_m)?;
    Ok(CalibratedTab { record, image, calibration })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn args(list: &[&str]) -> Vec<String> {
        list.iter().map(|s| s.to_string()).collect()
    }

    #[test]
    fn parses_export_with_grid_anywhere() {
        let Command::Export { project, output, with_grid } =
            parse_args(args(&["export", "--grid", "p.json", "o.png"])).unwrap()
        else {
            panic!("expected export");
        };
        assert_eq!(project, Path::new("p.json"));
        assert_eq!(output, Path::new("o.png"));
        assert!(with_grid);
    }

    #[test]
    fn export_defaults_output_and_requires_project() {
        let Command::Export { output, with_grid, .. } = parse_args(args(&["export", "p.json"])).unwrap() else {
            panic!("expected export");
        };
        assert_eq!(output, Path::new(DEFAULT_EXPORT_FILE));
        assert!(!with_grid);
        assert!(parse_args(args(&["export"])).is_err());
    }

    #[test]
    fn rejects_unknown_flags_and_surplus_arguments() {
        assert!(parse_args(args(&["--gird"])).is_err());
        assert!(parse_args(args(&["export", "p.json", "o.png", "extra"])).is_err());
        assert!(parse_args(args(&["a.jpg", "b.jpg"])).is_err());
        assert!(parse_args(args(&["--grid", "a.jpg"])).is_err());
        assert!(matches!(parse_args(args(&["export", "p.json", "--help"])), Ok(Command::Help)));
    }

    #[test]
    fn plain_argument_opens_gui_with_file() {
        let Command::Gui { initial_file } = parse_args(args(&["photo.jpg"])).unwrap() else {
            panic!("expected gui");
        };
        assert_eq!(initial_file.as_deref(), Some(Path::new("photo.jpg")));
    }
}
