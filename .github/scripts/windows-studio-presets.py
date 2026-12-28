"""Bounded native Windows Settings preset journey for the hosted synthetic fixture."""

import ctypes as c
from ctypes import wintypes as w
from contextlib import contextmanager
import os
import sys
import time

# All commands have fixed names, roles and values. No action or arbitrary data
# from an accessibility provider is interpreted as a command.
ACTIONS = ("settings", "appearance", "expand", "small", "cancel", "check-standard", "dashboard")
UIA_ACTION = r"""
Mark-Stage 'from_handle'
$hwnd = [IntPtr]([long]$env:W2G_UIA_HWND)
$owner = [int]$env:W2G_UIA_PID
$scope = [System.Windows.Automation.TreeScope]::Descendants
[double[]]$client = $env:W2G_UIA_CLIENT.Split('|')
if ($client.Length -ne 4 -or $client[2] -le 0 -or $client[3] -le 0) { throw 'Invalid fixture rectangle' }
function Owned-Root {
    $root = $A::FromHandle($hwnd)
    if ($null -eq $root -or $root.Current.ProcessId -ne $owner -or
        $root.Current.NativeWindowHandle -ne $hwnd.ToInt32()) { throw 'Preset root ownership mismatch' }
    return $root
}
function Find-Target([string]$name, $role) {
    Mark-Stage 'conditions'
    $match = [System.Windows.Automation.AndCondition]::new(
        $P::new($A::NameProperty, $name),
        $P::new($A::ControlTypeProperty, $role))
    $deadline = [DateTime]::UtcNow.AddSeconds(6)
    do {
        Mark-Stage 'find_all'
        $nodes = (Owned-Root).FindAll($scope, $match)
        if ($nodes.Count -gt 1) { throw 'Ambiguous preset target' }
        if ($nodes.Count -eq 1) {
            $node = $nodes[0]
            $current = $node.Current
            $box = $current.BoundingRectangle
            if ($current.ProcessId -ne $owner -or $current.Name -cne $name -or
                $current.ControlType -ne $role) { throw 'Preset target identity changed' }
            if ($current.IsEnabled -and -not $current.IsOffscreen -and
                $box.Width -gt 0 -and $box.Height -gt 0 -and
                $box.Left -ge $client[0] -and $box.Top -ge $client[1] -and
                $box.Right -le ($client[0] + $client[2]) -and
                $box.Bottom -le ($client[1] + $client[3])) {
                return $node
            }
        }
        [Threading.Thread]::Sleep(100)
    } while ([DateTime]::UtcNow -lt $deadline)
    throw 'No unique visible, enabled preset target'
}
function Pattern($node, $kind) {
    $result = $null
    if (-not $node.TryGetCurrentPattern($kind, [ref]$result)) { throw 'Expected UIA pattern unavailable' }
    return $result
}
function Select-Target([string]$name, $role) {
    $target = Find-Target $name $role
    $pattern = Pattern $target ([System.Windows.Automation.SelectionItemPattern]::Pattern)
    if ($pattern.Current.IsSelected) { throw 'Unexpected already selected target' }
    $null = Owned-Root
    Mark-Stage 'nodes'
    $pattern.Select()
}
function Check-Value($target, [string]$expected) {
    $value = Pattern $target ([System.Windows.Automation.ValuePattern]::Pattern)
    if ($value.Current.Value -cne $expected) { throw 'Unexpected preset value' }
}
$CT = [System.Windows.Automation.ControlType]
$small = 'Small (960 ' + [char]0x00D7 + ' 560)'
$standard = 'Standard (1280 ' + [char]0x00D7 + ' 720)'
switch ($env:W2G_UIA_PRESET_STEP) {
    'settings' { Select-Target 'Settings' $CT::TreeItem }
    'appearance' { Select-Target 'Appearance & accessibility' $CT::TreeItem }
    'expand' {
        $target = Find-Target 'Window size' $CT::ComboBox
        Check-Value $target $standard
        $pattern = Pattern $target ([System.Windows.Automation.ExpandCollapsePattern]::Pattern)
        if ($pattern.Current.ExpandCollapseState -ne [System.Windows.Automation.ExpandCollapseState]::Collapsed) {
            throw 'Preset picker already open'
        }
        $null = Owned-Root
        $pattern.Expand()
    }
    'small' { Select-Target $small $CT::ListItem }
    'check-standard' { Check-Value (Find-Target 'Window size' $CT::ComboBox) $standard }
    'cancel' {
        $target = Find-Target 'Cancel preview' $CT::Button
        $pattern = Pattern $target ([System.Windows.Automation.InvokePattern]::Pattern)
        $null = Owned-Root
        $pattern.Invoke()
    }
    'dashboard' { Select-Target 'Dashboard' $CT::TreeItem }
    default { throw 'Unexpected preset test stage' }
}
Mark-Stage 'serialize'
[Console]::Out.WriteLine('PRESET_ACTION_OK')
"""


