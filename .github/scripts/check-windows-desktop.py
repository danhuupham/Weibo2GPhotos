#!/usr/bin/env python3
"""Check a disposable hosted Windows input desktop, not Studio or a user's PC."""

import ctypes as c
import os
import secrets
import sys
import time
from contextlib import ExitStack
from types import SimpleNamespace

# Fixed Win32 widths even when importing the guard tests on Linux.
BOOL, DWORD, WORD = c.c_int32, c.c_uint32, c.c_uint16
HANDLE, WPARAM, LPARAM = c.c_void_p, c.c_size_t, c.c_ssize_t
F13 = 0x7C
KEY_DOWN, KEY_UP = 0x100, 0x101
LEFT_COLOR, RIGHT_COLOR = 0x285AD0, 0xDC7035


class Rect(c.Structure):
    _fields_ = [(name, c.c_int32) for name in ("left", "top", "right", "bottom")]


class KeyboardInput(c.Structure):
    _fields_ = [("key", WORD), ("scan", WORD), ("flags", DWORD),
                ("time", DWORD), ("extra", WPARAM)]


class MouseInput(c.Structure):  # Required for the Win32 INPUT union's size/alignment.
    _fields_ = [("x", c.c_int32), ("y", c.c_int32), ("data", DWORD),
                ("flags", DWORD), ("time", DWORD), ("extra", WPARAM)]


class HardwareInput(c.Structure):
    _fields_ = [("message", DWORD), ("low", WORD), ("high", WORD)]


class InputPayload(c.Union):
    _fields_ = [("keyboard", KeyboardInput), ("mouse", MouseInput),
                ("hardware", HardwareInput)]


class Input(c.Structure):
    _fields_ = [("kind", DWORD), ("payload", InputPayload)]


class Message(c.Structure):
    _fields_ = [("hwnd", HANDLE), ("message", DWORD), ("wparam", WPARAM),
                ("lparam", LPARAM), ("time", DWORD), ("x", c.c_int32),
                ("y", c.c_int32), ("private", DWORD)]


class Paint(c.Structure):
    _fields_ = [("dc", HANDLE), ("erase", BOOL), ("rect", Rect),
                ("restore", BOOL), ("update", BOOL), ("reserved", c.c_byte * 32)]


def require(condition, description):
    if not condition:
        raise RuntimeError(description)


def bind(api, dll, name, result, *args):
    function = getattr(dll, name)
    function.restype = result
    function.argtypes = list(args)
    setattr(api, name, function)


