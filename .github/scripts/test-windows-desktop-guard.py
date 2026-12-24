#!/usr/bin/env python3
"""Stand-ins only: verify the input guard without loading a Windows DLL."""

import ctypes as c
import importlib.util
from pathlib import Path
import unittest

spec = importlib.util.spec_from_file_location(
    "desktop_probe", Path(__file__).with_name("check-windows-desktop.py"))
probe = importlib.util.module_from_spec(spec)
spec.loader.exec_module(probe)


class Desktop:
    def __init__(self):
        self.input_desktop = 1
        self.active = True
        self.thread_active = True
        self.foreground = 123
        self.foreground_sequence = []
        self.focus = 123
        self.owner = 456
        self.modifier = False
        self.inserted = 2
        self.sent = []
        self.closed = []
        self.session = 1
        self.connection = c.c_int32(0)
        self.session_freed = []

    def ProcessIdToSessionId(self, pid, session):
        session._obj.value = self.session
        return True

    def WTSQuerySessionInformationW(self, server, session, query, info, size):
        info._obj.value = c.addressof(self.connection)
        size._obj.value = c.sizeof(self.connection)
        return True

    def WTSFreeMemory(self, info):
        self.session_freed.append(info.value)

    def OpenInputDesktop(self, flags, inherit, access):
        return self.input_desktop

    def CloseDesktop(self, handle):
        self.closed.append(handle)

    def GetThreadDesktop(self, thread):
        return 2

    def GetCurrentThreadId(self):
        return 3

    def GetUserObjectInformationW(self, desktop, index, value, size, needed):
        value._obj.value = self.active if desktop == 1 else self.thread_active
        return True

    def GetAsyncKeyState(self, key):
        return 0x8000 if self.modifier and key == 0x11 else 0

    def GetForegroundWindow(self):
        if self.foreground_sequence:
            return self.foreground_sequence.pop(0)
        return self.foreground

    def GetFocus(self):
        return self.focus

    def GetWindowThreadProcessId(self, hwnd, owner):
        owner._obj.value = self.owner
        return 1

    def SendInput(self, count, events, size):
        self.sent.append([(event.kind, event.payload.keyboard.key,
                           event.payload.keyboard.flags, event.payload.keyboard.extra)
                          for event in events])
        return self.inserted


class CaptureDesktop(Desktop):
    """A memory DC stand-in, starting with the exact stale fixture colors."""

    def __init__(self, paint):
        super().__init__()
        self.paint = paint
        self.colors = (probe.LEFT_COLOR, probe.RIGHT_COLOR)
        self.calls = []

    def GetClientRect(self, hwnd, rect):
        rect._obj.right, rect._obj.bottom = 320, 200
        return True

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
        return 43

    def DeleteObject(self, bitmap):
        self.calls.append(("delete", bitmap))

    def DeleteDC(self, dest):
        self.calls.append(("delete_dc", dest))

    def PatBlt(self, dest, x, y, width, height, operation):
        self.calls.append(("fill", dest, operation))
        self.colors = (0, 0)
        return True

    def GetPixel(self, dest, x, y):
        return self.colors[int(x >= 160)]

    def PrintWindow(self, hwnd, dest, flags):
        self.calls.append(("print", hwnd, dest, flags))
        if self.paint:
            self.colors = (probe.LEFT_COLOR, probe.RIGHT_COLOR)
        return True


class GuardTests(unittest.TestCase):
    def test_inactive_sessions_never_open_input_desktop(self):
        for session, connection in ((0, 0), (1, 4)):  # Session 0 or WTSDisconnected
            desktop = Desktop()
            desktop.session, desktop.connection.value = session, connection
            with self.assertRaises(RuntimeError):
                probe.active_session(desktop, 456)
            self.assertEqual(desktop.closed, [])
            self.assertEqual(desktop.sent, [])
            self.assertEqual(bool(desktop.session_freed), session != 0)

    def test_printwindow_noop_cannot_pass_and_resources_are_released(self):
        for paint in (False, True):
            desktop = CaptureDesktop(paint)
            if paint:
                probe.capture_client(desktop, 123, 456)
            else:
                with self.assertRaisesRegex(RuntimeError, "did not contain the synthetic colors"):
                    probe.capture_client(desktop, 123, 456)
            self.assertEqual(desktop.calls, [
                ("get", 123), ("select", 41, 42), ("fill", 41, 0x42),
                ("print", 123, 41, 1), ("select", 41, 43), ("delete", 42),
                ("delete_dc", 41), ("release", 123, 40),
            ])

    def test_wrong_desktop_focus_owner_or_modifier_sends_nothing(self):
        for field, value in (("active", False), ("thread_active", False),
                             ("foreground", 999), ("focus", 999), ("owner", 999),
                             ("modifier", True), ("foreground_sequence", [123, 999])):
            with self.subTest(field=field):
                desktop = Desktop()
                setattr(desktop, field, value)
                with self.assertRaises(RuntimeError):
                    probe.send_f13(desktop, 123, 456, 789)
                self.assertEqual(desktop.sent, [])
                self.assertEqual(desktop.closed, [1])

    def test_input_desktop_unavailable_sends_nothing(self):
        desktop = Desktop()
        desktop.input_desktop = None
        with self.assertRaisesRegex(RuntimeError, "OpenInputDesktop unavailable"):
            probe.send_f13(desktop, 123, 456, 789)
        self.assertEqual(desktop.sent, [])
        self.assertEqual(desktop.closed, [])

    def test_capture_guard_rejects_other_pid_before_window_dc(self):
        desktop = Desktop()
        desktop.owner = 999
        with self.assertRaisesRegex(RuntimeError, "owned foreground/focus"):
            probe.capture_client(desktop, 123, 456)

    def test_only_the_marked_pair_is_sent_once(self):
        desktop = Desktop()
        probe.send_f13(desktop, 123, 456, 789)
        self.assertEqual(desktop.sent, [[(1, probe.F13, 0, 789), (1, probe.F13, 2, 789)]])

    def test_incomplete_insertion_fails_without_retry(self):
        for inserted in (0, 1):
            desktop = Desktop()
            desktop.inserted = inserted
            with self.assertRaisesRegex(RuntimeError, "complete F13 pair"):
                probe.send_f13(desktop, 123, 456, 789)
            self.assertEqual(len(desktop.sent), 1)


if __name__ == "__main__":
    unittest.main()
