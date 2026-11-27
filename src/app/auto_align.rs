//! Running automatic layer alignment in the background and applying it.

use std::sync::mpsc::{self, Receiver, TryRecvError};

use super::image_tab::ImageTab;
use super::status::Status;
use super::HomoKuzelApp;
use nalgebra::Matrix3;

use crate::align::{self, AlignReport};
use crate::geometry::WorldExtent;
use crate::project::LayerAdjustment;
use crate::warp::{self, MapLayer};

/// An alignment computing on a worker thread.
pub struct PendingAlignment {
    receiver: Receiver<AlignReport>,
    /// Each aligned layer as the aligner saw it, in the order given to it.
    layers: Vec<LayerSnapshot>,
}

/// Everything about one layer that an alignment result depends on. A result
/// is only valid for layers that still match their snapshot exactly; tabs
/// are found by id, so closing or reordering other tabs doesn't matter.
#[derive(Debug, Clone, PartialEq)]
struct LayerSnapshot {
    tab_id: usize,
    img_to_world: Matrix3<f64>,
    extent: WorldExtent,
    adjustment: LayerAdjustment,
    pivot: (f64, f64),
}

impl LayerSnapshot {
    fn new(tab_id: usize, layer: &MapLayer<'_>) -> Self {
        Self {
            tab_id,
            img_to_world: layer.calibration.fit.h_img_to_world,
            extent: layer.calibration.image_extent,
            pivot: layer.pivot(),
            adjustment: layer.adjustment.clone(),
        }
    }

    fn of(tab: &ImageTab) -> Option<Self> {
        Some(Self::new(tab.id, &tab.map_layer()?))
    }
}

impl HomoKuzelApp {
    pub(super) fn auto_align_running(&self) -> bool {
        self.pending_alignment.is_some()
    }

    /// Abandons a running alignment; its result will never be applied.
    pub(super) fn cancel_auto_align(&mut self) {
        self.pending_alignment = None;
    }

    /// Prepares the enabled, calibrated layers and starts registering them.
    /// The selected layer stays fixed (if it takes part; else the first one).
    pub(super) fn start_auto_align(&mut self) {
        if self.auto_align_running() {
            return;
        }
        let (tab_indices, layers): (Vec<usize>, Vec<_>) = self
            .tabs
            .iter()
            .enumerate()
            .filter(|(_, tab)| tab.adjustment.enabled)
            .filter_map(|(i, tab)| Some((i, tab.map_layer()?)))
            .unzip();
        if layers.len() < 2 {
            self.status = Status::warning("Auto-align needs at least two enabled, calibrated photos.");
            return;
        }
        let anchor = tab_indices.iter().position(|&i| i == self.merged.selected_layer).unwrap_or(0);
        let Some(input) = align::prepare(&layers, anchor, self.settings.pixels_per_meter) else {
            self.status = Status::warning("Auto-align found nothing to compare: the layers don't overlap the map.");
            return;
        };

        let snapshots =
            tab_indices.iter().zip(&layers).map(|(&i, layer)| LayerSnapshot::new(self.tabs[i].id, layer)).collect();
        let (sender, receiver) = mpsc::channel();
        std::thread::spawn(move || {
            // The receiver is gone if the run was cancelled; nothing to do then.
            let _ = sender.send(align::align(&input));
        });
        self.pending_alignment = Some(PendingAlignment { receiver, layers: snapshots });
        let fixed = &self.tabs[tab_indices[anchor]].name;
        self.status = Status::info(format!("Auto-aligning… (\"{fixed}\" stays fixed)"));
    }

    /// Applies a finished alignment; call once per frame.
    pub(super) fn poll_auto_align(&mut self, ctx: &egui::Context) {
        let Some(pending) = &self.pending_alignment else { return };
        let report = match pending.receiver.try_recv() {
            Ok(report) => report,
            Err(TryRecvError::Empty) => {
                ctx.request_repaint();
                return;
            }
            Err(TryRecvError::Disconnected) => {
                self.pending_alignment = None;
                self.status = Status::error("Auto-align stopped unexpectedly.");
                return;
            }
        };
        let pending = self.pending_alignment.take().expect("checked above");
        let summary = self.apply_alignment(&pending.layers, &report);
        // Re-render now, so the merged map's own summary doesn't replace this one.
        self.recompute_dirty(ctx);
        self.status = summary;
    }

    /// Current tab index of every snapshotted layer, or `None` if any of
    /// them is gone or changed since the snapshot.
    fn locate_unchanged(&self, layers: &[LayerSnapshot]) -> Option<Vec<usize>> {
        layers
            .iter()
            .map(|snapshot| {
                let index = self.tabs.iter().position(|tab| tab.id == snapshot.tab_id)?;
                (LayerSnapshot::of(&self.tabs[index]).as_ref() == Some(snapshot)).then_some(index)
            })
            .collect()
    }

    fn apply_alignment(&mut self, layers: &[LayerSnapshot], report: &AlignReport) -> Status {
        let Some(tab_indices) = self.locate_unchanged(layers) else {
            return Status::warning("Auto-align result discarded: layers changed while it was running.");
        };

        let mut moved = 0;
        for (k, correction) in report.corrections.iter().enumerate() {
            // The anchor (identity) and unmatched layers stay exactly as they are.
            let Some(correction) = correction.filter(|c| *c != Matrix3::identity()) else { continue };
            let tab = &mut self.tabs[tab_indices[k]];
            let corrected = warp::corrected_adjustment(layers[k].pivot, &tab.adjustment, &correction);
            if corrected != tab.adjustment {
                tab.adjustment = corrected;
                moved += 1;
            }
        }
        self.merged.dirty = true;
        let name = |k: usize| self.tabs[tab_indices[k]].name.as_str();
        alignment_summary(report, moved, name)
    }
}

