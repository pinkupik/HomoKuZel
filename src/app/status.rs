//! The one-line status message shown under the tab bar.

use egui::Color32;

use super::theme;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StatusKind {
    Info,
    /// Calibration / render statistics.
    Metric,
    Success,
    /// Not a failure, but something the user should act on.
    Warning,
    Error,
}

#[derive(Debug, Clone)]
pub struct Status {
    pub kind: StatusKind,
    pub text: String,
}

impl Status {
    pub fn info(text: impl Into<String>) -> Self {
        Self { kind: StatusKind::Info, text: text.into() }
    }

    pub fn metric(text: impl Into<String>) -> Self {
        Self { kind: StatusKind::Metric, text: text.into() }
    }

    pub fn success(text: impl Into<String>) -> Self {
        Self { kind: StatusKind::Success, text: text.into() }
    }

    pub fn warning(text: impl Into<String>) -> Self {
        Self { kind: StatusKind::Warning, text: text.into() }
    }

    pub fn error(text: impl Into<String>) -> Self {
        Self { kind: StatusKind::Error, text: text.into() }
    }

    pub fn color(&self) -> Color32 {
        match self.kind {
            StatusKind::Info => theme::NEUTRAL_TEXT,
            StatusKind::Metric => theme::HIGHLIGHT,
            StatusKind::Success => theme::SUCCESS,
            StatusKind::Warning => theme::WARNING,
            StatusKind::Error => theme::ERROR,
        }
    }
}
