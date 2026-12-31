#!/usr/bin/env python3
"""Stand-ins for the owned discard-visual guards; never use native input/capture."""

import importlib.util
from contextlib import contextmanager, nullcontext
import json
import os
from pathlib import Path
from types import SimpleNamespace
import struct
import subprocess
import tempfile
import time
import unittest
from unittest.mock import patch


def load(name, file):
    spec = importlib.util.spec_from_file_location(name, Path(__file__).with_name(file))
    module = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(module)
    return module


visual = load("discard_visual", "smoke-windows-discard-visual.py")
guard = load("studio_guard", "test-windows-studio-guard.py")
CLIENT = (0, 0, 960, 560)


def node(target, focus=False, value=-1, rect=(0, 0, 0, 0)):
    item = guard.node(target, focus)
    item.update(value=value, rect=rect)
    return item


def timer(value):
    return guard.state(node(visual.TIMER, True, value))


def modal(focus=visual.KEEP):
    keep = node(visual.KEEP, focus == visual.KEEP, rect=(430, 310, 124, 34))
    discard = node(visual.DISCARD, focus == visual.DISCARD, rect=(570, 310, 155, 34))
    content = node(visual.CONTENT, rect=(227, 229, 506, 130))
    return guard.state(node(visual.DIALOG, rect=CLIENT), content, keep, discard,
                       inside=(content.copy(), keep.copy(), discard.copy()))


