#!/usr/bin/env python3
"""Hosted-only keyboard smoke of the real offline Studio demo, not the tray."""

import ctypes as c
import hashlib
import importlib.util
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

# Reuse the runner-proven local Framework/MTA client without launching the
# production host. This journey's HWND, input and dialog guards stay separate.
spec = importlib.util.spec_from_file_location(
    "minimized_smoke", Path(__file__).with_name("smoke-windows-studio-minimized.py"))
uia = importlib.util.module_from_spec(spec)
spec.loader.exec_module(uia)

TITLE = "Weibo2GPhotos Studio · Offline demo · Normal"
ALBUM = "Alpine light"
DASHBOARD = (50024, "Dashboard")  # UIA_TreeItemControlTypeId
PROFILE = (50019, "Profile")  # UIA_TabItemControlTypeId
COVER = (50019, "Cover")  # UIA_TabItemControlTypeId
OPENER = (50000, "Remove local profile…")
REVIEW = (50032, "Remove local profile")
REVIEW_DETAIL = f"Remove local profile “{ALBUM}”? Uploaded history and Google Photos items stay unchanged."
CANCEL = (50000, "Cancel")
COMMIT = (50000, "Remove local profile")
PHOTOS_PANE = (50026, "Photos")  # Pane's named Region maps to Group, not the sidebar TreeItem.
LAUNCHER_BUTTON = (50000, "Quick launcher")
LAUNCHER_DIALOG = (50032, "Studio quick launcher")
SEARCH = (50004, "Search Studio")
STUDIO_MENU_BUTTON = (50000, "Studio menu")
MENU_KIND = 50009  # UIA_MenuControlTypeId
STUDIO_MENU = (MENU_KIND, "Studio menu")
MENU_ITEM_KIND = 50011  # UIA_MenuItemControlTypeId
MENU_ITEMS = tuple((MENU_ITEM_KIND, name) for name in (
    "Dashboard", "Issues", "History", "Photos", "Albums", "Settings",
    "Refresh Studio", "Activity", "Quick launcher"))
KEYS = {"alt-4": 0x34, "alt-5": 0x35, "tab": 9, "right": 0x27, "enter": 13, "escape": 27}
UIA_NAMES = tuple(dict.fromkeys(name for _, name in (
    PROFILE, OPENER, (50020, REVIEW_DETAIL), CANCEL, COMMIT, DASHBOARD, PHOTOS_PANE, LAUNCHER_BUTTON,
    LAUNCHER_DIALOG, SEARCH, STUDIO_MENU_BUTTON, *MENU_ITEMS, COVER)))

