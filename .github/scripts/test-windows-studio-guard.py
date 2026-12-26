#!/usr/bin/env python3
"""Stand-ins for Studio's external HWND/semantic focus guard; never send native input."""

from fnmatch import fnmatchcase
import importlib.util
from itertools import cycle
from pathlib import Path
import sqlite3
import subprocess
import tempfile
import unittest
from contextlib import closing
from types import SimpleNamespace
from unittest.mock import Mock, patch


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

    def GetDpiForWindow(self, hwnd):
        return 96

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
    detail = node((50020, smoke.REVIEW_DETAIL))
    return state(node(smoke.REVIEW), cancel, commit, detail, inside=(cancel, commit, detail))


class GuardTests(unittest.TestCase):
    def rejected(self, api, key, view, target=None):
        with self.assertRaises(RuntimeError):
            smoke.send_key(api, 123, 456, key, view, target)
        self.assertEqual(api.sent, [])

    def test_only_fixed_pairs_and_exact_intended_focus(self):
        api = Desktop()
        for key, view, target in (
                ("tab", state(), None),
                ("right", state(node(smoke.COVER, True), node(smoke.PROFILE)), smoke.COVER),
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
        for key in ("tab", "right", "alt-4", "alt-5"):
            self.rejected(Desktop(), key, review())
        for view, target in (
                (state(node(smoke.COVER), node(smoke.PROFILE)), smoke.COVER),
                (state(node(smoke.COVER, True)), smoke.COVER),
                (state(node(smoke.COVER, True), node(smoke.PROFILE)), smoke.PROFILE),
                (state(node(smoke.COVER, True), node(smoke.PROFILE)), None)):
            self.rejected(Desktop(), "right", view, target)
        self.rejected(Desktop(), "escape", state(node(smoke.CANCEL, True)))
        self.rejected(Desktop(), "delete", state())

    def test_launcher_journey_sends_only_fixed_guarded_inputs(self):
        button, photos = node(smoke.LAUNCHER_BUTTON, True), node(smoke.PHOTOS_PANE)
        edit = node(smoke.SEARCH, True)
        launcher = state(node(smoke.LAUNCHER_DIALOG), edit, inside=(edit,))
        api = Desktop()
        for key, view, target in (("alt-4", state(node(smoke.DASHBOARD), button), None),
                                  ("enter", state(photos, button), smoke.LAUNCHER_BUTTON),
                                  ("escape", launcher, smoke.LAUNCHER_DIALOG),
                                  ("alt-5", state(photos, button), None)):
            is_chord = key in ("alt-4", "alt-5")
            api.inserted = 4 if is_chord else 2
            smoke.send_key(api, 123, 456, key, view, target)
            vk = smoke.KEYS[key]
            expected = [(1, vk, 0, 0), (1, vk, 2, 0)]
            if is_chord:
                expected = [(1, 0x12, 0, 0), *expected, (1, 0x12, 2, 0)]
            self.assertEqual(api.sent[-1], expected)
        self.assertEqual(len(api.sent), 4)

        for key, view, target in (
                ("alt-4", state(button), None),
                ("enter", state(button), smoke.LAUNCHER_BUTTON),
                ("enter", state(photos, button, button), smoke.LAUNCHER_BUTTON),
                ("enter", launcher, smoke.SEARCH),
                ("escape", state(node(smoke.LAUNCHER_DIALOG), edit), smoke.LAUNCHER_DIALOG),
                ("escape", state(node(smoke.LAUNCHER_DIALOG), edit, inside=(dict(edit, id="other"),)),
                 smoke.LAUNCHER_DIALOG),
                ("escape", launcher, None),
                ("alt-5", state(button, node((50024, "Photos"))), None),  # Sidebar is not the pane.
                ("alt-5", state(photos, dict(button, visible=False)), None),
                ("alt-5", state(photos, button, node(smoke.LAUNCHER_DIALOG)), None)):
            self.rejected(Desktop(), key, view, target)

        for field, value in (("owner", 999), ("modifier", True), ("gui_focus", 999)):
            api = Desktop()
            setattr(api, field, value)
            self.rejected(api, "alt-5", state(photos, button))

    def test_studio_menu_only_opens_and_dismisses_exact_scoped_controls(self):
        button, photos = node(smoke.STUDIO_MENU_BUTTON, True), node(smoke.PHOTOS_PANE)

        def menu_view():
            items = [node(item) for item in smoke.MENU_ITEMS]
            return state(photos, node(smoke.STUDIO_MENU_BUTTON), node(smoke.STUDIO_MENU, True),
                         *items, inside=items)

        api = Desktop()
        opened = menu_view()
        self.assertTrue(smoke.menu_ready(opened))
        smoke.send_key(api, 123, 456, "enter", state(photos, button), smoke.STUDIO_MENU_BUTTON)
        smoke.send_key(api, 123, 456, "escape", opened, smoke.STUDIO_MENU)
        self.assertEqual(api.sent, [[(1, 13, 0, 0), (1, 13, 2, 0)], [(1, 27, 0, 0), (1, 27, 2, 0)]])

        for view in (state(button), state(photos, button, button),
                     state(photos, dict(button, focused=False)),
                     state(photos, dict(button, enabled=False)),
                     state(photos, dict(button, visible=False)),
                     state(photos, button, node(smoke.STUDIO_MENU)),
                     state(photos, button, node(smoke.MENU_ITEMS[0]))):
            self.rejected(Desktop(), "enter", view, smoke.STUDIO_MENU_BUTTON)
        self.rejected(Desktop(), "enter", opened, smoke.MENU_ITEMS[0])
        self.rejected(Desktop(), "escape", opened, None)
        for key in ("tab", "right", "alt-4", "alt-5"):
            self.rejected(Desktop(), key, opened)
        for partial in (node((smoke.MENU_KIND, None), True),
                        node((smoke.MENU_KIND, "Unexpected"))):
            background = state(photos, node(smoke.DASHBOARD), node(smoke.LAUNCHER_BUTTON, True),
                               partial)
            for key in ("tab", "right", "alt-4", "alt-5"):
                self.rejected(Desktop(), key, background)
            self.rejected(Desktop(), "enter", state(photos, button, partial), smoke.STUDIO_MENU_BUTTON)
        for field, value in (("owner", 999), ("foreground", 999), ("gui_focus", 999)):
            api = Desktop()
            setattr(api, field, value)
            self.rejected(api, "enter", state(photos, button), smoke.STUDIO_MENU_BUTTON)
            self.rejected(api, "escape", opened, smoke.STUDIO_MENU)

        for change in (
                lambda view: view["inside"].pop(),
                lambda view: view["inside"].append(view["inside"][0]),
                lambda view: view["inside"].__setitem__(0, dict(view["inside"][0], id="other")),
                lambda view: view["inside"][0].update(enabled=False),
                lambda view: view["inside"][0].update(visible=False),
                lambda view: view["all"].append(node((smoke.MENU_KIND, "Unexpected"))),
                lambda view: view["all"].append(node((smoke.MENU_ITEM_KIND, "Unexpected"))),
                lambda view: view["all"].append(node(smoke.MENU_ITEMS[0], True)),
                lambda view: view["all"].append(node(smoke.LAUNCHER_DIALOG)),
                lambda view: view["all"].append(node(smoke.REVIEW))):
            malformed = menu_view()
            change(malformed)
            self.assertFalse(smoke.menu_ready(malformed))
            self.rejected(Desktop(), "escape", malformed, smoke.STUDIO_MENU)

    def test_menu_uia_protocol_requires_nine_owned_scoped_menu_items(self):
        self.assertEqual(len(smoke.UIA_NAMES), 18)
        menu_index = smoke.UIA_NAMES.index(smoke.STUDIO_MENU[1])
        records = [f"UIA_ROW|A|{menu_index}|50009|1|1|1|42:1"]
        for identity, (kind, label) in enumerate(smoke.MENU_ITEMS, 2):
            index = smoke.UIA_NAMES.index(label)
            records.extend(f"UIA_ROW|{scope}|{index}|{kind}|1|1|0|42:{identity}"
                           for scope in ("A", "D"))
        response = lambda rows: ("\n".join(rows + ["UIA_OK"]) + "\n").encode("utf-8")
        parsed = smoke.parse_uia_rows(response(records))
        self.assertTrue(smoke.menu_ready(parsed))
        self.assertFalse(smoke.menu_ready(smoke.parse_uia_rows(response(records[:-1]))))
        mismatch = records[:-1] + [records[-1].rsplit("|", 1)[0] + "|99:1"]
        self.assertFalse(smoke.menu_ready(smoke.parse_uia_rows(response(mismatch))))
        with self.assertRaises(RuntimeError):
            smoke.parse_uia_rows(response(records + ["UIA_ROW|D|-1|50011|1|1|0|99:2"]))
        partial = smoke.parse_uia_rows(response(["UIA_ROW|A|-1|50009|1|1|1|99:3"]))
        self.assertTrue(smoke.menu_present(partial["all"]))
        self.rejected(Desktop(), "tab", partial)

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

    def test_startup_waits_for_exact_owned_native_input_focus(self):
        api = Desktop()
        api.gui_focus = 0
        api.GetDpiForWindow = lambda _hwnd: 96
        api.GetWindowDpiAwarenessContext = lambda _hwnd: 4
        api.GetAwarenessFromDpiAwarenessContext = lambda _context: 2
        api.AreDpiAwarenessContextsEqual = lambda *_args: True

        def client_rect(_hwnd, rect):
            rect._obj.right, rect._obj.bottom = 960, 560
            return True

        api.GetClientRect = client_rect
        child = Mock(pid=456)
        child.poll.return_value = None
        journey = Mock()
        now = [100.]
        sleeps = []

        def settle_focus(seconds):
            sleeps.append(seconds)
            now[0] += seconds
            api.gui_focus = 123

        def finish_journey():
            api.gui_focus = 0
            with self.assertRaisesRegex(RuntimeError, "not the exact foreground input window"):
                smoke.send_key(api, 123, 456, "tab", state())
            child.poll.return_value = 0
            return "synthetic journey"

        journey.return_value.run.side_effect = finish_journey
        with patch.object(smoke.subprocess, "Popen", return_value=child) as launch, \
                patch.object(smoke.subprocess, "CREATE_NO_WINDOW", 0, create=True), \
                patch.object(smoke.uia, "fixture_environment", return_value={}), \
                patch.object(smoke.time, "monotonic", side_effect=lambda: now[0]), \
                patch.object(smoke.time, "sleep", side_effect=settle_focus):
            self.assertEqual(smoke.run_demo(Path("offline-fixture.exe"), api, journey, "w2g-test-"),
                             "synthetic journey")
        self.assertEqual(launch.call_count, 1)
        self.assertEqual(sleeps, [0.1])
        self.assertEqual(journey.call_args.args[:3], (api, child, 123))
        journey.return_value.run.assert_called_once_with()
        child.kill.assert_not_called()
        self.assertEqual(api.sent, [])

    def test_startup_refuses_unready_or_exited_owned_window_without_input(self):
        for field, value in (("owner", 999), ("title", "Another window"),
                             ("gui_focus", 0), ("active_window", 999), ("gui_flags", 4),
                             ("foreground", 999), ("foreground_race", None), ("exited", None)):
            with self.subTest(field=field):
                api = Desktop()
                child = Mock(pid=456)
                child.poll.return_value = 0 if field == "exited" else None
                if field == "foreground_race":
                    api.GetForegroundWindow = Mock(side_effect=cycle((123, 123, 999)))
                elif field != "exited":
                    setattr(api, field, value)
                journey = Mock()
                now = [100.]

                def sleep(seconds):
                    now[0] += seconds

                expected = ("exited before foreground input was ready" if field == "exited"
                            else "not ready before startup deadline")
                with patch.object(smoke.subprocess, "Popen", return_value=child), \
                        patch.object(smoke.subprocess, "CREATE_NO_WINDOW", 0, create=True), \
                        patch.object(smoke.uia, "fixture_environment", return_value={}), \
                        patch.object(smoke.time, "monotonic", side_effect=lambda: now[0]), \
                        patch.object(smoke.time, "sleep", side_effect=sleep):
                    with self.assertRaisesRegex(RuntimeError, expected):
                        smoke.run_demo(Path("offline-fixture.exe"), api, journey, "w2g-test-")
                journey.assert_not_called()
                self.assertEqual(api.sent, [])
                if field == "exited":
                    self.assertEqual(now[0], 100.)
                    child.kill.assert_not_called()
                else:
                    self.assertGreaterEqual(now[0], 135.)
                    self.assertLessEqual(now[0], 135.1)
                    child.kill.assert_called_once_with()
                    child.wait.assert_called_once_with(timeout=10)

    def test_preflight_path_filter_covers_studio_ui_changes(self):
        workflow = Path(__file__).resolve().parents[1] / "workflows/windows-desktop-preflight.yml"
        lines = workflow.read_text(encoding="utf-8").splitlines()
        def positive_paths(source):
            start = source.index("  pull_request:") + 1
            self.assertEqual(source[start], "    paths:")
            patterns = []
            for line in source[start + 1:]:
                if not line.startswith("      - "):
                    break
                # The workflow uses only literal positive paths or a terminal /**.
                # For this subset fnmatchcase has GitHub's exact/recursive semantics.
                self.assertRegex(line, r"^      - '[A-Za-z0-9._/-]+(?:/\*\*)?'$")
                patterns.append(line.split("'")[1])
            self.assertTrue(patterns)
            # Reject unsupported YAML rather than silently ignoring more path rules.
            self.assertEqual(source[start + 1 + len(patterns)], "  workflow_dispatch:")
            return patterns

        patterns = positive_paths(lines)
        boundary = lines.index("  workflow_dispatch:")
        hidden_exclusion = lines[:boundary] + [
            "      # still part of the YAML path list",
            "      - '!crates/weibo2gphotos/src/desktop/gpui_ui/**'",
        ] + lines[boundary:]
        with self.assertRaises(AssertionError):
            positive_paths(hidden_exclusion)
        for path, expected in (
                ("crates/weibo2gphotos/src/desktop/gpui_ui/mod.rs", True),
                ("crates/weibo2gphotos/src/desktop/gpui_ui/theme.rs", True),
                ("crates/weibo2gphotos/src/desktop/gpui_ui/albums/mod.rs", True),
                ("crates/weibo2gphotos/src/desktop/gpui_ui/settings.rs", True),
                ("crates/weibo2gphotos/src/desktop/gpui_ui/future/nested/component.rs", True),
                ("crates/weibo2gphotos/src/desktop/types.rs", True),
                ("crates/weibo2gphotos/src/desktop/config_service.rs", True),
                (".github/workflows/windows-desktop-preflight.yml", True),
                (".github/scripts/smoke-windows-studio.py", True),
                (".github/scripts/test-windows-discard-visual-guard.py", True),
                ("crates/w2g-db/src/core.rs", True),
                ("crates/w2g-db/src/schema.rs", True),
                ("crates/w2g-db/src/queries/photos.rs", True),
                ("crates/w2g-db/src/albums.rs", True),
                ("crates/w2g-db/src/runs.rs", True),
                ("crates/w2g-gphotos/src/collections.rs", True),
                ("crates/w2g-gphotos/src/rpc/client.rs", True),
                ("crates/w2g-weibo/src/models.rs", True),
                ("crates/w2g-core/src/config_profiles.rs", True),
                ("crates/w2g-core/src/pacing.rs", True),
                ("crates/w2g-core/src/shutdown.rs", True),
                ("crates/w2g-core/src/sina_cdn.rs", True),
                ("crates/w2g-core/src/net/mod.rs", True),
                ("crates/w2g-gphotos/src/error.rs", True),
                ("crates/w2g-weibo/src/lib.rs", True),
                ("crates/w2g-media/Cargo.toml", True),
                ("crates/w2g-motion-photo/Cargo.toml", True),
                ("crates/w2g-native-time/Cargo.toml", True),
                ("crates/w2g-sync/Cargo.toml", True),
                ("crates/weibo2gphotos/examples/studio-demo.rs", True),
                ("crates/weibo2gphotos/src/lib.rs", True),
                ("crates/weibo2gphotos/src/app_ops.rs", True),
                ("crates/weibo2gphotos/src/error.rs", True),
                ("crates/weibo2gphotos/src/formatting.rs", True),
                ("crates/weibo2gphotos/build.rs", True),
                ("rust-toolchain.toml", True),
                (".cargo/config.toml", True),
                ("crates/weibo2gphotos/Cargo.toml", True),
                ("crates/xtask/src/main.rs", False),
                ("crates/weibo2gphotos/src/cli/mod.rs", False),
                ("docs/design/desktop-studio-ui.md", False),
                ("Cargo.lock", True),
                ("Cargo.toml", True),
                ("crates/weibo2gphotos/src/desktop_extra/mod.rs", False),
                ("crates/w2g-core/src_extra/future.rs", False),
                ("crates/w2g-sync/tests/maintenance_tests.rs", False),
                ("crates/w2g-motion-photo/README.md", False),
                ("", False)):
            with self.subTest(path=path):
                self.assertEqual(any(fnmatchcase(path, pattern) for pattern in patterns), expected)

        # Exercise actual runtime sources and future nested modules. Manually
        # listing imports missed newly reached provider and teardown paths.
        repo = workflow.parents[2]
        for source_dir in (
                "crates/w2g-core/src", "crates/w2g-db/src", "crates/w2g-gphotos/src",
                "crates/w2g-media/src", "crates/w2g-motion-photo/src", "crates/w2g-native-time/src",
                "crates/w2g-sync/src", "crates/w2g-weibo/src",
                "crates/weibo2gphotos/src/desktop", "crates/weibo2gphotos/src/platform",
                "crates/weibo2gphotos/src/services", "crates/weibo2gphotos/assets",
                "crates/weibo2gphotos/locales"):
            files = [path.relative_to(repo).as_posix() for path in (repo / source_dir).rglob("*")
                     if path.is_file()]
            self.assertTrue(files, source_dir)
            for path in (*files, f"{source_dir}/future/nested/module.rs"):
                with self.subTest(path=path):
                    self.assertTrue(any(fnmatchcase(path, pattern) for pattern in patterns))

    def test_partial_sequences_only_release_pressed_keys_and_fail(self):
        alt, digit = 0x12, smoke.KEYS["alt-5"]
        view = state(node(smoke.PHOTOS_PANE), node(smoke.LAUNCHER_BUTTON, True))
        chord = [(1, alt, 0, 0), (1, digit, 0, 0), (1, digit, 2, 0), (1, alt, 2, 0)]
        tab = [(1, smoke.KEYS["tab"], flags, 0) for flags in (0, 2)]
        for key, workspace, events, missing in (
                ("alt-5", view, chord, ([], [chord[3]], chord[2:], [chord[3]], [])),
                ("tab", state(), tab, ([], [tab[1]], []))):
            for prefix, releases in enumerate(missing):
                with self.subTest(key=key, inserted_prefix=prefix):
                    api = Desktop()
                    insert = api.SendInput
                    counts = iter((prefix, len(releases)))

                    def input_prefix(count, native_events, size):
                        api.inserted = next(counts)
                        return insert(count, native_events, size)

                    api.SendInput = input_prefix
                    if prefix == len(events):
                        smoke.send_key(api, 123, 456, key, workspace)
                    else:
                        with self.assertRaisesRegex(RuntimeError, "incomplete"):
                            smoke.send_key(api, 123, 456, key, workspace)
                    self.assertEqual(api.sent, [events, releases] if releases else [events])

    def test_cleanup_refuses_changed_native_foreground_or_desktop(self):
        view = state(node(smoke.PHOTOS_PANE), node(smoke.LAUNCHER_BUTTON, True))
        for field, value in (("owner", 999), ("foreground", 999), ("gui_focus", 999),
                             ("active_window", 999), ("gui_flags", 4), ("title", "other HWND"),
                             ("active", False), ("thread_active", False)):
            with self.subTest(changed_field=field):
                api = Desktop()
                original = api.SendInput

                def lose_desktop(count, events, size):
                    api.inserted = 2  # Alt and the digit went down.
                    result = original(count, events, size)
                    setattr(api, field, value)
                    return result

                api.SendInput = lose_desktop
                with self.assertRaises(RuntimeError):
                    smoke.send_key(api, 123, 456, "alt-5", view)
                self.assertEqual(len(api.sent), 1)

    def test_partial_release_only_cleanup_fails_without_any_more_input(self):
        api = Desktop()
        original = api.SendInput
        counts = iter((2, 1))

        def incomplete(count, events, size):
            api.inserted = next(counts)
            return original(count, events, size)

        api.SendInput = incomplete
        with self.assertRaisesRegex(RuntimeError, "release-only cleanup"):
            smoke.send_key(api, 123, 456, "alt-5",
                           state(node(smoke.PHOTOS_PANE), node(smoke.LAUNCHER_BUTTON, True)))
        self.assertEqual(api.sent, [[(1, 0x12, 0, 0), (1, 0x35, 0, 0),
                                    (1, 0x35, 2, 0), (1, 0x12, 2, 0)],
                                   [(1, 0x35, 2, 0), (1, 0x12, 2, 0)]])

    def test_fixed_uia_protocol_preserves_exact_scope_and_unknown_focus(self):
        # Root dialog, exact Cancel/Remove, then matching descendants with the
        # same numeric runtime identity. No provider can emit arbitrary names.
        records = ["UIA_ROW|A|4|50032|1|1|0|42:1",
                   "UIA_ROW|A|3|50000|1|1|1|42:2",
                   "UIA_ROW|A|4|50000|1|1|0|42:3",
                   "UIA_ROW|D|3|50000|1|1|1|42:2",
                   "UIA_ROW|D|4|50000|1|1|0|42:3",
                   "UIA_ROW|A|2|50020|1|1|0|42:5",
                   "UIA_ROW|D|2|50020|1|1|0|42:5"]
        response = lambda rows: ("\n".join(rows + ["UIA_OK"]) + "\n").encode("utf-8")
        parsed = smoke.parse_uia_rows(response(records))
        self.assertTrue(smoke.review_ready(parsed))
        api = Desktop()
        smoke.send_key(api, 123, 456, "enter", parsed, smoke.CANCEL)
        self.assertEqual(len(api.sent), 1)
        self.rejected(Desktop(), "enter", smoke.parse_uia_rows(response(
            records + ["UIA_ROW|A|-1|50025|1|1|1|42:4"])), smoke.CANCEL)
        self.rejected(Desktop(), "enter", smoke.parse_uia_rows(response(
            [*records[:3], records[3].replace("42:2", "42:8"), *records[4:]])), smoke.CANCEL)
        self.rejected(Desktop(), "enter", smoke.parse_uia_rows(response(records[:-1])), smoke.CANCEL)
        self.rejected(Desktop(), "enter", smoke.parse_uia_rows(response(
            [*records[:-1], records[-1].replace("42:5", "42:8")])), smoke.CANCEL)
        self.rejected(Desktop(), "enter", smoke.parse_uia_rows(response(
            records + ["UIA_ROW|A|3|50000|1|1|0|42:9"])), smoke.CANCEL)
        for invalid in (response(records + records[:1]),
                        response(["UIA_ROW|X|3|50000|1|1|1|42:2"]),
                        response([f"UIA_ROW|A|{len(smoke.UIA_NAMES)}|50000|1|1|1|42:2"]),
                        response(["UIA_ROW|A|3|unknown|1|1|1|42:2"]),
                        response(["UIA_ROW|A|3|50000|1|1|2|42:2"]),
                        response(["UIA_ROW|A|-1|50000|1|1|0|42:2"]),
                        response(["UIA_ROW|A|3|50000|1|1|1|42:2147483648"]),
                        response(["UIA_ROW|A|3|50000|1|1|1|42:-01"]),
                        response(["UIA_ROW|A|3|50000|1|1|1|raw-provider-text"]),
                        records[0].encode("utf-8"), b"raw\xffdata"):
            with self.assertRaises((RuntimeError, UnicodeError)):
                smoke.parse_uia_rows(invalid)

    def test_proven_local_loader_and_readonly_readiness_retry(self):
        self.assertNotIn("FromHandle(", smoke.uia.UIA_PREFLIGHT)
        self.assertNotIn("FindAll(", smoke.uia.UIA_PREFLIGHT)
        self.assertIn("UIA_PREFLIGHT_OK", smoke.uia.UIA_PREFLIGHT)
        self.assertIn("[Reflection.Assembly]::LoadFrom", smoke.READ_UIA)
        self.assertNotIn("Add-Type -AssemblyName", smoke.READ_UIA)
        self.assertNotIn("ConvertFrom-Json", smoke.READ_UIA)
        self.assertNotIn("ConvertTo-Json", smoke.READ_UIA)
        self.assertEqual(smoke.uia.uia_failure(b"UIA_ERROR:load_client:FileLoadException"),
                         "UIA load_client: FileLoadException")
        self.assertEqual(smoke.uia.uia_failure(b"raw provider output"), "UIA query exited nonzero")
        with tempfile.TemporaryDirectory() as directory:
            home = Path(directory)
            marker = home / "uia-stage"
            self.assertEqual(smoke.uia.uia_timeout_stage(marker), "startup")
            marker.write_text("find_all", encoding="utf-8")
            self.assertEqual(smoke.uia.uia_timeout_stage(marker), "find_all")
            marker.write_text("raw provider output", encoding="utf-8")
            self.assertEqual(smoke.uia.uia_timeout_stage(marker), "unknown")
            api = Desktop()
            process = SimpleNamespace(pid=456, poll=lambda: None)
            valid = SimpleNamespace(returncode=0, stdout=b"UIA_ROW|A|1|50000|1|1|1|42:2\nUIA_OK\n")
            now = [100.]
            attempts = []

            def transient(_home, _env, _script, timeout):
                attempts.append(timeout)
                if len(attempts) == 1:
                    now[0] += timeout
                    raise subprocess.TimeoutExpired("stand-in", timeout)
                now[0] += 0.25
                return valid

            def permanent(_home, _env, _script, timeout):
                attempts.append(timeout)
                now[0] += timeout
                marker.write_text("find_all", encoding="utf-8")
                raise subprocess.TimeoutExpired("stand-in", timeout)

            with patch.object(smoke.time, "monotonic", side_effect=lambda: now[0]):
                journey = smoke.Journey(api, process, 123, home, {})
                with patch.object(smoke.uia, "uia_client", side_effect=transient):
                    journey.key("enter", smoke.OPENER)
                self.assertEqual(attempts, [8., 4.])
                self.assertLess(now[0], 112.)
                self.assertEqual(len(api.sent), 1, "retry only the read, never the key")
                api.sent.clear()
                for budget, expected, global_limit in ((12., [8., 4.], False),
                                                       (30., [20., 10.], False),
                                                       (3., [2., 1.], True)):
                    with self.subTest(budget=budget, global_limit=global_limit):
                        attempts.clear()
                        start = now[0]
                        journey.deadline = start + (budget if global_limit else 160.)
                        with patch.object(smoke.uia, "uia_client", side_effect=permanent):
                            with self.assertRaisesRegex(RuntimeError, "timed out at find_all"):
                                if budget == 30.:
                                    journey.state(start + budget)
                                else:
                                    journey.key("enter", smoke.OPENER)
                        self.assertEqual(attempts, expected)
                        self.assertEqual(now[0], start + budget)
                        self.assertEqual(api.sent, [])
                journey.deadline = now[0] + 160.
                with patch.object(smoke.uia, "uia_client", return_value=SimpleNamespace(returncode=0, stdout=b"malformed")):
                    with self.assertRaises(RuntimeError):
                        journey.key("enter", smoke.OPENER)
                self.assertEqual(api.sent, [])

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
