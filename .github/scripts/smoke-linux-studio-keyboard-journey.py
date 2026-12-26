#!/usr/bin/env python3
"""Exercise native keyboard browsing and menu accessibility in the offline Studio demo."""

import hashlib
import importlib
import os
import signal
import sqlite3
import subprocess
import sys
import time
from contextlib import closing
from pathlib import Path
from typing import NamedTuple

import gi

gi.require_version("Atspi", "2.0")
Atspi = importlib.import_module("gi.repository.Atspi")
GLib = importlib.import_module("gi.repository.GLib")

ALBUM = "Bờ biển"
FIRST_ROSTER_ITEM = "Alpine light · 1 Weibo source"
SECOND_ROSTER_ITEM = ALBUM + " · 1 Weibo source"
TITLE = "Weibo2GPhotos Studio · Offline demo · Errors"
BUTTON = Atspi.Role.PUSH_BUTTON
DIALOG = (Atspi.Role.DIALOG, "Photo preview")
ERRORS = {
    "HTTP 503 · sample service temporarily unavailable",
    "Stopped while preparing a batch",
    "Connection timed out while fetching a sample post",
}


def command(*args):
    return subprocess.run(args, stdout=subprocess.PIPE, stderr=subprocess.DEVNULL,
                          check=True, timeout=5, encoding="utf-8").stdout


def wait(description, probe, children, seconds=10):
    deadline = time.monotonic() + seconds
    while time.monotonic() < deadline:
        if any(child.poll() is not None for child in children):
            raise RuntimeError(f"process exited before {description}")
        try:
            if result := probe():
                return result
        except (GLib.Error, subprocess.SubprocessError):
            # A frame may retire an accessible node, or a window may still be mapping.
            pass
        time.sleep(0.1)
    raise RuntimeError(f"did not observe {description}")


def enable_accessibility():
    status = ("gdbus", "call", "--session", "--dest", "org.a11y.Bus",
              "--object-path", "/org/a11y/bus")
    command(*status, "--method", "org.freedesktop.DBus.Properties.Set",
            "org.a11y.Status", "IsEnabled", "<true>")
    if command(*status, "--method", "org.freedesktop.DBus.Properties.Get",
               "org.a11y.Status", "IsEnabled").strip() != "(<true>,)":
        raise RuntimeError("could not enable AT-SPI on the private bus")
    Atspi.init()
    Atspi.set_timeout(1500, 3000)


def mapped_window(pid, title=TITLE):
    ids = command("xdotool", "search", "--all", "--onlyvisible", "--pid",
                  str(pid), "--name", "^Weibo2GPhotos Studio").split()
    if len(ids) != 1:
        return None
    xid = int(ids[0])
    for line in command("wmctrl", "-u", "-lp").splitlines():
        fields = line.split(maxsplit=4)
        if (len(fields) == 5 and int(fields[0], 16) == xid
                and fields[2] == str(pid) and fields[4] == title):
            return xid
    return None


def invoke_menu_click(action):
    # AccessKit returns the same action name through both AT-SPI APIs; this
    # fixture uses the C locale. The Python get_action_name binding is deprecated.
    if (action is None or action.get_n_actions() != 1
            or action.get_localized_name(0) != "click" or not action.do_action(0)):
        raise RuntimeError("Studio menu trigger has no working accessible Click")


class Focus(NamedTuple):
    label: tuple
    path: tuple


class Snapshot(NamedTuple):
    focus: Focus | None
    labels: set
    dialog_names: set
    selected_menu_items: set
    list_rows: dict
    studio_menu_trigger: Atspi.Accessible | None

    @property
    def names(self):
        return {name for _, name in self.labels}


def roster_cursor(state, expected):
    # Kit List owns the focused node; an individual ListItem is selected but
    # is no longer an independently tabbable toggle. Check the exact roster
    # ancestry and sole selected item before delivering the next input.
    rosters = [path for path, rows in state.list_rows.items()
               if sum(name == FIRST_ROSTER_ITEM for name, _ in rows) == 1
               and sum(name == SECOND_ROSTER_ITEM for name, _ in rows) == 1]
    return (len(rosters) == 1 and state.focus is not None
            and state.focus.label[0] == Atspi.Role.LIST and state.focus.path == rosters[0]
            and [name for name, selected in state.list_rows[rosters[0]] if selected] == [expected])


