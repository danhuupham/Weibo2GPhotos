#!/usr/bin/env python3
"""Observe the real isolated Windows tray icon and menu; select no commands."""

import ctypes as c
import importlib.util
import os
import sqlite3
import subprocess
from pathlib import Path
import sys
import time
import tomllib
from typing import NamedTuple


def load(name, filename):
    spec = importlib.util.spec_from_file_location(name, Path(__file__).with_name(filename))
    module = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(module)
    return module


uia = load("minimized_smoke", "smoke-windows-studio-minimized.py")
desktop = load("desktop_probe", "check-windows-desktop.py")
require = desktop.require
DWORD, HANDLE, BOOL = desktop.DWORD, desktop.HANDLE, desktop.BOOL
TRAY_CLASS = "tray_icon_app"
# tray-icon 0.29.0: one TrayIconBuilder::new() consumes counter 1;
# the Windows constructor consumes 2 for NOTIFYICONDATA.uID. No GUID is set.
TRAY_VERSION, ICON_ID = "0.29.0", 2
RIGHT_DOWN, RIGHT_UP = 0x0008, 0x0010
INPUT_KEYS = (1, 2, 4, 5, 6, 0x10, 0x11, 0x12, 0x5B, 0x5C)

# Never walk the desktop/taskbar tree. Query the measured icon point only,
# then the exact app-owned popup HWND. Emit only numeric identity/fixed marker.
READ_TRAY_UIA = uia.UIA_INIT + r"""
Mark-Stage 'from_handle'
$owner = [int]$env:W2G_UIA_PID
function Write-IconBlocked([string]$reason) {
    [Console]::Out.WriteLine('TRAY_ICON_BLOCKED|' + $reason)
    exit 0
}
if ($env:W2G_TRAY_MODE -eq 'icon') {
    # Resolve Point through the already loaded, installed UIAutomationClient.
    # No assembly search or guessed WindowsBase installation path.
    $pointType = $A.GetMethod('FromPoint').GetParameters()[0].ParameterType
    if ($pointType.FullName -cne 'System.Windows.Point' -or
        $pointType.Assembly.GetName().Name -cne 'WindowsBase') { throw 'Unexpected point type' }
    $point = [Activator]::CreateInstance($pointType,
        [object[]]@([double]$env:W2G_TRAY_X, [double]$env:W2G_TRAY_Y))
    $node = $A::FromPoint($point)
    Mark-Stage 'nodes'
    if ($null -eq $node) { Write-IconBlocked 'no-element' }
    $current = $node.Current
    if ($current.ProcessId -ne $owner) { Write-IconBlocked 'wrong-owner' }
    # Diagnose a known overflow button only at the measured point. Do not
    # open it, traverse the taskbar or emit the observed provider label.
    if ($current.Name -ieq 'Show hidden icons') { Write-IconBlocked 'overflow-control' }
    if ($current.ControlType -ne [System.Windows.Automation.ControlType]::Button) {
        Write-IconBlocked 'wrong-role'
    }
    if ($current.Name -cne 'Weibo2GPhotos Studio - Idle') { Write-IconBlocked 'wrong-name' }
    if ($current.IsOffscreen) { Write-IconBlocked 'offscreen' }
    if (-not $current.IsEnabled) { Write-IconBlocked 'disabled' }
    if (-not $current.BoundingRectangle.Contains($point)) { Write-IconBlocked 'outside-bounds' }
    $clickable = [Activator]::CreateInstance($pointType)
    # This initial capability accepts only the measured center itself. An
    # alternate clickable point needs a new native and UIA hit proof.
    if (-not $node.TryGetClickablePoint([ref]$clickable)) { Write-IconBlocked 'no-clickable-point' }
    if ($clickable.X -ne $point.X -or $clickable.Y -ne $point.Y) {
        Write-IconBlocked 'different-clickable-point'
    }
    Mark-Stage 'serialize'
    [Console]::Out.WriteLine('TRAY_ICON_OK|' + ($node.GetRuntimeId() -join ':'))
} elseif ($env:W2G_TRAY_MODE -eq 'menu') {
    $root = $A::FromHandle([IntPtr]([long]$env:W2G_UIA_HWND))
    if ($null -eq $root -or $root.Current.ProcessId -ne $owner -or $root.Current.IsOffscreen) {
        throw 'Popup owner mismatch'
    }
    Mark-Stage 'conditions'
    [string[]]$names = @('Open Weibo2GPhotos', 'Start Sync', 'Stop Sync (Finish Batch)',
        'Live Feed Watch', 'Launch at Windows Login', 'Quit Weibo2GPhotos')
    $matching = $P::new($A::ControlTypeProperty, [System.Windows.Automation.ControlType]::MenuItem)
    Mark-Stage 'find_all'
    $nodes = $root.FindAll([System.Windows.Automation.TreeScope]::Descendants, $matching)
    if ($nodes.Count -ne $names.Length) { throw 'Expected six exact idle menu items' }
    Mark-Stage 'nodes'
    $seen = @{}
    foreach ($node in $nodes) {
        $current = $node.Current
        $index = [Array]::IndexOf($names, [string]$current.Name)
        if ($current.ProcessId -ne $owner -or $index -lt 0 -or $seen.ContainsKey($index) -or
            $current.IsOffscreen -or $current.BoundingRectangle.Width -le 0. -or
            $current.BoundingRectangle.Height -le 0. -or $current.IsEnabled -ne ($index -ne 2)) {
            throw 'Idle menu fingerprint mismatch'
        }
        $seen[$index] = $true
    }
    Mark-Stage 'serialize'
    [Console]::Out.WriteLine('TRAY_MENU_OK')
} else { throw 'Unexpected tray query' }
""" + uia.UIA_END


