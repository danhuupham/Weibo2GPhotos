#!/usr/bin/env python3
"""Hosted-only visual proof of the real offline demo, never the desktop."""

import ctypes as c
from contextlib import ExitStack, contextmanager
from functools import partial
import hashlib
import importlib.util
import json
import math
import os
from pathlib import Path
import sqlite3
import struct
import subprocess
import sys
import tempfile
import time
import zlib

# Reuse the native-proven input desktop, exact cross-process focus/owner,
# synthetic fixture snapshot, and local Framework UIA loader from Stage B.
spec = importlib.util.spec_from_file_location(
    "studio_smoke", Path(__file__).with_name("smoke-windows-studio.py"))
stage = importlib.util.module_from_spec(spec)
spec.loader.exec_module(stage)
probe, uia, require = stage.probe, stage.uia, stage.require

DASHBOARD = stage.DASHBOARD
ACCOUNTS = (50024, "Accounts")  # UIA_TreeItemControlTypeId
SCHEDULE = (50024, "Sync & schedules")
TIMER = (50004, "Live Feed Watch interval in minutes")
DIRTY = (50024, "• Sync & schedules · Unsaved changes")
DIALOG = (50032, "Discard unsaved changes?")
KEEP = (50000, "Keep editing")
DISCARD = (50000, "Discard changes and close")
CONTENT = (50026, "Your edits in this work area have not been saved.")
TARGETS = (DASHBOARD, SCHEDULE, TIMER, DIRTY, DIALOG, KEEP, DISCARD, ACCOUNTS, CONTENT)
NAMES = tuple(name for _, name in TARGETS)
KEYS = {"settings": 0x36, "tab": 9, "down": 0x28, "enter": 13, "end": 0x23,
        "backspace": 8, "one": 0x31, "escape": 27}
CAPTURE = "w2g-discard-dialog-proof.png"
DISCARD_SIZE = (960, 560)
README_SIZE = stage.README_SIZE
README_PREFIX = "w2g-dashboard-visual-"
STATUS_ROWS = tuple((50000, f"{label}: {count} ({count / 5:.1f}%)") for label, count in (
    ("Uploaded", 366), ("Pending", 26), ("Duplicate", 20), ("GIF", 15),
    ("Invalid ratio", 15), ("Multiple faces", 15), ("No face", 15), ("Trashed", 15), ("Failed", 13)))
PNG_SIGNATURE = b"\x89PNG\r\n\x1a\n"
# Win32 PrintWindow flags: request the owned client including composed content.
PW_CLIENTONLY = 1
PW_RENDERFULLCONTENT = 2

def parse_rows(output):
    lines = output.decode("utf-8-sig").splitlines()
    require(0 < len(lines) <= 257 and lines[-1] == "UIA_OK", "invalid discard UIA response")
    common, extras = [], {}
    for line in lines[:-1]:
        fields = line.split("|")
        require(len(fields) == 13 and fields[0] == "UIA_ROW", "invalid discard UIA row")
        scope, identity, value, coords = fields[1], fields[7], fields[8], fields[9:]
        common.append("|".join(fields[:8]))
        extras[scope, identity] = value, coords
    state = stage.parse_uia_rows(("\n".join(common + ["UIA_OK"]) + "\n").encode("utf-8"), NAMES)
    for scope, nodes in (("A", state["all"]), ("D", state["inside"])):
        for node in nodes:
            value, coords = extras[scope, node["id"]]
            target = node["kind"], node["name"]
            read_timer = target == TIMER and node["focused"] and node["enabled"]
            require(value in (("0", "1", "2") if read_timer else ("-1",)), "unexpected timer state index")
            try:
                box = tuple(float(x) for x in coords)
            except ValueError:
                raise RuntimeError("invalid dialog UIA rectangle") from None
            geometric = node["visible"] and target in (DIALOG, CONTENT, KEEP, DISCARD)
            require(all(math.isfinite(x) for x in box) and
                    (box[2] > 0 and box[3] > 0 if geometric else box == (0., 0., 0., 0.)),
                    "invalid dialog UIA rectangle")
            node.update(value=int(value), rect=box)
    return state


def timer_ready(state, expected):
    nodes = state["all"]
    return stage.focused(nodes, TIMER) and stage.matches(nodes, TIMER)[0]["value"] == expected