class Journey:
    def __init__(self, app, window, wm):
        self.app = app
        self.window = window
        self.children = (app, wm)

    def state(self):
        desktop = Atspi.get_desktop(0)
        if desktop is None:
            return None
        desktop.clear_cache()
        matches = [child for i in range(desktop.get_child_count())
                   if (child := desktop.get_child_at_index(i)) is not None
                   and child.get_process_id() == self.app.pid]
        if len(matches) != 1:
            return None
        focused = []
        labels = set()
        dialog_names = set()
        selected_menu_items = set()
        list_rows = {}
        studio_menu_trigger = None
        stack = [(matches[0], (), False, None)]
        while stack:
            node, path, in_dialog, list_path = stack.pop()
            states = node.get_state_set()
            if states.contains(Atspi.StateType.DEFUNCT):
                continue
            label = (node.get_role(), node.get_name() or "")
            labels.add(label)
            if label == (BUTTON, "Studio menu"):
                if studio_menu_trigger is not None:
                    raise RuntimeError("expected one Studio menu trigger")
                studio_menu_trigger = node
            if label[0] == Atspi.Role.MENU_ITEM and states.contains(Atspi.StateType.SELECTED):
                selected_menu_items.add(label[1])
            if label[0] == Atspi.Role.LIST:
                list_path = path
                list_rows[path] = []
            elif label[0] == Atspi.Role.LIST_ITEM and list_path is not None:
                list_rows[list_path].append((label[1], states.contains(Atspi.StateType.SELECTED)))
            in_dialog = in_dialog or label == DIALOG
            if in_dialog:
                dialog_names.add(label[1])
            if states.contains(Atspi.StateType.FOCUSED):
                focused.append(Focus(label, path))
            for i in range(node.get_child_count()):
                if child := node.get_child_at_index(i):
                    stack.append((child, (*path, i), in_dialog, list_path))
        if len(focused) > 1:
            return None
        return Snapshot(focused[0] if focused else None, labels, dialog_names,
                        selected_menu_items, list_rows, studio_menu_trigger)

    def observe(self, description, predicate):
        def probe():
            state = self.state()
            return state if state and predicate(state) else None

        return wait(description, probe, self.children)

    def keys(self, *keys):
        if int(command("xdotool", "getactivewindow")) != self.window:
            raise RuntimeError("demo is not the foreground X11 window")
        command("xdotool", "key", "--clearmodifiers", *keys)

    def tab_to(self, description, match):
        state = self.observe(description + " to mount",
                             lambda s: any(match(label) for label in s.labels))
        for _ in range(96):
            if state.focus and match(state.focus.label):
                return state.focus.label
            previous = state.focus
            self.keys("Tab")
            state = self.observe("keyboard focus to advance",
                                 lambda s: s.focus is not None and s.focus != previous)
        raise RuntimeError("Tab did not reach " + description)

    def inspect_activity(self):
        self.keys("alt+4")
        opener = (BUTTON, "Activity")
        dialog = (Atspi.Role.DIALOG, "Activity")
        self.observe("Photos gallery", lambda s: (Atspi.Role.LANDMARK, "Photo results") in s.labels)
        self.tab_to("Activity toolbar button", lambda label: label == opener)
        for dismiss in ("Escape", "ctrl+j"):
            self.keys("Return")
            self.observe("Activity panel to open", lambda s: dialog in s.labels)
            self.keys(dismiss)
            self.observe("Activity dismissed and its button refocused", lambda s: (
                dialog not in s.labels and s.focus is not None and s.focus.label == opener
            ))

    def inspect_album_photo(self):
        self.keys("alt+5")
        self.observe("initial album heading",
                     lambda s: (Atspi.Role.HEADING, "Alpine light") in s.labels)
        self.tab_to("saved album roster", lambda label: label[0] == Atspi.Role.LIST)
        self.observe("exact roster with the initial album highlighted", lambda s: (
            roster_cursor(s, FIRST_ROSTER_ITEM) and (Atspi.Role.HEADING, "Alpine light") in s.labels
        ))
        self.keys("Down")
        self.observe("second album highlighted without switching the active profile", lambda s: (
            roster_cursor(s, SECOND_ROSTER_ITEM)
            and (Atspi.Role.HEADING, "Alpine light") in s.labels
            and (Atspi.Role.HEADING, ALBUM) not in s.labels
        ))
        self.keys("Return")
        self.observe("selected Bờ biển heading",
                     lambda s: (Atspi.Role.HEADING, ALBUM) in s.labels)
        self.tab_to("View Photos", lambda label: label == (BUTTON, "View Photos"))
        self.keys("Return")

        def inspect(label):
            return label[0] == BUTTON and label[1].startswith("Inspect ")

        def scoped(label):
            return inspect(label) and label[1].endswith(" " + ALBUM)

        self.observe("photo results scoped to Bờ biển", lambda s: (
            "Photo results" in s.names
            and any(scoped(label) for label in s.labels)
            and all(scoped(label) for label in s.labels if inspect(label))
        ))
        opener = self.tab_to("photo Inspect button", scoped)
        filename = opener[1].removeprefix("Inspect ").removesuffix(" " + ALBUM)
        pid = filename.rsplit(".", 1)[0]
        self.keys("Return")
        self.observe("photo preview with the selected local record", lambda s: (
            DIALOG in s.labels and filename in s.dialog_names
            and "Copy PID: " + pid in s.dialog_names
        ))
        self.keys("Escape")
        self.observe("photo preview dismissed and exact Inspect focus restored",
                     lambda s: DIALOG not in s.labels and s.focus is not None
                     and s.focus.label == opener)

    def inspect_history(self):
        self.keys("alt+3")
        show = (BUTTON, "Show error details")
        hide = (BUTTON, "Hide error details")
        self.observe("run history with hidden synthetic errors", lambda s: (
            "Run history" in s.names and show in s.labels and not (ERRORS & s.names)
        ))
        self.tab_to("Show error details", lambda label: label == show)
        self.keys("Return")
        self.observe("one synthetic diagnostic disclosed with focus on Hide",
                     lambda s: len(ERRORS & s.names) == 1 and s.focus is not None
                     and s.focus.label == hide)
        self.keys("Return")
        self.observe("diagnostic hidden and focus returned to Show",
                     lambda s: not (ERRORS & s.names) and s.focus is not None
                     and s.focus.label == show)

    def inspect_studio_menu(self):
        # Use the same owned demo at Studio's real minimum client size.
        command("wmctrl", "-i", "-r", str(self.window), "-e", "0,-1,-1,960,560")

        def compact():
            geometry = command("xdotool", "getwindowgeometry", "--shell", str(self.window))
            return {"WIDTH=960", "HEIGHT=560"} <= set(geometry.splitlines())

        wait("compact Studio client", compact, self.children)
        opener = (BUTTON, "Studio menu")
        menu = (Atspi.Role.MENU, "Studio menu")
        commands = {
            "Dashboard", "Issues", "History", "Photos", "Albums", "Settings",
            "Refresh Studio", "Activity", "Quick launcher",
        }

        def observe_menu():
            return self.observe("named Studio menu and its commands", lambda s: (
                menu in s.labels
                and {name for role, name in s.labels if role == Atspi.Role.MENU_ITEM} == commands
            ))

        def open_menu():
            self.keys("Return")
            return observe_menu()

        def choose(name, state):
            for _ in range(len(commands)):
                if state.selected_menu_items == {name}:
                    break
                previous = state.selected_menu_items
                self.keys("Down")
                state = self.observe("menu selection to move", lambda s: (
                    menu in s.labels and len(s.selected_menu_items) == 1
                    and s.selected_menu_items != previous
                ))
            if state.selected_menu_items != {name}:
                raise RuntimeError(f"did not select Studio menu command {name}")
            self.keys("Return")

        self.tab_to("Studio menu toolbar button", lambda label: label == opener)
        open_menu()
        self.keys("alt+4", "ctrl+k", "ctrl+j", "Tab")
        self.observe("menu retains History after outer shortcuts", lambda s: (
            menu in s.labels and "Run history" in s.names
            and s.focus is not None and s.focus.label == menu
        ))
        self.keys("Escape")
        self.observe("Studio menu dismissed and its trigger refocused", lambda s: (
            menu not in s.labels and s.focus is not None and s.focus.label == opener
        ))
        choose("Photos", open_menu())
        self.observe("Photos reached through Studio menu", lambda s: (
            menu not in s.labels and (Atspi.Role.LANDMARK, "Photo results") in s.labels
        ))
        self.tab_to("Studio menu in Photos", lambda label: label == opener)
        choose("Activity", open_menu())
        activity = (Atspi.Role.DIALOG, "Activity")
        self.observe("Activity reached through Studio menu", lambda s: (
            menu not in s.labels and activity in s.labels
        ))
        self.keys("Escape")
        state = self.observe("Activity returned to Studio menu trigger", lambda s: (
            activity not in s.labels and s.focus is not None and s.focus.label == opener
        ))

        # Exercise the screen reader's action, not merely keyboard focus or an
        # advertised interface. The synthetic accessible click must open Kit's menu.
        action = state.studio_menu_trigger.get_action_iface() if state.studio_menu_trigger else None
        invoke_menu_click(action)
        observe_menu()
        self.keys("Escape")
        self.observe("accessible menu activation dismissed", lambda s: (
            menu not in s.labels and s.focus is not None and s.focus.label == opener
        ))


