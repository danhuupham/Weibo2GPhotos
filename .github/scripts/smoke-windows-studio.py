#!/usr/bin/env python3
"""Hosted-only keyboard smoke of the real offline Studio demo, not the tray."""

import ctypes as c
import hashlib
import importlib.util
import json
import os
from pathlib import Path
import sqlite3
import subprocess
import sys
import tempfile
import time
from contextlib import closing

spec = importlib.util.spec_from_file_location(
    "desktop_probe", Path(__file__).with_name("check-windows-desktop.py"))
probe = importlib.util.module_from_spec(spec)
spec.loader.exec_module(probe)
require = probe.require

TITLE = "Weibo2GPhotos Studio · Offline demo · Normal"
ALBUM = "Alpine light"
PROFILE = (50019, "Profile")  # UIA_TabItemControlTypeId
OPENER = (50000, "Remove local profile…")
REVIEW = (50032, f"Remove local profile “{ALBUM}”? Uploaded history and Google Photos items stay unchanged.")
CANCEL = (50000, "Cancel")
COMMIT = (50000, "Remove local profile")
KEYS = {"albums": 0x35, "tab": 9, "enter": 13, "escape": 27}

# Read only matching names and focused elements under the launched HWND. Do not
# use RootElement, global FocusedElement, UIA invocation, or any text/value pattern.
READ_UIA = r"""
$ErrorActionPreference = 'Stop'
[Console]::OutputEncoding = [Text.UTF8Encoding]::new($false)
Add-Type -AssemblyName UIAutomationClient, UIAutomationTypes
$A = [System.Windows.Automation.AutomationElement]
$P = [System.Windows.Automation.PropertyCondition]
$scope = [System.Windows.Automation.TreeScope]::Descendants
$root = $A::FromHandle([IntPtr]([long]$env:W2G_UIA_HWND))
$owner = [int]$env:W2G_UIA_PID
if ($null -eq $root -or $root.Current.ProcessId -ne $owner) { throw 'UIA root owner mismatch' }
$conditions = @($P::new($A::HasKeyboardFocusProperty, $true))
foreach ($name in (ConvertFrom-Json $env:W2G_UIA_NAMES)) {
    $conditions += $P::new($A::NameProperty, [string]$name)
}
$matching = [System.Windows.Automation.OrCondition]::new([System.Windows.Automation.Condition[]]$conditions)
function Read-Nodes($element) {
    $nodes = $element.FindAll($scope, $matching)
    if ($nodes.Count -gt 512) { throw 'Unexpected UIA result size' }
    foreach ($node in $nodes) {
        $current = $node.Current
        if ($current.ProcessId -ne $owner) { throw 'UIA descendant owner mismatch' }
        [pscustomobject]@{
            kind = $current.ControlType.Id; name = $current.Name
            visible = -not $current.IsOffscreen; enabled = $current.IsEnabled
            focused = $current.HasKeyboardFocus; id = ($node.GetRuntimeId() -join ':')
        }
    }
}
$all = @(Read-Nodes $root)
$dialogCondition = [System.Windows.Automation.AndCondition]::new(
    $P::new($A::NameProperty, $env:W2G_UIA_REVIEW),
    $P::new($A::ControlTypeProperty, [System.Windows.Automation.ControlType]::Window))
$dialogs = $root.FindAll($scope, $dialogCondition)
$inside = @()
if ($dialogs.Count -eq 1) { $inside = @(Read-Nodes ($dialogs[0])) }
ConvertTo-Json -Compress -Depth 4 @{all = $all; inside = $inside}
"""


class GuiThread(c.Structure):
    _fields_ = [("size", probe.DWORD), ("flags", probe.DWORD),
                *[(name, probe.HANDLE) for name in ("active", "focus", "capture", "menu",
                                                   "move_size", "caret")], ("caret_rect", probe.Rect)]


def native_api():
    api = probe.native_api()
    user = c.WinDLL("user32", use_last_error=True)
    probe.bind(api, user, "GetGUIThreadInfo", probe.BOOL, probe.DWORD, c.POINTER(GuiThread))
    probe.bind(api, user, "GetWindowTextW", c.c_int, probe.HANDLE, c.c_wchar_p, c.c_int)
    probe.bind(api, user, "PostMessageW", probe.BOOL, probe.HANDLE, probe.DWORD,
               probe.WPARAM, probe.LPARAM)
    return api


def owned_thread(api, hwnd, pid):
    owner = probe.DWORD()
    thread = api.GetWindowThreadProcessId(hwnd, c.byref(owner)) if hwnd else 0
    if not thread or owner.value != pid:
        return 0
    title = c.create_unicode_buffer(128)
    return thread if api.GetWindowTextW(hwnd, title, len(title)) and title.value == TITLE else 0


def foreground(api, hwnd, pid):
    thread = owned_thread(api, hwnd, pid)
    info = GuiThread()
    info.size = c.sizeof(info)
    require(thread and api.GetForegroundWindow() == hwnd
            and api.GetGUIThreadInfo(thread, c.byref(info))
            and info.active == hwnd and info.focus == hwnd and not info.flags & 0x1E
            and api.GetForegroundWindow() == hwnd,
            "Studio demo is not the exact foreground input window")


