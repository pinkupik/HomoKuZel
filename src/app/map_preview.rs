//! A rendered map uploaded to the GPU, together with the canvas transform
//! that relates its pixels to world metres, and [`LivePreview`], which keeps
//! one up to date without blocking the window.

use egui::{ColorImage, TextureHandle};

use super::job::{self, Job, Poll};
use super::overlay::{self, WorldView};
use super::viewport::{ImageViewport, ViewFrame};
use super::{assets, theme};
use crate::geometry::CanvasTransform;
use crate::progress::{Cancelled, Progress};
use crate::warp::{self, RenderedMap};

/// Canvas size cap while the user is dragging something: enough to judge the
/// result in a side panel, a fraction of the full preview's per-frame cost.
const DRAFT_PREVIEW_MAX_CANVAS_DIM: u32 = 1024;

/// Which mouse button drags the view around.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PanWith {
    /// Any button: the view has no other use for dragging.
    AnyButton,
    /// Middle button only: primary drags edit things drawn on the map.
    MiddleButton,
}

/// Resolution of a live preview.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PreviewQuality {
    /// Cheap render while a mouse button is held (dragging markers or values).
    Draft,
    Full,
}

impl PreviewQuality {
    /// Draft while any pointer button is down, full otherwise.
    pub fn for_current_input(ctx: &egui::Context) -> Self {
        if ctx.input(|i| i.pointer.any_down()) {
            Self::Draft
        } else {
            Self::Full
        }
    }

    pub fn max_canvas_dim(self) -> u32 {
        match self {
            Self::Draft => DRAFT_PREVIEW_MAX_CANVAS_DIM,
            Self::Full => warp::PREVIEW_MAX_CANVAS_DIM,
        }
    }
}

/// A rendered map converted for upload (which a worker thread can do).
pub struct PreviewImage {
    image: ColorImage,
    canvas: CanvasTransform,
    quality: PreviewQuality,
}

impl PreviewImage {
    fn new(map: &RenderedMap, quality: PreviewQuality) -> Self {
        Self { image: assets::color_image(&map.image), canvas: map.canvas, quality }
    }
}

pub struct MapPreview {
    pub texture: TextureHandle,
    pub canvas: CanvasTransform,
    pub quality: PreviewQuality,
}

impl MapPreview {
    /// Stores a rendered map in `slot`, reusing the existing GPU texture
    /// (one allocation per preview, not per frame).
    fn store(slot: &mut Option<Self>, ctx: &egui::Context, texture_name: &str, rendered: PreviewImage) {
        let PreviewImage { image, canvas, quality } = rendered;
        match slot {
            Some(preview) => {
                assets::replace(&mut preview.texture, image);
                preview.canvas = canvas;
                preview.quality = quality;
            }
            None => {
                let texture = assets::upload(ctx, texture_name, image);
                *slot = Some(Self { texture, canvas, quality });
            }
        }
    }

    /// Shows the map in a pannable, zoomable view, optionally with the
    /// metric grid and cursor coordinates on top.
    pub fn show(&self, ui: &mut egui::Ui, viewport: &mut ImageViewport, show_grid: bool, pan: PanWith) -> ViewFrame {
        let frame = viewport.show(ui, &self.texture, theme::MAP_BACKGROUND);
        let panning = match pan {
            PanWith::AnyButton => frame.response.dragged(),
            PanWith::MiddleButton => frame.response.dragged_by(egui::PointerButton::Middle),
        };
        if panning {
            viewport.pan_by(frame.response.drag_delta());
        }
        if show_grid {
            overlay::draw_map_overlay(ui, &WorldView { frame: &frame, canvas: &self.canvas });
        }
        frame
    }

    /// Human-readable size summary, e.g. `"canvas 1200x800 @ 25.00 px/m"`.
    pub fn describe(&self) -> String {
        format!("canvas {}x{} @ {:.2} px/m", self.canvas.width, self.canvas.height, self.canvas.pixels_per_meter)
    }
}

/// A preview kept up to date with whatever it shows. Drafts (while the user
/// drags) are rendered right away, since they are cheap and must follow the
/// pointer; full quality renders in the background, and the previous map
/// stays on screen until it is done.
pub struct LivePreview {
    texture_name: String,
    shown: Option<MapPreview>,
    /// The full-quality render in progress; replacing it cancels it.
    rendering: Option<Job<Option<PreviewImage>>>,
}

impl LivePreview {
    pub fn new(texture_name: impl Into<String>) -> Self {
        Self { texture_name: texture_name.into(), shown: None, rendering: None }
    }

    pub fn shown(&self) -> Option<&MapPreview> {
        self.shown.as_ref()
    }

    /// The running render's progress, if one runs.
    pub fn rendering(&self) -> Option<&Progress> {
        self.rendering.as_ref().map(Job::progress)
    }

