//! Running automatic layer alignment in the background and applying it.

use std::fmt;
use std::sync::mpsc::{self, Receiver, TryRecvError};

use super::image_tab::ImageTab;
use super::status::Status;
use super::units;
use super::HomoKuzelApp;
use nalgebra::Matrix3;

use crate::align::{self, AlignReport, PairOutcome, Rejection, Similarity};
use crate::geometry::{transform_point, WorldExtent};
use crate::project::LayerAdjustment;
use crate::warp::{self, MapLayer};

const PERCENT: f64 = 100.0;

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
            // Only without enabled layers, which were filtered for above.
            self.status = Status::warning("Auto-align found no enabled layers to compare.");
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

        let mut moves = Vec::new();
        for (k, correction) in report.corrections.iter().enumerate() {
            // The anchor (identity) and unmatched layers stay exactly as they are.
            let Some(correction) = correction.filter(|c| *c != Matrix3::identity()) else { continue };
            let tab = &mut self.tabs[tab_indices[k]];
            let pivot = layers[k].pivot;
            let corrected = warp::corrected_adjustment(pivot, &tab.adjustment, &correction);
            if corrected != tab.adjustment {
                moves.push((k, LayerMove::new(pivot, &tab.adjustment, &correction)));
                tab.adjustment = corrected;
            }
        }
        self.merged.dirty = true;
        let name = |k: usize| self.tabs[tab_indices[k]].name.as_str();
        alignment_summary(report, &moves, name)
    }
}

/// How far auto-align moved one layer.
#[derive(Debug, Clone, Copy, PartialEq)]
struct LayerMove {
    /// Distance its pivot moved, metres.
    shift_m: f64,
    rotation_deg: f64,
    scale: f64,
}

impl LayerMove {
    fn new(pivot: (f64, f64), before: &LayerAdjustment, correction: &Matrix3<f64>) -> Self {
        let placed = transform_point(&warp::layer_adjustment_matrix(pivot, before), pivot);
        let moved = transform_point(correction, placed);
        let similarity = Similarity::from_matrix(correction);
        Self {
            shift_m: (moved.0 - placed.0).hypot(moved.1 - placed.1),
            rotation_deg: similarity.rotation_deg(),
            scale: similarity.scale(),
        }
    }
}

impl fmt::Display for LayerMove {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let scale_percent = (self.scale - 1.0) * PERCENT;
        write!(f, "{}, {:+.2}°, scale {scale_percent:+.2} %", units::format_cm(self.shift_m), self.rotation_deg)
    }
}

/// Why a pair wasn't used, for the status line.
fn rejection_reason(outcome: PairOutcome) -> Option<String> {
    match outcome {
        PairOutcome::Used { .. } => None,
        PairOutcome::Rejected(Rejection::NoTexture) => Some("too little texture or overlap to match".to_string()),
        PairOutcome::Rejected(Rejection::Implausible) => {
            Some("best fit needs too large a shift, rotation or scale".to_string())
        }
        PairOutcome::Weak { correlation } => {
            Some(format!("weak match {correlation:.2} (needs {:.2})", align::MIN_CORRELATION))
        }
        PairOutcome::Inconsistent { .. } => Some("disagrees with the other pairs".to_string()),
    }
}

