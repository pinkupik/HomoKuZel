//! Per-user preferences persisted between sessions by eframe (separate from
//! project files, which hold per-track data).

use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

const STORAGE_KEY: &str = "preferences";

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct Preferences {
    /// Bake the 1 m grid into exported PNGs.
    pub export_with_grid: bool,
    /// Draw the metric grid and cursor coordinates in map views.
    pub show_view_grid: bool,
    /// Install new builds at startup (only builds that can update themselves).
    pub auto_update: bool,
    /// Folder of the most recently opened or saved file.
    pub last_dir: Option<PathBuf>,
}

impl Default for Preferences {
    fn default() -> Self {
        Self { export_with_grid: true, show_view_grid: true, auto_update: true, last_dir: None }
    }
}

impl Preferences {
    pub fn load(storage: Option<&dyn eframe::Storage>) -> Self {
        storage.and_then(|s| eframe::get_value(s, STORAGE_KEY)).unwrap_or_default()
    }

    pub fn save(&self, storage: &mut dyn eframe::Storage) {
        eframe::set_value(storage, STORAGE_KEY, self);
    }

    /// Remembers the folder containing `file` for the next dialog.
    pub fn remember_file(&mut self, file: &Path) {
        if let Some(dir) = file.parent().filter(|d| !d.as_os_str().is_empty()) {
            self.last_dir = Some(dir.to_path_buf());
        }
    }
}