def require(condition, message):
    if not condition:
        raise RuntimeError(message)


def fits_client(work_size, frame_size, dpi, logical_size):
    return dpi > 0 and all(work >= frame + logical * dpi / 96
                           for work, frame, logical in zip(work_size, frame_size, logical_size, strict=True))


def matches_client(client, dpi, logical_size):
    return dpi > 0 and all(abs(actual - logical * dpi / 96) <= 1
                           for actual, logical in zip(client[2:], logical_size, strict=True))


def client_can_fit(api, hwnd, smoke, dpi):
    client = smoke.client_box(api, hwnd)
    outer = w.RECT()
    require(api.GetWindowRect(hwnd, c.byref(outer)), "native preset frame unavailable")
    monitor = smoke.MonitorInfo()
    monitor.size = c.sizeof(monitor)
    nearest = api.MonitorFromWindow(hwnd, 2)
    require(nearest and api.GetMonitorInfoW(nearest, c.byref(monitor)), "native preset monitor work area unavailable")
    work = monitor.work
    frame = (outer.right - outer.left - client[2], outer.bottom - outer.top - client[3])
    require(min(frame) >= 0, "native preset frame invalid")
    return fits_client((work.right - work.left, work.bottom - work.top), frame, dpi, (1280, 720))


def verify(api, hwnd, assert_owned, smoke, home, env, client):
    assert_owned()
    dpi = api.GetDpiForWindow(hwnd)
    if not client_can_fit(api, hwnd, smoke, dpi):
        print("UNSUPPORTED native preset transition: hosted monitor work area cannot fit Standard at observed DPI.", flush=True)
        return False
    require(matches_client(client, dpi, (1280, 720)), "expected Standard before preset transition")

    def action(step):
        require(step in ACTIONS, "unexpected fixture action")
        assert_owned()
        current = smoke.client_box(api, hwnd)
        context = dict(env, W2G_UIA_PRESET_STEP=step, W2G_UIA_CLIENT="|".join(map(str, current)))
        result = smoke.uia_client(home, context, smoke.UIA_INIT + UIA_ACTION + smoke.UIA_END, 18.)
        assert_owned()
        require(result.returncode == 0 and result.stdout.decode("utf-8-sig").strip() == "PRESET_ACTION_OK",
                f"Preset journey {step} failed ({smoke.uia_failure(result.stdout)})")

    def wait_size(logical):
        deadline = time.monotonic() + 8
        while True:
            assert_owned()
            require(not api.IsZoomed(hwnd) and api.GetDpiForWindow(hwnd) == dpi,
                    "preset journey unexpectedly maximized or moved to another DPI")
            current = smoke.client_box(api, hwnd)
            if matches_client(current, dpi, logical):
                smoke.verify_fixed_native_frame(api, hwnd)
                return
            require(time.monotonic() < deadline, "native client did not change to the selected preset")
            time.sleep(0.1)

    # Start at Standard so all Appearance controls can fit before opening the
    # picker. The Compact preview keeps the Cancel action visible in its footer.
    for step in ("settings", "appearance", "expand", "small"):
        action(step)
    wait_size((960, 560))
    compact = smoke.client_box(api, hwnd)
    result = smoke.uia_client(home, env, smoke.READ_UIA, 20.)
    assert_owned()
    require(result.returncode == 0 and smoke.navigation_ready(
        smoke.parse_uia_rows(result.stdout), compact, "Settings") and smoke.client_box(api, hwnd) == compact,
        "native Compact preview did not retain six visible enabled Settings navigation rows")
    action("cancel")
    wait_size((1280, 720))
    action("check-standard")
    action("dashboard")
    return True


