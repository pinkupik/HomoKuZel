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
- CI (`.github/workflows/build.yml`) runs a `check` job (fmt, clippy, test) and then builds macOS arm64 (.app zip), Windows x64 and Linux x64.

## Source layout

Pure logic (no egui; unit-tested):

| File | Role |
|---|---|
| `main.rs` | Dispatches the parsed CLI command, then launches the eframe window |
| `cli.rs` | `parse_args` → `Command`, and the headless `run_export` |
| `geometry.rs` | `transform_point`, `WorldExtent` (bbox ops), `CanvasTransform` (world ↔ canvas pixels) |
| `homography.rs` | `solve_homography`: normalized DLT, smallest eigenvector of AᵀA, per-point reprojection errors |
| `calibration.rs` | `calibrate(points, image_size) -> Calibration` (fit, H⁻¹, image extent). **Single entry point** for both GUI and CLI |
| `warp.rs` | `render_map(&[MapLayer], &RenderParams)`: one renderer for single-tab previews, the merged map and exports. Also `layer_adjustment_matrix`, `draw_grid_overlay` and the canvas size caps |
| `project.rs` | Serde project format, legacy migration, `resolve_image_path` / `portable_image_path` |

GUI (`src/app/`):

| File | Role |
|---|---|
| `mod.rs` | `HomoKuzelApp`, `RenderSettings`, `ActiveTab`, `Action`. File/tab/project operations, `perform`, `recompute_dirty`, the frame layout |
| `image_tab.rs` | `ImageTab` state: image, points, calibration, preview. `from_record` / `to_record`, `open_image` vs `attach_image`, `recompute` |
| `image_view.rs` | Photo panel (markers, drag/click handling), point-entry `Modal`, points table, preview panel |
| `merge_view.rs` | `MergedMap` state, `render_layers`, map view, layer list and adjustment editor |
| `toolbar.rs` | Top panel: buttons, px/m and margin, tab bar, status line. Returns `Action`s |
| `viewport.rs` | `ImageViewport` (zoom about cursor, pan) and `ViewFrame` (screen ↔ texture mapping). Used by every image view |
| `map_preview.rs` | `MapPreview`: an uploaded texture plus its `CanvasTransform` |
| `dialogs.rs` | rfd dialogs, `IMAGE_EXTENSIONS` (must match the `image` crate features in Cargo.toml), default file names |
| `status.rs`, `theme.rs`, `assets.rs` | Typed status messages, colours and error thresholds, embedded logo and texture upload |

## Coordinate systems (read this before touching any geometry)

All transforms are `nalgebra::Matrix3<f64>`, applied with `geometry::transform_point`, which does the homogeneous divide.

1. **Image pixel `(u, v)`**: source photo at full resolution, origin at the top-left, v pointing down. Stored as `PointRecord.pixel_u/v`.
2. **Layer-local world `(X, Y)` metres**: defined by the typed reference coordinates. `+Y` is "up". `Calibration.fit.h_img_to_world` maps 1 → 2, and `Calibration.h_world_to_img` maps 2 → 1.
3. **Global world metres**: the merged-map frame. `warp::layer_adjustment_matrix(image_extent, adj)` maps local → global (scale and rotation about the extent centre, then offset). The default adjustment is the identity.
4. **Canvas pixel**: `CanvasTransform { extent (margin included), pixels_per_meter, width, height }`, with `world_to_canvas` and `canvas_to_world_matrix`. **Y is flipped.** `CanvasTransform::fit` lowers the ppm when the canvas would exceed the cap (`PREVIEW_MAX_CANVAS_DIM` = 3000, `EXPORT_MAX_CANVAS_DIM` = 8000). Always use the returned transform, never the requested ppm.

The renderer inverse-maps each canvas pixel with `h_world_to_img · adjustment⁻¹ · canvas_to_world`, then takes a bilinear sample and composites with "over" in tab order. It is parallel over rows (rayon `par_chunks_mut`).

**Screen → world** (for cursor readouts and cone placement): `ViewFrame::screen_to_texture` gives canvas pixels, then `MapPreview.canvas` gives world metres.

## GUI architecture

- eframe 0.37 API: `App::ui(&mut self, ui, frame)`, `egui::Panel::{top,left,right}(..).show(ui, ..)`, `CentralPanel::default().show(ui, ..)`, `DragValue::range`, `Id::unique` (deterministic; `Id::new` is deprecated).
- **Actions**: panels never open dialogs or change tabs. They return `Action`s, which `HomoKuzelApp::perform` executes after layout.
- **Dirty flags**: an edit sets `tab.dirty` or `merged.dirty`. At the end of the frame, `recompute_dirty` recalibrates dirty tabs. The merged map is recomposited only while the Merge tab is visible, because exports render separately.
- `open_image` (the user picks a new photo: points and views are reset) is deliberately separate from `attach_image` (pixels only, used when restoring a project). Don't merge them.
- Tabs are addressed by index, so `close_tab` fixes up `active` and `selected_layer`. `ImageTab.id` exists only to keep texture names unique.
- Status messages are typed (`Status::info/metric/success/error`), and the colour comes from the kind.

## Project JSON (`project.rs`)

```json
{
  "tabs": [
    {
      "name": "DJI_0042.JPG",
      "image_path": "photos/DJI_0042.JPG",
      "points": [ { "label": "P1", "pixel_u": 1520.3, "pixel_v": 880.1, "world_x": 0.0, "world_y": 0.0 } ],
      "adjustment": { "enabled": true, "offset_x": 0.0, "offset_y": 0.0, "rotation_deg": 0.0, "scale": 1.0, "opacity": 1.0 }
    }
  ],
  "pixels_per_meter": 25.0,
  "margin_m": 4.0,
  "image_path": null,
  "points": null
}
```

- Every field has a serde default. **New fields must have one too**, so old projects still load.
- Top-level `image_path`/`points` are the legacy single-image format, migrated into `tabs[0]` on load.
- On save, an image inside the project folder is stored with a relative path. On load, a relative path is resolved against the project directory first, then the CWD.

## Known limitations

- `compute_extent` projects the image corners. If a corner is at or beyond the horizon (oblique photos), the extent explodes and the canvas gets clamped to a tiny ppm. Planned for phase 2.
- No RANSAC. The per-point error colours (green < 5 cm, yellow < 20 cm, red otherwise) are the only outlier hint.
- EXIF orientation is ignored, consistently in the GUI and the CLI, so pixel coordinates refer to the raw stored orientation.
- `image` 0.25 decodes JPEGs very slightly differently from 0.24 (≤ 3/255 per channel). Outputs from older versions won't be byte-identical.
- The app is built with eframe's `persistence` feature, which only stores egui's UI memory. There are no app settings yet.

## Roadmap

- **Phase 2 (UX):** grid, axes and cursor world-coordinate readout in the birdseye and merge views; keyboard shortcuts (Ctrl+O/S); persisted app settings (last directory, grid toggle); a robust extent for oblique photos; RANSAC or outlier hints.
- **Phase 3, cone placement tab:** a new `ActiveTab` variant over the merged map. Clicking places a cone, and cones export to a JSON of world XY for the simulator. **The user will provide the target JSON schema; don't invent one.** Notes:
  - Store cones in global world metres, not pixels, so they survive ppm, margin and adjustment changes.
  - Draw them each frame with the painter (world → canvas → `ViewFrame::texture_to_screen`). Don't bake them into the texture.
  - Persist them in the project JSON as a new defaulted field. Export the simulator JSON separately.
  - Likely needs: cone type/colour, select/drag/delete, undo, and an export origin/axes option.