# Read only matching names, focused elements and menu/menu-item roles under
# the launched HWND. Unexpected menus/items fail closed; no arbitrary names leave
# the client. Never use RootElement, global FocusedElement, UIA invocation or
# arbitrary values.
# The discard visual mode additionally reads the one exact focused synthetic timer.
READ_UIA = uia.UIA_INIT + r"""
Mark-Stage 'from_handle'
$root = $A::FromHandle([IntPtr]([long]$env:W2G_UIA_HWND))
$owner = [int]$env:W2G_UIA_PID
if ($null -eq $root -or $root.Current.ProcessId -ne $owner) { throw 'UIA root owner mismatch' }
Mark-Stage 'conditions'
[string[]]$names = $env:W2G_UIA_NAMES.Split([char]'|')
$visual = $env:W2G_UIA_VISUAL -eq 'discard'
if ((-not $visual -and $names.Length -ne 18) -or
        ($visual -and ($names.Length -ne 9 -or $names[7] -ne 'Accounts' -or
            $names[8] -ne 'Your edits in this work area have not been saved.' -or $names[2] -ne 'Live Feed Watch interval in minutes'))) {
    throw 'Unexpected fixture name set'
}
$conditions = @($P::new($A::HasKeyboardFocusProperty, $true))
foreach ($name in $names) { $conditions += $P::new($A::NameProperty, $name) }
if (-not $visual) {
    $conditions += $P::new($A::ControlTypeProperty, [System.Windows.Automation.ControlType]::Menu)
    $conditions += $P::new($A::ControlTypeProperty, [System.Windows.Automation.ControlType]::MenuItem)
}
$matching = [System.Windows.Automation.OrCondition]::new([System.Windows.Automation.Condition[]]$conditions)
$scope = [System.Windows.Automation.TreeScope]::Descendants
$records = [Collections.Generic.List[string]]::new()
$culture = [Globalization.CultureInfo]::InvariantCulture
function Read-Nodes($element, [string]$tag) {
    Mark-Stage 'find_all'
    $nodes = $element.FindAll($scope, $matching)
    if ($nodes.Count -gt 512) { throw 'Unexpected UIA result size' }
    Mark-Stage 'nodes'
    foreach ($node in $nodes) {
        $current = $node.Current
        if ($current.ProcessId -ne $owner) { throw 'UIA descendant owner mismatch' }
        $index = [Array]::IndexOf($names, [string]$current.Name)
        $focused = [int]$current.HasKeyboardFocus
        if ($index -lt 0 -and $focused -ne 1) { throw 'Matching UIA node changed' }
        # Emit only allowlisted name index (or anonymous focus), numeric role,
        # flags and numeric runtime identity. Never emit arbitrary node names.
        $kind = [int]$current.ControlType.Id
        $visible = [int](-not $current.IsOffscreen)
        $enabled = [int]$current.IsEnabled
        $runtimeId = $node.GetRuntimeId() -join ':'
        [string[]]$fields = @('UIA_ROW', $tag, $index.ToString($culture), $kind.ToString($culture),
            $visible.ToString($culture), $enabled.ToString($culture), $focused.ToString($culture), $runtimeId)
        if ($visual) {
            # Only the exact focused synthetic timer's value is read and only
            # the fixed state index is emitted, not arbitrary provider text.
            $value = -1
            if ($index -eq 2 -and $kind -eq 50004 -and $focused -eq 1 -and $enabled -eq 1) {
                $pattern = $null
                if (-not $node.TryGetCurrentPattern([System.Windows.Automation.ValuePattern]::Pattern, [ref]$pattern) -or
                        $pattern.Current.IsReadOnly) { throw 'Synthetic timer not editable' }
                $value = [Array]::IndexOf([string[]]@('30', '3', '31'), [string]$pattern.Current.Value)
                if ($value -lt 0) { throw 'Unexpected synthetic timer state' }
            }
            [double[]]$box = @(0., 0., 0., 0.)
            if ($visible -eq 1 -and (($index -eq 4 -and $kind -eq 50032) -or
                    (($index -eq 5 -or $index -eq 6) -and $kind -eq 50000) -or
                    ($index -eq 8 -and $kind -eq 50026))) {
                $rect = $current.BoundingRectangle
                $box = @($rect.X, $rect.Y, $rect.Width, $rect.Height)
            }
            $fields += @($value.ToString($culture), $box[0].ToString('R', $culture),
                $box[1].ToString('R', $culture), $box[2].ToString('R', $culture), $box[3].ToString('R', $culture))
        }
        $records.Add([string]::Join('|', $fields))
    }
}
Read-Nodes $root 'A'
Mark-Stage 'conditions'
$dialogName = $P::new($A::NameProperty, $env:W2G_UIA_REVIEW)
if (-not $visual) {
    $dialogName = [System.Windows.Automation.OrCondition]::new(
        $dialogName, $P::new($A::NameProperty, 'Studio quick launcher'))
}
$overlayCondition = [System.Windows.Automation.AndCondition]::new(
    $dialogName,
    $P::new($A::ControlTypeProperty, [System.Windows.Automation.ControlType]::Window))
if (-not $visual) {
    $menuCondition = [System.Windows.Automation.AndCondition]::new(
        $P::new($A::NameProperty, 'Studio menu'),
        $P::new($A::ControlTypeProperty, [System.Windows.Automation.ControlType]::Menu))
    $overlayCondition = [System.Windows.Automation.OrCondition]::new($overlayCondition, $menuCondition)
}
Mark-Stage 'find_all'
$overlays = $root.FindAll($scope, $overlayCondition)
if ($overlays.Count -eq 1) {
    if ($visual) {
        # The Kit dialog host spans the client. Only the named content Group
        # and its two buttons belong to the drawable confirmation.
        $groupCondition = [System.Windows.Automation.AndCondition]::new(
            $P::new($A::NameProperty, $names[8]),
            $P::new($A::ControlTypeProperty, [System.Windows.Automation.ControlType]::Group))
        $groups = $overlays[0].FindAll($scope, $groupCondition)
        $buttons = $P::new($A::ControlTypeProperty, [System.Windows.Automation.ControlType]::Button)
        if ($groups.Count -eq 1 -and $overlays[0].FindAll($scope, $buttons).Count -eq 2 -and
                $groups[0].FindAll($scope, $buttons).Count -eq 2) {
            Read-Nodes ($overlays[0]) 'D'
        }
    } else {
        Read-Nodes ($overlays[0]) 'D'
    }
}
Mark-Stage 'serialize'
foreach ($record in $records) { [Console]::Out.WriteLine($record) }
[Console]::Out.WriteLine('UIA_OK')
""" + uia.UIA_END