def library_snapshot():
    paths = list(Path(os.environ["TMPDIR"]).glob("w2g-demo-*/demo.sqlite3"))
    if len(paths) != 1:
        raise RuntimeError("expected one disposable demo library")
    db = paths[0]
    digest = hashlib.sha256()
    with closing(sqlite3.connect(db.as_uri() + "?mode=ro", uri=True)) as conn:
        conn.execute("BEGIN")
        counts = conn.execute(
            "SELECT (SELECT count(*) FROM albums), (SELECT count(*) FROM photos), "
            "(SELECT count(*) FROM sync_runs)"
        ).fetchone()
        if counts != (8, 400, 18):
            raise RuntimeError("expected the populated Errors demo")
        # SQLite's SQL dump omits the schema gate's user_version.
        digest.update(f"user_version={conn.execute('PRAGMA user_version').fetchone()[0]}\n".encode("ascii"))
        for line in conn.iterdump():
            digest.update((line + "\n").encode("utf-8"))
    return db, digest.digest(), (db.parent / "config.toml").read_bytes()


def stop(child):
    if child is not None and child.poll() is None:
        child.kill()
        child.wait(timeout=5)


def interrupted(_signum, _frame):
    raise RuntimeError("keyboard journey timed out")


def main():
    enable_accessibility()
    signal.signal(signal.SIGTERM, interrupted)
    wm = app = None
    try:
        wm = subprocess.Popen(["openbox", "--sm-disable"],
                              stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
        wait("Openbox readiness", lambda: "Name: Openbox" in command("wmctrl", "-m"), (wm,))
        app = subprocess.Popen([sys.argv[1], "errors", "--size", "1440x900"],
                               stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
        window = wait("managed demo window", lambda: mapped_window(app.pid), (app, wm), 45)
        command("xdotool", "windowactivate", "--sync", str(window))
        before = library_snapshot()
        journey = Journey(app, window, wm)
        journey.inspect_activity()
        journey.inspect_album_photo()
        journey.inspect_history()
        journey.inspect_studio_menu()
        if library_snapshot() != before:
            raise RuntimeError("read-only keyboard journey changed demo library or config")
        journey.keys("alt+F4")
        if app.wait(timeout=10) != 0 or before[0].parent.exists():
            raise RuntimeError("demo did not exit and remove its temporary library")
        print("Native X11 keyboard journey passed: Activity focus return, scoped album/photos, preview focus return, "
              "History error disclosure, compact Studio menu actions, unchanged fixture and orderly exit.")
    finally:
        stop(app)
        stop(wm)


if __name__ == "__main__":
    try:
        main()
    except (RuntimeError, OSError, ValueError, sqlite3.Error, subprocess.SubprocessError,
            GLib.Error) as error:
        raise SystemExit(f"Native keyboard journey: {error}") from None
