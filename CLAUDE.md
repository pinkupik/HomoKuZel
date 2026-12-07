# CLAUDE.md — HomoKuŽel

## What this is

A Rust desktop tool (egui/eframe 0.37) that turns **several overlapping drone photos of a racetrack into one metric top-down map**. That map is later used to build a track layout (cones etc.) for a simulator.

Workflow:
1. Each photo goes in its own **image tab**. The user clicks ≥4 reference points and types each one's real-world X/Y in **metres**.
2. A homography (image → ground plane) is solved per tab, and a rectified "birdseye" preview updates live.
3. The **Merged Map** tab composites every enabled, calibrated tab onto one world canvas. Per-layer offset, rotation, scale and opacity fix the seams.
4. Export a PNG (optionally with a 1 m grid baked in), or save a project `.json`.

## Working standards (from the user — always apply)

- Clean code is the standard: small, well-named functions; no copy-paste; named constants instead of magic numbers.
- Investigate and fix **root causes**. Don't patch the first symptom you see.
- Split big work into phases and report between them. Don't try to do everything in one pass.
- Every change must pass `cargo fmt --check`, `cargo clippy --all-targets -- -D warnings` and `cargo test`. CI enforces this.

## Commands

```bash
cargo build --release                          # target/release/homokuzel
cargo test                                     # unit tests (geometry, solver, render, project, CLI, tab logic)
cargo clippy --all-targets -- -D warnings
cargo fmt                                      # rustfmt.toml: max_width 120
cargo run -- photo.jpg | project.json          # GUI with a file preloaded
cargo run -- export proj.json out.png --grid   # headless merged export, no window
```

- Requires Rust **≥ 1.95** (egui 0.37 MSRV).
- Linux needs the X11/GL headers listed in README.md. eframe is built with both `x11` and `wayland`.
- CI (`.github/workflows/build.yml`) runs a `check` job (fmt, clippy, test), tests on Windows and macOS, and then builds macOS arm64 (.app zip), Windows x64 and Linux x64. On pushes to `main`, a `release` job (`packaging/publish_release.sh`) publishes them as the `continuous` release; its tag, manifest format and file names must match `updater.rs`.

## Source layout

Pure logic (no egui; unit-tested):

| File | Role |
|---|---|
| `main.rs` | Dispatches the parsed CLI command, then launches the eframe window |
| `cli.rs` | `parse_args` → `Command`, and the headless `run_export` |
| `geometry.rs` | `transform_point`, `ForwardProjection` (a homography restricted to in front of the camera; horizon clipping), `WorldExtent`, `CanvasTransform` (world ↔ canvas pixels) |
| `homography.rs` | `solve_homography` (normalized DLT, smallest eigenvector of AᵀA). It rejects non-finite input, a non-unique null space (duplicates) and a near-singular normalized H (collinear layouts). Also `rms_without_each` (outlier hint) |
| `calibration.rs` | `calibrate(points, image_size, max_range_m) -> Calibration`: fit, forward/backward projections, visible-ground extent, outlier hint. **Single entry point** for both GUI and CLI |
| `warp.rs` | `render_map(&[MapLayer], &RenderParams, &Progress)`: one renderer for single-tab previews, the merged map and exports. `MapLayer` owns an `Arc` of its photo and a clone of its calibration, so it can go to a worker thread. Also `layer_adjustment_matrix`, `draw_grid_overlay` and the canvas size caps |
| `progress.rs` | `Progress`: shared stage label, done/total counts and a cancel flag, and `Cancelled`. Long computations (`render_on`, `align::prepare`/`align`, photo decoding) advance it and return `Err(Cancelled)` once it is cancelled. Callers begin the stage, so several renders can form one |
| `georef.rs` | Georeference sidecars for exported PNGs (`.pgw` world file + `.georef.json`), `export_map` (render at export resolution, optional grid, PNG and sidecars; the one export of GUI and CLI), `resolution_note` (warns when the size cap lowered px/m) |
| `photo.rs` | `photo::load` (decode + apply EXIF orientation; GUI and CLI) and `upright_points` (converts `PixelFrame::Stored` points of old projects) |
| `updater.rs` | Self-update (Linux, Windows, macOS arm64) from the rolling `continuous` GitHub release: `Updater::check` (manifest commit ≠ `HOMOKUZEL_COMMIT`) and `install` (sha256, test-run, rename; Windows moves the running exe aside first and `remove_retired` deletes it at the next start; macOS re-signs the `.app`). `for_this_build` is `None` unless CI set the commit, so dev builds never replace themselves |
| `window_backend.rs` | Linux: prefer X11/XWayland when `DISPLAY` is set, because winit 0.30's Wayland backend has no file drop and no window icon |
| `console.rs` | Windows: attach to the parent console for CLI runs (release builds use the GUI subsystem) |
| `project.rs` | Serde project format (`Project`, `RenderSettings` flattened into it, `track`), legacy migration, `resolve_image_path` / `portable_image_path` |
| `align.rs` | Automatic layer alignment: `prepare` renders each layer onto a shared grid (`GrayImage` + mask), `register_pair` (coarse NCC shift search, then Gauss–Newton on normalized intensities, coarse to fine), `solve_corrections` (one linear least-squares solve for all layers, anchor fixed), `solve_consistent` (drops false matches), `align` |
| `track.rs` | `TrackLayout` (cones by `ConeKind`, car `Pose`, start/finish `Line`s), `SimulatorMap` = the simulator JSON field for field (also how projects store the track), `relative_to_car`, `export_warnings`, `load_map`/`save_map`. Fixture: `tests/fixtures/sample_map.json` |