def matches(nodes, target):
    return [n for n in nodes if (n["kind"], n["name"]) == target]


def present(nodes, target):
    found = matches(nodes, target)
    return len(found) == 1 and found[0]["visible"]


def focused(nodes, target):
    found = matches(nodes, target)
    return (len(found) == 1 and found[0]["focused"] and found[0]["enabled"]
            and found[0]["visible"]
            and sum(n["focused"] for n in nodes) == 1)


def review_ready(state):
    return (present(state["all"], REVIEW) and focused(state["all"], CANCEL)
            and focused(state["inside"], CANCEL) and present(state["inside"], COMMIT)
            and matches(state["all"], CANCEL)[0]["id"] == matches(state["inside"], CANCEL)[0]["id"])


def send_key(api, hwnd, pid, key, state, target=None):
    require(key in KEYS, "unapproved key")
    # Enter only opens the exact Profile tab/review or cancels the exact known
    # review. Missing/duplicate labels, wrong focus, or another review fail closed.
    if key == "enter":
        require(target in (PROFILE, OPENER, CANCEL) and focused(state["all"], target),
                "Enter requires exact unambiguous intended control focus")
        if target == CANCEL:
            require(review_ready(state), "Cancel is not in the expected synthetic review")
        else:
            require(not matches(state["all"], REVIEW), "review already open")
    elif key == "escape":
        require(review_ready(state), "Escape requires the exact synthetic review")
    else:
        require(not matches(state["all"], REVIEW), "navigation refused while review is open")
    vk = KEYS[key]
    require(c.sizeof(probe.Input) == (40 if c.sizeof(probe.HANDLE) == 8 else 28),
            "unexpected INPUT ABI")
    events = (probe.Input * 2)()
    for event, flags in zip(events, (0, 2)):
        event.kind = 1
        event.payload.keyboard = probe.KeyboardInput(vk, 0, flags, 0, 0)
    probe.active_desktop(api)
    require(not any(api.GetAsyncKeyState(k) & 0x8000
                    for k in (0x10, 0x11, 0x12, 0x5B, 0x5C, vk)), "key or modifier already held")
    foreground(api, hwnd, pid)
    require(api.SendInput(2, events, c.sizeof(probe.Input)) == 2,
            "incomplete Studio key pair; no retry")


def snapshot(home):
    paths = list(home.glob("w2g-demo-*"))
    require(len(paths) == 1 and paths[0].resolve().parent == home.resolve(), "unexpected demo home")
    config_path = paths[0] / "config.toml"
    db = paths[0] / "demo.sqlite3"
    require(all(p.is_file() and p.resolve().parent == paths[0].resolve() for p in (config_path, db)),
            "demo config/database unavailable")
    config = config_path.read_bytes()
    # Hash the logical content in one read-only snapshot (no raw database artifact).
    with closing(sqlite3.connect(db.resolve().as_uri() + "?mode=ro", uri=True, timeout=2)) as conn:
        conn.execute("BEGIN")
        require(conn.execute("SELECT count(*) FROM albums WHERE configured=1").fetchone() == (20,)
                and conn.execute("SELECT count(*) FROM albums WHERE name=? AND configured=1",
                                 (ALBUM,)).fetchone() == (1,)
                and conn.execute("SELECT count(*) FROM photos").fetchone() == (500,),
                "unexpected Normal demo fixture")
        schema_version = conn.execute("PRAGMA user_version").fetchone()[0]
        digest = hashlib.sha256()
        for line in conn.iterdump():
            digest.update(line.encode("utf-8") + b"\n")
    return config, schema_version, digest.digest()