class Point(c.Structure):
    _fields_ = [("x", c.c_int32), ("y", c.c_int32)]


class IconIdentifier(c.Structure):
    _fields_ = [("size", DWORD), ("hwnd", HANDLE), ("id", DWORD), ("guid", c.c_ubyte * 16)]


class GuiThread(c.Structure):
    _fields_ = [("size", DWORD), ("flags", DWORD),
                *[(name, HANDLE) for name in ("active", "focus", "capture", "menu", "move_size", "caret")],
                ("caret_rect", desktop.Rect)]


class Icon(NamedTuple):
    hwnd: int
    thread: int
    shell_pid: int
    taskbar: int
    hit: int
    rect: tuple[int, int, int, int]

    def center(self):
        l, t, r, b = self.rect
        return Point((l + r) // 2, (t + b) // 2)


def native_api():
    api = desktop.native_api()
    user = c.WinDLL("user32", use_last_error=True)
    shell = c.WinDLL("shell32", use_last_error=True)
    enum = c.WINFUNCTYPE(BOOL, HANDLE, desktop.LPARAM)
    for name, result, args in (
        ("EnumWindows", BOOL, (enum, desktop.LPARAM)),
        ("EnumThreadWindows", BOOL, (DWORD, enum, desktop.LPARAM)),
        ("GetClassNameW", c.c_int, (HANDLE, c.c_wchar_p, c.c_int)),
        ("GetShellWindow", HANDLE, ()),
        ("FindWindowW", HANDLE, (c.c_wchar_p, c.c_wchar_p)),
        ("WindowFromPoint", HANDLE, (Point,)),
        ("GetAncestor", HANDLE, (HANDLE, DWORD)),
        ("GetGUIThreadInfo", BOOL, (DWORD, c.POINTER(GuiThread))),
        ("IsWindowVisible", BOOL, (HANDLE,)),
        ("SetCursorPos", BOOL, (c.c_int, c.c_int)),
        ("GetCursorPos", BOOL, (c.POINTER(Point),)),
    ):
        desktop.bind(api, user, name, result, *args)
    desktop.bind(api, shell, "Shell_NotifyIconGetRect", c.c_int32,
                 c.POINTER(IconIdentifier), c.POINTER(desktop.Rect))
    require(api.SetThreadDpiAwarenessContext(HANDLE(-4)), "tray probe DPI context unavailable")
    require(c.sizeof(IconIdentifier) == (40 if c.sizeof(HANDLE) == 8 else 28),
            "unexpected notification identifier ABI")
    return api, enum


def owner(api, hwnd):
    pid = DWORD()
    thread = api.GetWindowThreadProcessId(hwnd, c.byref(pid)) if hwnd else 0
    return (pid.value, thread) if thread else (0, 0)


def class_name(api, hwnd):
    value = c.create_unicode_buffer(80)
    return value.value if api.GetClassNameW(hwnd, value, len(value)) else ""


def session_id(api, pid):
    result = DWORD()
    require(api.ProcessIdToSessionId(pid, c.byref(result)) and result.value,
            "tray process session unavailable")
    return result.value


def tray_window(api, callback_type, pid):
    found = []

    @callback_type
    def inspect(hwnd, _):
        # Never inspect classes or text of unrelated windows.
        if owner(api, hwnd)[0] == pid and class_name(api, hwnd) == TRAY_CLASS:
            found.append(hwnd)
        return True

    require(api.EnumWindows(inspect, 0), "cannot enumerate owned tray callback")
    require(len(found) <= 1, "ambiguous owned tray callbacks")
    return found[0] if found else None


def icon_hit(api, hwnd, pid, session):
    actual_pid, thread = owner(api, hwnd)
    require(actual_pid == pid and class_name(api, hwnd) == TRAY_CLASS and not api.IsWindowVisible(hwnd),
            "tray callback identity changed")
    ident = IconIdentifier(c.sizeof(IconIdentifier), hwnd, ICON_ID)
    box = desktop.Rect()
    if api.Shell_NotifyIconGetRect(c.byref(ident), c.byref(box)) != 0:
        return None, "exact Shell icon rectangle unavailable"
    l, t, r, b = box.left, box.top, box.right, box.bottom
    if not (0 < r - l <= 256 and 0 < b - t <= 256):
        return None, "exact Shell icon rectangle unusable"
    shell_pid, _ = owner(api, api.GetShellWindow())
    taskbar = api.FindWindowW("Shell_TrayWnd", None)
    if (not shell_pid or shell_pid == pid or owner(api, taskbar)[0] != shell_pid
            or not api.IsWindowVisible(taskbar) or session_id(api, shell_pid) != session):
        return None, "primary Shell taskbar unavailable"
    hit = api.WindowFromPoint(Point((l + r) // 2, (t + b) // 2))
    if owner(api, hit)[0] != shell_pid or api.GetAncestor(hit, 2) != taskbar:
        return None, "registered icon not hit-testable in primary taskbar"
    return Icon(hwnd, thread, shell_pid, taskbar, hit, (l, t, r, b)), "exact icon point awaiting authentication"


def parse_icon_token(output):
    # Reject arbitrary provider output rather than propagating or logging it.
    prefix = "TRAY_ICON_OK|"
    text = output.decode("utf-8-sig", errors="replace").strip()
    if not text.startswith(prefix):
        return None
    ids = text[len(prefix):].split(":")
    if not 1 <= len(ids) <= 32 or any(
        not value or len(value) > 11 or not value.lstrip("-").isascii()
        or not value.lstrip("-").isdigit() or value.count("-") > 1
        or not -(2**31) <= int(value) < 2**31 or str(int(value)) != value
        for value in ids
    ):
        return None
    return text



ICON_BLOCKERS = {
    "no-element": "measured point has no UI Automation element",
    "wrong-owner": "point element is not owned by the verified Shell",
    "overflow-control": "measured Shell point hits the hidden-icons control",
    "wrong-role": "point element is not a Button",
    "wrong-name": "point button does not have the exact idle Studio name",
    "offscreen": "point button is offscreen",
    "disabled": "point button is disabled",
    "outside-bounds": "measured point is outside the button bounds",
    "no-clickable-point": "point button has no UI Automation clickable point",
    "different-clickable-point": "UI Automation clickable point differs from the measured Shell center",
}


def icon_result(output):
    token = parse_icon_token(output)
    if token is not None:
        return token, "exact idle icon identity"
    text = output.decode("utf-8-sig", errors="replace").strip()
    prefix = "TRAY_ICON_BLOCKED|"
    code = text[len(prefix):] if text.startswith(prefix) else ""
    # Never include unmatched provider text in an error or a log.
    reason = ICON_BLOCKERS.get(code, "exact visible idle icon UI Automation identity unavailable")
    return None, reason

def gui_thread(api, thread):
    info = GuiThread()
    info.size = c.sizeof(info)
    require(api.GetGUIThreadInfo(thread, c.byref(info)), "native GUI thread state unavailable")
    return info


def cursor_at(api, point):
    actual = Point()
    return api.GetCursorPos(c.byref(actual)) and (actual.x, actual.y) == (point.x, point.y)


def require_unheld(api, *, except_key=None):
    require(not any(api.GetAsyncKeyState(k) & 0x8000 for k in INPUT_KEYS if k != except_key),
            "mouse button or modifier already held")


def require_idle_thread(api, *, allowed_capture=None):
    info = gui_thread(api, 0)
    require(not info.flags & 0x1E and (not info.capture or info.capture == allowed_capture),
            "another input capture or menu is active")


def right_click(api, verify, verify_release):
    require(c.sizeof(desktop.Input) == (40 if c.sizeof(HANDLE) == 8 else 28), "unexpected INPUT ABI")
    events = (desktop.Input * 2)()
    for event, flags in zip(events, (RIGHT_DOWN, RIGHT_UP), strict=True):
        event.kind = 0  # INPUT_MOUSE
        event.payload.mouse = desktop.MouseInput(0, 0, 0, flags, 0, 0)
    verify()
    require_unheld(api)
    inserted = api.SendInput(2, events, c.sizeof(desktop.Input))
    if inserted == 1:
        # Never retry right-click. Release only the injected down, and only
        # while the exact Shell target is still independently proven.
        verify_release()
        require_unheld(api, except_key=2)  # Only our injected right button may be held.
        require(api.SendInput(1, c.byref(events[1]), c.sizeof(desktop.Input)) == 1,
                "partial mouse release failed; no retry")
    require(inserted == 2, "partial mouse input; no retry")


def owned_popup(api, callback_type, icon, pid):
    require(owner(api, icon.hwnd) == (pid, icon.thread) and class_name(api, icon.hwnd) == TRAY_CLASS,
            "tray callback changed during menu observation")
    info = gui_thread(api, icon.thread)
    if not info.flags & 0x10 or info.menu != icon.hwnd:  # GUI_POPUPMENUMODE
        return None
    found = []

    @callback_type
    def inspect(hwnd, _):
        if (owner(api, hwnd) == (pid, icon.thread) and api.IsWindowVisible(hwnd)
                and class_name(api, hwnd) == "#32768"):
            found.append(hwnd)
        return True

    require(api.EnumThreadWindows(icon.thread, inspect, 0), "cannot enumerate owned popup windows")
    require(len(found) <= 1, "ambiguous owned popup windows")
    if not found or api.GetForegroundWindow() not in (icon.hwnd, found[0]):
        return None
    return found[0]


def read_uia(home, env, deadline, **values):
    stage = home / "tray-uia-stage"
    stage.unlink(missing_ok=True)
    result = uia.probe_before_deadline(deadline, 8., lambda timeout: uia.uia_client(
        home, dict(env, W2G_UIA_STAGE_PATH=str(stage), **values), READ_TRAY_UIA, timeout))
    if result is None:
        print(f"Tray UIA timeout at {uia.uia_timeout_stage(stage)}", flush=True)
        return b""
    if result.returncode != 0:
        print(uia.uia_failure(result.stdout), flush=True)
        return b""
    return result.stdout


def probe(home, env, pid, still_hidden):
    api, callback_type = native_api()
    session = session_id(api, os.getpid())

    def fixture_guard():
        require(still_hidden() and session_id(api, pid) == session, "owned hidden Studio changed")
        desktop.active_session(api, pid)

    def native_hit():
        fixture_guard()
        hwnd = tray_window(api, callback_type, pid)
        return icon_hit(api, hwnd, pid, session) if hwnd else (None, "owned tray callback unavailable")

    def token_at(icon, deadline):
        point = icon.center()
        return icon_result(read_uia(home, env, deadline, W2G_TRAY_MODE="icon",
                                         W2G_UIA_PID=str(icon.shell_pid),
                                         W2G_TRAY_X=str(point.x), W2G_TRAY_Y=str(point.y)))

    deadline = time.monotonic() + 30
    reason = "owned tray callback unavailable"
    while time.monotonic() < deadline:
        icon, reason = native_hit()
        if icon:
            token, reason = token_at(icon, deadline)
            if token:
                if native_hit()[0] == icon:
                    break
                reason = "Shell hit changed during point query"
        time.sleep(0.2)
    else:
        raise RuntimeError(reason + "; no mouse input")

    # A registered rect alone is not enough: exact native and UIA hit identity
    # must still hold after the cursor moves, immediately before input.
    point = icon.center()
    require(native_hit()[0] == icon, "Shell icon moved before cursor positioning")
    require_unheld(api)
    require_idle_thread(api)
    require(api.SetCursorPos(point.x, point.y) and cursor_at(api, point), "cursor positioning failed")

    def verify_hit():
        require(native_hit()[0] == icon and cursor_at(api, point), "Shell hit changed before mouse input")
        require(token_at(icon, time.monotonic() + 8)[0] == token, "Shell UIA identity changed before mouse input")
        require(native_hit()[0] == icon and cursor_at(api, point), "Shell hit changed during UIA query")

    def verify():
        verify_hit()
        require_idle_thread(api)

    def verify_release():
        verify_hit()
        # The injected down may capture exactly the proven hit HWND, never
        # some other Shell child even within the same primary taskbar.
        require_idle_thread(api, allowed_capture=icon.hit)

    print("Tray phase: exact registered, visible idle icon hit proven", flush=True)
    right_click(api, verify, verify_release)
    deadline = time.monotonic() + 20
    while time.monotonic() < deadline:
        fixture_guard()
        popup = owned_popup(api, callback_type, icon, pid)
        if popup:
            result = read_uia(home, env, deadline, W2G_TRAY_MODE="menu",
                              W2G_UIA_PID=str(pid), W2G_UIA_HWND=str(popup))
            if (result.decode("utf-8-sig", errors="replace").strip() == "TRAY_MENU_OK"
                    and owned_popup(api, callback_type, icon, pid) == popup):
                fixture_guard()
                print("Tray phase: exact owned idle menu observed; no menu item selected", flush=True)
                return
        time.sleep(0.2)
    raise RuntimeError("owned idle popup could not be proven; no menu action attempted")


def verify_pin():
    lock = tomllib.loads((Path(__file__).resolve().parents[2] / "Cargo.lock").read_text(encoding="utf-8"))
    versions = [p["version"] for p in lock["package"] if p["name"] == "tray-icon"]
    require(versions == [TRAY_VERSION], "unreviewed tray-icon identity version")


if __name__ == "__main__":
    if (sys.platform != "win32" or os.environ.get("GITHUB_ACTIONS") != "true"
            or os.environ.get("RUNNER_ENVIRONMENT") != "github-hosted"
            or os.environ.get("RUNNER_OS") != "Windows"
            or os.environ.get("GITHUB_REPOSITORY") != "danhuupham/Weibo2GPhotos"):
        raise SystemExit("Refusing tray capability probe outside a GitHub-hosted Windows runner")
    try:
        verify_pin()
        require(len(sys.argv) == 2, "expected path to built host binary")
        binary = Path(sys.argv[1]).resolve(strict=True)
        require(binary.is_file() and binary.name == "weibo2gphotos.exe", "expected weibo2gphotos.exe")
        uia.run(binary, hidden_probe=probe)
        print("Hosted tray capability observed: real idle icon and owned popup; Open/Quit untested, fixture disposed.")
    except RuntimeError as error:
        raise SystemExit(f"Hosted tray capability unavailable: {error}") from None
    except (OSError, ValueError, TypeError, KeyError, AttributeError,
            c.ArgumentError, sqlite3.Error, subprocess.TimeoutExpired) as error:
        raise SystemExit(f"Hosted tray capability unavailable: {type(error).__name__}") from None
