#!/usr/bin/env python3
"""Native tray capability stand-ins; never launch or input to a desktop."""

import ctypes as c
import importlib.util
from itertools import repeat
from pathlib import Path
import unittest
from unittest.mock import patch

spec = importlib.util.spec_from_file_location(
    "tray_capability", Path(__file__).with_name("smoke-windows-tray-capability.py"))
tray = importlib.util.module_from_spec(spec)
spec.loader.exec_module(tray)
PID, THREAD, CALLBACK, TASKBAR, SHELL_PID, POPUP = 456, 40, 200, 300, 789, 400
RECT = (100, 100, 124, 124)
TOKEN = b"TRAY_ICON_OK|42:-7\r\n"


class Api:
    def __init__(self):
        self.windows = {
            CALLBACK: (PID, THREAD, tray.TRAY_CLASS, False),
            TASKBAR: (SHELL_PID, 50, "Shell_TrayWnd", True),
            301: (SHELL_PID, 50, "", True),
            302: (SHELL_PID, 50, "OtherShellWindow", True),
            303: (SHELL_PID, 50, "SiblingTaskbarChild", True),
            800: (800, 80, "Unrelated", True),
        }
        self.class_reads = []
        self.hit = 301
        self.cursor = (0, 0)
        self.moves = []
        self.sent = []
        self.rect = RECT
        self.held = 0
        self.inserted = 2
        self.hit_after_send = None
        self.capture_after_send = 0
        self.held_after_send = 0
        self.menu_owner = CALLBACK
        self.foreign_popup = False
        self.menu_open = False
        self.capture = 0

    def ProcessIdToSessionId(self, pid, out):
        out._obj.value = 1
        return 1

    def EnumWindows(self, callback, _):
        for hwnd in self.windows:
            callback(hwnd, 0)
        return 1

    def EnumThreadWindows(self, thread, callback, _):
        for hwnd, (_, actual_thread, _, _) in self.windows.items():
            if actual_thread == thread:
                callback(hwnd, 0)
        return 1

    def GetWindowThreadProcessId(self, hwnd, pid):
        p, thread, _, _ = self.windows.get(hwnd, (0, 0, "", False))
        pid._obj.value = p
        return thread

    def GetClassNameW(self, hwnd, value, _):
        self.class_reads.append(hwnd)
        value.value = self.windows[hwnd][2]
        return len(value.value)

    def IsWindowVisible(self, hwnd):
        return self.windows[hwnd][3]

    def GetShellWindow(self):
        return TASKBAR

    def FindWindowW(self, name, title):
        assert (name, title) == ("Shell_TrayWnd", None)
        return TASKBAR

    def Shell_NotifyIconGetRect(self, ident, rect):
        assert ident._obj.hwnd == CALLBACK and ident._obj.id == tray.ICON_ID
        assert not any(ident._obj.guid)
        if self.rect is None:
            return 1
        rect._obj.left, rect._obj.top, rect._obj.right, rect._obj.bottom = self.rect
        return 0

    def WindowFromPoint(self, point):
        assert (point.x, point.y) == (112, 112)
        return self.hit

    def GetAncestor(self, hwnd, flag):
        assert flag == 2
        return TASKBAR if hwnd in (301, 303) else hwnd

    def SetCursorPos(self, x, y):
        self.cursor = (x, y)
        self.moves.append(self.cursor)
        return 1

    def GetCursorPos(self, out):
        out._obj.x, out._obj.y = self.cursor
        return 1

    def GetGUIThreadInfo(self, thread, out):
        if self.menu_open and thread == THREAD:
            out._obj.flags = 0x10
            out._obj.menu = self.menu_owner
        if not thread:
            out._obj.capture = self.capture
        return 1

    def GetForegroundWindow(self):
        return CALLBACK if self.menu_open else TASKBAR

    def GetAsyncKeyState(self, key):
        return 0x8000 if key == self.held else 0

    def SendInput(self, count, events, size):
        assert size == c.sizeof(tray.desktop.Input)
        values = c.cast(events, c.POINTER(tray.desktop.Input))
        assert all(values[i].kind == 0 for i in range(count))
        self.sent.append(tuple(values[i].payload.mouse.flags for i in range(count)))
        if len(self.sent) == 1:
            if self.hit_after_send is not None:
                self.hit = self.hit_after_send
            self.capture = self.capture_after_send
            self.held = self.held_after_send
        if count == self.inserted == 2:
            self.menu_open = True
            self.windows[POPUP] = (PID if not self.foreign_popup else 800, THREAD, "#32768", True)
        return self.inserted if count == 2 else 1


