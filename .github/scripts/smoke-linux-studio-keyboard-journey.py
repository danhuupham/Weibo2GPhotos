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

ALBUM = "Bảo Lam"
FIRST_ROSTER_ITEM = "Aster Vale · 1 Weibo source"
SECOND_ROSTER_ITEM = ALBUM + " · 1 Weibo source · Needs cover"
TITLE = "Weibo2GPhotos Studio · Offline demo · Errors"
BUTTON = Atspi.Role.PUSH_BUTTON
DIALOG = (Atspi.Role.DIALOG, "Photo preview")
ERRORS = {
    "HTTP 503 · sample service temporarily unavailable",
    "Stopped while preparing a batch",
    "Connection timed out while fetching a sample post",
}


def command(*args, data=None):
    # xclip's writer forks; do not leave its inherited output pipe open.
    return subprocess.run(args, input=data, stdout=subprocess.PIPE if data is None else subprocess.DEVNULL,
                          stderr=subprocess.DEVNULL, check=True, timeout=5, encoding="utf-8").stdout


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


class Focus(NamedTuple):
    label: tuple
    path: tuple
    in_dialog: bool = False


class Snapshot(NamedTuple):
    focus: Focus | None
    labels: set
    dialog_labels: set
    list_rows: dict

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


def photo_preview_ready(state, filename, *, disclosed=False):
    required = {
        DIALOG, (Atspi.Role.HEADING, ALBUM), (BUTTON, "View album"),
        (Atspi.Role.LABEL, filename), (BUTTON, "Technical details"),
    }
    if not filename or not required <= state.dialog_labels:
        return False
    technical_copies = {name for role, name in state.dialog_labels if role == BUTTON
                        and name.startswith(("Copy PID: ", "Copy Post ID: ", "Copy Media key: "))}
    if not disclosed:
        return not technical_copies
    pid = filename.rsplit(".", 1)[0]
    return {name for name in technical_copies if name.startswith("Copy PID: ")} == {"Copy PID: " + pid}