GUI (`src/app/`):

| File | Role |
|---|---|
| `mod.rs` | `HomoKuzelApp`, `ActiveTab`, `Action`. Tab management, `perform`, undo dispatch, `recompute_dirty`, the frame layout, `App::save` |
| `job.rs` | `Job<T>`: work on a new thread with its own `Progress`; `poll` once per frame (repaints every 100 ms while running). **Dropping a job cancels it**, so replacing one never applies a stale result |
| `task.rs` | `Task`: the one user-started background operation (load project, open photos, export, auto-align). `Task::spawn(ctx, name, context, work, finish)` runs `work` as a `Job`, then `finish(app, ctx, context, result)` on the UI thread. Toolbar progress bar + Cancel (`Action::CancelTask`). While one runs, actions with `Action::starts_task` are refused in `request` (and their buttons disabled) |
| `auto_align.rs` | Runs `align::prepare` + `align::align` as a task, applies the result as one undoable step; results are discarded if alignments changed meanwhile |
| `auto_update.rs` | Runs `updater` on a worker thread at startup (preference `auto_update`), polls the result |
| `session.rs` | Protecting work: `project_snapshot`, `is_modified`, `confirmation_for`, `request`, close interception, window title |
| `confirm.rs` | The "discard work?" modal |
| `history.rs` | Generic snapshot undo/redo (`History<T>`) |
| `file_ops.rs` | Open, save, load and export flows, plus dialog start directories |
| `preferences.rs` | Per-user `Preferences` (grid toggles, last directory) persisted through eframe storage |
| `shortcuts.rs` | One table mapping keys → `Action`, used for both input handling and tooltips |
| `overlay.rs` | `WorldView` (screen ↔ world metres), adaptive grid, axes, cursor coordinate readout |
| `image_tab.rs` | `ImageTab` state: image, points, calibration, preview. `from_record` / `to_record`, `open_image` vs `attach_image`, `recompute` |
| `image_view.rs` | Photo panel (markers, drag/click handling), point-entry `Modal`, points table, preview panel |
| `merge_view.rs` | `MergedMap` state (incl. `MergeMode::{Align, Track}`), `layers`, `refresh`/`poll` of its `LivePreview`, map view (returns the `ViewFrame`), layer list and adjustment editor |
| `track_editor.rs` | `TrackEditor`: tools (cone kinds, car, start/finish line), gestures on the map via `WorldView`, drawing, side panel, track undo |
| `toolbar.rs` | Top panel: buttons, px/m and margin, tab bar, status line. Returns `Action`s |
| `viewport.rs` | `ImageViewport` (zoom about cursor, pan) and `ViewFrame` (screen ↔ texture mapping). Used by every image view |
| `map_preview.rs` | `MapPreview`: an uploaded texture plus its `CanvasTransform` and `PreviewQuality`; `show()` = view + pan + optional overlay. `LivePreview`: renders drafts inline and full quality as a `Job`, keeps the previous map on screen meanwhile, reuses the texture |
| `units.rs` | Display formatting of lengths (`format_cm`) |
| `dialogs.rs` | rfd dialogs, `IMAGE_EXTENSIONS` (must match the `image` crate features in Cargo.toml), default file names |
| `status.rs`, `theme.rs`, `assets.rs` | Typed status messages, colours and error thresholds, embedded logo and texture upload |