def contains(outer, inner):
    x, y, w, h = outer
    a, b, c_, d = inner
    return a >= x and b >= y and a + c_ <= x + w and b + d <= y + h


def modal_ready(state, focus, client, dpi):
    nodes, inside = state["all"], state["inside"]
    if focus not in (KEEP, DISCARD) or not (
            stage.present(nodes, DIALOG) and stage.focused(nodes, focus)
            and stage.focused(inside, focus)
            and all(stage.present(nodes, target) and stage.present(inside, target)
                    and stage.matches(nodes, target)[0]["enabled"]
                    and stage.matches(inside, target)[0]["enabled"]
                    and stage.matches(nodes, target)[0]["id"] == stage.matches(inside, target)[0]["id"]
                    and stage.matches(nodes, target)[0]["rect"] == stage.matches(inside, target)[0]["rect"]
                    for target in (CONTENT, KEEP, DISCARD))
            and not any(stage.focused(nodes, target) for target in (TIMER, SCHEDULE, DIRTY, DASHBOARD, ACCOUNTS))):
        return False
    host = stage.matches(nodes, DIALOG)[0]["rect"]
    card = stage.matches(inside, CONTENT)[0]["rect"]
    x, y, w, h = client
    a, b, cw, ch = card
    keep, discard = (stage.matches(inside, target)[0]["rect"] for target in (KEEP, DISCARD))
    separate = (keep[0] + keep[2] <= discard[0] or discard[0] + discard[2] <= keep[0]
                or keep[1] + keep[3] <= discard[1] or discard[1] + discard[3] <= keep[1])
    # Kit's 540px surface has 1px borders and 16px side padding. The
    # content starts below the title (1.25rem) and its 0.5rem gap; the
    # symmetric border/padding cancel when reconstructing the popup center.
    scale = dpi / 96
    return (dpi > 0 and host == client and contains(host, card)
            and abs(cw - 506 * scale) <= 1
            and abs(a + cw / 2 - x - w / 2) <= 2
            and abs(b + ch / 2 - 0.875 * 16 * scale - y - h / 2) <= 2
            and contains(card, keep) and contains(card, discard) and separate)


def native_api():
    api = stage.native_api()
    # Reuse #188's physical-pixel client geometry API. DPI awareness is
    # changed only for this disposable probe thread, never desktop settings.
    api.geometry, _ = uia.native_api()
    return api


def client_box(api, hwnd, logical_size=DISCARD_SIZE):
    require(logical_size in (DISCARD_SIZE, README_SIZE), "unknown demo client size")
    geo = api.geometry
    require(geo.IsWindowVisible(hwnd) and not geo.IsIconic(hwnd), "visible demo client unavailable")
    box = tuple(uia.client_box(geo, hwnd))
    width, height = box[2:]
    dpi = geo.GetDpiForWindow(hwnd)
    require(dpi and 1 <= width <= 2048 and 1 <= height <= 2048
            and abs(width * 96 / dpi - logical_size[0]) <= 2
            and abs(height * 96 / dpi - logical_size[1]) <= 2,
            "unexpected native demo client size")
    return box


def send_key(api, hwnd, pid, key, state, target=None):
    require(key in KEYS, "unapproved discard-visual key")
    nodes = state["all"]
    dialog = bool(stage.matches(nodes, DIALOG))

    def ready(action):
        return modal_ready(state, action, client_box(api, hwnd), api.GetDpiForWindow(hwnd))

    if key == "settings":
        require(not dialog and stage.present(nodes, DASHBOARD), "Settings entry requires Dashboard")
    elif key == "tab":
        require(not dialog or ready(KEEP),
                "dialog Tab requires focused Keep editing")
    elif key == "down":
        require(not dialog and stage.focused(nodes, ACCOUNTS) and stage.present(nodes, SCHEDULE),
                "Down requires focused Accounts and visible Sync & schedules")
    elif key == "enter":
        require((target == SCHEDULE and not dialog and stage.focused(nodes, SCHEDULE)) or
                (target == DISCARD and dialog and ready(DISCARD)),
                "Enter requires exact intended synthetic control")
    elif key == "escape":
        require(dialog and ready(KEEP),
                "Escape requires exact dirty-close confirmation")
    else:
        expected = {"end": 0, "backspace": 0, "one": 1}[key]
        require(not dialog and timer_ready(state, expected), "editing requires exact synthetic timer state")
    stage.send_pair(api, hwnd, pid, KEYS[key])