def native_api():
    api = SimpleNamespace()
    user = c.WinDLL("user32", use_last_error=True)
    kernel = c.WinDLL("kernel32", use_last_error=True)
    gdi = c.WinDLL("gdi32", use_last_error=True)
    wts = c.WinDLL("wtsapi32", use_last_error=True)
    pointer = c.POINTER
    for name, result, args in (
        ("OpenInputDesktop", HANDLE, (DWORD, BOOL, DWORD)),
        ("CloseDesktop", BOOL, (HANDLE,)),
        ("GetThreadDesktop", HANDLE, (DWORD,)),
        ("GetUserObjectInformationW", BOOL, (HANDLE, c.c_int, HANDLE, DWORD, pointer(DWORD))),
        ("SetThreadDpiAwarenessContext", HANDLE, (HANDLE,)),
        ("GetWindowDpiAwarenessContext", HANDLE, (HANDLE,)),
        ("GetAwarenessFromDpiAwarenessContext", c.c_int, (HANDLE,)),
        ("AreDpiAwarenessContextsEqual", BOOL, (HANDLE, HANDLE)),
        ("GetDpiForWindow", DWORD, (HANDLE,)),
        ("RegisterClassW", WORD, (HANDLE,)),
        ("UnregisterClassW", BOOL, (c.c_wchar_p, HANDLE)),
        ("CreateWindowExW", HANDLE, (DWORD, c.c_wchar_p, c.c_wchar_p, DWORD,
                                     c.c_int, c.c_int, c.c_int, c.c_int,
                                     HANDLE, HANDLE, HANDLE, HANDLE)),
        ("DefWindowProcW", LPARAM, (HANDLE, DWORD, WPARAM, LPARAM)),
        ("ShowWindow", BOOL, (HANDLE, c.c_int)),
        ("UpdateWindow", BOOL, (HANDLE,)),
        ("DestroyWindow", BOOL, (HANDLE,)),
        ("SetForegroundWindow", BOOL, (HANDLE,)),
        ("GetForegroundWindow", HANDLE, ()),
        ("GetWindowThreadProcessId", DWORD, (HANDLE, pointer(DWORD))),
        ("GetFocus", HANDLE, ()),
        ("GetAsyncKeyState", c.c_int16, (c.c_int,)),
        ("SendInput", DWORD, (DWORD, pointer(Input), c.c_int)),
        ("GetMessageExtraInfo", LPARAM, ()),
        ("PeekMessageW", BOOL, (pointer(Message), HANDLE, DWORD, DWORD, DWORD)),
        ("DispatchMessageW", LPARAM, (pointer(Message),)),
        ("BeginPaint", HANDLE, (HANDLE, pointer(Paint))),
        ("EndPaint", BOOL, (HANDLE, pointer(Paint))),
        ("GetClientRect", BOOL, (HANDLE, pointer(Rect))),
        ("FillRect", c.c_int, (HANDLE, pointer(Rect), HANDLE)),
        ("GetDC", HANDLE, (HANDLE,)),
        ("ReleaseDC", c.c_int, (HANDLE, HANDLE)),
        ("PrintWindow", BOOL, (HANDLE, HANDLE, DWORD)),
    ):
        bind(api, user, name, result, *args)
    bind(api, kernel, "GetCurrentThreadId", DWORD)
    bind(api, kernel, "GetModuleHandleW", HANDLE, c.c_wchar_p)
    bind(api, kernel, "ProcessIdToSessionId", BOOL, DWORD, pointer(DWORD))
    bind(api, wts, "WTSQuerySessionInformationW", BOOL,
         HANDLE, DWORD, c.c_int, pointer(HANDLE), pointer(DWORD))
    bind(api, wts, "WTSFreeMemory", None, HANDLE)
    for name, result, args in (
        ("CreateSolidBrush", HANDLE, (DWORD,)),
        ("CreateCompatibleDC", HANDLE, (HANDLE,)),
        ("CreateCompatibleBitmap", HANDLE, (HANDLE, c.c_int, c.c_int)),
        ("SelectObject", HANDLE, (HANDLE, HANDLE)),
        ("PatBlt", BOOL, (HANDLE, c.c_int, c.c_int, c.c_int, c.c_int, DWORD)),
        ("GetPixel", DWORD, (HANDLE, c.c_int, c.c_int)),
        ("DeleteObject", BOOL, (HANDLE,)),
        ("DeleteDC", BOOL, (HANDLE,)),
    ):
        bind(api, gdi, name, result, *args)
    return api


def active_desktop(api):
    # An OpenInputDesktop handle alone is insufficient in a disconnected session.
    input_desktop = api.OpenInputDesktop(0, False, 1)  # DESKTOP_READOBJECTS
    require(input_desktop, "OpenInputDesktop unavailable")
    try:
        current = api.GetThreadDesktop(api.GetCurrentThreadId())
        for desktop in (input_desktop, current):
            receives_input, size = BOOL(), DWORD()
            require(desktop and api.GetUserObjectInformationW(
                desktop, 6, c.byref(receives_input), c.sizeof(BOOL), c.byref(size)
            ) and receives_input.value, "thread/input desktop is not receiving input")
    finally:
        api.CloseDesktop(input_desktop)


def active_session(api, pid):
    session = DWORD()
    require(api.ProcessIdToSessionId(pid, c.byref(session)) and session.value != 0,
            "interactive non-session-zero process required")
    info, size = HANDLE(), DWORD()
    require(api.WTSQuerySessionInformationW(None, session.value, 8, c.byref(info), c.byref(size)),
            "WTS connection state unavailable")  # WTSConnectState
    try:
        require(info.value and size.value >= c.sizeof(c.c_int32)
                and c.cast(info, c.POINTER(c.c_int32)).contents.value == 0,
                "session is not WTSActive")
    finally:
        api.WTSFreeMemory(info)
    active_desktop(api)