## Coordinate systems (read this before touching any geometry)

All transforms are `nalgebra::Matrix3<f64>`, applied with `geometry::transform_point`, which does the homogeneous divide.

1. **Image pixel `(u, v)`**: source photo at full resolution, **upright** (EXIF orientation applied by `photo::load`), origin at the top-left, v pointing down. Stored as `PointRecord.pixel_u/v`. **Corner convention everywhere:** pixel k spans [k, k+1) and its centre is k + 0.5. Clicks, extents and `bilinear_sample` all use it (the sampler subtracts 0.5 internally). Canvas pixels follow the same rule (`cx + 0.5` is a centre).
2. **Layer-local world `(X, Y)` metres**: defined by the typed reference coordinates. `+Y` is "up". `Calibration.img_to_world` maps 1 → 2 and `Calibration.world_to_img` maps 2 → 1. Both are `ForwardProjection`s, which return `None` for points behind the camera or beyond the horizon. Use them, not raw matrices, for anything that could leave the reference area.
3. **Global world metres**: the merged-map frame. `warp::layer_adjustment_matrix(pivot, adj)` maps local → global (scale and rotation about the pivot, then offset). The default adjustment is the identity. The pivot is stored in `LayerAdjustment.pivot` and pinned (`ImageTab::pin_pivot_if_aligned`) once the layer is both calibrated and aligned (non-identity), so editing points or the range never moves an aligned layer. It is deliberately *not* pinned for unaligned layers: that would change the project as a side effect of calibrating, which undo can't revert. Replacing a tab's photo resets its alignment. `None` falls back to the extent centre.
4. **Canvas pixel**: `CanvasTransform { extent (margin included), pixels_per_meter, width, height }`, with `world_to_canvas` and `canvas_to_world_matrix`. **Y is flipped.** `CanvasTransform::fit` lowers the ppm when the canvas would exceed the cap (`PREVIEW_MAX_CANVAS_DIM` = 3000, `EXPORT_MAX_CANVAS_DIM` = 8000). Always use the returned transform, never the requested ppm.

Per canvas pixel and layer, the renderer (`LayerSampler::sample`) maps canvas → layer-local world (`adjustment⁻¹ · canvas_to_world`). It skips the pixel if that point lies outside the layer's range-limited `image_extent`, or if it is behind the camera (`world_to_img.apply`). Otherwise it takes a bilinear sample and composites with "over" in tab order. The range is therefore enforced per layer, even where the margin or other layers extend the canvas. It is parallel over rows (rayon `par_chunks_mut`).

**Horizon handling:** a homography sends the image's horizon line to infinity. Without clipping, sky pixels project to mirrored "ground" and blow up extents. `calibrate` therefore maps the image outline with `ForwardProjection::project_visible` (clip at the horizon, then project) and intersects the result with the reference-point bbox grown by `max_range_m`, which is a project setting. Don't re-test clipped vertices with `apply`: they lie exactly on its threshold, and rounding would drop about half of them. A horizon sweep test guards this.