fn alignment_summary<'a>(report: &AlignReport, moved: usize, name: impl Fn(usize) -> &'a str) -> Status {
    let matched: Vec<f64> = report.pairs.iter().filter(|p| p.accepted).filter_map(|p| p.correlation).collect();
    let weakest = matched.iter().copied().reduce(f64::min);
    let quality = weakest.map_or(String::new(), |c| format!(", weakest match {c:.2}"));
    let layers = if moved == 1 { "layer" } else { "layers" };
    let summary = format!(
        "Auto-aligned {moved} {layers} ({}/{} overlapping pairs matched{quality})",
        matched.len(),
        report.pairs.len()
    );

    let rejected: Vec<String> = report
        .pairs
        .iter()
        .filter(|p| !p.accepted)
        .map(|p| format!("{} ↔ {}", name(p.reference), name(p.moving)))
        .collect();
    let unconnected: Vec<&str> =
        report.corrections.iter().enumerate().filter(|(_, c)| c.is_none()).map(|(k, _)| name(k)).collect();
    match (rejected.is_empty(), unconnected.is_empty()) {
        (true, true) => Status::success(format!("{summary}. Ctrl+Z to undo.")),
        _ => Status::warning(format!(
            "{summary}. No reliable match: {}. Not moved: {}.",
            if rejected.is_empty() { "-".to_string() } else { rejected.join(", ") },
            if unconnected.is_empty() { "-".to_string() } else { unconnected.join(", ") }
        )),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::align::PairReport;
    use crate::app::image_tab::LoadedImage;
    use crate::app::preferences::Preferences;
    use crate::app::{assets, ActiveTab};
    use image::{Rgba, RgbaImage};

    const IMAGE_SIZE: u32 = 64;
    const SHIFT_M: f64 = 0.5;

    /// A session with `count` calibrated tabs (a 1 px = 1 cm square each).
    fn app_with_calibrated_tabs(count: usize) -> HomoKuzelApp {
        let ctx = egui::Context::default();
        let mut app = HomoKuzelApp::with_preferences(&ctx, Preferences::default());
        while app.tabs.len() < count {
            app.push_tab();
        }
        let pixels = RgbaImage::from_pixel(IMAGE_SIZE, IMAGE_SIZE, Rgba([128, 128, 128, 255]));
        for tab in &mut app.tabs {
            let texture = assets::upload_rgba(&ctx, format!("test_{}", tab.id), &pixels);
            tab.image = Some(LoadedImage { pixels: pixels.clone(), texture });
            let size = f64::from(IMAGE_SIZE);
            for (u, v) in [(0.0, 0.0), (size, 0.0), (size, size), (0.0, size)] {
                tab.add_point((u, v), (u / 100.0, -v / 100.0));
            }
            tab.recompute(&app.settings);
            assert!(tab.is_calibrated());
        }
        app
    }

    fn snapshots(app: &HomoKuzelApp, tabs: &[usize]) -> Vec<LayerSnapshot> {
        tabs.iter().map(|&i| LayerSnapshot::of(&app.tabs[i]).expect("calibrated")).collect()
    }

    /// Layer 0 is the anchor, layer 1 is shifted by `SHIFT_M` along X.
    fn shift_second_layer() -> AlignReport {
        let shift = Matrix3::new(1.0, 0.0, SHIFT_M, 0.0, 1.0, 0.0, 0.0, 0.0, 1.0);
        AlignReport {
            corrections: vec![Some(Matrix3::identity()), Some(shift)],
            pairs: vec![PairReport { reference: 0, moving: 1, correlation: Some(0.9), accepted: true }],
        }
    }

    #[test]
    fn result_follows_its_layers_when_another_tab_closes() {
        let mut app = app_with_calibrated_tabs(3);
        let layers = snapshots(&app, &[1, 2]);
        app.close_tab(0);

        app.apply_alignment(&layers, &shift_second_layer());
        assert_eq!(app.tabs[0].adjustment.offset_x, 0.0, "the anchor stays put");
        assert!((app.tabs[1].adjustment.offset_x - SHIFT_M).abs() < 1e-9, "the aligned tab moved");
    }

    #[test]
    fn result_is_discarded_when_its_layer_was_closed() {
        let mut app = app_with_calibrated_tabs(3);
        let layers = snapshots(&app, &[0, 1]);
        app.close_tab(0);

        let status = app.apply_alignment(&layers, &shift_second_layer());
        assert!(status.text.contains("discarded"), "{}", status.text);
        assert!(app.tabs.iter().all(|t| t.adjustment == LayerAdjustment::default()), "no tab moved");
    }

    #[test]
    fn result_is_discarded_when_a_layer_was_recalibrated() {
        let mut app = app_with_calibrated_tabs(2);
        let layers = snapshots(&app, &[0, 1]);
        app.tabs[1].points[0].world_x += SHIFT_M;
        app.tabs[1].recompute(&app.settings);

        let status = app.apply_alignment(&layers, &shift_second_layer());
        assert!(status.text.contains("discarded"), "{}", status.text);
        assert_eq!(app.tabs[1].adjustment, LayerAdjustment::default());
    }

    #[test]
    fn loading_a_project_cancels_a_running_alignment() {
        let ctx = egui::Context::default();
        let mut app = app_with_calibrated_tabs(2);
        app.select(ActiveTab::Merge);
        app.start_auto_align();
        assert!(app.auto_align_running());

        let path = std::env::temp_dir().join(format!("homokuzel_auto_align_{}.json", std::process::id()));
        std::fs::write(&path, r#"{ "tabs": [ { "name": "a" }, { "name": "b" } ] }"#).unwrap();
        app.load_project(&ctx, &path).unwrap();
        assert!(!app.auto_align_running());
    }
}