    /// Whether the map shown is a draft that should be re-rendered now that
    /// `wanted` quality is asked for (and no such render is running yet).
    pub fn needs_upgrade(&self, wanted: PreviewQuality) -> bool {
        let shows_draft = self.shown.as_ref().is_some_and(|p| p.quality == PreviewQuality::Draft);
        shows_draft && wanted == PreviewQuality::Full && self.rendering.is_none()
    }

    /// Renders with `render` (`Ok(None)`: nothing to show) at `quality`,
    /// cancelling any render still running. Returns whether the map shown
    /// changed already, which only a draft does.
    pub fn render<F>(&mut self, ctx: &egui::Context, quality: PreviewQuality, render: F) -> bool
    where
        F: FnOnce(&Progress) -> Result<Option<RenderedMap>, Cancelled> + Send + 'static,
    {
        self.rendering = None;
        match quality {
            PreviewQuality::Draft => {
                // A fresh progress is never cancelled, so a result is certain.
                let Ok(map) = render(&Progress::new()) else { return false };
                self.store(ctx, map.map(|map| PreviewImage::new(&map, quality)));
                true
            }
            PreviewQuality::Full => {
                let job =
                    Job::spawn(ctx, move |progress| Ok(render(progress)?.map(|map| PreviewImage::new(&map, quality))));
                self.rendering = Some(job);
                false
            }
        }
    }

    /// Shows a finished background render; call once per frame while the
    /// preview is visible. Returns whether the map shown changed.
    pub fn poll(&mut self, ctx: &egui::Context) -> bool {
        let Some(job) = &self.rendering else { return false };
        match job.poll() {
            Poll::Running => false,
            Poll::Done(rendered) => {
                self.rendering = None;
                self.store(ctx, rendered);
                true
            }
            Poll::Failed => {
                // A bug in the renderer; the previous map stays on screen.
                eprintln!("Rendering the {} preview failed.", self.texture_name);
                self.rendering = None;
                false
            }
        }
    }

    /// Shows nothing, and stops rendering.
    pub fn clear(&mut self) {
        self.shown = None;
        self.rendering = None;
    }

    /// A spinner with the render's progress while one runs.
    pub fn rendering_indicator(&self, ui: &mut egui::Ui) {
        if let Some(progress) = self.rendering() {
            ui.spinner();
            ui.weak(job::describe(progress));
        }
    }

    fn store(&mut self, ctx: &egui::Context, rendered: Option<PreviewImage>) {
        match rendered {
            Some(rendered) => MapPreview::store(&mut self.shown, ctx, &self.texture_name, rendered),
            None => self.shown = None,
        }
    }

    /// [`Self::poll`], blocking until the running render is done.
    #[cfg(test)]
    pub fn wait(&mut self, ctx: &egui::Context) -> bool {
        let job = self.rendering.take().expect("a render is running");
        let Poll::Done(rendered) = job.wait() else { panic!("the render failed") };
        self.store(ctx, rendered);
        true
    }
}

#[cfg(test)]
mod tests {
    use std::sync::mpsc;

    use super::*;
    use crate::geometry::WorldExtent;
    use crate::warp::RenderParams;

    fn empty_world(_: &Progress) -> Result<Option<RenderedMap>, Cancelled> {
        let extent = WorldExtent { x_min: 0.0, x_max: 10.0, y_min: 0.0, y_max: 10.0 };
        let params = RenderParams { pixels_per_meter: 1.0, margin_m: 0.0, max_canvas_dim: 100 };
        Ok(Some(warp::empty_map(extent, &params)))
    }

    fn shown_quality(preview: &LivePreview) -> Option<PreviewQuality> {
        preview.shown().map(|p| p.quality)
    }

    #[test]
    fn a_draft_shows_at_once_and_full_quality_replaces_it_when_done() {
        let ctx = egui::Context::default();
        let mut preview = LivePreview::new("test");
        assert!(preview.render(&ctx, PreviewQuality::Draft, empty_world));
        assert_eq!(shown_quality(&preview), Some(PreviewQuality::Draft));
        assert!(preview.needs_upgrade(PreviewQuality::Full));

        assert!(!preview.render(&ctx, PreviewQuality::Full, empty_world), "rendered in the background");
        assert!(!preview.needs_upgrade(PreviewQuality::Full), "already on its way");
        assert_eq!(shown_quality(&preview), Some(PreviewQuality::Draft), "the draft stays meanwhile");

        assert!(preview.wait(&ctx));
        assert_eq!(shown_quality(&preview), Some(PreviewQuality::Full));
        assert!(preview.rendering().is_none());
    }

    #[test]
    fn a_new_render_cancels_the_one_in_progress() {
        let ctx = egui::Context::default();
        let mut preview = LivePreview::new("test");
        let (started, wait_started) = mpsc::channel();
        preview.render(&ctx, PreviewQuality::Full, move |progress| {
            started.send(progress.clone()).unwrap();
            Err(Cancelled)
        });
        let abandoned = wait_started.recv().unwrap();

        preview.render(&ctx, PreviewQuality::Draft, empty_world);
        assert!(abandoned.is_cancelled());
        assert!(!preview.poll(&ctx), "nothing more arrives");
    }
}