**Screen → world** (for cursor readouts and cone placement): `overlay::WorldView { frame, canvas }` provides `screen_to_world` / `world_to_screen`.

## GUI architecture

- eframe 0.37 API: `App::ui(&mut self, ui, frame)`, `egui::Panel::{top,left,right}(..).show(ui, ..)`, `CentralPanel::default().show(ui, ..)`, `DragValue::range`, `Id::unique` (deterministic; `Id::new` is deprecated).
- **Actions**: panels never open dialogs or change tabs. They return `Action`s (dropped files too, as `Action::OpenImages` / `Action::OpenFile`), which go through `HomoKuzelApp::request` after layout. `request` asks for confirmation (`session::confirmation_for`) when the action would discard work; `perform` executes unconditionally.
- **Unsaved changes** are derived: `is_modified()` compares `project_snapshot()` with `saved_project`, the baseline taken on save, load and startup. Never add a manual "modified" flag, and don't cache `is_modified`: one in-memory snapshot per frame is cheap (no I/O), and a cache would need the same invalidation a flag does. The window title shows `*`, and closing the window with unsaved changes is intercepted (`CancelClose`, then a confirmable `Action::Quit`).
- **Undo** uses `history::History<T>`, which stores snapshots. `observe(current, editing)` runs once per frame and records a step when a gesture ends (no pointer button held, no text field focused). Every edit is therefore covered without per-site bookkeeping. Point edits have per-tab history; Ctrl+Z / Ctrl+Shift+Z / Ctrl+Y yield to a focused text field.
- **Dirty flags**: an edit sets `tab.dirty` or `merged.dirty`. At the end of the frame, `recompute_dirty` recalibrates every dirty tab (cheap; the merge needs it) but **renders only what is visible**: the active tab's preview (`refresh_preview`, lazily, via `preview_stale`) or the merged map. Exports render separately.
- **Preview quality**: while any pointer button is down, previews render at `PreviewQuality::Draft` (1024 px cap) right away on the UI thread, then re-render at full quality on release (`needs_upgrade`) **in the background** (`LivePreview`); a new render cancels the running one. The texture image is converted on the worker and the GPU texture is reused (`TextureHandle::set`). The merged map's summary goes to the status when its render lands, unless `invalidate_keeping_status` (auto-align) asked to keep the status.
- **Background work**: nothing slow runs on the UI thread. Project loading and opening photos decode in parallel (`LoadedProject::read`, `PhotoLoad`, which also prepares the texture image); the session changes only in the task's `finish`. Opening into a tab remembers its id, not its index.
- `open_image` (the user picks a new photo: points and views are reset) is deliberately separate from `attach_image` (pixels only, used when restoring a project). Don't merge them.
- `NativeOptions.persistence_path` is keyed by `APP_TITLE`, not `APP_ID`, so preferences saved before the app id existed survive. `APP_ID` must match `StartupWMClass` in `packaging/linux/homokuzel.desktop`.
- Tabs are addressed by index, so `close_tab` fixes up `active` and `selected_layer`. `ImageTab.id` exists only to keep texture names unique.
- Status messages are typed (`Status::info/metric/success/warning/error`), and the colour comes from the kind. Each `ImageTab` keeps the status of its last recalibration (`status()`), shown when the tab is selected and in an empty preview.
- Point edits go through `ImageTab` methods (`add_point`, `begin_marker_drag`/`drag_marker_to`, `remove_point`, `clear_points`), which own the `dirty` flag. Marker drags keep the grab offset, picked at `press_origin` because egui reports drags only after a threshold.
- `DragValue`s use `.clamp_existing_to_range(false)`. egui clamps existing values by default and reports that as a change, which would silently rewrite project values.

## Project JSON (`project.rs`)