def parse_uia_rows(output, names=UIA_NAMES):
    lines = output.decode("utf-8-sig").splitlines()
    require(0 < len(lines) <= 1025 and lines[-1] == "UIA_OK", "invalid UIA response count or completion marker")
    state = {"all": [], "inside": []}
    seen = set()
    for line in lines[:-1]:
        fields = line.split("|")
        require(len(fields) == 8 and fields[0] == "UIA_ROW", "invalid UIA row format")
        _, scope, index, kind, visible, enabled, focused, runtime_id = fields
        require(scope in ("A", "D") and index in ("-1", *map(str, range(len(names)))),
                "unknown UIA scope or name index")
        require(kind.isascii() and kind.isdigit() and len(kind) == 5 and 50000 <= int(kind) <= 50040,
                "invalid UIA control type")
        require(all(flag in ("0", "1") for flag in (visible, enabled, focused)), "invalid UIA row flags")
        require(index != "-1" or focused == "1", "anonymous UIA node is not focused")
        parts = runtime_id.split(":")
        require(0 < len(parts) <= 32 and all(part.isascii() and len(part) <= 11
                    and part.lstrip("-").isdigit() and part.count("-") <= 1
                    and -(2**31) <= int(part) < 2**31 and str(int(part)) == part for part in parts),
                "invalid UIA runtime identity")
        require((scope, runtime_id) not in seen, "duplicate UIA runtime identity")
        seen.add((scope, runtime_id))
        state["all" if scope == "A" else "inside"].append(dict(
            kind=int(kind), name=None if index == "-1" else names[int(index)],
            visible=visible == "1", enabled=enabled == "1", focused=focused == "1", id=runtime_id))
    return state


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


def foreground_ready(api, hwnd, pid):
    thread = owned_thread(api, hwnd, pid)
    info = GuiThread()
    info.size = c.sizeof(info)
    return bool(thread and api.GetForegroundWindow() == hwnd
                and api.GetGUIThreadInfo(thread, c.byref(info))
                and info.active == hwnd and info.focus == hwnd and not info.flags & 0x1E
                and api.GetForegroundWindow() == hwnd)


def foreground(api, hwnd, pid):
    require(foreground_ready(api, hwnd, pid), "Studio demo is not the exact foreground input window")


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


def menu_present(nodes):
    # Even a partial menu tree blocks background or unintended input.
    return any(n["kind"] in (MENU_KIND, MENU_ITEM_KIND) for n in nodes)


def menu_ready(state):
    nodes, inside = state["all"], state["inside"]
    if (not focused(nodes, STUDIO_MENU) or matches(nodes, REVIEW) or matches(nodes, LAUNCHER_DIALOG)
            or sum(n["kind"] == MENU_KIND for n in nodes) != 1
            or any(sum(n["kind"] == MENU_ITEM_KIND for n in scope) != len(MENU_ITEMS)
                   for scope in (nodes, inside))):
        return False
    return all(present(nodes, item) and present(inside, item)
               and matches(nodes, item)[0]["enabled"] and matches(inside, item)[0]["enabled"]
               and matches(nodes, item)[0]["id"] == matches(inside, item)[0]["id"]
               for item in MENU_ITEMS)


def scoped_detail_ready(state, detail):
    def exact(nodes):
        # The Kit text Label maps to a platform text control. Match the
        # exact visible text and runtime identity, never a window title.
        return [node for node in nodes if node["name"] == detail and node["kind"] == 50020]
    root, inside = exact(state["all"]), exact(state["inside"])
    return (len(root) == len(inside) == 1 and root[0]["visible"] and inside[0]["visible"]
            and root[0]["id"] == inside[0]["id"])


