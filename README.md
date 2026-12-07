# HomoKuŽel

Interactive tool for perspective rectification. Load an image, click reference points with known real-world coordinates, and get a metric bird's-eye view in real time.

Built in Rust with [egui](https://github.com/emilk/egui).

## Features

- **Multi-image tabs** — work with multiple drone photos in parallel within the same session
- **Merged map & fine-tuning** — stitch overlapping photos onto a unified metric world canvas with interactive offset (X/Y), rotation, scale, and opacity adjustments
- **Live preview** — the rectified output updates instantly as you add, move, or edit points
- **Per-point error feedback** — color-coded reprojection error (green < 5 cm, yellow < 20 cm, red beyond) so bad clicks are obvious at a glance
- **Native file dialogs** — open images, save/load projects (.json), export output via OS file pickers
- **Drag and drop** — drop one or more images, or a project file, directly into the window
- **Headless export** — `homokuzel export project.json output.png --grid` for scripting / CI
- **Cross-platform** — builds on Windows, macOS (Apple Silicon), and Linux

## Build

Requires a Rust toolchain ([rustup](https://rustup.rs/), stable channel, Rust 1.95 or newer).

On Linux you also need X11/GL dev headers:

```bash
sudo apt install libx11-dev libxcursor-dev libxrandr-dev libxi-dev \
                  libgl1-mesa-dev libxkbcommon-dev
```

```bash
cargo build --release
```

### Installing on Linux

The Linux download is an archive. Unpack it and run `./install.sh` to add HomoKuŽel, with its icon, to your application menu (per user, no root needed). A bare Linux binary cannot carry a file icon.

On Wayland desktops the app runs through XWayland, because the windowing library (winit) supports neither dropped files nor window icons on native Wayland. To force native Wayland, run it with `DISPLAY=` (empty).

### Updates

Every push to `main` that passes CI is published as the [latest build](https://github.com/pinkupik/HomoKuZel/releases/tag/continuous). Binaries from there update themselves: at startup the app checks for a newer build in the background, verifies its checksum, test-runs it and replaces its own file, and the toolbar tells you to restart. Untick **Auto-update** to turn that off, or run `homokuzel update` to update by hand. Binaries you build yourself never update themselves. Only the binary is updated, not the icon or the launcher entry.

On Windows the replaced version stays next to the new one as `homokuzel.old-….exe` until the next start, because a running program can't be deleted. On macOS, move the app to the Applications folder first: macOS runs freshly downloaded apps from a read-only copy.

## Usage

```bash
# Launch the GUI
./target/release/homokuzel

# Launch with an image pre-loaded
./target/release/homokuzel photo.jpg

# Headless export from a saved project
./target/release/homokuzel export project.json output.png --grid

# (every exported PNG gets map.pgw + map.georef.json sidecars with its world position)

# Write the project's track as a simulator map
./target/release/homokuzel export-track project.json map.json [--relative-to-car]
```

### GUI workflow

1. Open or drag-and-drop an image.
2. Left-click to place reference points. A dialog asks for the real-world X/Y coordinates (in metres). Tab between fields, Enter to confirm.
3. With 4+ points the homography is computed and the bird's-eye view appears in the right pane.
4. Adjust points as needed — error indicators highlight inaccurate ones.
5. Export the rectified image as PNG (optionally with a 1 m grid overlay).

### Controls

- **Scroll** (or pinch / Ctrl+scroll) to zoom toward the cursor, **drag** to pan
- **Click** empty space to add a point
- **Drag** an existing marker to reposition it
- **Right-click** a marker to delete it
- **Fit** button resets the view
- Map views show a metric grid, the world axes and the cursor's world coordinates (toggle **View grid**)
- Shortcuts: Ctrl+O open image, Ctrl+T add image tab, Ctrl+S save, Ctrl+Shift+S save as, Ctrl+L load project, Ctrl+E export, Ctrl+Z undo, Ctrl+Shift+Z / Ctrl+Y redo
- Unsaved changes are marked with `*` in the title. Loading, quitting, closing a tab with points, clearing points and replacing a calibrated photo all ask before discarding work

### Automatic alignment

In **Merged Map → Align layers**, **Auto-align layers** matches the overlapping photos by their image content and adjusts each layer's offset, rotation and scale so they line up; the selected layer stays fixed. It runs in the background, tolerates exposure differences between photos, corrects misalignments of up to a few metres, and is undoable with Ctrl+Z. Pairs that don't match reliably (too little overlap or texture) are named in the status line.

### Track editor

In **Merged Map → Edit track** you place the track on the merged map:

- Tools: yellow / blue / orange / big orange cones (click to place, click an existing cone to change its colour, drag to move, right-click or Delete to remove), **Car start** (press for position, drag for heading), **Start/Finish line** (drag end to end; ends snap to cones; each line has a Clear button). Middle-drag pans.
- **Select** (click, Shift-click or drag a box; drag a selected cone to move them all; Delete; change their colour) and **Measure** (drag; shows length and bearing, ends snap to cones).
- **Order cones along track** sorts each boundary's cones into driving order, starting next to the car.
- Works before any photo is calibrated: the map then shows an empty world around the track. Opening or dropping a map `.json` imports it as the track.
- **Import / Export map JSON** reads and writes the simulator format (`car_position`, `car_heading` in degrees, `yellow_cones`, `blue_cones`, `orange_cones`, `big_cones`, `start_line`, `finish_line`). Coordinates are metres in the map frame, or relative to the car if you tick **Export relative to car**.
- The track is saved inside the project file, and Ctrl+Z / Ctrl+Shift+Z undo and redo edits.

### Accuracy hints

- **Error**: per-point reprojection error (green < 5 cm, yellow < 20 cm, red beyond).
- **RMS w/o** (6+ points): fit error of the other points if this one is removed. A value much lower than the rest marks the likely mistyped or misclicked point.
- **range (m)**: how far beyond its reference points each photo is rendered. This bounds oblique photos that see to the horizon.

## Project files

Projects are saved as JSON containing every image tab (image path, point coordinates, merge alignment) and the render settings. Images inside the project's folder are stored with relative paths, so the folder can be moved or shared. Projects can be reloaded later or used with the headless `export` subcommand.

## Architecture

| File | Purpose |
|------|---------|
| `main.rs` | Entry point |
| `cli.rs` | Argument parsing, headless `export` subcommand |
| `geometry.rs` | Point transforms, world extents, world ↔ canvas mapping |
| `homography.rs` | Normalized DLT solver (eigendecomposition of AᵀA) |
| `calibration.rs` | Reference points → homography + ground extent (shared by GUI and CLI) |
| `warp.rs` | Inverse-mapped bilinear rendering and layer compositing (finest photo wins, seams fade), parallelized with rayon |
| `project.rs` | JSON project save/load (serde) |
| `app/` | GUI (eframe/egui): tabs, views, toolbar, dialogs |

## Testing

```bash
cargo test
```

Unit tests cover the homography solver (synthetic ground truth), canvas transforms, layer adjustments, map rendering, project migration and path handling, CLI parsing, and tab logic. CI also runs `cargo fmt --check` and `cargo clippy --all-targets -- -D warnings`.

## License

MIT