class Journey:
    def __init__(self, api, process, hwnd, home, env):
        self.api, self.process, self.hwnd, self.home = api, process, hwnd, home
        self.deadline = time.monotonic() + 160
        self.env = dict(env, W2G_UIA_HWND=str(hwnd), W2G_UIA_PID=str(process.pid),
                        W2G_UIA_NAMES=json.dumps([n for _, n in (PROFILE, OPENER, REVIEW, CANCEL, COMMIT)]),
                        W2G_UIA_REVIEW=REVIEW[1])
        self.powershell = str(Path(env["SystemRoot"]) / "System32/WindowsPowerShell/v1.0/powershell.exe")

    def state(self):
        require(self.process.poll() is None and time.monotonic() < self.deadline,
                "Studio demo exited or journey deadline elapsed")
        foreground(self.api, self.hwnd, self.process.pid)
        result = subprocess.run([self.powershell, "-NoProfile", "-NonInteractive", "-Command", READ_UIA],
                                env=self.env, cwd=self.home, stdout=subprocess.PIPE,
                                stderr=subprocess.DEVNULL, creationflags=subprocess.CREATE_NO_WINDOW,
                                timeout=8, check=False)
        require(result.returncode == 0, "owned-window UI Automation query failed")
        return json.loads(result.stdout.decode("utf-8-sig"))

    def wait(self, description, predicate):
        deadline = min(self.deadline, time.monotonic() + 12)
        while time.monotonic() < deadline:
            state = self.state()
            if predicate(state):
                return state
            time.sleep(0.1)
        raise RuntimeError("did not observe " + description)

    def key(self, key, target=None):
        # Fresh HWND-scoped UIA focus immediately before every key; then verify
        # native GUI-thread focus once more in send_key before actual input.
        send_key(self.api, self.hwnd, self.process.pid, key, self.state(), target)

    def tab_to(self, target):
        state = self.wait(target[1] + " to mount", lambda s: len(matches(s["all"], target)) == 1)
        for _ in range(48):
            if focused(state["all"], target):
                return
            old = {n["id"] for n in state["all"] if n["focused"]}
            self.key("tab")
            state = self.wait("Tab focus to advance", lambda s: any(
                n["focused"] and n["id"] not in old for n in s["all"]))
        raise RuntimeError("Tab did not reach " + target[1])

    def run(self):
        before = snapshot(self.home)
        self.key("albums")  # Existing unmodified 5 shortcut outside inputs.
        self.tab_to(PROFILE)
        self.key("enter", PROFILE)
        self.tab_to(OPENER)
        for key in ("escape", "enter"):
            self.key("enter", OPENER)
            self.wait("scoped removal review with Cancel focused", review_ready)
            require(snapshot(self.home) == before, "opening review changed synthetic fixture")
            self.key(key, CANCEL if key == "enter" else None)
            self.wait("review dismissed and exact opener focus restored", lambda s:
                      not matches(s["all"], REVIEW) and focused(s["all"], OPENER))
            require(snapshot(self.home) == before, "cancelling review changed synthetic fixture")
        # Normal native Close targets only this owned HWND; no IPC or generic Alt-F4.
        foreground(self.api, self.hwnd, self.process.pid)
        require(self.api.PostMessageW(self.hwnd, 0x10, 0, 0), "owned Close request failed")
        require(self.process.wait(timeout=15) == 0, "Studio demo did not close cleanly")
        require(not list(self.home.glob("w2g-demo-*")), "demo home was not cleaned on Close")


def run(binary):
    api = native_api()
    probe.active_session(api, os.getpid())
    with tempfile.TemporaryDirectory(prefix="w2g-windows-smoke-") as path:
        home = Path(path).resolve()
        # No inherited tokens, provider settings or a personal profile. The demo
        # itself uses an in-memory credential store and creates its own database.
        env = {k: os.environ[k] for k in ("SystemRoot", "WINDIR", "PATH") if k in os.environ}
        env.update(dict.fromkeys(("TEMP", "TMP", "TMPDIR", "HOME", "USERPROFILE", "APPDATA", "LOCALAPPDATA"),
                                 str(home)))
        child = subprocess.Popen([str(binary), "normal", "--size", "960x560"], cwd=home, env=env,
                                 stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL,
                                 creationflags=subprocess.CREATE_NO_WINDOW)
        try:
            deadline = time.monotonic() + 35
            while time.monotonic() < deadline and child.poll() is None:
                hwnd = api.GetForegroundWindow()
                if owned_thread(api, hwnd, child.pid):
                    foreground(api, hwnd, child.pid)
                    break
                time.sleep(0.1)
            else:
                raise RuntimeError("owned foreground Studio demo never appeared")
            probe.active_session(api, child.pid)
            dpi = api.GetDpiForWindow(hwnd)
            context = api.GetWindowDpiAwarenessContext(hwnd)
            awareness = api.GetAwarenessFromDpiAwarenessContext(context)
            rect = probe.Rect()
            require(dpi and awareness in (0, 1, 2) and api.GetClientRect(hwnd, c.byref(rect)),
                    "Studio DPI/awareness/client size unavailable")
            pmv2 = bool(api.AreDpiAwarenessContextsEqual(context, probe.HANDLE(-4)))
            print(f"Observed Studio demo: {dpi} DPI, awareness={awareness}, per-monitor-v2={pmv2}, "
                  f"client {rect.right}x{rect.bottom}", flush=True)
            Journey(api, child, hwnd, home, env).run()
        finally:
            if child.poll() is None:
                child.kill()
                child.wait(timeout=10)
    print("Windows Studio demo passed: scoped profile removal Escape/Enter Cancel, "
          "opener focus restored, synthetic fixture unchanged, clean Close. No tray or high-DPI claim.")


if __name__ == "__main__":
    if (sys.platform != "win32" or os.environ.get("GITHUB_ACTIONS") != "true"
            or os.environ.get("RUNNER_ENVIRONMENT") != "github-hosted"
            or os.environ.get("RUNNER_OS") != "Windows"):
        raise SystemExit("Refusing Studio smoke outside a GitHub-hosted Windows runner")
    try:
        require(len(sys.argv) == 2, "expected path to the built offline Studio demo")
        binary = Path(sys.argv[1]).resolve(strict=True)
        require(binary.is_file() and binary.name == "studio-demo.exe", "expected studio-demo.exe")
        run(binary)
    except (RuntimeError, OSError, AttributeError, ValueError, sqlite3.Error, subprocess.TimeoutExpired) as error:
        raise SystemExit(f"Hosted Windows Studio smoke unavailable: {error}") from None
