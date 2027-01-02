#!/usr/bin/env python3
"""Keyboard-only native sync acceptance, on one fresh first-party hosted Windows runner."""

import ctypes as c
import importlib.util
import os
from pathlib import Path
import re
import subprocess
import sys
import tempfile
import time


def sibling(name):
    spec = importlib.util.spec_from_file_location(name, Path(__file__).with_name(f"{name}.py"))
    module = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(module)
    return module


studio = sibling("smoke-windows-studio")
journey = sibling("first_sync_journey")
probe, require = studio.probe, studio.require

BUTTON, EDIT, WINDOW = 50000, 50004, 50032
BUTTONS = {"New", "Save profile", "Review destination…", "Check Weibo photos", "Sync Album"}
DIALOG_BUTTONS = {journey.BIND: {"Cancel", "Confirm"}}
DIALOGS = (*DIALOG_BUTTONS, "Activity")
RECEIPTS = {"Quick launcher": None, journey.BOUND: None, journey.PREVIEW_RECEIPT: None,
            journey.SCOPE: "Activity", journey.RECEIPT: "Activity"}
NAMES = tuple(sorted(BUTTONS | {"Cancel", "Confirm", "Dashboard"} | set(DIALOGS)
                     | set(journey.REVIEW_TITLES.values()) | set(RECEIPTS)
                     | set(journey.TEXT_FIELDS)))
READ_UIA = (studio.uia.UIA_INIT
            + Path(__file__).with_name("read-windows-first-sync-uia.ps1").read_text(encoding="utf-8")
            + studio.uia.UIA_END)


def surface(state, dialog):
    overlays = [node for node in state["all"] if node["kind"] == WINDOW]
    if dialog is None:
        return not overlays and not state["inside"]
    title = journey.REVIEW_TITLES.get(dialog, dialog)
    return (dialog in DIALOGS and len(overlays) == 1
            and overlays[0]["name"] == title and overlays[0]["visible"]
            and (dialog not in journey.REVIEW_TITLES or studio.scoped_detail_ready(state, dialog)))


def scoped_focus(state, target, dialog):
    if not surface(state, dialog) or not studio.focused(state["all"], target):
        return False
    if dialog is None:
        return True
    return (studio.focused(state["inside"], target)
            and studio.matches(state["inside"], target)[0]["id"] == studio.matches(state["all"], target)[0]["id"])


def default_cancel_ready(state, dialog):
    return (dialog in DIALOG_BUTTONS
            and scoped_focus(state, (BUTTON, "Cancel"), dialog)
            and studio.present(state["inside"], (BUTTON, "Confirm")))


def approve(key, target, dialog, state):
    require(surface(state, dialog), "input refused on unexpected dialog or workspace")
    if key == "enter":
        allowed = BUTTONS if dialog is None else DIALOG_BUTTONS.get(dialog, set())
        require(target in allowed and scoped_focus(state, (BUTTON, target), dialog),
                "Enter requires the exact focused, enabled synthetic button and intended dialog")
    elif key == "fill":
        require(dialog is None and target in journey.TEXT_FIELDS and scoped_focus(state, (EDIT, target), None),
                "typing requires the exact focused, enabled synthetic edit")
    elif key == "tab":
        if dialog is not None:
            # The two UIA native reads may straddle a focus change. Require
            # one identical runtime ID in both snapshots, not just any focus.
            root_focus = [n["id"] for n in state["all"] if n["focused"]]
            inner_focus = [n["id"] for n in state["inside"] if n["focused"]]
            require((len(root_focus) == 1 and root_focus == inner_focus)
                    or (not inner_focus and studio.focused(
                        state["all"], (WINDOW, journey.REVIEW_TITLES.get(dialog, dialog)))),
                    "refusing modal Tab when focus is outside the intended dialog")
    elif key == "albums":
        require(dialog is None and studio.present(state["all"], studio.DASHBOARD),
                "Albums shortcut requires fixture Dashboard")
    elif key == "activity":
        require(dialog is None and studio.present(state["all"], (BUTTON, "Sync Album")),
                "Activity shortcut requires the album workspace")
    else:
        raise RuntimeError("unapproved first-sync key")


def sequence(key, target):
    # Text is selected solely from the fixed fixture. KEYEVENTF_UNICODE uses the
    # WM_CHAR input path without clipboard, layout-dependent VKs or UIA SetValue.
    if key == "fill":
        return [(0, ord(char), flag) for char in journey.TEXT_FIELDS[target] for flag in (4, 6)]
    chords = {"albums": (0x12, 0x33), "activity": (0x11, 0x4A), "tab": (9,), "enter": (13,)}
    keys = chords[key]
    return [(vk, 0, 0) for vk in keys] + [(vk, 0, 2) for vk in reversed(keys)]


