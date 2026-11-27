//! Native file dialogs and file-type detection.

use std::path::{Path, PathBuf};

use rfd::FileDialog;

/// Image formats the `image` crate is compiled to decode (see Cargo.toml features).
pub const IMAGE_EXTENSIONS: &[&str] = &["png", "jpg", "jpeg", "bmp", "webp", "tif", "tiff"];
const PROJECT_EXTENSIONS: &[&str] = &["json"];
const PNG_EXTENSIONS: &[&str] = &["png"];

pub const DEFAULT_PROJECT_FILE: &str = "project.json";
pub const DEFAULT_BIRDSEYE_FILE: &str = "homokuzel_output.png";
pub const DEFAULT_MERGED_FILE: &str = "homokuzel_merged.png";

fn has_extension(path: &Path, extensions: &[&str]) -> bool {
    path.extension()
        .and_then(|e| e.to_str())
        .is_some_and(|e| extensions.iter().any(|known| known.eq_ignore_ascii_case(e)))
}

pub fn is_image_file(path: &Path) -> bool {
    has_extension(path, IMAGE_EXTENSIONS)
}

pub fn is_project_file(path: &Path) -> bool {
    has_extension(path, PROJECT_EXTENSIONS)
}

/// File name for status messages, falling back to the full path.
pub fn display_name(path: &Path) -> String {
    path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_else(|| path.display().to_string())
}

fn dialog(title: &str, start_dir: Option<&Path>) -> FileDialog {
    let dialog = FileDialog::new().set_title(title);
    match start_dir {
        Some(dir) => dialog.set_directory(dir),
        None => dialog,
    }
}

pub fn pick_image(start_dir: Option<&Path>) -> Option<PathBuf> {
    dialog("Open Drone Photo", start_dir).add_filter("Image Files", IMAGE_EXTENSIONS).pick_file()
}

pub fn pick_project(start_dir: Option<&Path>) -> Option<PathBuf> {
    dialog("Load Project", start_dir).add_filter("HomoKuŽel Project (*.json)", PROJECT_EXTENSIONS).pick_file()
}

pub fn save_project(start_dir: Option<&Path>, file_name: &str) -> Option<PathBuf> {
    dialog("Save Project", start_dir)
        .add_filter("HomoKuŽel Project (*.json)", PROJECT_EXTENSIONS)
        .set_file_name(file_name)
        .save_file()
}

pub fn save_png(title: &str, start_dir: Option<&Path>, file_name: &str) -> Option<PathBuf> {
    dialog(title, start_dir).add_filter("PNG Image (*.png)", PNG_EXTENSIONS).set_file_name(file_name).save_file()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn detects_file_types_case_insensitively() {
        assert!(is_image_file(Path::new("a/DJI_0001.JPG")));
        assert!(is_image_file(Path::new("x.tiff")));
        assert!(!is_image_file(Path::new("x.json")));
        assert!(is_project_file(Path::new("track.JSON")));
        assert!(!is_project_file(Path::new("noext")));
    }
}