/// The status after applying an alignment: which layer stayed fixed, how far
/// each moved layer moved, and what couldn't be used and why.
fn alignment_summary<'a>(
    report: &AlignReport,
    moves: &[(usize, LayerMove)],
    name: impl Fn(usize) -> &'a str,
) -> Status {
    let matched: Vec<f64> = report
        .pairs
        .iter()
        .filter_map(|p| match p.outcome {
            PairOutcome::Used { correlation } => Some(correlation),
            _ => None,
        })
        .collect();
    let weakest = matched.iter().copied().reduce(f64::min).map_or(String::new(), |c| format!(", weakest {c:.2}"));
    let pairs = format!("{}/{} overlapping pairs matched{weakest}", matched.len(), report.pairs.len());
    let anchor = name(report.anchor);
    let head = if moves.is_empty() {
        format!("Auto-align moved nothing; \"{anchor}\" stays fixed ({pairs}).")
    } else {
        let moved: Vec<String> = moves.iter().map(|(k, m)| format!("\"{}\" {m}", name(*k))).collect();
        format!("Auto-aligned to \"{anchor}\" ({pairs}): {}. Ctrl+Z to undo.", moved.join("; "))
    };

    let mut problems: Vec<String> = report
        .pairs
        .iter()
        .filter_map(|p| Some(format!("{} ↔ {}: {}", name(p.reference), name(p.moving), rejection_reason(p.outcome)?)))
        .collect();
    let unconnected: Vec<&str> =
        report.corrections.iter().enumerate().filter(|(_, c)| c.is_none()).map(|(k, _)| name(k)).collect();
    if !unconnected.is_empty() {
        problems.push(format!("not tied to \"{anchor}\", left alone: {}", unconnected.join(", ")));
    }
    if problems.is_empty() {
        Status::success(head)
    } else {
        Status::warning(format!("{head} Not used: {}.", problems.join("; ")))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::align::PairReport;
    use crate::app::image_tab::LoadedImage;
    use crate::app::preferences::Preferences;
    use crate::app::status::StatusKind;
    use crate::app::{assets, ActiveTab};
    use crate::mipmap::MipPyramid;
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
            tab.image = Some(LoadedImage { pixels: MipPyramid::new(pixels.clone()), texture });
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
            pairs: vec![PairReport { reference: 0, moving: 1, outcome: PairOutcome::Used { correlation: 0.9 } }],
            anchor: 0,
        }
    }

    #[test]
    fn result_follows_its_layers_when_another_tab_closes() {
        let mut app = app_with_calibrated_tabs(3);
        let layers = snapshots(&app, &[1, 2]);
        app.close_tab(0);

        let status = app.apply_alignment(&layers, &shift_second_layer());
        assert!(status.text.contains("50.0 cm"), "{}", status.text);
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
        let loaded = app.load_project(&ctx, &path);
        std::fs::remove_file(&path).unwrap();
        loaded.unwrap();
        assert!(!app.auto_align_running());
    }

    fn report(outcomes: &[(usize, usize, PairOutcome)], corrections: Vec<Option<Matrix3<f64>>>) -> AlignReport {
        let pairs = outcomes.iter().map(|&(reference, moving, outcome)| PairReport { reference, moving, outcome });
        AlignReport { corrections, pairs: pairs.collect(), anchor: 0 }
    }

    const NAMES: [&str; 3] = ["A", "B", "C"];

    #[test]
    fn summary_names_the_anchor_and_how_far_each_layer_moved() {
        let moved = LayerMove { shift_m: 0.42, rotation_deg: 1.3, scale: 1.004 };
        let report = report(
            &[(0, 1, PairOutcome::Used { correlation: 0.82 })],
            vec![Some(Matrix3::identity()), Some(Matrix3::identity())],
        );
        let status = alignment_summary(&report, &[(1, moved)], |k| NAMES[k]);
        assert_eq!(status.kind, StatusKind::Success);
        assert_eq!(
            status.text,
            "Auto-aligned to \"A\" (1/1 overlapping pairs matched, weakest 0.82): \"B\" 42.0 cm, +1.30°, scale +0.40 %. \
             Ctrl+Z to undo."
        );
    }

    #[test]
    fn layer_move_measures_shift_rotation_and_scale_at_the_pivot() {
        let pivot = (10.0, 5.0);
        let before = LayerAdjustment { offset_x: 2.0, ..LayerAdjustment::default() };
        // Placed pivot is (12, 5); rotate 2° and scale 1.01 about it, then shift 0.3 m along Y.
        let (sin, cos) = 2.0_f64.to_radians().sin_cos();
        let (a, b) = (1.01 * cos, 1.01 * sin);
        let (px, py) = (12.0, 5.0);
        #[rustfmt::skip]
        let correction = Matrix3::new(
            a, -b, px - (a * px - b * py),
            b, a, py - (b * px + a * py) + 0.3,
            0.0, 0.0, 1.0,
        );
        let moved = LayerMove::new(pivot, &before, &correction);
        assert!((moved.shift_m - 0.3).abs() < 1e-9, "{moved:?}");
        assert!((moved.rotation_deg - 2.0).abs() < 1e-9, "{moved:?}");
        assert!((moved.scale - 1.01).abs() < 1e-9, "{moved:?}");
    }

    #[test]
    fn summary_says_why_pairs_were_not_used() {
        let report = report(
            &[
                (0, 1, PairOutcome::Used { correlation: 0.9 }),
                (0, 2, PairOutcome::Weak { correlation: 0.21 }),
                (1, 2, PairOutcome::Rejected(Rejection::Implausible)),
            ],
            vec![Some(Matrix3::identity()), Some(Matrix3::identity()), None],
        );
        let status = alignment_summary(&report, &[], |k| NAMES[k]);
        assert_eq!(status.kind, StatusKind::Warning);
        assert!(status.text.starts_with("Auto-align moved nothing; \"A\" stays fixed"), "{}", status.text);
        assert!(!status.text.contains("Ctrl+Z"), "nothing to undo");
        for part in [
            "A ↔ C: weak match 0.21 (needs 0.35)",
            "B ↔ C: best fit needs too large a shift, rotation or scale",
            "left alone: C",
        ] {
            assert!(status.text.contains(part), "missing {part:?} in {}", status.text);
        }
    }
}
