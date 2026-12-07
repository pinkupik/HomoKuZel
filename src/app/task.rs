//! The heavy operation the user started (loading, exporting, aligning), run
//! as a [`Job`] so the window stays responsive. One runs at a time: actions
//! that would start another are refused until it finishes or is cancelled,
//! so a task never has to cope with another one changing the session.

use egui::{ProgressBar, RichText};

use super::job::{self, Job, Poll};
use super::status::Status;
use super::{Action, HomoKuzelApp};
use crate::progress::{Cancelled, Progress};

const PROGRESS_BAR_WIDTH: f32 = 220.0;
/// Hover text of controls disabled while a task runs.
pub const BUSY_HINT: &str = "Another task is running: wait for it to finish or cancel it.";

/// Applies a finished task's result to the session.
pub type Finish<C, T> = fn(&mut HomoKuzelApp, &egui::Context, C, T);

pub struct Task {
    /// What the task does, e.g. "Export"; used in messages about it.
    name: &'static str,
    running: Box<dyn Running>,
}

impl Task {
    /// Runs `work` in the background and, once it is done, hands its result
    /// to `finish` on the UI thread together with `context`: whatever the
    /// finishing step needs to know about how the task was started.
    pub fn spawn<C, T>(
        ctx: &egui::Context,
        name: &'static str,
        context: C,
        work: impl FnOnce(&Progress) -> Result<T, Cancelled> + Send + 'static,
        finish: Finish<C, T>,
    ) -> Self
    where
        C: 'static,
        T: Send + 'static,
    {
        Self { name, running: Box::new(Pending { job: Job::spawn(ctx, work), context, finish }) }
    }

    pub fn progress(&self) -> &Progress {
        self.running.progress()
    }
}

/// A [`Pending`] with its types erased, so tasks of any kind share a slot.
trait Running {
    fn progress(&self) -> &Progress;
    /// The poll result, the finishing step bound in.
    fn poll(self: Box<Self>) -> Polled;
    #[cfg(test)]
    fn wait(self: Box<Self>) -> Polled;
}

/// A finished task's result, bound to the step that applies it.
type Apply = Box<dyn FnOnce(&mut HomoKuzelApp, &egui::Context)>;

enum Polled {
    Running(Box<dyn Running>),
    Done(Apply),
    Failed,
}

struct Pending<C, T> {
    job: Job<T>,
    context: C,
    finish: Finish<C, T>,
}

impl<C: 'static, T: 'static> Pending<C, T> {
    fn polled(self: Box<Self>, poll: Poll<T>) -> Polled {
        match poll {
            Poll::Running => Polled::Running(self),
            Poll::Done(result) => {
                let Self { context, finish, .. } = *self;
                Polled::Done(Box::new(move |app, ctx| finish(app, ctx, context, result)))
            }
            Poll::Failed => Polled::Failed,
        }
    }
}

impl<C: 'static, T: 'static> Running for Pending<C, T> {
    fn progress(&self) -> &Progress {
        self.job.progress()
    }

    fn poll(self: Box<Self>) -> Polled {
        let poll = self.job.poll();
        self.polled(poll)
    }

    #[cfg(test)]
    fn wait(self: Box<Self>) -> Polled {
        let poll = self.job.wait();
        self.polled(poll)
    }
}

impl HomoKuzelApp {
    pub(super) fn is_busy(&self) -> bool {
        self.task.is_some()
    }

    /// Whether `action` can run now: anything but a second task can.
    pub(super) fn can_start(&self, action: &Action) -> bool {
        !(self.is_busy() && action.starts_task())
    }

    /// [`Self::can_start`], saying why not in the status. Checked before
    /// anything is asked or opened.
    pub(super) fn may_start(&mut self, action: &Action) -> bool {
        match &self.task {
            Some(task) if !self.can_start(action) => {
                self.status = Status::warning(format!("{} is still running: wait for it or cancel it.", task.name));
                false
            }
            _ => true,
        }
    }

    /// Runs `task`, which the caller made sure is the only one (see [`Self::may_start`]).
    pub(super) fn start_task(&mut self, task: Task) {
        debug_assert!(self.task.is_none(), "{} replaced a running task", task.name);
        self.task = Some(task);
    }

    /// Abandons the running task; its result will never be applied.
    pub(super) fn cancel_task(&mut self) {
        if let Some(task) = self.task.take() {
            self.status = Status::info(format!("{} cancelled.", task.name));
        }
    }

    /// Applies the running task's result once it is done; call once per frame.
    pub(super) fn poll_task(&mut self, ctx: &egui::Context) {
        let Some(Task { name, running }) = self.task.take() else { return };
        self.handle(ctx, name, running.poll());
    }

    /// Blocks until the running task is done and applies its result.
    #[cfg(test)]
    pub(super) fn finish_task(&mut self, ctx: &egui::Context) {
        let Task { name, running } = self.task.take().expect("a task is running");
        self.handle(ctx, name, running.wait());
    }

    fn handle(&mut self, ctx: &egui::Context, name: &'static str, polled: Polled) {
        match polled {
            Polled::Running(running) => self.task = Some(Task { name, running }),
            Polled::Done(finish) => finish(self, ctx),
            Polled::Failed => self.status = Status::error(format!("{name} stopped unexpectedly.")),
        }
    }

    /// The running task's progress and a Cancel button, if a task runs.
    pub(super) fn task_bar(&self, ui: &mut egui::Ui) -> Option<Action> {
        let task = self.task.as_ref()?;
        let progress = task.progress();
        let mut action = None;
        ui.horizontal(|ui| {
            ui.label(RichText::new(task.name).strong());
            let bar = match progress.fraction() {
                Some(fraction) => ProgressBar::new(fraction),
                None => ProgressBar::new(0.0).animate(true),
            };
            ui.add(bar.desired_width(PROGRESS_BAR_WIDTH).text(job::describe(progress)));
            if ui.button("Cancel").clicked() {
                action = Some(Action::CancelTask);
            }
        });
        action
    }
}
