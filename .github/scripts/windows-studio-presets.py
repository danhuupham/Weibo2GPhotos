"""Bounded native Windows Settings preset journey for the hosted synthetic fixture."""

import ctypes as c
from ctypes import wintypes as w
from contextlib import contextmanager
import os
import sys
import time

# All commands have fixed names, roles and values. No action or arbitrary data
# from an accessibility provider is interpreted as a command.
ACTIONS = ("settings", "appearance", "expand", "check-standard-option",
           "check-large-option", "check-no-large", "check-extra-large-option",
           "check-no-extra-large", "dismiss", "large", "extra-large",
           "check-large", "check-extra-large", "cancel", "check-standard",
           "dashboard", "minimize", "close")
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
function Assert-Option-Absent([string]$name) {
    $match = [System.Windows.Automation.AndCondition]::new(
        $P::new($A::NameProperty, $name),
        $P::new($A::ControlTypeProperty, [System.Windows.Automation.ControlType]::ListItem))
    if ((Owned-Root).FindAll($scope, $match).Count -ne 0) {
        throw 'Unavailable preset is still offered'
    }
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
function Invoke-Button([string]$name) {
    $target = Find-Target $name ([System.Windows.Automation.ControlType]::Button)
    $pattern = Pattern $target ([System.Windows.Automation.InvokePattern]::Pattern)
    $null = Owned-Root
    $pattern.Invoke()
}
function Check-Value($target, [string]$expected) {
    $value = Pattern $target ([System.Windows.Automation.ValuePattern]::Pattern)
    if ($value.Current.Value -cne $expected) { throw 'Unexpected preset value' }
}
$CT = [System.Windows.Automation.ControlType]
$large = 'Large (1600 ' + [char]0x00D7 + ' 900)'
$extraLarge = 'Extra Large (1920 ' + [char]0x00D7 + ' 1080)'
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
    'check-standard-option' { $null = Find-Target $standard $CT::ListItem }
    'check-large-option' { $null = Find-Target $large $CT::ListItem }
    'check-no-large' { Assert-Option-Absent $large }
    'check-extra-large-option' { $null = Find-Target $extraLarge $CT::ListItem }
    'check-no-extra-large' { Assert-Option-Absent $extraLarge }
    'dismiss' {
        $target = Find-Target 'Window size' $CT::ComboBox
        $pattern = Pattern $target ([System.Windows.Automation.ExpandCollapsePattern]::Pattern)
        $null = Owned-Root
        $pattern.Collapse()
    }
    'large' { Select-Target $large $CT::ListItem }
    'extra-large' { Select-Target $extraLarge $CT::ListItem }
    'check-large' { Check-Value (Find-Target 'Window size' $CT::ComboBox) $large }
    'check-extra-large' { Check-Value (Find-Target 'Window size' $CT::ComboBox) $extraLarge }
    'check-standard' { Check-Value (Find-Target 'Window size' $CT::ComboBox) $standard }
    'cancel' { Invoke-Button 'Cancel preview' }
    'minimize' { Invoke-Button 'Minimize' }
    'close' { Invoke-Button 'Close' }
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


def client_can_fit(api, hwnd, smoke, dpi, logical_size=(1280, 720)):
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
    return fits_client((work.right - work.left, work.bottom - work.top), frame, dpi, logical_size)


def perform_action(step, smoke, home, env, client):
    require(step in ACTIONS, "unexpected fixture action")
    context = dict(env, W2G_UIA_PRESET_STEP=step, W2G_UIA_CLIENT="|".join(map(str, client)))
    result = smoke.uia_client(home, context, smoke.UIA_INIT + UIA_ACTION + smoke.UIA_END, 18.)
    require(result.returncode == 0 and result.stdout.decode("utf-8-sig").strip() == "PRESET_ACTION_OK",
            f"UIA action {step} failed ({smoke.uia_failure(result.stdout)})")


def verify(api, hwnd, assert_owned, smoke, home, env, client):
    assert_owned()
    dpi = api.GetDpiForWindow(hwnd)
    if not client_can_fit(api, hwnd, smoke, dpi):
        print("UNSUPPORTED native preset transition: hosted monitor work area cannot fit Standard at observed DPI.", flush=True)
        return None
    require(matches_client(client, dpi, (1280, 720)), "expected Standard before preset transition")
    fits_large = client_can_fit(api, hwnd, smoke, dpi, (1600, 900))
    fits_extra_large = client_can_fit(api, hwnd, smoke, dpi, (1920, 1080))
    require(not fits_extra_large or fits_large, "inconsistent native preset fit")

    def action(step):
        assert_owned()
        perform_action(step, smoke, home, env, smoke.client_box(api, hwnd))
        assert_owned()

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

    for step in ("settings", "appearance", "expand", "check-standard-option"):
        action(step)
    action("check-large-option" if fits_large else "check-no-large")
    action("check-extra-large-option" if fits_extra_large else "check-no-extra-large")
    if not fits_large:
        action("dismiss")
        action("check-standard")
        action("dashboard")
        return False

    # Exercise the largest actually available choice, then return to Standard.
    choice = "extra-large" if fits_extra_large else "large"
    logical_size = (1920, 1080) if fits_extra_large else (1600, 900)
    action(choice)
    wait_size(logical_size)
    action(f"check-{choice}")
    preview = smoke.client_box(api, hwnd)
    result = smoke.uia_client(home, env, smoke.READ_UIA, 20.)
    assert_owned()
    require(result.returncode == 0 and smoke.navigation_ready(
        smoke.parse_uia_rows(result.stdout), preview, "Settings") and smoke.client_box(api, hwnd) == preview,
        "native larger preset preview did not retain six visible enabled Settings navigation rows")
    action("cancel")
    wait_size((1280, 720))
    action("check-standard")
    action("dashboard")
    print(f"Verified actual native preset preview at {logical_size[0]}x{logical_size[1]} logical pixels.", flush=True)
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


def display_mode_candidates(modes, original, work_extent, dpi, logical_size=(1280, 720)):
    # Select only driver-enumerated modes with room for the desired client,
    # the observed work-area reduction, and a conservative frame allowance.
    # The actual HWND still supplies authoritative frame and DPI after launch.
    reserve = (max(0, original.width - work_extent[0]),
               max(0, original.height - work_extent[1]))
    required = tuple((logical * dpi + 95) // 96 + margin for logical, margin
                     in zip((logical_size[0] + 16, logical_size[1] + 48), reserve, strict=True))
    def fitting(mode):
        return mode.bits >= 32 and mode.width >= required[0] and mode.height >= required[1]

    if fitting(original):
        return True, []
    candidates = sorted((mode for mode in modes if fitting(mode)),
                        key=lambda value: (value.width * value.height, value.width,
                                           value.frequency != original.frequency))
    return False, candidates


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
    api.SetThreadDpiAwarenessContext.argtypes = (w.HANDLE,)
    api.SetThreadDpiAwarenessContext.restype = w.HANDLE
    api.GetDpiForSystem.argtypes = ()
    api.GetDpiForSystem.restype = w.UINT
    api.SystemParametersInfoW.argtypes = (w.UINT, w.UINT, w.LPVOID, w.UINT)
    api.SystemParametersInfoW.restype = w.BOOL
    require(c.sizeof(DisplayMode) == 220, "unexpected Windows DEVMODEW layout")

    def mode(index):
        value = DisplayMode()
        value.size = c.sizeof(value)
        if not api.EnumDisplaySettingsW(None, index, c.byref(value)):
            return False, None
        # Do not pass a truncated driver-private extension to ChangeDisplaySettings.
        return True, value if value.size == c.sizeof(value) and value.extra == 0 else None

    _, original = mode(0xffffffff)  # ENUM_CURRENT_SETTINGS
    changed = False
    previous_dpi_context = api.SetThreadDpiAwarenessContext(w.HANDLE(-4))
    try:
        work = w.RECT()
        dpi = api.GetDpiForSystem() if previous_dpi_context else 0
        work_ok = previous_dpi_context and api.SystemParametersInfoW(0x0030, 0, c.byref(work), 0)
        if original is None or not work_ok or not dpi:
            print("Hosted current display mode or work area could not be safely queried; actual preset fit will be checked.", flush=True)
        else:
            extent = work.right - work.left, work.bottom - work.top
            print(f"Hosted current display {original.width}x{original.height}, work area {extent[0]}x{extent[1]}, system DPI={dpi}.", flush=True)
            modes = []
            enumerated = 0
            for index in range(512):
                exists, candidate = mode(index)
                if not exists:
                    break
                enumerated += 1
                if candidate is not None:
                    modes.append(candidate)
            current_fits, candidates = display_mode_candidates(modes, original, extent, dpi, (1920, 1080))
            if not current_fits:
                for logical_size in ((1600, 900), (1280, 720)):
                    _, smaller_candidates = display_mode_candidates(modes, original, extent, dpi, logical_size)
                    candidates.extend(mode for mode in smaller_candidates if mode not in candidates)
            print(f"Hosted display modes enumerated={enumerated}, usable={len(modes)}, fitting-alternatives={len(candidates)}.", flush=True)
            if not current_fits:
                for candidate in candidates:
                    # Use CDS_TEST first and never write the registry.
                    if api.ChangeDisplaySettingsW(c.byref(candidate), 2) == 0 and api.ChangeDisplaySettingsW(
                            c.byref(candidate), 0) == 0:
                        changed = True
                        print(f"Hosted display temporarily enlarged using supported mode {candidate.width}x{candidate.height}.", flush=True)
                        break
                if not changed:
                    print("Hosted display mode could not be enlarged; actual preset fit will be checked.", flush=True)
        yield
    finally:
        try:
            if changed:
                require(api.ChangeDisplaySettingsW(c.byref(original), 0) == 0, "could not restore hosted display mode")
        finally:
            if previous_dpi_context:
                require(api.SetThreadDpiAwarenessContext(previous_dpi_context), "could not restore probe DPI context")