def review_ready(state):
    return (present(state["all"], REVIEW) and scoped_detail_ready(state, REVIEW_DETAIL)
            and focused(state["all"], CANCEL)
            and focused(state["inside"], CANCEL) and present(state["inside"], COMMIT)
            and matches(state["all"], CANCEL)[0]["id"] == matches(state["inside"], CANCEL)[0]["id"])


def launcher_ready(state):
    nodes, inside = state["all"], state["inside"]
    return (present(nodes, LAUNCHER_DIALOG) and not matches(nodes, REVIEW) and not menu_present(nodes)
            and focused(nodes, SEARCH) and focused(inside, SEARCH)
            and matches(nodes, SEARCH)[0]["id"] == matches(inside, SEARCH)[0]["id"])


def send_key(api, hwnd, pid, key, state, target=None):
    require(key in KEYS, "unapproved key")
    nodes = state["all"]
    no_menu = not menu_present(nodes)
    no_overlay = no_menu and not matches(nodes, REVIEW) and not matches(nodes, LAUNCHER_DIALOG)
    # Enter never activates a menu or launcher item or commits profile removal.
    if key == "enter":
        require(target in (PROFILE, OPENER, CANCEL, LAUNCHER_BUTTON, STUDIO_MENU_BUTTON)
                and focused(nodes, target), "Enter requires exact unambiguous intended control focus")
        if target == CANCEL:
            require(review_ready(state) and no_menu and not matches(nodes, LAUNCHER_DIALOG),
                    "Cancel is not in the expected synthetic review")
        else:
            require(no_overlay and (target not in (LAUNCHER_BUTTON, STUDIO_MENU_BUTTON)
                                    or present(nodes, PHOTOS_PANE)),
                    "expected the intended workspace with no overlay")
    elif key == "escape":
        if target == LAUNCHER_DIALOG:
            ready = launcher_ready(state)
        elif target == STUDIO_MENU:
            ready = menu_ready(state)
        else:
            ready = target is None and review_ready(state) and no_menu and not matches(nodes, LAUNCHER_DIALOG)
        require(ready, "Escape requires the intended focused synthetic overlay")
    else:
        require(no_overlay, "navigation refused while an overlay is open")
        if key == "alt-4":
            require(present(nodes, DASHBOARD) and present(nodes, LAUNCHER_BUTTON),
                    "Photos shortcut requires the owned Studio workspace")
        elif key == "alt-5":
            require(present(nodes, PHOTOS_PANE) and focused(nodes, LAUNCHER_BUTTON),
                    "Albums shortcut requires restored launcher-button focus in Photos")
        elif key == "right":
            require(target == COVER and focused(nodes, COVER) and present(nodes, PROFILE),
                    "Right arrow requires focused Albums Cover tab with Profile tab visible")
    send_pair(api, hwnd, pid, KEYS[key], alt=key in ("alt-4", "alt-5"))


