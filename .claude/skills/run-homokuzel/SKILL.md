---
name: run-homokuzel
description: Build, run, and drive HomoKuŽel (the egui drone-photo map tool). Use when asked to start or run the app, check a GUI change in the running app, click through it, take a screenshot, run auto-align or the track editor, export a map from the CLI, or run its tests.
---

HomoKuŽel is a native egui/eframe window. Agents drive it with
`.claude/skills/run-homokuzel/driver.py`: X11 input (XTest via ctypes) and
screenshots (ImageMagick `import`), one command per invocation. Export
features are also reachable headless through the CLI. All paths are relative
to the repository root; run every command from there.

**Verified only on WSL2 + WSLg** (Ubuntu, `DISPLAY=:0`, Weston). A plain
Linux box would need Xvfb (`xvfb-run`); that path is untested.

## Prerequisites

Rust ≥ 1.95, the X11/GL headers from README.md for building, and for the
driver: `x11-utils` (xwininfo), `imagemagick` (import), `libxtst6`,
Python 3 with Pillow. All of these were already present here.

## Build

```bash
cargo build --release          # the driver runs target/release/homokuzel
```

## Run (agent path)

```bash
D=.claude/skills/run-homokuzel/driver.py
python3 $D fixtures                                     # -> target/driver/fixtures/{misaligned,track_only}.json
python3 $D launch target/driver/fixtures/misaligned.json   # prints "window 0x…; keyboard focus: yes"
python3 $D click 1330 50                                # "Merged Map" tab
python3 $D shot before                                  # -> target/driver/before.png  (Read it!)
python3 $D quit
```

| command | what it does |
|---|---|
| `fixtures [DIR]` | writes `misaligned.json` (two photos cut from one synthetic orthophoto, the 2nd misplaced 1.0 m / −0.6 m / 2°) and `track_only.json` (`tests/fixtures/sample_map.json`, no photos) |
| `launch FILE` | kills any running instance (and waits until its window is gone), starts the app with a project/photo, waits until it accepts input |
| `click X Y [B]` / `drag X1 Y1 X2 Y2 [B]` / `move X Y` | window-relative pixels; B = 1 left, 2 middle, 3 right |
| `key COMBO` | `ctrl+z`, `ctrl+shift+z`, `Delete`, … (X keysym names) |
| `keydown K` / `keyup K` | hold e.g. `shift` around a `click`/`drag` |
| `shot NAME [X0 Y0 X1 Y1]` | screenshot, optionally cropped, to `target/driver/NAME.png` |
| `focus` | whether the app has keyboard focus (see Gotchas) |
| `quit` | SIGKILL; unsaved changes are discarded |

Window is 1400×900. Coordinates that worked (default layout; take a `shot` to
confirm before clicking somewhere new):

| control | x, y |
|---|---|
| "Merged Map" tab | 1330, 50 |
| Edit track toggle | 1194, 111 |
| Auto-align layers (Align mode) | 1124, 143 |
| layer list row 2 (Align mode) | 1147, 244 |
| Select / Measure tool (Edit track) | 1093, 161 / 1093, 184 |
| status line (crop for `shot`) | 0 70 1400 100 |
| side-panel adjustment fields (crop) | 1062 270 1400 430 |

Verified flows:

```bash
# Auto-align undoes the planted misplacement; undo/redo it.
python3 $D launch target/driver/fixtures/misaligned.json
python3 $D click 1330 50 && python3 $D click 1124 143 && python3 -c "import time; time.sleep(3)"
python3 $D click 1147 244 && python3 $D move 1200 850 && python3 $D shot aligned   # status: "… 116.6 cm, -2.00° …"
python3 $D key ctrl+z && python3 $D shot undone 1062 270 1400 430                   # Offset X 1.00, Y -0.60, 2.0°
python3 $D key ctrl+shift+z && python3 $D shot redone 1062 270 1400 430

# Track editor: shift-drag adds an unselected cone to the selection.
python3 $D launch target/driver/fixtures/track_only.json
python3 $D click 1330 50 && python3 $D click 1194 111 && python3 $D click 1093 161
python3 $D click 359 159 && python3 $D keydown shift && python3 $D drag 401 148 401 190 && python3 $D keyup shift
python3 $D move 1200 850 && python3 $D shot track_select 300 130 480 260
```

## Run headless (CLI, no window)

```bash
F=target/driver/fixtures
./target/release/homokuzel export $F/misaligned.json target/driver/export.png --grid   # + .pgw and .georef.json
./target/release/homokuzel export-track $F/track_only.json target/driver/map.json
```

## Run (human path)

```bash
cargo run --release -- target/driver/fixtures/misaligned.json   # window opens; close it to stop
```

## Test

```bash
cargo fmt --check && cargo clippy --all-targets -- -D warnings && cargo test
```

## Gotchas

- **Keyboard focus only goes to a freshly launched window.** Weston (WSLg)
  ignores `XSetInputFocus`. Once anything else takes focus (the user clicks
  their terminal), XTest key events go nowhere (focus is `0x0`), so Ctrl+Z
  "does nothing". Clicks still work. `launch` prints whether focus is held;
  `focus` checks again. If it says NOT, relaunch. Tell-tale sign: undo always
  changes the status line (a re-render or "Nothing to undo."), so an unchanged
  status after Ctrl+Z means the key never arrived.
- **Input right after the window appears is dropped.** A click 1.5 s after
  the window mapped was lost; 2.5 s worked. `launch` waits 3.5 s.
- **Plain `pkill` leaves the old window mapped for seconds.** The next launch
  then found the dying window ("no window with specified ID exists") and the
  run hung. The driver uses SIGKILL and waits for process and window to go.
- **`WAYLAND_DISPLAY` must be empty** (the driver does it) or eframe picks
  Wayland and xwininfo/XTest can't see the window.
- **Hover matters in the track editor:** Delete removes the hovered cone when
  nothing is selected. Park the pointer (`move 1200 850`, over the side panel)
  before screenshots and key presses.
- **Shift-click vs shift-drag:** `click` with a held shift goes through
  `click_select` (toggle); a `drag` with shift goes through `select_for_move`.
  They are different code paths.
- **Fixture PNGs are generated** (`*.png` is gitignored). Re-run `fixtures`
  after a clean checkout.

## Troubleshooting

- **`no window with specified ID exists`** (from `shot`) or **`window 0x… is
  gone`** (from input commands): a stale window id from an instance that was
  killed. Re-run `launch`.
- **Ctrl+Z / Delete have no effect, status line unchanged**: no keyboard
  focus (see Gotchas). `python3 $D focus`; relaunch.