class BitmapInfoHeader(c.Structure):
    _fields_ = [("size", probe.DWORD), ("width", c.c_int32), ("height", c.c_int32),
                ("planes", probe.WORD), ("bits", probe.WORD), ("compression", probe.DWORD),
                ("image_size", probe.DWORD), ("xppm", c.c_int32), ("yppm", c.c_int32),
                ("colors", probe.DWORD), ("important", probe.DWORD)]


class BitmapInfo(c.Structure):
    _fields_ = [("header", BitmapInfoHeader), ("colors", probe.DWORD * 1)]


def png_bytes(width, height, bgra):
    require(1 <= width <= 2048 and 1 <= height <= 2048 and len(bgra) == width * height * 4,
            "invalid native capture dimensions")
    rgb = bytearray(width * height * 3)
    rgb[0::3], rgb[1::3], rgb[2::3] = bgra[2::4], bgra[1::4], bgra[0::4]
    # Fail closed on a black, blank or essentially uniform PrintWindow result.
    require(len({bytes(rgb[i:i + 3]) for i in range(0, len(rgb), 3 * 37)}) >= 16,
            "owned Studio client capture was blank or uniform")

    def chunk(kind, data):
        return struct.pack(">I", len(data)) + kind + data + struct.pack(">I", zlib.crc32(kind + data))

    stride = width * 3
    rows = b"".join(b"\0" + rgb[i:i + stride] for i in range(0, len(rgb), stride))
    return (PNG_SIGNATURE + chunk(b"IHDR", struct.pack(">IIBBBBB", width, height, 8, 2, 0, 0, 0))
            + chunk(b"IDAT", zlib.compress(rows)) + chunk(b"IEND", b""))


@contextmanager
def selected_bitmap(api, dest, bitmap):
    previous = api.SelectObject(dest, bitmap)
    require(previous and previous != probe.HANDLE(-1).value, "bitmap selection failed")
    try:
        yield
    finally:
        require(api.SelectObject(dest, previous) == bitmap, "memory bitmap deselection failed")


def capture_owned_client(api, hwnd, pid, expected, logical_size=DISCARD_SIZE):
    # This is the cross-process Studio foreground guard, not Stage A's
    # current-thread GetFocus guard. No desktop DC or screen rectangle.
    probe.active_session(api, pid)
    stage.foreground(api, hwnd, pid)
    require(client_box(api, hwnd, logical_size) == expected, "native client moved before capture")
    width, height = expected[2:]
    with ExitStack() as cleanup:
        source = api.GetDC(hwnd)
        require(source, "owned window DC unavailable")
        cleanup.callback(api.ReleaseDC, hwnd, source)
        dest = api.CreateCompatibleDC(source)
        require(dest, "memory DC unavailable")
        cleanup.callback(api.DeleteDC, dest)
        bitmap = api.CreateCompatibleBitmap(source, width, height)
        require(bitmap, "memory bitmap unavailable")
        cleanup.callback(api.DeleteObject, bitmap)
        info = BitmapInfo(header=BitmapInfoHeader(size=c.sizeof(BitmapInfoHeader), width=width,
                                                  height=-height, planes=1, bits=32))
        pixels = (c.c_ubyte * (width * height * 4))()

        def read_pixels():
            # GetDIBits requires the bitmap to be deselected.
            require(api.GetDIBits(source, bitmap, 0, height, pixels, c.byref(info), 0) == height,
                    "could not read complete top-down owned client bitmap")
            return bytes(pixels)

        with selected_bitmap(api, dest, bitmap):
            require(api.PatBlt(dest, 0, 0, width, height, 0x42), "memory bitmap initialization failed")
        baseline = read_pixels()  # Memory only; verify every RGB byte, ignore undefined alpha.
        require(not any(baseline[0::4]) and not any(baseline[1::4]) and not any(baseline[2::4]),
                "memory bitmap was not fully zeroed")
        with selected_bitmap(api, dest, bitmap):
            stage.foreground(api, hwnd, pid)
            require(client_box(api, hwnd, logical_size) == expected, "native client moved at capture")
            # GPUI's D3D11 swap chain is composed content, not a GDI-painted
            # client. PW_CLIENTONLY alone returned blank pixels on the hosted VM.
            require(api.PrintWindow(hwnd, dest, PW_CLIENTONLY | PW_RENDERFULLCONTENT),
                    "PrintWindow owned client capture unavailable")
        stage.foreground(api, hwnd, pid)
        require(client_box(api, hwnd, logical_size) == expected, "native client moved during capture")
        return png_bytes(width, height, read_pixels())