class GuardTests(unittest.TestCase):
    def run_probe(self, api, tokens=None, menu=b"TRAY_MENU_OK", hidden=True):
        now = [100.]
        queries = []

        def read(home, env, deadline, **values):
            mode = values["W2G_TRAY_MODE"]
            queries.append(mode)
            if mode == "menu":
                self.assertEqual(values["W2G_UIA_HWND"], str(POPUP))
                self.assertEqual(values["W2G_UIA_PID"], str(PID))
                return menu
            self.assertEqual(values["W2G_UIA_PID"], str(SHELL_PID))
            self.assertEqual((values["W2G_TRAY_X"], values["W2G_TRAY_Y"]), ("112", "112"))
            return next(tokens, TOKEN) if tokens is not None else TOKEN

        with patch.object(tray, "native_api", return_value=(api, lambda fn: fn)), \
                patch.object(tray.desktop, "active_session"), \
                patch.object(tray, "read_uia", side_effect=read), \
                patch("builtins.print"), \
                patch.object(tray.time, "monotonic", side_effect=lambda: now[0]), \
                patch.object(tray.time, "sleep", side_effect=lambda n: now.__setitem__(0, now[0] + n)):
            tray.probe(Path("."), {}, PID, lambda: hidden)
        return queries

    def test_exact_icon_and_popup_observed_without_selecting(self):
        api = Api()
        self.assertEqual(self.run_probe(api), ["icon", "icon", "menu"])
        self.assertEqual(api.moves, [(112, 112)])
        self.assertEqual(api.sent, [(tray.RIGHT_DOWN, tray.RIGHT_UP)])
        self.assertNotIn(800, api.class_reads)

    def test_untrusted_or_unavailable_icon_never_sends_input(self):
        for field, value in (("hit", 302), ("hit", 800), ("rect", None), ("rect", (0, 0, 0, 0))):
            with self.subTest(field=field, value=value):
                api = Api()
                setattr(api, field, value)
                with self.assertRaises(RuntimeError):
                    self.run_probe(api)
                self.assertEqual((api.moves, api.sent), ([], []))
        api = Api()
        api.windows[201] = (PID, THREAD, tray.TRAY_CLASS, False)
        with self.assertRaisesRegex(RuntimeError, "ambiguous owned tray callbacks"):
            self.run_probe(api)
        self.assertEqual(api.sent, [])
        api = Api()
        with self.assertRaises(RuntimeError):
            self.run_probe(api, hidden=False)
        self.assertEqual(api.sent, [])

    def test_input_guard_rejects_stale_identity_or_held_input(self):
        api = Api()
        with self.assertRaisesRegex(RuntimeError, "UIA identity changed"):
            self.run_probe(api, iter((TOKEN, b"TRAY_ICON_OK|99")))
        self.assertEqual(api.sent, [])
        for key in tray.INPUT_KEYS:
            api = Api()
            api.held = key
            with self.assertRaisesRegex(RuntimeError, "already held"):
                self.run_probe(api)
            self.assertEqual((api.moves, api.sent), ([], []))
        api = Api()
        api.capture = 800
        with self.assertRaisesRegex(RuntimeError, "another input capture"):
            self.run_probe(api)
        self.assertEqual((api.moves, api.sent), ([], []))

    def test_partial_input_never_retries_down_or_selects_menu(self):
        api = Api()
        api.inserted = 1
        with self.assertRaisesRegex(RuntimeError, "partial mouse input"):
            self.run_probe(api)
        self.assertEqual(api.sent, [(tray.RIGHT_DOWN, tray.RIGHT_UP), (tray.RIGHT_UP,)])
        api = Api()
        api.inserted = 0
        with self.assertRaisesRegex(RuntimeError, "partial mouse input"):
            self.run_probe(api)
        self.assertEqual(api.sent, [(tray.RIGHT_DOWN, tray.RIGHT_UP)])
        api = Api()
        api.inserted = 1
        api.hit_after_send = 303  # Same primary taskbar/root, different exact native hit.
        with self.assertRaisesRegex(RuntimeError, "Shell hit changed"):
            self.run_probe(api)
        self.assertEqual(api.sent, [(tray.RIGHT_DOWN, tray.RIGHT_UP)])
        for capture in (301, 303):
            api = Api()
            api.inserted = 1
            api.capture_after_send = capture
            with self.assertRaises(RuntimeError):
                self.run_probe(api)
            expected = [(tray.RIGHT_DOWN, tray.RIGHT_UP)]
            if capture == 301:
                expected.append((tray.RIGHT_UP,))
            self.assertEqual(api.sent, expected)
        api = Api()
        api.inserted = 1
        api.held_after_send = 0x11
        with self.assertRaisesRegex(RuntimeError, "modifier already held"):
            self.run_probe(api)
        self.assertEqual(api.sent, [(tray.RIGHT_DOWN, tray.RIGHT_UP)])

    def test_sanitized_point_diagnostics_never_enable_input(self):
        for code, reason in tray.ICON_BLOCKERS.items():
            with self.subTest(code=code):
                api = Api()
                blocked = f"TRAY_ICON_BLOCKED|{code}".encode()
                self.assertEqual(tray.icon_result(blocked), (None, reason))
                with self.assertRaisesRegex(RuntimeError, reason):
                    self.run_probe(api, repeat(blocked))
                self.assertEqual((api.moves, api.sent), ([], []))
        for malformed in (b"TRAY_ICON_BLOCKED|unrecognized actual label", b"overflow-control",
                          b"TRAY_ICON_BLOCKED|wrong-name\nextra text"):
            self.assertEqual(tray.icon_result(malformed),
                             (None, "exact visible idle icon UI Automation identity unavailable"))

    def test_foreign_or_unverified_menu_is_not_capability(self):
        for field, value in (("menu_owner", 800), ("foreign_popup", True)):
            api = Api()
            setattr(api, field, value)
            with self.assertRaisesRegex(RuntimeError, "idle popup could not be proven"):
                self.run_probe(api)
            self.assertEqual(api.sent, [(tray.RIGHT_DOWN, tray.RIGHT_UP)])
        api = Api()
        with self.assertRaisesRegex(RuntimeError, "idle popup could not be proven"):
            self.run_probe(api, menu=b"TRAY_MENU_OK\nother")
        self.assertEqual(api.sent, [(tray.RIGHT_DOWN, tray.RIGHT_UP)])

    def test_lockfile_change_triggers_native_capability_workflow(self):
        workflow = Path(__file__).resolve().parents[1] / "workflows/windows-studio-minimized.yml"
        lines = workflow.read_text(encoding="utf-8").splitlines()
        start = lines.index("  pull_request:") + 1
        end = lines.index("  workflow_dispatch:", start)
        self.assertEqual(lines[start], "    paths:")
        paths = [line.partition("#")[0].rstrip() for line in lines[start + 1:end]]
        self.assertIn("      - 'Cargo.lock'", paths)

    def test_unreviewed_or_ambiguous_tray_version_is_rejected(self):
        for versions in ([], ["0.28.0"], ["0.30.0"], [tray.TRAY_VERSION, "0.28.0"]):
            packages = [{"name": "tray-icon", "version": version} for version in versions]
            with (patch.object(tray.tomllib, "loads", return_value={"package": packages}),
                  self.assertRaisesRegex(RuntimeError, "unreviewed tray-icon identity version")):
                tray.verify_pin()

    def test_point_response_accepts_numeric_identity_only(self):
        tray.verify_pin()
        self.assertEqual(tray.parse_icon_token(TOKEN), "TRAY_ICON_OK|42:-7")
        for invalid in (b"", b"TRAY_ICON_OK|anything", b"TRAY_ICON_OK|1:2\nextra",
                        b"TRAY_ICON_OK|01", b"TRAY_ICON_OK|2147483648", b"TRAY_ICON_OK|--1"):
            self.assertIsNone(tray.parse_icon_token(invalid))


if __name__ == "__main__":
    unittest.main()