def inputs(events):
    result = (probe.Input * len(events))()
    for entry, (vk, scan, flags) in zip(result, events, strict=True):
        entry.kind = 1
        entry.payload.keyboard = probe.KeyboardInput(vk, scan, flags, 0, 0)
    return result


def missing_releases(prefix):
    held = {}
    for vk, scan, flags in prefix:
        if flags & 2:
            held.pop((vk, scan), None)
        else:
            held[vk, scan] = flags
    return [(vk, scan, held[vk, scan] | 2) for vk, scan in reversed(held)]


class Windows:
    def __init__(self, app, home, env):
        self.api = studio.native_api()
        geo, callback = studio.uia.native_api()
        self.app, self.home = app, home
        self.deadline = time.monotonic() + 360
        probe.active_session(self.api, app.pid)
        self.hwnd = self.wait("owned foreground window", lambda: (
            hwnd if (hwnd := studio.uia.owned_window(geo, callback, app.pid, expected_title=journey.TITLE))
            and self.in_foreground(hwnd) else None), seconds=40)
        self.env = dict(env, W2G_UIA_HWND=str(self.hwnd), W2G_UIA_PID=str(app.pid),
                        W2G_UIA_STAGE_PATH=str(home / "uia-stage"), W2G_UIA_NAMES="|".join(NAMES))

    def in_foreground(self, hwnd):
        owner, title, info = probe.DWORD(), c.create_unicode_buffer(128), studio.GuiThread()
        info.size = c.sizeof(info)
        api = self.api
        thread = api.GetWindowThreadProcessId(hwnd, c.byref(owner))
        return (self.app.poll() is None and thread and owner.value == self.app.pid
                and api.GetWindowTextW(hwnd, title, len(title)) and title.value == journey.TITLE
                and api.GetForegroundWindow() == hwnd and api.GetGUIThreadInfo(thread, c.byref(info))
                and info.active == hwnd and info.focus == hwnd and not info.flags & 0x1E
                and api.GetForegroundWindow() == hwnd)

    def wait(self, phase, read, seconds=15):
        deadline = min(self.deadline, time.monotonic() + seconds)
        while time.monotonic() < deadline:
            require(self.app.poll() is None, "native first-sync fixture exited early")
            if value := read():
                return value
            time.sleep(0.05)
        raise RuntimeError("timed out waiting for " + phase)

    def state(self):
        require(self.in_foreground(self.hwnd), "lost exact foreground fixture before UIA read")
        timeout = min(12, self.deadline - time.monotonic())
        require(timeout > 0, "native first-sync input deadline passed")
        marker = Path(self.env["W2G_UIA_STAGE_PATH"])
        marker.write_text("startup", encoding="utf-8")
        try:
            result = studio.uia.uia_client(self.home, self.env, READ_UIA, timeout)
        except subprocess.TimeoutExpired:
            raise RuntimeError(f"fixture UIA query timed out at {studio.uia.uia_timeout_stage(marker)}") from None
        if result.returncode != 0:
            failure = studio.uia.uia_failure(result.stdout)
            raise RuntimeError(f"fixture UIA query failed: {failure} "
                               f"(exit {result.returncode}, last stage {studio.uia.uia_timeout_stage(marker)})")
        require(self.in_foreground(self.hwnd), "lost exact foreground fixture after UIA read")
        return studio.parse_uia_rows(result.stdout, NAMES)

    def emit(self, events):
        probe.active_desktop(self.api)
        require(self.in_foreground(self.hwnd), "input refused after fixture foreground/owner changed")
        return self.api.SendInput(len(events), inputs(events), c.sizeof(probe.Input))

    def send(self, key, target=None, dialog=None):
        approve(key, target, dialog, self.state())
        events = sequence(key, target)
        require(c.sizeof(probe.Input) == (40 if c.sizeof(probe.HANDLE) == 8 else 28), "incorrect INPUT ABI")
        keys = {0x10, 0x11, 0x12, 0x5B, 0x5C, *(vk for vk, _, _ in events if vk)}
        require(not any(self.api.GetAsyncKeyState(vk) & 0x8000 for vk in keys), "key or modifier already held")
        count = self.emit(events)
        if 0 < count < len(events) and (releases := missing_releases(events[:count])):
            require(self.emit(releases) == len(releases), "partial input; release failed")
        require(count == len(events), "incomplete input; will not retry")

    def tab_to(self, target, dialog):
        def mounted():
            state = self.state()
            nodes = state["all" if dialog is None else "inside"]
            found = studio.matches(nodes, target)
            return state if surface(state, dialog) and len(found) == 1 and found[0]["enabled"] else None

        state = self.wait(target[1], mounted)
        for _ in range(64):
            if scoped_focus(state, target, dialog):
                return
            previous = {n["id"] for n in state["all"] if n["focused"]}
            self.send("tab", dialog=dialog)

            def advanced():
                current = self.state()
                return current if any(n["focused"] and n["id"] not in previous for n in current["all"]) else None

            state = self.wait("Tab focus to advance", advanced)
        raise RuntimeError("Tab did not reach " + target[1])

    def shortcut(self, key):
        if key == "albums":
            self.wait("accessible Dashboard", lambda: studio.present(self.state()["all"], studio.DASHBOARD), seconds=25)
        self.send(key)

    def default_cancel(self, dialog):
        # Observe the real modal's initial settled focus before sending any
        # Tab or Enter. Reaching Cancel by Tab is not default-focus evidence.
        require(dialog in DIALOG_BUTTONS, "unknown first-sync review")
        self.wait("review initially focused Cancel",
                  lambda: default_cancel_ready(self.state(), dialog))

    def press_button(self, label, dialog=None):
        self.tab_to((BUTTON, label), dialog)
        self.send("enter", label, dialog)

    def fill(self, label):
        self.tab_to((EDIT, label), None)
        self.send("fill", label)

    def gone(self, dialog):
        require(dialog in DIALOGS, "unknown fixture dialog")
        self.wait("dialog dismissal", lambda: surface(self.state(), None))

    def show(self, text, dialog=None):
        require(text in RECEIPTS and RECEIPTS[text] == dialog, "unexpected synthetic receipt")
        def visible():
            state = self.state()
            return surface(state, dialog) and any(n["name"] == text and n["visible"]
                for n in state["all" if dialog is None else "inside"])
        self.wait(text, visible)


