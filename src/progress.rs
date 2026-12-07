//! Progress reporting and cancellation for long computations (rendering,
//! alignment, loading), shared between the worker doing the work and
//! whoever watches it. Cheap to clone; every clone refers to the same state.

use std::fmt;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, PoisonError};

/// The work was abandoned because [`Progress::cancel`] was called.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Cancelled;

impl fmt::Display for Cancelled {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("cancelled")
    }
}

impl std::error::Error for Cancelled {}

#[derive(Debug, Clone, Default)]
pub struct Progress(Arc<Shared>);

#[derive(Debug, Default)]
struct Shared {
    cancelled: AtomicBool,
    done: AtomicU64,
    /// Units of work in the current stage; 0 when it can't be counted.
    total: AtomicU64,
    stage: Mutex<String>,
}

impl Progress {
    pub fn new() -> Self {
        Self::default()
    }

    /// Starts a stage of `total` units (0: an amount that can't be counted).
    pub fn begin(&self, stage: &str, total: u64) {
        *self.0.stage.lock().unwrap_or_else(PoisonError::into_inner) = stage.to_string();
        self.0.done.store(0, Ordering::Relaxed);
        self.0.total.store(total, Ordering::Relaxed);
    }

    /// One more unit of the current stage is done. Safe from several threads.
    pub fn advance(&self) {
        self.0.done.fetch_add(1, Ordering::Relaxed);
    }

    pub fn cancel(&self) {
        self.0.cancelled.store(true, Ordering::Relaxed);
    }

    pub fn is_cancelled(&self) -> bool {
        self.0.cancelled.load(Ordering::Relaxed)
    }

    /// `Err(Cancelled)` once cancelled; for `?` between steps of the work.
    pub fn check(&self) -> Result<(), Cancelled> {
        if self.is_cancelled() {
            Err(Cancelled)
        } else {
            Ok(())
        }
    }

    /// What is being done right now.
    pub fn stage(&self) -> String {
        self.0.stage.lock().unwrap_or_else(PoisonError::into_inner).clone()
    }

    /// How much of the current stage is done, from 0 to 1, or `None` if its
    /// amount of work isn't known.
    pub fn fraction(&self) -> Option<f32> {
        let total = self.0.total.load(Ordering::Relaxed);
        let done = self.0.done.load(Ordering::Relaxed).min(total);
        (total > 0).then(|| (done as f64 / total as f64) as f32)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn counts_units_of_the_current_stage() {
        let progress = Progress::new();
        assert_eq!(progress.fraction(), None, "nothing started");
        progress.begin("Rendering", 4);
        progress.advance();
        assert_eq!(progress.stage(), "Rendering");
        assert_eq!(progress.fraction(), Some(0.25));

        progress.begin("Writing", 0);
        assert_eq!(progress.fraction(), None, "an uncounted stage");
    }

    #[test]
    fn cancelling_is_seen_by_every_clone() {
        let progress = Progress::new();
        let worker = progress.clone();
        assert_eq!(worker.check(), Ok(()));
        progress.cancel();
        assert_eq!(worker.check(), Err(Cancelled));
    }
}