def hosted():
    return (sys.platform == "win32" and os.environ.get("GITHUB_ACTIONS") == "true"
            and os.environ.get("RUNNER_ENVIRONMENT") == "github-hosted"
            and os.environ.get("RUNNER_OS") == "Windows"
            and os.environ.get("GITHUB_REPOSITORY") == "danhuupham/Weibo2GPhotos")


def hosted_readme():
    return (hosted() and os.environ.get("GITHUB_EVENT_NAME") == "workflow_dispatch"
            and os.environ.get("GITHUB_REF") == "refs/heads/main")


def observe_readme_display(api):
    """Observe one primary, input-desktop monitor in physical pixels."""
    probe.active_session(api, os.getpid())
    geo = api.geometry
    monitor = uia.MonitorInfo()
    monitor.size = c.sizeof(monitor)
    primary = geo.MonitorFromPoint(uia.w.POINT(0, 0), 1)  # MONITOR_DEFAULTTOPRIMARY
    require(geo.GetSystemMetrics(80) == 1 and primary
            and geo.GetMonitorInfoW(primary, c.byref(monitor)) and monitor.flags & 1,
            "one primary hosted display required for README capture")
    screen, work = monitor.screen, monitor.work
    size = (screen.right - screen.left, screen.bottom - screen.top)
    extent = (work.left, work.top, work.right, work.bottom)
    dpi = geo.GetDpiForSystem()
    require((screen.left, screen.top) == (0, 0) and min(size) > 0
            and size == (geo.GetSystemMetrics(0), geo.GetSystemMetrics(1))
            and 0 <= work.left < work.right <= size[0]
            and 0 <= work.top < work.bottom <= size[1] and dpi > 0,
            "hosted physical display geometry unavailable")
    return size, extent, dpi


def readme_fits(observed):
    _, (left, top, right, bottom), dpi = observed
    # Reserve frame/title-bar space as well as the full native client. The
    # later exact HWND geometry remains authoritative; no cropping or scaling.
    return dpi == 96 and right - left >= README_SIZE[0] + 16 and bottom - top >= README_SIZE[1] + 48


def servercore_display(home, env, size=None):
    require(hosted_readme(), "README display operation requires trusted manual main run")
    powershell = str(Path(env["SystemRoot"]) / "System32/WindowsPowerShell/v1.0/powershell.exe")
    script = Path(__file__).with_name("windows-readme-display.ps1").resolve(strict=True)
    args = [powershell, "-NoProfile", "-NonInteractive", "-File", str(script)]
    if size is not None:
        require(len(size) == 2 and all(type(n) is int and 320 <= n <= 8192 for n in size),
                "unexpected hosted display dimensions")
        args += ["-Mode", "Set", "-Width", str(size[0]), "-Height", str(size[1])]
    try:
        response = subprocess.run(args, env=env, cwd=home, stdin=subprocess.DEVNULL,
                                  stdout=subprocess.PIPE, stderr=subprocess.DEVNULL,
                                  creationflags=subprocess.CREATE_NO_WINDOW, timeout=12, check=False)
    except subprocess.TimeoutExpired:
        raise RuntimeError("ServerCore display command timed out") from None
    require(response.returncode == 0, "ServerCore display command unavailable or unsuccessful")
    lines = response.stdout.decode("utf-8-sig").splitlines()
    if size is not None:
        require(lines and lines[-1] == "W2G_DISPLAY_SET_OK", "ServerCore display set was not acknowledged")
        return None
    require(len(lines) == 1 and lines[0].startswith("W2G_DISPLAY="), "unexpected ServerCore display query")
    dimensions = lines[0].removeprefix("W2G_DISPLAY=").split("x")
    require(len(dimensions) == 2 and all(s.isascii() and s.isdecimal() and 1 <= len(s) <= 4 for s in dimensions),
            "unexpected ServerCore display dimensions")
    result = tuple(map(int, dimensions))
    require(all(320 <= n <= 8192 for n in result), "unexpected ServerCore display dimensions")
    return result