def cargo_artifact(path, target):
    binary = Path(path).resolve(strict=True)
    fingerprint = re.fullmatch(r"ui-([0-9a-f]{16})\.exe", binary.name)
    require(binary.is_file() and fingerprint, "not a Cargo Studio UI test executable")
    debug = target.resolve() / "debug"
    # Cargo reports the exact artifact. Validate the conventional debug/deps
    # layout and stable Cargo's fingerprinted build/<crate>/<hash>/out layout.
    require(binary in {debug / "deps" / binary.name,
                       debug / "build/w2g-studio" / fingerprint[1] / "out" / binary.name},
            "not a Cargo Studio UI test executable in the expected target directory")
    return binary


def verify_fixture_test(binary, env):
    # Enumeration cannot run the native test, and uses the same disposable
    # environment without the native opt-in used by run_fixture.
    result = subprocess.run([binary, "--ignored", "--exact", "--list", journey.TEST],
                            cwd=env["HOME"], env=env, stdin=subprocess.DEVNULL, capture_output=True,
                            encoding="utf-8", creationflags=subprocess.CREATE_NO_WINDOW, timeout=15, check=False)
    require(result.returncode == 0
            and result.stdout.splitlines() == [f"{journey.TEST}: test", "", "1 test, 0 benchmarks"],
            "Cargo executable does not expose the exact ignored first-sync fixture")


def main():
    require(sys.platform == "win32" and os.environ.get("GITHUB_ACTIONS") == "true"
            and os.environ.get("RUNNER_ENVIRONMENT") == "github-hosted" and os.environ.get("RUNNER_OS") == "Windows"
            and os.environ.get("GITHUB_REPOSITORY", "").lower() == "danhuupham/weibo2gphotos",
            "refusing first-sync input outside the repository's disposable hosted Windows desktop")
    require(len(sys.argv) == 2, "expected one Cargo-reported libtest executable")
    binary = cargo_artifact(sys.argv[1], Path(__file__).resolve().parents[2] / "target")
    with tempfile.TemporaryDirectory(prefix="w2g-native-first-sync-") as temp:
        home = Path(temp).resolve()
        env = studio.uia.fixture_environment(home)
        verify_fixture_test(binary, env)
        journey.run_fixture(binary, env, lambda app: Windows(app, home, env))


if __name__ == "__main__":
    main()