def owned_foreground(api, hwnd, pid):
    owner = DWORD()
    require(hwnd and api.GetForegroundWindow() == hwnd
            and api.GetWindowThreadProcessId(hwnd, c.byref(owner))
            and owner.value == pid and api.GetFocus() == hwnd
            and api.GetForegroundWindow() == hwnd,
            "owned foreground/focus check failed")


def send_f13(api, hwnd, pid, marker):
    require(c.sizeof(Input) == (40 if c.sizeof(HANDLE) == 8 else 28), "unexpected INPUT ABI")
    events = (Input * 2)()
    for event, flags in zip(events, (0, 2)):  # INPUT_KEYBOARD, KEYEVENTF_KEYUP
        event.kind = 1
        event.payload.keyboard = KeyboardInput(F13, 0, flags, 0, marker)
    active_desktop(api)
    require(not any(api.GetAsyncKeyState(key) & 0x8000
                    for key in (0x10, 0x11, 0x12, 0x5B, 0x5C, F13)),
            "modifier/F13 already held; no input sent")
    # SendInput is not HWND-targeted. Do not bypass foreground restrictions or retry.
    owned_foreground(api, hwnd, pid)
    require(api.SendInput(2, events, c.sizeof(Input)) == 2,
            "SendInput did not insert the complete F13 pair")


def wait_for(api, predicate, phase):
    deadline = time.monotonic() + 5
    message = Message()
    while time.monotonic() < deadline:
        for _ in range(128):  # Bound each message drain as well as the wait.
            if not api.PeekMessageW(c.byref(message), None, 0, 0, 1):
                break
            api.DispatchMessageW(c.byref(message))
        if predicate():
            return
        time.sleep(0.01)
    raise RuntimeError(phase + " timed out")


