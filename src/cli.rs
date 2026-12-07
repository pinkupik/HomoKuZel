//! Command-line parsing and the headless `export` / `export-track` subcommands.

use std::path::{Path, PathBuf};
use std::sync::Arc;

use anyhow::Context;
use image::RgbaImage;

use crate::calibration::{self, Calibration};
use crate::georef;
use crate::photo;
use crate::progress::Progress;
use crate::project::{self, ImageTabRecord, Project};
use crate::track::{self, ConeKind, TrackLayout};
use crate::updater::Updater;
use crate::warp::{self, MapLayer, RenderParams};

const EXPORT_COMMAND: &str = "export";
const EXPORT_TRACK_COMMAND: &str = "export-track";
const UPDATE_COMMAND: &str = "update";
const DEFAULT_EXPORT_FILE: &str = "homokuzel_output.png";
const DEFAULT_TRACK_FILE: &str = "map.json";
const GRID_FLAG: &str = "--grid";
const RELATIVE_TO_CAR_FLAG: &str = "--relative-to-car";
const HELP_FLAGS: &[&str] = &["-h", "--help"];
/// Every option, with the only command it applies to.
const COMMAND_FLAGS: &[(&str, &str)] = &[(GRID_FLAG, EXPORT_COMMAND), (RELATIVE_TO_CAR_FLAG, EXPORT_TRACK_COMMAND)];

pub const USAGE: &str = "\
HomoKuŽel - interactive drone-photo -> metric birdseye rectifier

USAGE:
    homokuzel [image.jpg | project.json]
        Launch the GUI, optionally pre-loading an image or project.

    homokuzel export <project.json> [output.png] [--grid]
        Headless mode: recompute every tab's homography from a saved project
        and write the merged birdseye PNG. No window is opened. Pass --grid to
        bake in the 1 m grid + origin marker, same as the GUI's export checkbox.

    homokuzel export-track <project.json> [map.json] [--relative-to-car]
        Write the project's track (cones, car start, start/finish lines) as a
        simulator map JSON. --relative-to-car expresses everything in the car's
        frame (car at the origin, heading 0).

    homokuzel update
        Replace this binary with the build of the newest commit on GitHub.
        The GUI also does this in the background at startup.
";

pub enum Command {
    Gui { initial_file: Option<PathBuf> },
    Export { project: PathBuf, output: PathBuf, with_grid: bool },
    ExportTrack { project: PathBuf, output: PathBuf, relative_to_car: bool },
    Update,
    Help,
}

/// Parses process arguments (without the program name). Unknown flags and
/// surplus arguments are errors rather than being mistaken for file names.
pub fn parse_args(args: impl IntoIterator<Item = String>) -> anyhow::Result<Command> {
    let args: Vec<String> = args.into_iter().collect();
    if args.iter().any(|a| HELP_FLAGS.contains(&a.as_str())) {
        return Ok(Command::Help);
    }
    let (flags, positional): (Vec<&str>, Vec<&str>) = args.iter().map(String::as_str).partition(|a| a.starts_with('-'));
    let command = match positional.first() {
        Some(&c) if c == EXPORT_COMMAND || c == EXPORT_TRACK_COMMAND => c,
        _ => "",
    };
    for flag in &flags {
        match COMMAND_FLAGS.iter().find(|(name, _)| name == flag) {
            None => anyhow::bail!("unknown option {flag}"),
            Some((_, owner)) if *owner != command => anyhow::bail!("{flag} only applies to {owner}"),
            Some(_) => {}
        }
    }
    let has_flag = |flag: &str| flags.contains(&flag);

    match positional.as_slice() {
        [c, rest @ ..] if *c == EXPORT_COMMAND => {
            let (project, output) = project_and_output(EXPORT_COMMAND, rest, DEFAULT_EXPORT_FILE)?;
            Ok(Command::Export { project, output, with_grid: has_flag(GRID_FLAG) })
        }
        [c, rest @ ..] if *c == EXPORT_TRACK_COMMAND => {
            let (project, output) = project_and_output(EXPORT_TRACK_COMMAND, rest, DEFAULT_TRACK_FILE)?;
            Ok(Command::ExportTrack { project, output, relative_to_car: has_flag(RELATIVE_TO_CAR_FLAG) })
        }
        [UPDATE_COMMAND] => Ok(Command::Update),
        [UPDATE_COMMAND, ..] => anyhow::bail!("{UPDATE_COMMAND} takes no arguments"),
        [] => Ok(Command::Gui { initial_file: None }),
        [file] => Ok(Command::Gui { initial_file: Some(file.into()) }),
        _ => anyhow::bail!("the GUI takes at most one file"),
    }
}