def send_pair(api, hwnd, pid, vk, *, alt=False):
    """Send one guarded key, optionally one of the two fixed workspace chords."""
    require(not alt or vk in (0x34, 0x35), "unapproved Alt chord")
    require(c.sizeof(probe.Input) == (40 if c.sizeof(probe.HANDLE) == 8 else 28),
            "unexpected INPUT ABI")
    sequence = ((vk, 0), (vk, 2))
    if alt:
        sequence = ((0x12, 0), *sequence, (0x12, 2))
    events = (probe.Input * len(sequence))()
    for event, (key, flags) in zip(events, sequence, strict=True):
        event.kind = 1
        event.payload.keyboard = probe.KeyboardInput(key, 0, flags, 0, 0)
    probe.active_desktop(api)
    require(not any(api.GetAsyncKeyState(k) & 0x8000
                    for k in (0x10, 0x11, 0x12, 0x5B, 0x5C, vk)), "key or modifier already held")
    foreground(api, hwnd, pid)
    inserted = api.SendInput(len(events), events, c.sizeof(probe.Input))
    if 0 < inserted < len(events):
        # SendInput may have inserted only the prefix, leaving our Alt or
        # action key held down. Attempt only those missing releases, once.
        prefix = sequence[:inserted]
        held = {key for key, flags in prefix if flags == 0}
        held.difference_update(key for key, flags in prefix if flags == 2)
        releases = [events[i] for i, (key, flags) in enumerate(sequence)
                    if flags == 2 and key in held]
        cleanup = (probe.Input * len(releases))(*releases)
        # Neither a switch of foreground owner nor loss of the input desktop
        # permits even release-only input. Never retry the original command.
        probe.active_desktop(api)
        foreground(api, hwnd, pid)
        require(api.SendInput(len(cleanup), cleanup, c.sizeof(probe.Input)) == len(cleanup),
                "incomplete Studio key sequence and release-only cleanup; no retry")
    require(inserted == len(events), "incomplete Studio key sequence; no retry")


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
    names = UIA_NAMES
    review_name = REVIEW[1]
    read_uia = READ_UIA
    parse_rows = staticmethod(parse_uia_rows)

    def __init__(self, api, process, hwnd, home, env):
        self.api, self.process, self.hwnd, self.home = api, process, hwnd, home
        self.deadline = time.monotonic() + 160
        self.marker = home / "uia-stage"
        self.env = dict(env, W2G_UIA_HWND=str(hwnd), W2G_UIA_PID=str(process.pid),
                        W2G_UIA_NAMES="|".join(self.names), W2G_UIA_REVIEW=self.review_name,
                        W2G_UIA_STAGE_PATH=str(self.marker))

    def state(self, deadline=None):
        deadline = min(self.deadline, deadline if deadline is not None else time.monotonic() + 12)
        last_stage = "startup"
        for attempt in range(2):
            if time.monotonic() >= deadline:
                break
            require(self.process.poll() is None, "Studio demo exited during UI Automation query")
            foreground(self.api, self.hwnd, self.process.pid)
            self.marker.unlink(missing_ok=True)
            remaining = deadline - time.monotonic()
            if remaining <= 0:
                break
            # Reserve one third of the remaining budget for a second read.
            # A full timeout on the first read must not exhaust the deadline.
            limit = remaining * 2 / 3 if attempt == 0 else remaining
            try:
                result = uia.uia_client(self.home, self.env, self.read_uia, min(limit, 20.))
            except subprocess.TimeoutExpired:
                # Read-only readiness query, never a retry of native keyboard input.
                last_stage = uia.uia_timeout_stage(self.marker)
                continue
            require(result.returncode == 0, f"owned-window UI Automation query failed ({uia.uia_failure(result.stdout)})")
            require(time.monotonic() < deadline and self.process.poll() is None,
                    "UI Automation query exceeded deadline or Studio exited")
            state = self.parse_rows(result.stdout)
            foreground(self.api, self.hwnd, self.process.pid)
            return state
        raise RuntimeError(f"owned-window UI Automation query timed out at {last_stage}")

    def wait(self, description, predicate, limit=12):
        deadline = min(self.deadline, time.monotonic() + limit)
        while time.monotonic() < deadline:
            state = self.state(deadline)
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
                return state
            old = {n["id"] for n in state["all"] if n["focused"]}
            self.key("tab")
            state = self.wait("Tab focus to advance", lambda s: any(
                n["focused"] and n["id"] not in old for n in s["all"]))
        raise RuntimeError("Tab did not reach " + target[1])

    def run(self):
        before = snapshot(self.home)
        self.wait("owned Dashboard accessibility tree", lambda s: present(s["all"], DASHBOARD), limit=30)
        self.key("alt-4")
        self.wait("Photos pane, not just its sidebar row", lambda s: present(s["all"], PHOTOS_PANE))
        self.key("tab")
        self.key("tab")
        self.wait("tabbed Quick launcher button", lambda s: focused(s["all"], LAUNCHER_BUTTON))
        self.key("enter", LAUNCHER_BUTTON)
        self.wait("launcher with search focused inside", launcher_ready)
        self.key("escape", LAUNCHER_DIALOG)
        self.wait("launcher dismissed and its Photos toolbar button refocused", lambda s:
                  not matches(s["all"], LAUNCHER_DIALOG) and present(s["all"], PHOTOS_PANE)
                  and focused(s["all"], LAUNCHER_BUTTON))
        self.key("alt-5")
        self.wait("Albums stage tabs after Alt+5", lambda s:
                  present(s["all"], COVER) and present(s["all"], PROFILE)
                  and not matches(s["all"], PHOTOS_PANE))
        require(snapshot(self.home) == before, "launcher keyboard journey changed synthetic fixture")
        self.tab_to(COVER)
        self.key("right", COVER)
        self.wait("focused Albums Profile tab after Right arrow", lambda s: focused(s["all"], PROFILE))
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
        # Preserve the launcher-to-Albums journey above. Return to the owned
        # Photos workspace and exercise only the menu's open/dismiss contract.
        self.key("alt-4")
        self.wait("Photos pane for Studio menu", lambda s: present(s["all"], PHOTOS_PANE))
        opener = self.tab_to(STUDIO_MENU_BUTTON)
        opener_id = matches(opener["all"], STUDIO_MENU_BUTTON)[0]["id"]
        self.key("enter", STUDIO_MENU_BUTTON)
        self.wait("focused Studio menu with all nine exact menu items inside", menu_ready)
        self.key("escape", STUDIO_MENU)
        self.wait("Studio menu dismissed and exact Photos trigger refocused", lambda s:
                  not menu_present(s["all"]) and present(s["all"], PHOTOS_PANE)
                  and focused(s["all"], STUDIO_MENU_BUTTON)
                  and matches(s["all"], STUDIO_MENU_BUTTON)[0]["id"] == opener_id)
        require(snapshot(self.home) == before, "Studio menu changed synthetic fixture")
        # Normal native Close targets only this owned HWND; no IPC or generic Alt-F4.
        foreground(self.api, self.hwnd, self.process.pid)
        require(self.api.PostMessageW(self.hwnd, 0x10, 0, 0), "owned Close request failed")
        require(self.process.wait(timeout=15) == 0, "Studio demo did not close cleanly")
        require(not list(self.home.glob("w2g-demo-*")), "demo home was not cleaned on Close")