def wait_readme_display(api, predicate, description):
    deadline = time.monotonic() + 6
    while True:
        observed = observe_readme_display(api)
        if predicate(observed):
            return observed
        require(time.monotonic() < deadline, description)
        time.sleep(0.1)


@contextmanager
def readme_display(api):
    require(hosted_readme(), "README display operation requires trusted manual main run")
    # These bindings are used only by the opt-in capture, never the ordinary
    # hosted discard/profile tests or a developer desktop.
    geo = api.geometry
    user = c.WinDLL("user32", use_last_error=True)
    probe.bind(geo, user, "MonitorFromPoint", probe.HANDLE, uia.w.POINT, probe.DWORD)
    probe.bind(geo, user, "GetSystemMetrics", c.c_int, c.c_int)
    probe.bind(geo, user, "GetDpiForSystem", probe.DWORD)
    original = observe_readme_display(api)
    print(f"Hosted original display {original}", flush=True)
    require(original[2] == 96, "README exact native PNG pixels require 96 DPI")
    if readme_fits(original):
        yield
        require(observe_readme_display(api) == original, "hosted display changed during README capture")
        return
    # GitHub-hosted Windows Server supports its built-in ServerCore display
    # cmdlets where the video driver offers the requested mode. Require a
    # matching original query before attempting a temporary, reversible change.
    with tempfile.TemporaryDirectory(prefix="w2g-readme-display-") as temp:
        home = Path(temp).resolve()
        env = uia.fixture_environment(home)
        env.update({key: os.environ[key] for key in ("GITHUB_ACTIONS", "RUNNER_ENVIRONMENT", "RUNNER_OS",
                                                   "GITHUB_REPOSITORY", "GITHUB_EVENT_NAME", "GITHUB_REF")})
        require(servercore_display(home, env) == original[0], "ServerCore original display disagrees with Win32")
        require(observe_readme_display(api) == original, "hosted original display changed before adjustment")
        try:
            probe.active_session(api, os.getpid())
            servercore_display(home, env, (1920, 1080))
            observed = wait_readme_display(api, lambda state: state[0] == (1920, 1080) and readme_fits(state),
                                           "hosted display did not provide a fitting 1920x1080 mode")
            require(servercore_display(home, env) == observed[0], "ServerCore requested display disagrees with Win32")
            print(f"Hosted temporary README display {observed}", flush=True)
            yield
            require(observe_readme_display(api) == observed, "hosted display changed during README capture")
        finally:
            # Even a failed or timed-out set can have changed the display.
            # Restore the measured original mode, never a guessed default.
            probe.active_session(api, os.getpid())
            servercore_display(home, env, original[0])
            restored = wait_readme_display(api, lambda state: state == original, "hosted original display was not restored")
            require(servercore_display(home, env) == restored[0], "ServerCore restored display disagrees with Win32")
            print(f"Hosted original display restored {restored}", flush=True)


def capture_name(theme):
    require(theme in (None, "light", "dark"), "unknown demo appearance")
    return CAPTURE if theme is None else f"studio-{theme}.png"


def dashboard_targets(theme):
    require(theme in ("light", "dark"), "unknown dashboard appearance")
    toggle = "dark" if theme == "light" else "light"
    # The existing owned UIA reader accepts 11 exact names, never arbitrary text.
    return ((50000, f"Switch to {toggle} mode"), (50026, "Total photos: 500"), *STATUS_ROWS)


def dashboard_ready(state, theme):
    nodes = state["all"]
    return (not state["inside"] and not stage.menu_present(nodes)
            and all(stage.present(nodes, target) for target in dashboard_targets(theme)))


def dashboard_snapshot(home, theme):
    fixture = stage.snapshot(home)
    path = next(home.glob("w2g-demo-*")) / "studio-preferences.json"
    require(path.is_file() and path.resolve().parent == path.parent.resolve(), "demo appearance unavailable")
    with path.open("rb") as file:
        preferences = file.read(4097)
    require(len(preferences) <= 4096, "unexpected demo appearance size")
    style = json.loads(preferences)
    require(style.get("color_scheme") == theme and style.get("language") == "en"
            and style.get("reduce_motion") is True, "unexpected demo appearance")
    return fixture, preferences