def capture_client(api, hwnd, pid):
    owned_foreground(api, hwnd, pid)
    rect = Rect()
    require(api.GetClientRect(hwnd, c.byref(rect)), "client rectangle unavailable")
    width, height = rect.right, rect.bottom
    require(8 <= width <= 1024 and 8 <= height <= 1024, "unexpected synthetic client size")
    with ExitStack() as cleanup:
        source = api.GetDC(hwnd)
        require(source, "owned window DC unavailable")
        cleanup.callback(api.ReleaseDC, hwnd, source)
        dest = api.CreateCompatibleDC(source)
        require(dest, "memory DC unavailable")
        cleanup.callback(api.DeleteDC, dest)
        bitmap = api.CreateCompatibleBitmap(source, width, height)
        require(bitmap, "memory bitmap unavailable")
        cleanup.callback(api.DeleteObject, bitmap)
        previous = api.SelectObject(dest, bitmap)
        require(previous and previous != HANDLE(-1).value, "bitmap selection failed")
        cleanup.callback(api.SelectObject, dest, previous)
        # Start from known black pixels so PrintWindow success alone cannot pass.
        points = ((width // 4, height // 2), (width * 3 // 4, height // 2))
        require(api.PatBlt(dest, 0, 0, width, height, 0x42)
                and all(api.GetPixel(dest, *point) == 0 for point in points),
                "memory bitmap initialization failed")  # BLACKNESS, no source DC
        # The target is only our client HWND, never a desktop DC or screen rectangle.
        require(api.PrintWindow(hwnd, dest, 1), "PrintWindow client capture unavailable")
        require(tuple(api.GetPixel(dest, *point) for point in points) == (LEFT_COLOR, RIGHT_COLOR),
                "owned client capture did not contain the synthetic colors")


def run():
    api = native_api()
    pid = os.getpid()
    active_session(api, pid)
    marker = secrets.randbits(30) + 1
    received = []
    paint_failed = False
    wndproc = c.WINFUNCTYPE(LPARAM, HANDLE, DWORD, WPARAM, LPARAM)

    class WindowClass(c.Structure):
        _fields_ = [("style", DWORD), ("procedure", wndproc),
                    ("class_extra", c.c_int), ("window_extra", c.c_int),
                    ("instance", HANDLE), ("icon", HANDLE), ("cursor", HANDLE),
                    ("background", HANDLE), ("menu", c.c_wchar_p), ("name", c.c_wchar_p)]

    with ExitStack() as cleanup:
        pmv2 = HANDLE(-4)
        old_context = api.SetThreadDpiAwarenessContext(pmv2)
        require(old_context, "per-monitor-v2 thread context unavailable")
        cleanup.callback(api.SetThreadDpiAwarenessContext, old_context)
        brushes = []
        for color in (LEFT_COLOR, RIGHT_COLOR):
            brush = api.CreateSolidBrush(color)
            require(brush, "synthetic brush unavailable")
            brushes.append(brush)
            cleanup.callback(api.DeleteObject, brush)

        def draw(hwnd, dc):
            nonlocal paint_failed
            bounds = Rect()
            if not dc or not api.GetClientRect(hwnd, c.byref(bounds)):
                paint_failed = True
                return
            middle = bounds.right // 2
            for rect, brush in zip((Rect(0, 0, middle, bounds.bottom),
                                    Rect(middle, 0, bounds.right, bounds.bottom)), brushes):
                if not api.FillRect(dc, c.byref(rect), brush):
                    paint_failed = True

        @wndproc
        def procedure(hwnd, message, wparam, lparam):
            if message == 0xF:  # WM_PAINT
                paint = Paint()
                dc = api.BeginPaint(hwnd, c.byref(paint))
                draw(hwnd, dc)
                if dc:
                    api.EndPaint(hwnd, c.byref(paint))
                return 0
            if message == 0x318:  # WM_PRINTCLIENT
                draw(hwnd, wparam)
                return 0
            if message in (KEY_DOWN, KEY_UP) and wparam == F13:
                if api.GetMessageExtraInfo() == marker:
                    received.append(message)
                return 0  # The synthetic window has no F13 command.
            return api.DefWindowProcW(hwnd, message, wparam, lparam)

        instance = api.GetModuleHandleW(None)
        name = "W2GHostedDesktopProbe" + str(pid)
        window_class = WindowClass(0, procedure, 0, 0, instance, None, None, None, None, name)
        require(instance and api.RegisterClassW(c.byref(window_class)), "window class registration failed")
        cleanup.callback(api.UnregisterClassW, name, instance)
        hwnd = api.CreateWindowExW(0, name, "Weibo2GPhotos synthetic desktop probe",
                                   0x00CF0000, 100, 100, 320, 200, None, None, instance, None)
        require(hwnd, "synthetic window creation failed")
        cleanup.callback(api.DestroyWindow, hwnd)
        context = api.GetWindowDpiAwarenessContext(hwnd)
        dpi = api.GetDpiForWindow(hwnd)
        require(dpi and api.GetAwarenessFromDpiAwarenessContext(context) == 2
                and api.AreDpiAwarenessContextsEqual(context, pmv2),
                "owned window DPI/awareness unavailable")
        print(f"Observed synthetic window: {dpi} DPI, per-monitor aware v2", flush=True)
        api.ShowWindow(hwnd, 5)
        api.UpdateWindow(hwnd)
        api.SetForegroundWindow(hwnd)  # One ordinary activation request; no workaround.
        wait_for(api, lambda: api.GetForegroundWindow() == hwnd and api.GetFocus() == hwnd,
                 "owned foreground window; no input sent")
        send_f13(api, hwnd, pid, marker)
        wait_for(api, lambda: received == [KEY_DOWN, KEY_UP], "marked F13 down/up in owned window")
        capture_client(api, hwnd, pid)
        require(not paint_failed, "synthetic paint failed")
    print("Hosted Windows desktop preflight passed: active input desktop, owned F13 receipt, "
          "owned client capture. No Studio, tray or increased-DPI layout test.")


if __name__ == "__main__":
    if (sys.platform != "win32" or os.environ.get("GITHUB_ACTIONS") != "true"
            or os.environ.get("RUNNER_ENVIRONMENT") != "github-hosted"
            or os.environ.get("RUNNER_OS") != "Windows"):
        raise SystemExit("Refusing desktop probe outside a GitHub-hosted Windows runner")
    try:
        run()
    except (RuntimeError, OSError, AttributeError) as error:
        raise SystemExit(f"Hosted Windows desktop preflight unavailable: {error}") from None