def run_demo(binary, api, journey_type, prefix):
    """Launch one guarded, disposable offline demo journey on the hosted desktop."""
    probe.active_session(api, os.getpid())
    with tempfile.TemporaryDirectory(prefix=prefix) as path:
        home = Path(path).resolve()
        # No inherited tokens, provider settings or a personal profile. The demo
        # itself uses an in-memory credential store and creates its own database.
        env = uia.fixture_environment(home)
        child = subprocess.Popen([str(binary), "normal", "--size", "960x560"], cwd=home, env=env,
                                 stdin=subprocess.DEVNULL, stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL,
                                 creationflags=subprocess.CREATE_NO_WINDOW)
        try:
            deadline = time.monotonic() + 35
            while time.monotonic() < deadline and child.poll() is None:
                hwnd = api.GetForegroundWindow()
                # An owned foreground HWND can appear before its GUI-thread input focus settles.
                if foreground_ready(api, hwnd, child.pid):
                    break
                time.sleep(0.1)
            else:
                require(child.poll() is None, "Studio demo exited before foreground input was ready")
                raise RuntimeError("owned Studio foreground input window was not ready before startup deadline")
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
            return journey_type(api, child, hwnd, home, env).run()
        finally:
            if child.poll() is None:
                child.kill()
                child.wait(timeout=10)


def run(binary):
    uia.uia_preflight()
    run_demo(binary, native_api(), Journey, "w2g-windows-smoke-")
    print("Windows Studio demo passed: Photos launcher focus restored and Alt+5 opened Albums, "
          "scoped profile removal Escape/Enter Cancel, opener focus restored, "
          "Studio menu nine scoped items and Escape trigger focus, "
          "synthetic fixture unchanged, clean Close. No menu-item invocation, tray or high-DPI claim.")


if __name__ == "__main__":
    if (sys.platform != "win32" or os.environ.get("GITHUB_ACTIONS") != "true"
            or os.environ.get("RUNNER_ENVIRONMENT") != "github-hosted"
            or os.environ.get("RUNNER_OS") != "Windows"):
        raise SystemExit("Refusing Studio smoke outside a GitHub-hosted Windows runner")
    try:
        if sys.argv[1:] == ["--uia-preflight"]:
            uia.uia_preflight()
        else:
            require(len(sys.argv) == 2, "expected path to the built offline Studio demo")
            binary = Path(sys.argv[1]).resolve(strict=True)
            require(binary.is_file() and binary.name == "studio-demo.exe", "expected studio-demo.exe")
            run(binary)
    except RuntimeError as error:
        raise SystemExit(f"Hosted Windows Studio smoke unavailable: {error}") from None
    except (OSError, AttributeError, ValueError, KeyError, TypeError, c.ArgumentError, sqlite3.Error, subprocess.TimeoutExpired) as error:
        # Never print raw provider output or the subprocess command on timeout.
        raise SystemExit(f"Hosted Windows Studio smoke unavailable: {type(error).__name__}") from None