class Journey:
    def __init__(self, app, window, wm):
        self.app = app
        self.window = window
        self.children = (app, wm)

    def state(self, *, inspect_descriptions=None, tree_items=None):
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
        dialog_labels = set()
        list_rows = {}
        stack = [(matches[0], (), False, None)]
        while stack:
            node, path, in_dialog, list_path = stack.pop()
            states = node.get_state_set()
            if states.contains(Atspi.StateType.DEFUNCT):
                continue
            label = (node.get_role(), node.get_name() or "")
            labels.add(label)
            if tree_items is not None and label[0] == Atspi.Role.TREE_ITEM:
                tree_items[path] = label[1]
            if inspect_descriptions is not None and label[0] == BUTTON and label[1].startswith("Inspect "):
                inspect_descriptions[label[1]] = node.get_description() or ""
            if label[0] == Atspi.Role.LIST:
                list_path = path
                list_rows[path] = []
            elif label[0] == Atspi.Role.LIST_ITEM and list_path is not None:
                list_rows[list_path].append((label[1], states.contains(Atspi.StateType.SELECTED)))
            in_dialog = in_dialog or label == DIALOG
            if in_dialog:
                dialog_labels.add(label)
            if states.contains(Atspi.StateType.FOCUSED):
                focused.append(Focus(label, path, in_dialog))
            for i in range(node.get_child_count()):
                if child := node.get_child_at_index(i):
                    stack.append((child, (*path, i), in_dialog, list_path))
        if len(focused) > 1:
            return None
        return Snapshot(focused[0] if focused else None, labels, dialog_labels, list_rows)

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
        self.keys("alt+2")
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
        self.keys("alt+3")
        self.observe("initial album heading",
                     lambda s: (Atspi.Role.HEADING, "Aster Vale") in s.labels)
        self.tab_to("saved album roster", lambda label: label[0] == Atspi.Role.LIST)
        self.observe("exact roster with the initial album highlighted", lambda s: (
            roster_cursor(s, FIRST_ROSTER_ITEM) and (Atspi.Role.HEADING, "Aster Vale") in s.labels
        ))
        self.keys("Down")
        self.observe("second album highlighted without switching the active profile", lambda s: (
            roster_cursor(s, SECOND_ROSTER_ITEM)
            and (Atspi.Role.HEADING, "Aster Vale") in s.labels
            and (Atspi.Role.HEADING, ALBUM) not in s.labels
        ))
        self.keys("Return")
        self.observe("selected Bảo Lam heading",
                     lambda s: (Atspi.Role.HEADING, ALBUM) in s.labels)
        self.tab_to("View Photos", lambda label: label == (BUTTON, "View Photos"))
        self.keys("Return")

        def inspect(label):
            return label[0] == BUTTON and label[1].startswith("Inspect ")

        def scoped(label):
            return inspect(label) and label[1].endswith(" " + ALBUM)

        self.observe("photo results scoped to Bảo Lam", lambda s: (
            "Photo results" in s.names
            and any(scoped(label) for label in s.labels)
            and all(scoped(label) for label in s.labels if inspect(label))
        ))
        opener = self.tab_to("photo Inspect button", scoped)
        self.inspect_photo_preview(opener)

    def inspect_photo_preview(self, opener):
        filename = opener[1].removeprefix("Inspect ").removesuffix(" " + ALBUM)
        pid = filename.rsplit(".", 1)[0]
        technical = (BUTTON, "Technical details")
        copy_pid = (BUTTON, "Copy PID: " + pid)

        def collapsed(state):
            return photo_preview_ready(state, filename)

        def focused(state, target, *, disclosed):
            return (photo_preview_ready(state, filename, disclosed=disclosed)
                    and state.focus is not None and state.focus.in_dialog and state.focus.label == target)

        self.keys("Return")
        self.observe("selected album and filename with hidden technical details", collapsed)
        self.tab_to("Technical details", lambda label: label == technical)
        self.observe("focused disclosure in the selected photo preview",
                     lambda s: focused(s, technical, disclosed=False))
        self.keys("Return")
        self.observe("disclosed exact selected PID", lambda s: focused(s, technical, disclosed=True))
        self.tab_to("Copy selected PID", lambda label: label == copy_pid)

        # The fixture owns an isolated X11 clipboard. Prime a distinct value so
        # the actual keyboard Copy must replace it with the selected photo's PID.
        clipboard = ("xclip", "-selection", "clipboard")
        sentinel = "before copying fixture PID"
        command(*clipboard, "-in", data=sentinel)
        wait("isolated clipboard sentinel", lambda: command(*clipboard, "-out") == sentinel, self.children)
        self.observe("exact Copy PID focus inside the selected photo preview",
                     lambda s: focused(s, copy_pid, disclosed=True))
        self.keys("Return")
        wait("exact selected PID copied to clipboard", lambda: command(*clipboard, "-out") == pid, self.children)
        self.observe("selected preview retained its Copy PID focus",
                     lambda s: focused(s, copy_pid, disclosed=True))

        def dismiss():
            self.keys("Escape")
            self.observe("photo preview dismissed and exact Inspect focus restored",
                         lambda s: DIALOG not in s.labels and s.focus is not None and s.focus.label == opener)

        dismiss()
        self.keys("Return")
        self.observe("new preview session defaults to hidden technical details", collapsed)
        dismiss()

    def inspect_history(self):
        self.keys("alt+5")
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
        if library_snapshot() != before:
            raise RuntimeError("read-only keyboard journey changed demo library or config")
        journey.keys("alt+F4")
        if app.wait(timeout=10) != 0 or before[0].parent.exists():
            raise RuntimeError("demo did not exit and remove its temporary library")
        print("Native X11 keyboard journey passed: Activity focus return, scoped album/photos, preview focus return, "
              "History error disclosure, unchanged fixture and orderly exit.")
    finally:
        stop(app)
        stop(wm)


if __name__ == "__main__":
    try:
        main()
    except (RuntimeError, OSError, ValueError, sqlite3.Error, subprocess.SubprocessError,
            GLib.Error) as error:
        raise SystemExit(f"Native keyboard journey: {error}") from None