def capture_worker(args, dashboard_theme=None):
    require(hosted() and len(args) == 6, "capture worker requires trusted hosted fixture")
    hwnd, pid, *box = map(int, args)
    expected = tuple(box)
    home = Path.cwd().resolve()
    name = capture_name(dashboard_theme)
    if dashboard_theme is None:
        require(home.name.startswith("w2g-discard-visual-"), "capture worker requires isolated fixture home")
        stage.snapshot(home)
    else:
        require(hosted_readme() and home.name.startswith(README_PREFIX), "README capture requires isolated main fixture")
        dashboard_snapshot(home, dashboard_theme)
    api = native_api()
    gdi = c.WinDLL("gdi32", use_last_error=True)
    probe.bind(api, gdi, "GetDIBits", c.c_int, probe.HANDLE, probe.HANDLE,
               probe.DWORD, probe.DWORD, c.c_void_p, c.POINTER(BitmapInfo), probe.DWORD)
    probe.active_session(api, os.getpid())
    logical_size = DISCARD_SIZE if dashboard_theme is None else README_SIZE
    png = capture_owned_client(api, hwnd, pid, expected, logical_size)
    with (home / name).open("xb") as output:
        output.write(png)


def bounded_capture(home, env, hwnd, pid, box, deadline, dashboard_theme=None):
    # PrintWindow is synchronous and can block in the target. One bounded owned
    # client attempt in a separate process, never retry or fall back to screen capture.
    worker_env = dict(env, **{k: os.environ[k] for k in
                            ("GITHUB_ACTIONS", "RUNNER_ENVIRONMENT", "RUNNER_OS", "GITHUB_REPOSITORY")})
    name = capture_name(dashboard_theme)
    mode = ["--capture-owned"]
    if dashboard_theme is not None:
        require(hosted_readme() and home.name.startswith(README_PREFIX), "README capture requires isolated main fixture")
        worker_env.update({k: os.environ[k] for k in ("GITHUB_EVENT_NAME", "GITHUB_REF")})
        mode = ["--capture-dashboard-owned", dashboard_theme]
    remaining = deadline - time.monotonic()
    require(remaining > 0, "capture deadline elapsed")
    try:
        result = subprocess.run([sys.executable, "-I", "-B", str(Path(__file__).resolve()),
                                 *mode, str(hwnd), str(pid), *map(str, box)],
                                cwd=home, env=worker_env, stdin=subprocess.DEVNULL,
                                stdout=subprocess.DEVNULL, stderr=subprocess.PIPE,
                                creationflags=subprocess.CREATE_NO_WINDOW,
                                timeout=min(10., remaining), check=False)
    except subprocess.TimeoutExpired:
        raise RuntimeError("bounded owned client capture timed out; no screenshot") from None
    if result.returncode != 0:
        # Only report known fixed diagnostics; never emit worker/provider output.
        known = {
            b"Hosted discard visual proof unavailable: owned Studio client capture was blank or uniform":
                "PrintWindow returned blank/uniform owned Studio pixels; no screenshot",
            b"Hosted discard visual proof unavailable: PrintWindow owned client capture unavailable":
                "PrintWindow owned client capture unavailable; no screenshot",
        }
        raise RuntimeError(known.get(result.stderr.strip(), "owned client capture failed; no screenshot"))
    require(time.monotonic() < deadline, "owned client capture exceeded deadline; no screenshot")
    path = home / name
    require(path.is_file() and path.resolve().parent == home.resolve()
            and 24 <= path.stat().st_size <= 16 * 1024 * 1024, "capture artifact unavailable")
    png = path.read_bytes()
    require(png.startswith(PNG_SIGNATURE) and struct.unpack(">II", png[16:24]) == box[2:],
            "unexpected capture PNG dimensions")
    return png