```json
{
  "tabs": [
    {
      "name": "DJI_0042.JPG",
      "image_path": "photos/DJI_0042.JPG",
      "points": [ { "label": "P1", "pixel_u": 1520.3, "pixel_v": 880.1, "world_x": 0.0, "world_y": 0.0 } ],
      "adjustment": { "enabled": true, "offset_x": 0.0, "offset_y": 0.0, "rotation_deg": 0.0, "scale": 1.0, "opacity": 1.0, "pivot": [12.5, 4.0] }
    }
  ],
  "pixels_per_meter": 25.0,
  "margin_m": 4.0,
  "max_range_m": 100.0,
  "image_path": null,
  "points": null
}
```

- Every field has a serde default (an empty tab `name` gets a generated name). **New fields must have one too**, so old projects still load.
- A tab keeps its `image_path` even if the photo failed to load, so re-saving never drops the reference.
- `pixel_frame` per tab: `"upright"` (new tabs) or `"stored"` (missing = projects from before EXIF support, whose points are in the raw stored pixel order). On load, stored-frame points of a photo that needs rotating are converted to upright, so the session shows as modified; if the photo is missing or unrotated the tab stays `"stored"` unchanged. The CLI converts the same way, in memory.
- Top-level `image_path`/`points` are the legacy single-image format, migrated into `tabs[0]` on load.
- On save, an image inside the project folder is stored with a relative path. On load, a relative path is resolved against the project directory first, then the CWD.

## Known limitations

- No RANSAC. Outlier hints are the per-point error colours (green < 5 cm, yellow < 20 cm, red otherwise) and the "RMS w/o" column. That column needs 6+ points, and the value far *below* the others marks the bad point. A raw leave-one-out error is deliberately **not** used: it inflates at high-leverage corner points and blames the wrong point (a test covers this).
- `image` 0.25 decodes JPEGs very slightly differently from 0.24 (≤ 3/255 per channel). Outputs from older versions won't be byte-identical.
- Oblique photos that see to the horizon render out to `max_range_m` (default 100 m). That is correct, but the area far from the reference points is mostly stretched pixels. Lower the range to trim it.

## Automatic alignment

- "Auto-align layers" (Merge → Align layers) registers every overlapping pair of enabled, calibrated layers and solves for consistent corrections. The **selected layer stays fixed** (the anchor).
- Corrections are similarities in global world metres, composed after the current alignment and decomposed back into offset/rotation/scale about the pinned pivot (`warp::corrected_adjustment`). Identity corrections (the anchor) are skipped.
- Assumes the calibrations are roughly right: the coarse search covers ±`SEARCH_RADIUS_M` (4 m), and fits implying more than `MAX_SCALE_CHANGE` / `MAX_ROTATION_DEG` or a shift beyond the search are rejected as implausible.
- Per pair, only pyramid levels where the overlap has `MIN_LEVEL_OVERLAP_PX` are used. The sampling stride comes from the overlap size, and only reference pixels the warp maps into the moving layer's valid bounds are visited (`LevelPair::sampling_region`), so cost scales with the overlap, not the layers. Refinement is Levenberg–Marquardt: a step is kept only if the correlation rises.
- `solve_consistent` drops the pair disagreeing most with the global solution while it exceeds `MAX_CONSTRAINT_RESIDUAL_PX`. Within a single loop the misfit is shared, so only a lower-correlated (or multiply-looped) false match can be singled out.
- Every pair overlapping in at least `MIN_OVERLAP_PX` ends with a `PairOutcome` (used, too little texture, implausible, weak, inconsistent); smaller overlaps are not reported. The status names the anchor, each moved layer's shift/rotation/scale, every unused pair with its reason, and layers left unconnected to the anchor.
- A running alignment snapshots each layer (tab id, homography, extent, adjustment, pivot) and finds tabs by id when the result arrives; any change discards it. It runs as a task, so it can be cancelled, and nothing else that starts a task can run meanwhile.
- `warp::map_canvas` / `render_on` render single layers onto a shared canvas; `render_map` is built from them.
- Tests: synthetic registration with rotation/scale/relighting, exact global solve, and an end-to-end case (photo misplaced by 1.2 m / 1.5° comes back within 5 cm / 0.1°).

## Track editor and simulator map