/// `<project> [output]` after a subcommand.
fn project_and_output(command: &str, args: &[&str], default_output: &str) -> anyhow::Result<(PathBuf, PathBuf)> {
    match args {
        [project] => Ok((project.into(), default_output.into())),
        [project, output] => Ok((project.into(), output.into())),
        [] => anyhow::bail!("{command} needs a project file"),
        _ => anyhow::bail!("{command} takes a project file and an optional output file"),
    }
}

/// Writes the project's track as a simulator map.
pub fn run_export_track(project_file: &Path, output: &Path, relative_to_car: bool) -> anyhow::Result<()> {
    let project = Project::load(project_file)?;
    let imported = TrackLayout::from_map(project.track);
    for warning in &imported.warnings {
        eprintln!("Warning (project track): {warning}");
    }
    let layout = if relative_to_car { imported.layout.relative_to_car() } else { imported.layout };
    track::save_map(&layout, output)?;
    for warning in layout.export_warnings() {
        eprintln!("Warning: {warning}");
    }
    let counts: Vec<String> =
        ConeKind::ALL.iter().map(|&kind| format!("{} {}", layout.count(kind), kind.label().to_lowercase())).collect();
    println!("Wrote {} ({} cones)", output.display(), counts.join(", "));
    Ok(())
}

/// Updates the running binary to the newest published build.
pub fn run_update() -> anyhow::Result<()> {
    let updater = Updater::for_this_build()
        .context("this build cannot update itself (only binaries from the GitHub release can)")?;
    match updater.check()? {
        Some(update) => {
            updater.install(&update)?;
            println!("Updated to {}", update.short_commit());
        }
        None => println!("Already up to date"),
    }
    Ok(())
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
        .filter_map(|record| match calibrate_tab(project_file, record, project.settings.max_range_m) {
            Ok(tab) => Some(tab),
            Err(e) => {
                eprintln!("Skipping tab '{}': {e:#}", record.name);
                None
            }
        })
        .collect();

    let layers: Vec<MapLayer> = tabs
        .into_iter()
        .map(|t| MapLayer {
            src: Arc::new(t.image),
            calibration: t.calibration,
            adjustment: t.record.adjustment.clone(),
        })
        .collect();

    let params = RenderParams::new(&project.settings, warp::EXPORT_MAX_CANVAS_DIM);
    let mut map = warp::render_map(&layers, &params, &Progress::new())?
        .context("No enabled, calibrated layers to export (each needs an image and >= 4 points)")?;
    if with_grid {
        warp::draw_grid_overlay(&mut map.image, &map.canvas);
    }
    georef::save_georeferenced_png(&map, output)?;
    if let Some(note) = georef::resolution_note(&map.canvas, project.settings.pixels_per_meter) {
        eprintln!("Warning: {note}");
    }

    println!(
        "Wrote {} ({}x{} px @ {:.2} px/m) from {} layers, with .pgw and .georef.json sidecars",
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
    let photo::Photo { pixels: image, orientation } =
        photo::load(&path).with_context(|| format!("opening {}", path.display()))?;
    let upright = photo::upright_points(&record.points, record.pixel_frame, orientation, image.dimensions());
    let points = upright.as_deref().unwrap_or(&record.points);
    let calibration = calibration::calibrate(points, image.dimensions(), max_range_m)?;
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
        assert!(parse_args(args(&["export", "p.json", "--relative-to-car"])).is_err(), "flag of another command");
        assert!(parse_args(args(&["export-track", "p.json", "--grid"])).is_err());
        assert!(matches!(parse_args(args(&["export", "p.json", "--help"])), Ok(Command::Help)));
    }

    #[test]
    fn parses_export_track() {
        let Command::ExportTrack { project, output, relative_to_car } =
            parse_args(args(&["export-track", "--relative-to-car", "p.json"])).unwrap()
        else {
            panic!("expected export-track");
        };
        assert_eq!(project, Path::new("p.json"));
        assert_eq!(output, Path::new(DEFAULT_TRACK_FILE));
        assert!(relative_to_car);
    }

    #[test]
    fn parses_update_without_arguments() {
        assert!(matches!(parse_args(args(&["update"])), Ok(Command::Update)));
        assert!(parse_args(args(&["update", "x"])).is_err());
    }

    #[test]
    fn plain_argument_opens_gui_with_file() {
        let Command::Gui { initial_file } = parse_args(args(&["photo.jpg"])).unwrap() else {
            panic!("expected gui");
        };
        assert_eq!(initial_file.as_deref(), Some(Path::new("photo.jpg")));
    }
}