class DiscardJourney(stage.Journey):
    """Reuse Stage B's bounded UIA state, wait and Tab focus traversal."""

    names = NAMES
    review_name = DIALOG[1]
    parse_rows = staticmethod(parse_rows)

    def __init__(self, api, process, hwnd, home, env):
        super().__init__(api, process, hwnd, home, env)
        self.deadline = time.monotonic() + 180
        self.env["W2G_UIA_VISUAL"] = "discard"

    def key(self, key, target=None):
        send_key(self.api, self.hwnd, self.process.pid, key, self.state(), target)

    def ready(self, state, focus, box=None):
        return modal_ready(state, focus, box or self.box(), self.api.GetDpiForWindow(self.hwnd))

    def box(self):
        return client_box(self.api, self.hwnd)

    def close_dirty(self):
        state = self.state()
        require(timer_ready(state, 2) and stage.present(state["all"], DIRTY)
                and not stage.matches(state["all"], DIALOG), "expected focused dirty timer before Close")
        probe.active_desktop(self.api)
        stage.foreground(self.api, self.hwnd, self.process.pid)
        require(self.api.PostMessageW(self.hwnd, 0x10, 0, 0), "owned Close request failed")
        self.wait("centered discard confirmation with Keep editing focused",
                  lambda s: self.ready(s, KEEP))

    def run(self):
        before = stage.snapshot(self.home)
        self.wait("owned Dashboard", lambda s: stage.present(s["all"], DASHBOARD), limit=30)
        self.key("settings")
        self.tab_to(ACCOUNTS)
        self.key("down")
        self.wait("focused schedule page", lambda s: stage.focused(s["all"], SCHEDULE))
        self.key("enter", SCHEDULE)
        self.tab_to(TIMER)
        self.wait("exact focused synthetic timer", lambda s: timer_ready(s, 0))
        self.key("end")
        self.key("backspace")
        self.wait("synthetic timer after Backspace", lambda s: timer_ready(s, 1))
        self.key("one")
        self.wait("dirty synthetic timer", lambda s: timer_ready(s, 2) and stage.present(s["all"], DIRTY))
        require(stage.snapshot(self.home) == before, "editing draft wrote synthetic data")
        self.close_dirty()
        # Fresh native semantic and geometry evidence immediately before and
        # after the one owned client capture; no artifact from unverified state.
        box = self.box()
        state = self.state()
        require(self.box() == box and self.ready(state, KEEP, box)
                and stage.snapshot(self.home) == before, "discard confirmation not ready for capture")
        png = bounded_capture(self.home, self.env, self.hwnd, self.process.pid, box, self.deadline)
        require(self.box() == box and self.ready(self.state(), KEEP, box)
                and self.box() == box and stage.snapshot(self.home) == before,
                "discard confirmation changed during capture")
        print(f"Candidate native discard client PNG {box[2]}x{box[3]}, DPI {self.api.GetDpiForWindow(self.hwnd)}; live UIA Keep editing focus verified. Inspect image pixels separately.", flush=True)
        self.key("escape")
        self.wait("draft and timer focus restored", lambda s: timer_ready(s, 2)
                  and stage.present(s["all"], DIRTY) and not stage.matches(s["all"], DIALOG))
        require(stage.snapshot(self.home) == before, "Escape changed saved fixture")
        self.close_dirty()
        self.key("tab")
        self.wait("explicit Discard focused", lambda s: self.ready(s, DISCARD))
        require(stage.snapshot(self.home) == before, "Tab changed saved fixture")
        self.key("enter", DISCARD)
        remaining = self.deadline - time.monotonic()
        require(remaining > 0 and self.process.wait(timeout=min(15., remaining)) == 0,
                "explicit discard did not close cleanly before deadline")
        require(not list(self.home.glob("w2g-demo-*")), "demo home not cleaned")
        return png


class DashboardJourney(stage.Journey):
    def __init__(self, api, process, hwnd, home, env, theme):
        self.theme = theme
        self.names = tuple(name for _, name in dashboard_targets(theme))
        super().__init__(api, process, hwnd, home, env)

    def parse_rows(self, output):
        return stage.parse_uia_rows(output, self.names)

    def run(self):
        before = dashboard_snapshot(self.home, self.theme)
        self.wait("owned Dashboard with every sample status", lambda s: dashboard_ready(s, self.theme), limit=40)
        box = client_box(self.api, self.hwnd, README_SIZE)
        require(dashboard_ready(self.state(), self.theme)
                and client_box(self.api, self.hwnd, README_SIZE) == box
                and dashboard_snapshot(self.home, self.theme) == before, "Dashboard not ready for capture")
        png = bounded_capture(self.home, self.env, self.hwnd, self.process.pid, box, self.deadline, self.theme)
        require(client_box(self.api, self.hwnd, README_SIZE) == box
                and dashboard_ready(self.state(), self.theme)
                and dashboard_snapshot(self.home, self.theme) == before,
                "Dashboard changed during capture")
        probe.active_desktop(self.api)
        stage.foreground(self.api, self.hwnd, self.process.pid)
        require(self.api.PostMessageW(self.hwnd, 0x10, 0, 0), "owned Close request failed")
        require(self.process.wait(timeout=15) == 0 and not list(self.home.glob("w2g-demo-*")),
                "Dashboard demo did not close and clean up")
        return png