- The Merged Map view has two modes: **Align layers** and **Edit track**. In Edit track, primary clicks and drags edit and middle drag pans (`PanWith::MiddleButton`).
- Simulator JSON (`SimulatorMap`, fixture `tests/fixtures/sample_map.json`): `car_position [x,y]`, `car_heading` (**degrees**, CCW from +X, as BROS's `load_map_from_json` reads it; `Pose::heading_deg` uses the same unit so nothing is converted on import/export), `yellow_cones`/`blue_cones`/`orange_cones`/`big_cones` as `[[x,y],...]`, and `start_line`/`finish_line` as two points or `[]` when unset (export warns). Same frame as the map: +X right, +Y up. A car at the origin with heading 0 has blue cones on its left (+Y).
- Cones are stored in global world metres and drawn every frame via `WorldView`; they are never baked into textures. Projects store the track in the simulator format (`Project.track`), so there's one format. Projects carry `format_version` (`PROJECT_FORMAT_VERSION`); files without it stored `car_heading` in radians and are converted to degrees on load.
- The world frame is defined by the typed survey coordinates, not by any photo or canvas. Re-aligning a layer moves that photo *relative to the world* and leaves cones where they are. This is intended: the cones are the ground truth the photos are fitted to.
- `.json` files are classified by content (`project::classify_json`): projects have `tabs` (or the legacy `image_path`), maps have the simulator keys. `Project::load` rejects anything else instead of yielding an empty project. Opening or dropping a map imports it as the track.
- Map import is lenient: a malformed line is dropped with a warning and everything valid is kept (`TrackLayout::from_map`). If a project's track had to be altered on load, the saved baseline stays the on-disk content, so the session shows as modified.
- While a dialog is open (point entry or confirmation), shortcuts and dropped files are ignored, so a pending confirmation's tab index can't go stale. Index-carrying actions are bounds-safe anyway.
- "Export relative to car" writes the layout in the car's frame (car at the origin, heading 0).
- The car is `Option<Pose>`: unplaced in a project means "no car_position key"; export (`SimulatorMap::for_export`) always writes one (origin + warning). Unknown map keys are kept in `extra` and written back.
- `serde_json` uses `float_roundtrip`: without it, parsing via `serde_json::Value` (as project loading does) changes coordinates in the last digit. A test guards exact round-trips.
- Without any calibrated photo the merged view shows an empty world (`warp::empty_map`) sized to the track's `bounds()`, so tracks can be imported and edited before calibration.
- Tools: Select (click / Shift-click / rubber band; drag a selected cone to move all; Delete; "Make:" kind buttons), Measure (snapping, length and bearing; not saved), cone kinds, car, lines. The selection stores cone indices, so every operation that removes or reorders cones calls `forget_indices()`.
- "Order cones along track" (`TrackLayout::order_boundaries` → `track::order_boundary`): per boundary kind, nearest-neighbour loop + 2-opt, rotated to start at the cone nearest the car and oriented along its heading. Selection operations live in the pure model (`cones_in_box`, `translate_cones`, `set_kind`, `remove_cones`).
- Editor interactions: a cone tool click on an existing cone changes its kind; Delete/Backspace removes the hovered cone; each timing line has its own Clear button. Track and layer-alignment edits have undo (alignment history resets when the tab set changes).
- CLI: `homokuzel export-track project.json [map.json] [--relative-to-car]`. Flags belong to exactly one subcommand (`COMMAND_FLAGS`).

## Roadmap

- Done: Phase 2 (horizon-aware calibration, range limit, overlay, outlier hint, shortcuts, preferences); Batch B (pinned pivot, visible-only rendering with draft quality, unsaved-changes guard, undo); track editor with simulator JSON import/export.
- Ideas: feature-based (scale/rotation-invariant) matching for photos whose calibration is badly off.
- Windows-only code can be type-checked locally with `cargo check --target x86_64-pc-windows-gnu` (needs the target and a mingw-w64 gcc, because `ring` compiles C).