# DEVMODEW display fields, matching winuser.h; no registry modification.
class DisplayMode(c.Structure):
    _fields_ = (
        ("device", w.WCHAR * 32), ("spec", w.WORD), ("driver", w.WORD),
        ("size", w.WORD), ("extra", w.WORD), ("fields", w.DWORD),
        ("display_union", c.c_byte * 16), ("color", w.SHORT), ("duplex", w.SHORT),
        ("y_resolution", w.SHORT), ("tt", w.SHORT), ("collate", w.SHORT),
        ("form_name", w.WCHAR * 32), ("log_pixels", w.WORD),
        ("bits", w.DWORD), ("width", w.DWORD), ("height", w.DWORD),
        ("flags", w.DWORD), ("frequency", w.DWORD), ("icm_method", w.DWORD),
        ("icm_intent", w.DWORD), ("media", w.DWORD), ("dither", w.DWORD),
        ("reserved1", w.DWORD), ("reserved2", w.DWORD), ("panning_width", w.DWORD),
        ("panning_height", w.DWORD),
    )


@contextmanager
def roomy_hosted_desktop():
    # Never change display modes on a developer machine or a self-hosted runner.
    require(sys.platform == "win32" and os.environ.get("GITHUB_ACTIONS") == "true"
            and os.environ.get("RUNNER_ENVIRONMENT") == "github-hosted"
            and os.environ.get("RUNNER_OS") == "Windows", "Refusing display change outside hosted Windows")
    api = c.WinDLL("user32", use_last_error=True)
    api.EnumDisplaySettingsW.argtypes = (w.LPCWSTR, w.DWORD, c.POINTER(DisplayMode))
    api.EnumDisplaySettingsW.restype = w.BOOL
    api.ChangeDisplaySettingsW.argtypes = (c.POINTER(DisplayMode), w.DWORD)
    api.ChangeDisplaySettingsW.restype = w.LONG
    require(c.sizeof(DisplayMode) == 220, "unexpected Windows DEVMODEW layout")

    def mode(index):
        value = DisplayMode()
        value.size = c.sizeof(value)
        if not api.EnumDisplaySettingsW(None, index, c.byref(value)):
            return None
        # Don't pass a truncated driver-private extension to ChangeDisplaySettings.
        return value if value.size == c.sizeof(value) and value.extra == 0 else None

    original = mode(0xffffffff)  # ENUM_CURRENT_SETTINGS
    changed = False
    try:
        if original is not None and (original.width < 1920 or original.height < 1080):
            # Pick an actually enumerated 1920x1080 (or 2560x1440 for higher
            # scaling) 32-bit mode. CDS_TEST precedes a dynamic, non-registry
            # ChangeDisplaySettings. Never apply unsupported modes.
            modes = []
            for index in range(512):
                candidate = mode(index)
                if candidate is None:
                    break
                if candidate.bits >= 32 and (candidate.width, candidate.height) in ((1920, 1080), (2560, 1440)):
                    modes.append(candidate)
            for candidate in sorted(modes, key=lambda value: (
                    value.width != 1920, value.frequency != original.frequency)):
                if api.ChangeDisplaySettingsW(c.byref(candidate), 2) == 0 and api.ChangeDisplaySettingsW(
                        c.byref(candidate), 0) == 0:
                    changed = True
                    print("Hosted display mode temporarily enlarged using a supported native mode.", flush=True)
                    break
            if not changed:
                print("Hosted display mode could not be enlarged; actual preset fit will be checked.", flush=True)
        yield
    finally:
        if changed:
            require(api.ChangeDisplaySettingsW(c.byref(original), 0) == 0, "could not restore hosted display mode")