def run_dashboard(binary):
    require(hosted_readme(), "README capture requires trusted manual main run")
    uia.uia_preflight()
    api = native_api()
    with readme_display(api):
        images = {theme: stage.run_demo(binary, api, partial(DashboardJourney, theme=theme), README_PREFIX,
                                       readme_theme=theme) for theme in ("light", "dark")}
    require(images["light"][16:24] == images["dark"][16:24] and images["light"] != images["dark"],
            "Dashboard images must be distinct and share the same dimensions")
    # Logical client geometry may be DPI-scaled. Only the requested physical
    # PNG dimensions are suitable for the README; never resize the captures.
    require(images["light"][16:24] == struct.pack(">II", *README_SIZE),
            f"Dashboard images require exact {README_SIZE[0]}x{README_SIZE[1]} PNG pixels")
    output = Path(os.environ["RUNNER_TEMP"]).resolve(strict=True) / "w2g-readme-dashboard"
    output.mkdir()
    for theme, png in images.items():
        with (output / capture_name(theme)).open("xb") as file:
            file.write(png)
        print(f"Owned {theme} Dashboard: {struct.unpack('>II', png[16:24])}, SHA256 {hashlib.sha256(png).hexdigest()}",
              flush=True)


def run(binary):
    uia.uia_preflight()
    api = native_api()
    png = stage.run_demo(binary, api, DiscardJourney, "w2g-discard-visual-")
    # Only this candidate owned synthetic client image is eligible for the
    # artifact. Its actual dialog/focus pixels require visual inspection.
    # Never expose the temporary SQLite database, timer values or preferences.
    output = Path(os.environ["RUNNER_TEMP"]).resolve(strict=True) / CAPTURE
    with output.open("xb") as file:
        file.write(png)
    print("Native discard journey passed: owned candidate capture, Escape restores draft, explicit Discard closes; image inspection pending.", flush=True)


if __name__ == "__main__":
    if not hosted():
        raise SystemExit("Refusing discard visual proof outside the trusted GitHub-hosted Windows runner")
    try:
        if sys.argv[1:] == ["--readme-display-preflight"]:
            with readme_display(native_api()):
                print("Hosted README display preflight passed; restoring before build.", flush=True)
        elif sys.argv[1:2] == ["--capture-owned"]:
            capture_worker(sys.argv[2:])
        elif sys.argv[1:2] == ["--capture-dashboard-owned"]:
            require(len(sys.argv) == 9 and sys.argv[2] in ("light", "dark"), "expected Dashboard capture arguments")
            capture_worker(sys.argv[3:], sys.argv[2])
        else:
            require(len(sys.argv) == 3 and sys.argv[1] in ("--discard-visual", "--dashboard-readme"),
                    "expected visual mode and offline demo")
            binary = Path(sys.argv[2]).resolve(strict=True)
            expected = Path(__file__).resolve().parents[2] / "target/debug/examples/studio-demo.exe"
            require(binary == expected.resolve(strict=True) and binary.is_file(), "expected built offline demo")
            if sys.argv[1] == "--dashboard-readme":
                run_dashboard(binary)
            else:
                run(binary)
    except RuntimeError as error:
        raise SystemExit(f"Hosted discard visual proof unavailable: {error}") from None
    except (OSError, AttributeError, ValueError, KeyError, TypeError, c.ArgumentError,
            sqlite3.Error, subprocess.TimeoutExpired, struct.error) as error:
        raise SystemExit(f"Hosted discard visual proof unavailable: {type(error).__name__}") from None
