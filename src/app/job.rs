//! Work running on a worker thread while the window stays responsive.
//!
//! A [`Job`] owns its worker's [`Progress`]: dropping the job cancels the
//! work, so replacing or abandoning a job never leaves a stale result to be
//! applied later. The UI polls it once per frame.

use std::sync::mpsc::{self, Receiver, TryRecvError};
use std::time::Duration;

use crate::progress::{Cancelled, Progress};

/// How often the window redraws while a job runs, to show its progress.
const PROGRESS_REPAINT_INTERVAL: Duration = Duration::from_millis(100);

pub struct Job<T> {
    receiver: Receiver<T>,
    progress: Progress,
    ctx: egui::Context,
}

/// The state of a [`Job`] when polled.
pub enum Poll<T> {
    Running,
    Done(T),
    /// The worker ended without a result: it panicked.
    Failed,
}

impl<T: Send + 'static> Job<T> {
    /// Runs `work` on a new thread. It should check the progress it is given
    /// regularly and return `Err(Cancelled)` once it is cancelled.
    pub fn spawn(ctx: &egui::Context, work: impl FnOnce(&Progress) -> Result<T, Cancelled> + Send + 'static) -> Self {
        let (sender, receiver) = mpsc::channel();
        let progress = Progress::new();
        let worker_progress = progress.clone();
        let worker_ctx = ctx.clone();
        std::thread::spawn(move || {
            // A cancelled job has been dropped, so nobody waits for a result.
            if let Ok(result) = work(&worker_progress) {
                // The receiver is gone if the job was dropped meanwhile.
                let _ = sender.send(result);
                worker_ctx.request_repaint();
            }
        });
        Self { receiver, progress, ctx: ctx.clone() }
    }
}

impl<T> Job<T> {
    /// Takes the result if the work is done; call once per frame. While it
    /// runs, the window is redrawn now and then to show the progress.
    pub fn poll(&self) -> Poll<T> {
        match self.receiver.try_recv() {
            Ok(result) => Poll::Done(result),
            Err(TryRecvError::Empty) => {
                self.ctx.request_repaint_after(PROGRESS_REPAINT_INTERVAL);
                Poll::Running
            }
            Err(TryRecvError::Disconnected) => Poll::Failed,
        }
    }

    pub fn progress(&self) -> &Progress {
        &self.progress
    }

    /// Blocks until the work is done (tests drive jobs to completion this way).
    #[cfg(test)]
    pub fn wait(&self) -> Poll<T> {
        self.receiver.recv().map_or(Poll::Failed, Poll::Done)
    }
}

impl<T> Drop for Job<T> {
    fn drop(&mut self) {
        self.progress.cancel();
    }
}

/// A short description of a job's progress, e.g. `"Rendering 42 %"`.
pub fn describe(progress: &Progress) -> String {
    const PERCENT: f32 = 100.0;
    let stage = progress.stage();
    match progress.fraction() {
        Some(fraction) => format!("{stage} {:.0} %", fraction * PERCENT),
        None => format!("{stage}…"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn delivers_the_result() {
        let job = Job::spawn(&egui::Context::default(), |_| Ok(42));
        assert!(matches!(job.wait(), Poll::Done(42)));
    }

    #[test]
    fn dropping_a_job_cancels_its_work() {
        let (started, wait_started) = mpsc::channel();
        let job = Job::spawn(&egui::Context::default(), move |progress| {
            started.send(progress.clone()).unwrap();
            Ok(())
        });
        let worker_progress = wait_started.recv().unwrap();
        drop(job);
        assert!(worker_progress.is_cancelled());
    }

    #[test]
    fn a_panicking_worker_fails_the_job() {
        let job: Job<()> = Job::spawn(&egui::Context::default(), |_| panic!("worker bug"));
        assert!(matches!(job.wait(), Poll::Failed));
    }

    #[test]
    fn describes_counted_and_uncounted_stages() {
        let progress = Progress::new();
        progress.begin("Rendering", 4);
        progress.advance();
        assert_eq!(describe(&progress), "Rendering 25 %");
        progress.begin("Writing PNG", 0);
        assert_eq!(describe(&progress), "Writing PNG…");
    }
}
