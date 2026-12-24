#!/usr/bin/env python3
"""Stand-ins for Studio's external HWND/semantic focus guard; never send native input."""

import importlib.util
from pathlib import Path
import sqlite3
import tempfile
import unittest
from contextlib import closing


def load(name, filename):
    spec = importlib.util.spec_from_file_location(name, Path(__file__).with_name(filename))
    module = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(module)
    return module


smoke = load("studio_smoke", "smoke-windows-studio.py")
base = load("desktop_guard", "test-windows-desktop-guard.py")


class Desktop(base.Desktop):
    def __init__(self):
        super().__init__()
        self.active_window = 123
        self.gui_focus = 123
        self.gui_flags = 0
        self.title = smoke.TITLE
        self.title_reads = 0

    def GetWindowTextW(self, hwnd, title, size):
        self.title_reads += 1
        title.value = self.title
        return len(self.title)

    def GetGUIThreadInfo(self, thread, info):
        info._obj.active = self.active_window
        info._obj.focus = self.gui_focus
        info._obj.flags = self.gui_flags
        return True


def node(target, focus=False, visible=True, enabled=True):
    kind, name = target
    return dict(kind=kind, name=name, visible=visible, enabled=enabled,
                focused=focus, id=str(target))


def state(*nodes, inside=()):
    return {"all": list(nodes), "inside": list(inside)}


def review():
    cancel, commit = node(smoke.CANCEL, True), node(smoke.COMMIT)
    return state(node(smoke.REVIEW), cancel, commit, inside=(cancel, commit))


class GuardTests(unittest.TestCase):
    def rejected(self, api, key, view, target=None):
        with self.assertRaises(RuntimeError):
            smoke.send_key(api, 123, 456, key, view, target)
        self.assertEqual(api.sent, [])

    def test_only_fixed_pairs_and_exact_intended_focus(self):
        api = Desktop()
        for key, view, target in (
                ("albums", state(), None), ("tab", state(), None),
                ("enter", state(node(smoke.PROFILE, True)), smoke.PROFILE),
                ("enter", state(node(smoke.OPENER, True)), smoke.OPENER),
                ("escape", review(), None), ("enter", review(), smoke.CANCEL)):
            smoke.send_key(api, 123, 456, key, view, target)
            vk = smoke.KEYS[key]
            self.assertEqual(api.sent[-1], [(1, vk, 0, 0), (1, vk, 2, 0)])
        self.assertEqual(len(api.sent), 6)

    def test_wrong_or_ambiguous_semantic_focus_cannot_activate(self):
        for view, target in (
                (state(node(smoke.OPENER)), smoke.OPENER),
                (state(node(smoke.OPENER, True, visible=False)), smoke.OPENER),
                (state(node(smoke.OPENER, True, enabled=False)), smoke.OPENER),
                (state(node(smoke.OPENER, True), node(smoke.OPENER)), smoke.OPENER),
                (state(node(smoke.OPENER, True), node(smoke.COMMIT, True)), smoke.OPENER),
                (state(node(smoke.COMMIT, True)), smoke.COMMIT),
                (state(node(smoke.CANCEL, True), node(smoke.REVIEW)), smoke.CANCEL),
                (state(node(smoke.OPENER, True), node(smoke.REVIEW)), smoke.OPENER)):
            self.rejected(Desktop(), "enter", view, target)
        mismatch = review()
        mismatch["inside"][0] = dict(mismatch["inside"][0], id="another-cancel")
        self.rejected(Desktop(), "enter", mismatch, smoke.CANCEL)
        for key in ("tab", "albums"):
            self.rejected(Desktop(), key, review())
        self.rejected(Desktop(), "escape", state(node(smoke.CANCEL, True)))
        self.rejected(Desktop(), "delete", state())

    def test_wrong_native_owner_focus_menu_or_desktop_prevents_input(self):
        view = state(node(smoke.OPENER, True))
        for field, value in (("owner", 999), ("title", "Another window"), ("foreground", 999),
                             ("gui_focus", 999), ("active_window", 999), ("gui_flags", 4),
                             ("active", False), ("thread_active", False), ("modifier", True),
                             ("foreground_sequence", [123, 999])):
            api = Desktop()
            setattr(api, field, value)
            self.rejected(api, "enter", view, smoke.OPENER)
            if field == "owner":
                self.assertEqual(api.title_reads, 0)

    def test_partial_pair_is_not_retried(self):
        api = Desktop()
        api.inserted = 1
        with self.assertRaises(RuntimeError):
            smoke.send_key(api, 123, 456, "tab", state())
        self.assertEqual(len(api.sent), 1)

    def test_snapshot_is_readonly_and_detects_mutation(self):
        with tempfile.TemporaryDirectory() as directory:
            home = Path(directory)
            fixture = home / "w2g-demo-fixture"
            fixture.mkdir()
            (fixture / "config.toml").write_text("synthetic")
            db = fixture / "demo.sqlite3"
            with closing(sqlite3.connect(db)) as conn, conn:
                conn.executescript("CREATE TABLE albums(name TEXT, configured INT); CREATE TABLE photos(id INT);")
                conn.executemany("INSERT INTO albums VALUES (?, 1)",
                                 [(smoke.ALBUM,)] + [(f"album{i}",) for i in range(19)])
                conn.executemany("INSERT INTO photos VALUES (?)", [(i,) for i in range(500)])
            before = smoke.snapshot(home)
            self.assertEqual(smoke.snapshot(home), before)
            with closing(sqlite3.connect(db)) as conn, conn:
                conn.execute("PRAGMA user_version = 1")
            self.assertNotEqual(smoke.snapshot(home), before)
            with closing(sqlite3.connect(db)) as conn, conn:
                conn.execute("PRAGMA user_version = 0")
            self.assertEqual(smoke.snapshot(home), before)
            with closing(sqlite3.connect(db)) as conn, conn:
                conn.execute("UPDATE photos SET id=999 WHERE id=0")
            self.assertNotEqual(smoke.snapshot(home), before)


if __name__ == "__main__":
    unittest.main(verbosity=1)