class CaptureDesktop(guard.Desktop):
    def __init__(self, painted, stale=False):
        super().__init__()
        self.painted, self.stale, self.printed = painted, stale, False
        self.calls, self.selected = [], 43

    def GetDC(self, hwnd):
        self.calls.append(("get", hwnd))
        return 40

    def ReleaseDC(self, hwnd, source):
        self.calls.append(("release", hwnd, source))

    def CreateCompatibleDC(self, source):
        return 41

    def CreateCompatibleBitmap(self, source, width, height):
        return 42

    def SelectObject(self, dest, bitmap):
        self.calls.append(("select", dest, bitmap))
        old, self.selected = self.selected, bitmap
        return old

    def PatBlt(self, dest, x, y, width, height, operation):
        self.calls.append(("fill", dest, operation))
        return True

    def PrintWindow(self, hwnd, dest, flags):
        self.calls.append(("print", hwnd, dest, flags))
        self.printed = True
        return True

    def GetDIBits(self, source, bitmap, start, height, pixels, info, usage):
        self.calls.append(("read", source, bitmap, self.selected, info._obj.header.height))
        if self.stale or (self.printed and self.painted):
            for i in range(0, len(pixels), 4):
                pixels[i:i + 4] = ((i // 4) % 256, (i // 64) % 256, 80, 0)
        else:
            pixels[:] = bytes(len(pixels))
        return height

    def DeleteObject(self, bitmap):
        self.calls.append(("delete", bitmap))

    def DeleteDC(self, dest):
        self.calls.append(("delete_dc", dest))


class VisualGuardTests(unittest.TestCase):
    def test_fixed_protocol_and_only_synthetic_timer_value(self):
        records = ["UIA_ROW|A|4|50032|1|1|0|42:1|-1|0|0|960|560",
                   "UIA_ROW|A|8|50026|1|1|0|42:4|-1|227|229|506|130",
                   "UIA_ROW|D|8|50026|1|1|0|42:4|-1|227|229|506|130",
                   "UIA_ROW|A|5|50000|1|1|1|42:2|-1|430|310|124|34",
                   "UIA_ROW|A|6|50000|1|1|0|42:3|-1|570|310|155|34",
                   "UIA_ROW|D|5|50000|1|1|1|42:2|-1|430|310|124|34",
                   "UIA_ROW|D|6|50000|1|1|0|42:3|-1|570|310|155|34"]
        response = lambda rows: ("\n".join(rows + ["UIA_OK"]) + "\n").encode()
        self.assertTrue(visual.modal_ready(visual.parse_rows(response(records)), visual.KEEP, CLIENT, 96))
        field = "UIA_ROW|A|2|50004|1|1|1|42:8|2|0|0|0|0"
        self.assertTrue(visual.timer_ready(visual.parse_rows(response([field])), 2))
        for rows in (records + records[:1], [field.replace("|2|0|0|0|0", "|99|0|0|0|0")],
                     [records[1].replace("|227|", "|nan|")],
                     [records[1].replace("|-1|227|", "|1|227|")],
                     [field.replace("|50004|", "|50000|")],
                     [field.replace("42:8", "raw-provider-text")]):
            with self.assertRaises((RuntimeError, UnicodeError)):
                visual.parse_rows(response(rows))
        with self.assertRaises(RuntimeError):
            visual.parse_rows(records[0].encode())
        self.assertIs(visual.DiscardJourney.state, visual.stage.Journey.state)
        self.assertIs(visual.DiscardJourney.wait, visual.stage.Journey.wait)
        process = SimpleNamespace(pid=456, poll=lambda: None)
        default = visual.stage.Journey(guard.Desktop(), process, 123, Path("."), {})
        visual_mode = visual.DiscardJourney(guard.Desktop(), process, 123, Path("."), {})
        self.assertNotIn("W2G_UIA_VISUAL", default.env)
        self.assertEqual(visual_mode.env["W2G_UIA_VISUAL"], "discard")

    def test_modal_requires_exact_scope_focus_and_centered_geometry(self):
        self.assertTrue(visual.modal_ready(modal(), visual.KEEP, CLIENT, 96))
        self.assertTrue(visual.modal_ready(modal(visual.DISCARD), visual.DISCARD, CLIENT, 96))
        # Live unfocused background controls stay mounted behind the modal dialog.
        live_behind = modal()
        live_behind["all"].extend([node(visual.TIMER), node(visual.ACCOUNTS), node(visual.DASHBOARD)])
        self.assertTrue(visual.modal_ready(live_behind, visual.KEEP, CLIENT, 96))
        for label, change in (
                ("off center", lambda s: s["all"][0].update(rect=(10, 10, 540, 160))),
                ("off client", lambda s: s["inside"][0].update(rect=(1000, 310, 124, 34))),
                ("wrong scope", lambda s: s["inside"][0].update(id="other")),
                ("focused background", lambda s: s["all"].append(node(visual.TIMER, True))),
                ("focused background Accounts", lambda s: s["all"].append(node(visual.ACCOUNTS, True))),
                ("foreign content", lambda s: s["inside"].pop(0)),
                ("duplicate content", lambda s: s["all"].append(s["all"][1].copy())),
                ("duplicate", lambda s: s["all"].append(node(visual.DISCARD)))):
            with self.subTest(label=label):
                state = modal()
                change(state)
                self.assertFalse(visual.modal_ready(state, visual.KEEP, CLIENT, 96))
        # Move the Group and both actions together in both scopes: a centered
        # viewport-sized dialog host alone cannot prove the popup is centered.
        for dx, dy in ((48, 0), (0, 48), (-3, 0), (3, 0), (0, -3), (0, 3)):
            state = modal()
            for item in [*state["all"][1:], *state["inside"]]:
                x, y, w, h = item["rect"]
                item["rect"] = (x + dx, y + dy, w, h)
            with self.subTest(offset=(dx, dy)):
                self.assertFalse(visual.modal_ready(state, visual.KEEP, CLIENT, 96))
        state = modal()
        for item in (state["all"][3], state["inside"][2]):
            item["rect"] = state["all"][2]["rect"]
        self.assertFalse(visual.modal_ready(state, visual.KEEP, CLIENT, 96))
        self.assertFalse(visual.modal_ready(modal(), visual.KEEP, CLIENT, 120))
        self.assertFalse(visual.modal_ready(modal(), visual.DISCARD, CLIENT, 96))
        self.assertFalse(visual.modal_ready(modal(), visual.KEEP, (950, 0, 960, 560), 96))

    def test_only_named_focused_synthetic_inputs_and_modal_actions_are_allowed(self):
        with patch.object(visual, "client_box", return_value=CLIENT):
            api = guard.Desktop()
            for key, state, target in (
                    ("settings", guard.state(node(visual.DASHBOARD)), None),
                    ("tab", guard.state(node(visual.SCHEDULE)), None),
                    ("down", guard.state(node(visual.ACCOUNTS, True), node(visual.SCHEDULE)), None),
                    ("enter", guard.state(node(visual.SCHEDULE, True)), visual.SCHEDULE),
                    ("end", timer(0), None), ("backspace", timer(0), None), ("one", timer(1), None),
                    ("escape", modal(), None), ("tab", modal(), None),
                    ("enter", modal(visual.DISCARD), visual.DISCARD)):
                visual.send_key(api, 123, 456, key, state, target)
                vk = visual.KEYS[key]
                self.assertEqual(api.sent[-1], [(1, vk, 0, 0), (1, vk, 2, 0)])
            for key, state, target in (
                    ("down", guard.state(node(visual.ACCOUNTS, True)), None),
                    ("down", guard.state(node(visual.SCHEDULE, True)), None),
                    ("one", timer(0), None), ("end", timer(2), None),
                    ("backspace", guard.state(node(visual.SCHEDULE, True)), None),
                    ("settings", modal(), None), ("tab", modal(visual.DISCARD), None),
                    ("escape", modal(visual.DISCARD), None),
                    ("enter", modal(), visual.DISCARD),
                    ("enter", guard.state(node(visual.SCHEDULE, True)), visual.DISCARD),
                    ("delete", timer(0), None)):
                api = guard.Desktop()
                with self.assertRaises(RuntimeError):
                    visual.send_key(api, 123, 456, key, state, target)
                self.assertEqual(api.sent, [])
            for attr, value in (("owner", 999), ("foreground", 999), ("modifier", True), ("gui_focus", 999)):
                api = guard.Desktop()
                setattr(api, attr, value)
                with self.assertRaises(RuntimeError):
                    visual.send_key(api, 123, 456, "backspace", timer(0))
                self.assertEqual(api.sent, [])
            api = guard.Desktop()
            api.inserted = 1
            with self.assertRaises(RuntimeError):
                visual.send_key(api, 123, 456, "one", timer(1))
            vk = visual.KEYS["one"]
            self.assertEqual(api.sent, [[(1, vk, 0, 0), (1, vk, 2, 0)], [(1, vk, 2, 0)]])

    def test_owned_bitmap_is_read_after_deselection_and_blank_cannot_pass(self):
        box = (0, 0, 64, 64)
        with patch.object(visual, "client_box", return_value=box):
            for painted in (False, True):
                api = CaptureDesktop(painted)
                if painted:
                    png = visual.capture_owned_client(api, 123, 456, box)
                    self.assertTrue(png.startswith(visual.PNG_SIGNATURE))
                    self.assertEqual(struct.unpack(">II", png[16:24]), (64, 64))
                else:
                    with self.assertRaisesRegex(RuntimeError, "blank or uniform"):
                        visual.capture_owned_client(api, 123, 456, box)
                self.assertEqual(api.calls, [
                    ("get", 123), ("select", 41, 42), ("fill", 41, 0x42),
                    ("select", 41, 43), ("read", 40, 42, 43, -64),
                    ("select", 41, 42), ("print", 123, 41, 3), ("select", 41, 43),
                    ("read", 40, 42, 43, -64), ("delete", 42), ("delete_dc", 41), ("release", 123, 40),
                ])
            stale = CaptureDesktop(True, stale=True)
            with self.assertRaisesRegex(RuntimeError, "memory bitmap was not fully zeroed"):
                visual.capture_owned_client(stale, 123, 456, box)
            self.assertFalse(stale.printed)
            self.assertEqual(stale.calls[-3:], [("delete", 42), ("delete_dc", 41), ("release", 123, 40)])
            wrong = CaptureDesktop(True)
            wrong.owner = 999
            with self.assertRaises(RuntimeError):
                visual.capture_owned_client(wrong, 123, 456, box)
            self.assertEqual(wrong.calls, [])

    def test_worker_timeout_one_attempt_and_no_artifact(self):
        with tempfile.TemporaryDirectory() as directory:
            home = Path(directory)
            gates = dict(GITHUB_ACTIONS="true", RUNNER_ENVIRONMENT="github-hosted",
                         RUNNER_OS="Windows", GITHUB_REPOSITORY="danhuupham/Weibo2GPhotos")
            with patch.dict(os.environ, gates), patch.object(visual.subprocess, "CREATE_NO_WINDOW", 0, create=True), \
                    patch.object(visual.subprocess, "run",
                                 side_effect=subprocess.TimeoutExpired("stand-in", 10)) as worker:
                with self.assertRaisesRegex(RuntimeError, "bounded owned client capture timed out"):
                    visual.bounded_capture(home, {}, 123, 456, CLIENT, time.monotonic() + 25)
                self.assertEqual(worker.call_count, 1)
                self.assertLessEqual(worker.call_args.kwargs["timeout"], 10)
                self.assertFalse((home / visual.CAPTURE).exists())
                worker.reset_mock()
                with self.assertRaisesRegex(RuntimeError, "capture deadline elapsed"):
                    visual.bounded_capture(home, {}, 123, 456, CLIENT, time.monotonic() - 1)
                worker.assert_not_called()

    def test_readme_launch_requests_1600_by_900_without_changing_discard(self):
        binary = Path("synthetic-studio-demo.exe")
        for theme, size in (("light", "1600x900"), ("dark", "1600x900"), (None, "960x560")):
            with self.subTest(theme=theme), patch.object(visual.stage.probe, "active_session"), \
                    patch.object(visual.stage.uia, "fixture_environment", return_value={}), \
                    patch.object(visual.stage.subprocess, "CREATE_NO_WINDOW", 0, create=True), \
                    patch.object(visual.stage.subprocess, "Popen", side_effect=RuntimeError("launch stand-in")) as launch:
                with self.assertRaisesRegex(RuntimeError, "launch stand-in"):
                    visual.stage.run_demo(binary, guard.Desktop(), None, "w2g-test-", readme_theme=theme)
                args = [str(binary), "normal", "--size", size]
                if theme is not None:
                    args += ["--readme-theme", theme]
                self.assertEqual(launch.call_args.args[0], args)

    def test_readme_client_requires_1600_by_900_at_native_dpi(self):
        geometry = SimpleNamespace(IsWindowVisible=lambda _: True, IsIconic=lambda _: False,
                                   GetDpiForWindow=lambda _: 96)
        api = SimpleNamespace(geometry=geometry)
        for dpi, box in ((96, (0, 0, 1600, 900)), (120, (0, 0, 2000, 1125))):
            geometry.GetDpiForWindow = lambda _, dpi=dpi: dpi
            with self.subTest(dpi=dpi), patch.object(visual.uia, "client_box", return_value=box):
                self.assertEqual(visual.client_box(api, 123, visual.README_SIZE), box)
        for dpi, box in ((96, (0, 0, 1280, 720)), (96, (0, 0, 1440, 900)),
                         (120, (0, 0, 1800, 1125)), (96, (0, 0, 1600, 897)), (144, (0, 0, 2400, 1350))):
            geometry.GetDpiForWindow = lambda _, dpi=dpi: dpi
            with self.subTest(dpi=dpi, box=box), patch.object(visual.uia, "client_box", return_value=box):
                with self.assertRaisesRegex(RuntimeError, "unexpected native demo client size"):
                    visual.client_box(api, 123, visual.README_SIZE)
        geometry.GetDpiForWindow = lambda _: 96
        with patch.object(visual.uia, "client_box", return_value=CLIENT):
            self.assertEqual(visual.client_box(api, 123), CLIENT)

    def test_readme_dashboard_requires_exact_sample_status_and_theme(self):
        for theme in ("light", "dark"):
            targets = visual.dashboard_targets(theme)
            self.assertEqual(len(targets), 11)
            self.assertTrue(visual.dashboard_ready(guard.state(*map(node, targets)), theme))
            self.assertFalse(visual.dashboard_ready(guard.state(*map(node, targets[1:])), theme))
            self.assertFalse(visual.dashboard_ready(guard.state(*map(node, targets), node(targets[0])), theme))
            wrong_theme = "dark" if theme == "light" else "light"
            self.assertFalse(visual.dashboard_ready(guard.state(*map(node, targets)), wrong_theme))
            hidden = guard.state(*map(node, targets))
            hidden["all"][-1]["visible"] = False
            self.assertFalse(visual.dashboard_ready(hidden, theme))
            modal = guard.state(*map(node, targets), inside=(node(visual.DIALOG),))
            self.assertFalse(visual.dashboard_ready(modal, theme))
            menu = guard.state(*map(node, targets), node((visual.stage.MENU_KIND, None)))
            self.assertFalse(visual.dashboard_ready(menu, theme))

    def test_readme_snapshot_checks_only_disposable_fixture_and_exact_theme(self):
        with tempfile.TemporaryDirectory(prefix=visual.README_PREFIX) as directory:
            home = Path(directory)
            demo = home / "w2g-demo-fixture"
            demo.mkdir()
            prefs = demo / "studio-preferences.json"
            style = dict(color_scheme="dark", language="en", reduce_motion=True)
            prefs.write_text(json.dumps(style), encoding="utf-8")
            with patch.object(visual.stage, "snapshot", return_value=b"synthetic logical snapshot") as db:
                fixture, saved = visual.dashboard_snapshot(home, "dark")
                db.assert_called_once_with(home)
                self.assertEqual(fixture, b"synthetic logical snapshot")
                self.assertEqual(json.loads(saved), style)
                for wrong in (dict(style, color_scheme="light"), dict(style, language="vi"),
                              dict(style, reduce_motion=False)):
                    prefs.write_text(json.dumps(wrong), encoding="utf-8")
                    with self.assertRaisesRegex(RuntimeError, "unexpected demo appearance"):
                        visual.dashboard_snapshot(home, "dark")
                prefs.write_bytes(b" " * 4097)
                with self.assertRaisesRegex(RuntimeError, "appearance size"):
                    visual.dashboard_snapshot(home, "dark")

    def test_readme_capture_requires_manual_main_and_uses_one_bounded_worker(self):
        gates = dict(GITHUB_ACTIONS="true", RUNNER_ENVIRONMENT="github-hosted",
                     RUNNER_OS="Windows", GITHUB_REPOSITORY="danhuupham/Weibo2GPhotos",
                     GITHUB_EVENT_NAME="workflow_dispatch", GITHUB_REF="refs/heads/main")
        with tempfile.TemporaryDirectory(prefix=visual.README_PREFIX) as directory, \
                patch.dict(os.environ, gates, clear=True), patch.object(visual.sys, "platform", "win32"), \
                patch.object(visual.subprocess, "CREATE_NO_WINDOW", 0, create=True), \
                patch.object(visual.subprocess, "run", side_effect=subprocess.TimeoutExpired("stand-in", 10)) as worker:
            home = Path(directory)
            self.assertTrue(visual.hosted_readme())
            with self.assertRaisesRegex(RuntimeError, "capture timed out"):
                visual.bounded_capture(home, {}, 123, 456, (0, 0, 1280, 720), time.monotonic() + 25, "light")
            self.assertEqual(worker.call_count, 1)
            self.assertEqual(worker.call_args.args[0][4:7], ["--capture-dashboard-owned", "light", "123"])
            self.assertEqual(worker.call_args.kwargs["env"]["GITHUB_REF"], "refs/heads/main")
            self.assertLessEqual(worker.call_args.kwargs["timeout"], 10)
            self.assertFalse((home / "studio-light.png").exists())
            worker.reset_mock()
            for bad in (dict(GITHUB_EVENT_NAME="push"), dict(GITHUB_REF="refs/heads/topic"),
                        dict(GITHUB_REPOSITORY="someone/fork"), dict(RUNNER_ENVIRONMENT="self-hosted")):
                with patch.dict(os.environ, bad):
                    self.assertFalse(visual.hosted_readme())
                    with self.assertRaisesRegex(RuntimeError, "requires isolated main fixture"):
                        visual.bounded_capture(home, {}, 123, 456, (0, 0, 1280, 720), time.monotonic() + 25, "light")
            with self.assertRaisesRegex(RuntimeError, "unknown demo appearance"):
                visual.bounded_capture(home, {}, 123, 456, (0, 0, 1280, 720), time.monotonic() + 25, "../outside")
            worker.assert_not_called()

    def test_readme_display_observes_physical_primary_work_area(self):
        def monitor_info(_, pointer):
            info = pointer._obj
            info.flags = 1
            info.screen.right, info.screen.bottom = 1024, 768
            info.work.right, info.work.bottom = 1024, 728
            return True

        metrics = {0: 1024, 1: 768, 80: 1}
        geo = SimpleNamespace(MonitorFromPoint=lambda *_: 1, GetMonitorInfoW=monitor_info,
                              GetSystemMetrics=lambda n: metrics[n], GetDpiForSystem=lambda: 96)
        api = SimpleNamespace(geometry=geo)
        with patch.object(visual.probe, "active_session"):
            original = visual.observe_readme_display(api)
            self.assertEqual(original, ((1024, 768), (0, 0, 1024, 728), 96))
            self.assertFalse(visual.readme_fits(original))
            self.assertTrue(visual.readme_fits(((1920, 1080), (0, 0, 1920, 1040), 96)))
            self.assertFalse(visual.readme_fits(((1920, 1080), (0, 0, 1920, 1040), 120)))
            for index, wrong in ((80, 2), (0, 1280)):
                saved = metrics[index]
                metrics[index] = wrong
                with self.assertRaises(RuntimeError):
                    visual.observe_readme_display(api)
                metrics[index] = saved

    def test_readme_display_preflight_and_capture_restore_original_on_failure(self):
        original = ((1024, 768), (0, 0, 1024, 728), 96)
        large = ((1920, 1080), (0, 0, 1920, 1040), 96)
        gates = dict(GITHUB_ACTIONS="true", RUNNER_ENVIRONMENT="github-hosted",
                     RUNNER_OS="Windows", GITHUB_REPOSITORY="danhuupham/Weibo2GPhotos",
                     GITHUB_EVENT_NAME="workflow_dispatch", GITHUB_REF="refs/heads/main")
        for condition in ("success", "capture failed", "set failed", "restore failed", "mismatch", "unsupported",
                          "original display changed before adjustment"):
            state, calls = [original], []

            def servercore(_, _env, size=None):
                calls.append(size)
                if size is None:
                    if condition == "unsupported":
                        raise RuntimeError("unsupported")
                    if condition == "original display changed before adjustment":
                        state[0] = large
                        return original[0]
                    return (1280, 720) if condition == "mismatch" else state[0][0]
                if size == large[0]:
                    state[0] = large
                    if condition == "set failed":
                        raise RuntimeError("set failed")
                elif condition == "restore failed":
                    raise RuntimeError("restore failed")
                else:
                    self.assertEqual(size, original[0])
                    state[0] = original

            with self.subTest(condition=condition), patch.dict(os.environ, gates), \
                    patch.object(visual, "hosted_readme", return_value=True), \
                    patch.object(visual.c, "WinDLL", create=True), patch.object(visual.probe, "bind"), \
                    patch.object(visual.probe, "active_session"), \
                    patch.object(visual, "observe_readme_display", side_effect=lambda _: state[0]), \
                    patch.object(visual, "servercore_display", side_effect=servercore):
                def journey():
                    with visual.readme_display(SimpleNamespace(geometry=object())):
                        self.assertEqual(state[0], large)
                        if condition == "capture failed":
                            raise RuntimeError("capture failed")
                if condition == "success":
                    journey()
                else:
                    with self.assertRaisesRegex(RuntimeError, "original display disagrees" if condition == "mismatch" else condition):
                        journey()
                if condition in ("mismatch", "unsupported", "original display changed before adjustment"):
                    self.assertEqual(calls, [None])
                    self.assertEqual(state[0], large if condition == "original display changed before adjustment" else original)
                else:
                    self.assertEqual(calls[1], large[0])
                    self.assertIn(original[0], calls[2:])
                    if condition != "restore failed":
                        self.assertEqual(state[0], original)
        with patch.object(visual, "hosted_readme", return_value=False), \
                patch.object(visual.c, "WinDLL", create=True) as native:
            with self.assertRaisesRegex(RuntimeError, "trusted manual main"):
                with visual.readme_display(None):
                    self.fail("untrusted display preflight ran")
            native.assert_not_called()

    def test_readme_display_skips_set_when_already_fitting_and_rejects_wrong_dpi(self):
        for dpi in (96, 120):
            original = ((1920, 1080), (0, 0, 1920, 1040), dpi)
            with patch.object(visual, "hosted_readme", return_value=True), \
                    patch.object(visual.c, "WinDLL", create=True), patch.object(visual.probe, "bind"), \
                    patch.object(visual, "observe_readme_display", return_value=original), \
                    patch.object(visual, "servercore_display") as command:
                api = SimpleNamespace(geometry=object())
                if dpi == 96:
                    with visual.readme_display(api):
                        pass
                else:
                    with self.assertRaisesRegex(RuntimeError, "require 96 DPI"):
                        with visual.readme_display(api):
                            self.fail("unexpected DPI reached capture")
                command.assert_not_called()

    def test_readme_display_poll_requires_observed_mode_before_deadline(self):
        original = ((1024, 768), (0, 0, 1024, 728), 96)
        large = ((1920, 1080), (0, 0, 1920, 1040), 96)
        with patch.object(visual, "observe_readme_display", side_effect=[original, large]) as observe, \
                patch.object(visual.time, "monotonic", side_effect=[0., 1.]), \
                patch.object(visual.time, "sleep") as sleep:
            self.assertEqual(visual.wait_readme_display(None, lambda state: state == large, "not fitting"), large)
            self.assertEqual(observe.call_count, 2)
            sleep.assert_called_once_with(0.1)
        with patch.object(visual, "observe_readme_display", return_value=original), \
                patch.object(visual.time, "monotonic", side_effect=[0., 7.]), \
                patch.object(visual.time, "sleep") as sleep:
            with self.assertRaisesRegex(RuntimeError, "not fitting"):
                visual.wait_readme_display(None, lambda state: state == large, "not fitting")
            sleep.assert_not_called()

    def test_servercore_display_command_is_bounded_and_accepts_only_fixed_output(self):
        with tempfile.TemporaryDirectory() as directory, patch.object(visual, "hosted_readme", return_value=True), \
                patch.object(visual.subprocess, "CREATE_NO_WINDOW", 0, create=True), \
                patch.object(visual.subprocess, "run") as invoke:
            home, env = Path(directory), {"SystemRoot": directory}
            invoke.return_value = SimpleNamespace(returncode=0, stdout=b"W2G_DISPLAY=1024x768\r\n")
            self.assertEqual(visual.servercore_display(home, env), (1024, 768))
            self.assertLessEqual(invoke.call_args.kwargs["timeout"], 12)
            for output in (b"W2G_DISPLAY=1024x768\nextra", b"W2G_DISPLAY=1024xcmd", b"W2G_DISPLAY=0x768"):
                invoke.return_value.stdout = output
                with self.assertRaises(RuntimeError):
                    visual.servercore_display(home, env)
            invoke.return_value.stdout = b"W2G_DISPLAY_SET_OK\r\n"
            visual.servercore_display(home, env, (1920, 1080))
            self.assertEqual(invoke.call_args.args[0][-6:], ["-Mode", "Set", "-Width", "1920", "-Height", "1080"])
            self.assertNotIn("-ExecutionPolicy", invoke.call_args.args[0])
            invoke.side_effect = subprocess.TimeoutExpired("stand-in", 12)
            with self.assertRaisesRegex(RuntimeError, "timed out"):
                visual.servercore_display(home, env, (1920, 1080))

    def test_readme_artifact_is_not_staged_if_display_restore_fails(self):
        @contextmanager
        def unrestored(_):
            yield
            raise RuntimeError("restore failed")
        with tempfile.TemporaryDirectory() as directory, patch.dict(os.environ, {"RUNNER_TEMP": directory}), \
                patch.object(visual, "hosted_readme", return_value=True), \
                patch.object(visual.uia, "uia_preflight"), patch.object(visual, "native_api"), \
                patch.object(visual, "readme_display", unrestored), \
                patch.object(visual.stage, "run_demo", side_effect=[b"image one", b"image two"]):
            with self.assertRaisesRegex(RuntimeError, "restore failed"):
                visual.run_dashboard(Path("synthetic-studio-demo.exe"))
            self.assertFalse((Path(directory) / "w2g-readme-dashboard").exists())

    def test_readme_upload_pair_is_not_created_from_one_success(self):
        with tempfile.TemporaryDirectory() as directory, patch.dict(os.environ, {"RUNNER_TEMP": directory}), \
                patch.object(visual, "hosted_readme", return_value=True), \
                patch.object(visual.uia, "uia_preflight"), patch.object(visual, "native_api"), \
                patch.object(visual, "readme_display", return_value=nullcontext()), \
                patch.object(visual.stage, "run_demo", side_effect=[b"image one", RuntimeError("second failed")]) as journey:
            with self.assertRaisesRegex(RuntimeError, "second failed"):
                visual.run_dashboard(Path("synthetic-studio-demo.exe"))
            self.assertEqual([call.kwargs["readme_theme"] for call in journey.call_args_list], ["light", "dark"])
            self.assertFalse((Path(directory) / "w2g-readme-dashboard").exists())

    def test_readme_pair_requires_distinct_exact_size_images(self):
        def image(width, height, red):
            row = bytes(component for i in range(width) for component in (i % 256, 0, red, 255))
            return visual.png_bytes(width, height, row * height)

        light, dark = image(1600, 900, 255), image(1600, 900, 0)
        scaled_light, scaled_dark = image(2000, 1125, 255), image(2000, 1125, 0)
        for pair, error in (
                ((light, light), "distinct and share the same dimensions"),
                ((light, scaled_dark), "distinct and share the same dimensions"),
                ((scaled_light, scaled_dark), "exact 1600x900 PNG pixels"),
                ((light, dark), None)):
            with self.subTest(error=error), tempfile.TemporaryDirectory() as directory, \
                    patch.dict(os.environ, {"RUNNER_TEMP": directory}), \
                    patch.object(visual, "hosted_readme", return_value=True), \
                    patch.object(visual.uia, "uia_preflight"), patch.object(visual, "native_api"), \
                    patch.object(visual, "readme_display", return_value=nullcontext()), \
                    patch.object(visual.stage, "run_demo", side_effect=pair):
                output = Path(directory) / "w2g-readme-dashboard"
                if error is None:
                    visual.run_dashboard(Path("synthetic-studio-demo.exe"))
                    self.assertEqual((output / "studio-light.png").read_bytes(), light)
                    self.assertEqual((output / "studio-dark.png").read_bytes(), dark)
                else:
                    with self.assertRaisesRegex(RuntimeError, error):
                        visual.run_dashboard(Path("synthetic-studio-demo.exe"))
                    self.assertFalse(output.exists())


if __name__ == "__main__":
    unittest.main(verbosity=1)
