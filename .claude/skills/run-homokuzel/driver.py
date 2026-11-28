#!/usr/bin/env python3
"""Drive the HomoKuŽel GUI through X11 (XTest via ctypes) and take screenshots.

Run from the repository root. One command per invocation; the window id is
kept in target/driver/win between calls. Screenshots land in target/driver/.

  driver.py fixtures [DIR]          generate test projects (default target/driver/fixtures)
  driver.py launch FILE             start target/release/homokuzel FILE, wait for its window
  driver.py focus                   print whether the app has keyboard focus
  driver.py click X Y [BUTTON]      window-relative coordinates; BUTTON 1/2/3
  driver.py drag X1 Y1 X2 Y2 [BUTTON]
  driver.py move X Y                hover (e.g. park the pointer off the map)
  driver.py key COMBO               e.g. ctrl+z, ctrl+shift+z, Delete
  driver.py keydown KEY / keyup KEY hold a key (shift) across click/drag
  driver.py shot NAME [X0 Y0 X1 Y1] screenshot (optionally cropped) -> target/driver/NAME.png
  driver.py quit                    kill the app (unsaved changes are discarded)
"""
import ctypes
import json
import os
import random
import re
import subprocess
import sys
import time
from pathlib import Path

STATE = Path("target/driver")
WIN_FILE = STATE / "win"
BINARY = Path("target/release/homokuzel")
WINDOW_WAIT_S = 20
# After the window appears, egui drops input for a while (measured on WSLg:
# a click 1.5 s after the window appeared was lost, 2.5 s worked). 1 s margin.
INPUT_READY_S = 3.5
# Pause after each input event so egui sees separate frames.
EVENT_PAUSE_S = 0.08
KEY_NAMES = {"ctrl": "Control_L", "shift": "Shift_L", "alt": "Alt_L"}


def x11():
    lib = ctypes.cdll.LoadLibrary("libX11.so.6")
    lib.XOpenDisplay.restype = ctypes.c_void_p
    lib.XStringToKeysym.restype = ctypes.c_ulong
    return lib


X11 = x11()
XTST = ctypes.cdll.LoadLibrary("libXtst.so.6")
DPY = ctypes.c_void_p(X11.XOpenDisplay(None))
if not DPY.value:
    sys.exit("cannot open X display: is DISPLAY set (WSLg :0, or Xvfb)?")


def window_id():
    if not WIN_FILE.exists():
        sys.exit("no window: run `driver.py launch FILE` first")
    return WIN_FILE.read_text().strip()


def find_window():
    tree = subprocess.run(["xwininfo", "-root", "-tree"], capture_output=True, text=True).stdout
    match = re.search(r"^\s*(0x[0-9a-f]+) \".*HomoKu", tree, re.MULTILINE)
    return match.group(1) if match else None


def origin():
    info = subprocess.run(["xwininfo", "-id", window_id()], capture_output=True, text=True).stdout
    x = re.search(r"Absolute upper-left X:\s+(-?\d+)", info)
    y = re.search(r"Absolute upper-left Y:\s+(-?\d+)", info)
    if not (x and y):
        sys.exit(f"window {window_id()} is gone (app quit or was killed): run `driver.py launch FILE` again")
    return int(x.group(1)), int(y.group(1))


def flush():
    X11.XFlush(DPY)
    time.sleep(EVENT_PAUSE_S)


def move(x, y):
    ox, oy = origin()
    XTST.XTestFakeMotionEvent(DPY, -1, x + ox, y + oy, 0)
    flush()


def button(number, down):
    XTST.XTestFakeButtonEvent(DPY, number, down, 0)
    flush()


def keycode(name: str):
    return X11.XKeysymToKeycode(DPY, X11.XStringToKeysym(KEY_NAMES.get(name, name).encode()))


def key_event(name: str, down: bool):
    XTST.XTestFakeKeyEvent(DPY, keycode(name), down, 0)
    flush()


def focused_window():
    focus, revert = ctypes.c_ulong(), ctypes.c_int()
    X11.XGetInputFocus(DPY, ctypes.byref(focus), ctypes.byref(revert))
    return focus.value


def stop_app():
    """SIGKILL, then wait until the process and its window are gone: after a
    plain SIGTERM the app lingers for seconds with its window still mapped,
    and the next launch would pick up that dying window."""
    subprocess.run(["pkill", "-KILL", "-x", "homokuzel"])
    deadline = time.time() + WINDOW_WAIT_S
    while time.time() < deadline:
        running = subprocess.run(["pgrep", "-x", "homokuzel"], capture_output=True).returncode == 0
        if not running and not find_window():
            return
        time.sleep(0.2)
    sys.exit("old homokuzel process or window did not go away")


