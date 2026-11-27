//! Running automatic layer alignment in the background and applying it.

use std::sync::mpsc::{self, Receiver, TryRecvError};

use super::status::Status;
use super::HomoKuzelApp;
use nalgebra::Matrix3;

use crate::align::{self, AlignReport};
use crate::project::LayerAdjustment;
use crate::warp;

/// An alignment computing on a worker thread.
pub struct PendingAlignment {
    receiver: Receiver<AlignReport>,
    /// Tab index of each aligned layer, in the order given to the aligner.
    tab_indices: Vec<usize>,
    /// The layers' pivots and alignments when the run started; results are
    /// only valid for exactly these.
    pivots: Vec<(f64, f64)>,
    adjustments: Vec<LayerAdjustment>,
}

impl HomoKuzelApp {
    pub(super) fn auto_align_running(&self) -> bool {
        self.pending_alignment.is_some()
    }

    /// Prepares the enabled, calibrated layers and starts registering them.
    /// The selected layer stays fixed (if it takes part; else the first one).
    pub(super) fn start_auto_align(&mut self) {
        if self.auto_align_running() {
            return;
        }
        let tab_indices: Vec<usize> =
            (0..self.tabs.len()).filter(|&i| self.tabs[i].adjustment.enabled && self.tabs[i].is_calibrated()).collect();
        if tab_indices.len() < 2 {
            self.status = Status::warning("Auto-align needs at least two enabled, calibrated photos.");
            return;
        }
        let layers: Vec<_> = tab_indices.iter().filter_map(|&i| self.tabs[i].map_layer()).collect();
        let anchor = tab_indices.iter().position(|&i| i == self.merged.selected_layer).unwrap_or(0);
        let Some(input) = align::prepare(&layers, anchor, self.settings.pixels_per_meter) else { return };

        let pivots = layers.iter().map(warp::MapLayer::pivot).collect();
        let adjustments = layers.iter().map(|l| l.adjustment.clone()).collect();
        let (sender, receiver) = mpsc::channel();
        std::thread::spawn(move || {
            // The receiver may be gone if the session was replaced; nothing to do then.
            let _ = sender.send(align::align(&input));
        });
        self.pending_alignment = Some(PendingAlignment { receiver, tab_indices, pivots, adjustments });
        let fixed = &self.tabs[self.pending_alignment.as_ref().expect("just set").tab_indices[anchor]].name;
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
        let summary = self.apply_alignment(&pending, &report);
        // Re-render now, so the merged map's own summary doesn't replace this one.
        self.recompute_dirty(ctx);
        self.status = summary;
    }

    fn apply_alignment(&mut self, pending: &PendingAlignment, report: &AlignReport) -> Status {
        let unchanged = pending
            .tab_indices
            .iter()
            .zip(&pending.adjustments)
            .all(|(&i, before)| self.tabs.get(i).is_some_and(|t| t.adjustment == *before));
        if !unchanged {
            return Status::warning("Auto-align result discarded: layers changed while it was running.");
        }

        let mut moved = 0;
        for (k, correction) in report.corrections.iter().enumerate() {
            // The anchor (identity) and unmatched layers stay exactly as they are.
            let Some(correction) = correction.filter(|c| *c != Matrix3::identity()) else { continue };
            let tab = &mut self.tabs[pending.tab_indices[k]];
            let corrected = warp::corrected_adjustment(pending.pivots[k], &tab.adjustment, &correction);
            if corrected != tab.adjustment {
                tab.adjustment = corrected;
                moved += 1;
            }
        }
        self.merged.dirty = true;
        let name = |k: usize| self.tabs[pending.tab_indices[k]].name.as_str();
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