def launch(file):
    stop_app()
    STATE.mkdir(parents=True, exist_ok=True)
    WIN_FILE.unlink(missing_ok=True)
    # Empty WAYLAND_DISPLAY forces the X11 backend, so xwininfo/XTest see it.
    env = dict(os.environ, WAYLAND_DISPLAY="")
    log = open(STATE / "app.log", "w")
    subprocess.Popen([str(BINARY), file], env=env, stdout=log, stderr=log, start_new_session=True)
    deadline = time.time() + WINDOW_WAIT_S
    while time.time() < deadline:
        win = find_window()
        if win:
            WIN_FILE.write_text(win)
            time.sleep(INPUT_READY_S)
            print(f"window {win}; keyboard focus: {'yes' if focused_window() == int(win, 16) else 'NO'}")
            return
        time.sleep(0.3)
    sys.exit(f"no window after {WINDOW_WAIT_S}s; see {STATE / 'app.log'}")


def shot(name, crop):
    path = STATE / f"{name}.png"
    subprocess.run(["import", "-window", window_id(), str(path)], check=True)
    if crop:
        from PIL import Image

        Image.open(path).crop(tuple(crop)).save(path)
    print(path)


def fixtures(directory):
    """misaligned.json: two photos cut from one synthetic orthophoto, the
    second placed 1.0 m / -0.6 m / 2 deg off (auto-align should undo it).
    track_only.json: the sample simulator map, no photos (track editor)."""
    from PIL import Image, ImageDraw

    out = Path(directory)
    out.mkdir(parents=True, exist_ok=True)
    random.seed(7)
    ortho = Image.new("RGB", (900, 500), (60, 70, 60))
    draw = ImageDraw.Draw(ortho)
    for _ in range(900):
        x, y = random.randrange(900), random.randrange(500)
        size = (random.randrange(6, 30), random.randrange(6, 30))
        draw.ellipse([x, y, x + size[0], y + size[1]], fill=tuple(random.randrange(256) for _ in range(3)))
    ortho.crop((0, 0, 550, 500)).save(out / "ortho_a.png")
    ortho.crop((350, 0, 900, 500)).save(out / "ortho_b.png")

    def points(u0):
        corners = [(20, 20), (530, 20), (530, 480), (20, 480)]
        return [
            dict(label=f"P{i + 1}", pixel_u=u, pixel_v=v, world_x=(u + u0) / 10, world_y=-v / 10)
            for i, (u, v) in enumerate(corners)
        ]

    misplaced = dict(enabled=True, offset_x=1.0, offset_y=-0.6, rotation_deg=2.0, scale=1.0, opacity=0.6)
    project = {
        "tabs": [
            {"name": "ortho_a.png", "image_path": "ortho_a.png", "points": points(0)},
            {"name": "ortho_b.png", "image_path": "ortho_b.png", "points": points(350), "adjustment": misplaced},
        ],
        "pixels_per_meter": 10,
        "margin_m": 1,
    }
    (out / "misaligned.json").write_text(json.dumps(project, indent=1))
    track = json.loads(Path("tests/fixtures/sample_map.json").read_text())
    (out / "track_only.json").write_text(json.dumps({"tabs": [], "pixels_per_meter": 10, "margin_m": 2, "track": track}))
    print("\n".join(str(out / f) for f in ("misaligned.json", "track_only.json")))


def main(args):
    cmd, rest = args[0], args[1:]
    ints = lambda values: [int(v) for v in values]  # noqa: E731
    if cmd == "fixtures":
        fixtures(rest[0] if rest else STATE / "fixtures")
    elif cmd == "launch":
        launch(rest[0])
    elif cmd == "focus":
        win = int(window_id(), 16)
        print("focused" if focused_window() == win else f"NOT focused (focus is {hex(focused_window())})")
    elif cmd == "click":
        x, y, *b = ints(rest)
        move(x, y)
        button(b[0] if b else 1, True)
        button(b[0] if b else 1, False)
    elif cmd == "drag":
        x1, y1, x2, y2, *b = ints(rest)
        steps = 10
        move(x1, y1)
        button(b[0] if b else 1, True)
        for i in range(1, steps + 1):
            move(x1 + (x2 - x1) * i // steps, y1 + (y2 - y1) * i // steps)
        button(b[0] if b else 1, False)
    elif cmd == "move":
        move(*ints(rest))
    elif cmd == "key":
        names = rest[0].split("+")
        for name in names:
            key_event(name, True)
        for name in reversed(names):
            key_event(name, False)
    elif cmd in ("keydown", "keyup"):
        key_event(rest[0], cmd == "keydown")
    elif cmd == "shot":
        shot(rest[0], ints(rest[1:5]) if len(rest) >= 5 else None)
    elif cmd == "quit":
        stop_app()
    else:
        sys.exit(__doc__)
    time.sleep(0.4)  # let the app render the result before the next command


if __name__ == "__main__":
    main(sys.argv[1:] or ["help"])
