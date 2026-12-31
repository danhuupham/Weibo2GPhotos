#!/usr/bin/env python3
"""Hosted-only real Studio minimized startup and single-instance Show smoke."""

import ctypes as c
from ctypes import wintypes as w
from contextlib import closing
import hashlib
import importlib.util
import json
import math
import os
from pathlib import Path
import sqlite3
import shutil
import subprocess
import sys
import tempfile
import time
from unittest.mock import Mock, patch

def load_preset_journey():
    spec = importlib.util.spec_from_file_location("native_presets", Path(__file__).with_name("windows-studio-presets.py"))
    helper = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(helper)
    return helper


TITLE = "Weibo2GPhotos Studio"
ALBUM = "Synthetic Studio smoke"
# Win32 window styles. A disabled resize frame must not also disable minimize.
WS_THICKFRAME, WS_MAXIMIZEBOX, WS_MINIMIZEBOX = 0x40000, 0x10000, 0x20000
NAVIGATION = ("Dashboard", "Photos", "Albums", "Issues", "History", "Settings")
DASHBOARD_CONTROL = "3D"  # Default Dashboard-only upload-activity chart range button.
UIA_NAMES = NAVIGATION + (DASHBOARD_CONTROL,)
UIA_STAGES = ("startup", "framework", "load_types", "load_client", "resolve_types", "loaded",
              "from_handle", "conditions", "find_all", "nodes", "serialize")
UIA_INIT = r"""
$ErrorActionPreference = 'Stop'
[Console]::OutputEncoding = [Text.UTF8Encoding]::new($false)
# The marker is in our disposable fixture home. It contains only a fixed stage
# name even if the client is killed during a blocking UI Automation call.
function Mark-Stage([string]$name) {
    $script:stage = $name
    [IO.File]::WriteAllText($env:W2G_UIA_STAGE_PATH, $name)
}
$stage = 'startup'
try {
Mark-Stage 'startup'
if ([Threading.Thread]::CurrentThread.GetApartmentState() -ne [Threading.ApartmentState]::MTA) { throw 'Expected MTA UIA client' }
# Resolve only the WPF assemblies installed alongside this running Framework.
# Do not invoke Add-Type's name resolver or search/download other assemblies.
Mark-Stage 'framework'
$runtime = [Runtime.InteropServices.RuntimeEnvironment]::GetRuntimeDirectory()
$typesPath = [IO.Path]::Combine($runtime, 'WPF', 'UIAutomationTypes.dll')
$clientPath = [IO.Path]::Combine($runtime, 'WPF', 'UIAutomationClient.dll')
if (-not [IO.File]::Exists($typesPath) -or -not [IO.File]::Exists($clientPath)) {
    [Console]::Out.WriteLine('UIA_ERROR:framework:MissingInstalledAssembly')
    exit 1
}
Mark-Stage 'load_types'
$types = [Reflection.Assembly]::LoadFrom($typesPath)
if ($types.GetName().Name -ne 'UIAutomationTypes') { throw 'Unexpected assembly identity' }
Mark-Stage 'load_client'
$client = [Reflection.Assembly]::LoadFrom($clientPath)
if ($client.GetName().Name -ne 'UIAutomationClient') { throw 'Unexpected assembly identity' }
Mark-Stage 'resolve_types'
$null = $types.GetType('System.Windows.Automation.ControlType', $true)
$null = $client.GetType('System.Windows.Automation.SelectionItemPattern', $true)
$A = $client.GetType('System.Windows.Automation.AutomationElement', $true)
$P = $client.GetType('System.Windows.Automation.PropertyCondition', $true)
"""
UIA_END = r"""
} catch {
    [Console]::Out.WriteLine("UIA_ERROR:${stage}:" + $_.Exception.GetType().Name)
    exit 1
}
"""
UIA_PREFLIGHT = UIA_INIT + r"""
Mark-Stage 'loaded'
[Console]::Out.WriteLine('UIA_PREFLIGHT_OK')
""" + UIA_END
READ_UIA = UIA_INIT + r"""
Mark-Stage 'from_handle'
$root = $A::FromHandle([IntPtr]([long]$env:W2G_UIA_HWND))
$owner = [int]$env:W2G_UIA_PID
if ($null -eq $root -or $root.Current.ProcessId -ne $owner) { throw 'UIA root owner mismatch' }
# Avoid PowerShell Utility module cmdlets: loading that module stalled the
# previous probe at Add-Type and the next probe before FindAll.
Mark-Stage 'conditions'
[string[]]$names = $env:W2G_UIA_NAMES.Split([char]'|')
if ($names.Length -ne 7) { throw 'Unexpected fixture name set' }
$conditions = @()
foreach ($name in $names) {
    $conditions += $P::new($A::NameProperty, $name)
}
$match = [System.Windows.Automation.OrCondition]::new([System.Windows.Automation.Condition[]]$conditions)
Mark-Stage 'find_all'
$nodes = $root.FindAll([System.Windows.Automation.TreeScope]::Descendants, $match)
if ($nodes.Count -gt 64) { throw 'Too many matching UIA elements' }
Mark-Stage 'nodes'
$records = [Collections.Generic.List[string]]::new()
$culture = [Globalization.CultureInfo]::InvariantCulture
foreach ($node in $nodes) {
    $current = $node.Current
    if ($current.ProcessId -ne $owner) { throw 'UIA descendant owner mismatch' }
    $nameIndex = [Array]::IndexOf($names, [string]$current.Name)
    if ($nameIndex -lt 0) { throw 'Matching UIA name changed' }
    $kind = $null
    $selected = -1
    if ($nameIndex -lt 6 -and $current.ControlType -eq [System.Windows.Automation.ControlType]::TreeItem) {
        $kind = 'ControlType.TreeItem'
        $selection = $null
        if ($node.TryGetCurrentPattern([System.Windows.Automation.SelectionItemPattern]::Pattern, [ref]$selection)) {
            $selected = [int]$selection.Current.IsSelected
        }
    } elseif ($nameIndex -eq 6 -and $current.ControlType -eq [System.Windows.Automation.ControlType]::Button) {
        $kind = 'ControlType.Button'
    }
    if ($null -eq $kind) { continue }
    # Only emit the allowlisted name index, known role, flags and invariant
    # coordinates of owned nodes; never emit arbitrary UIA names or values.
    $box = $current.BoundingRectangle
    $visible = [int](-not $current.IsOffscreen)
    $enabled = [int]$current.IsEnabled
    [string[]]$fields = @('UIA_ROW', $nameIndex.ToString($culture), $kind, $visible.ToString($culture),
        $enabled.ToString($culture), $selected.ToString($culture), ([double]$box.X).ToString('R', $culture),
        ([double]$box.Y).ToString('R', $culture), ([double]$box.Width).ToString('R', $culture),
        ([double]$box.Height).ToString('R', $culture))
    $records.Add([string]::Join('|', $fields))
}
Mark-Stage 'serialize'
foreach ($record in $records) { [Console]::Out.WriteLine($record) }
[Console]::Out.WriteLine('UIA_OK')
""" + UIA_END


def require(condition, description):
    if not condition:
        raise RuntimeError(description)


def probe_before_deadline(deadline, limit, probe):
    remaining = deadline - time.monotonic()
    if remaining <= 0:
        return None
    try:
        return probe(min(remaining, limit))
    except subprocess.TimeoutExpired:
        # Readiness is polled; an individual timed-out subprocess is not ready.
        return None


def uia_failure(output):
    parts = output.decode("utf-8-sig", errors="replace").strip().split(":")
    if (len(parts) == 3 and parts[0] == "UIA_ERROR"
            and parts[1] in UIA_STAGES
            and len(parts[2]) <= 64 and parts[2].isascii() and parts[2].isidentifier()):
        return f"UIA {parts[1]}: {parts[2]}"
    return "UIA query exited nonzero"


def uia_timeout_stage(path):
    try:
        value = path.read_text(encoding="utf-8")
    except (OSError, UnicodeError):
        return "startup"
    return value if value in UIA_STAGES else "unknown"


def parse_uia_rows(output):
    lines = output.decode("utf-8-sig").splitlines()
    require(0 < len(lines) <= 65 and lines[-1] == "UIA_OK", "invalid UIA response count or completion marker")
    rows = []
    seen = set()
    for line in lines[:-1]:
        fields = line.split("|")
        require(len(fields) == 10 and fields[0] == "UIA_ROW", "invalid UIA row format")
        _, index, kind, visible, enabled, selected, *bounds = fields
        require(index in tuple(str(i) for i in range(len(UIA_NAMES))), "unknown UIA name index")
        index = int(index)
        require(kind == ("ControlType.TreeItem" if index < len(NAVIGATION) else "ControlType.Button"),
                "unexpected UIA role")
        require(index not in seen, "duplicate UIA row")
        seen.add(index)
        require(visible in ("0", "1") and enabled in ("0", "1") and selected in ("-1", "0", "1"),
                "invalid UIA row flags")
        try:
            rect = [float(value) for value in bounds]
        except ValueError:
            raise RuntimeError("invalid UIA row bounds") from None
        require(all(math.isfinite(value) for value in rect), "non-finite UIA row bounds")
        rows.append(dict(name=UIA_NAMES[index], kind=kind, rect=rect, visible=visible == "1", enabled=enabled == "1",
                         selected=None if selected == "-1" else selected == "1"))
    return rows


def valid_bounds(node, client):
    rect = node.get("rect", [])
    return (node.get("visible") is True and len(rect) == 4
            and all(isinstance(value, (int, float)) and math.isfinite(value) for value in rect)
            and rect[2] > 0 and rect[3] > 0
            and client[0] <= rect[0] and rect[0] + rect[2] <= client[0] + client[2]
            and client[1] <= rect[1] and rect[1] + rect[3] <= client[1] + client[3])


def navigation_ready(nodes, client, workspace="Dashboard"):
    rows = []
    for name in NAVIGATION:
        matches = [node for node in nodes if node.get("kind") == "ControlType.TreeItem"
                   and node.get("name") == name]
        if (len(matches) != 1 or not valid_bounds(matches[0], client) or matches[0].get("enabled") is not True
                or matches[0].get("selected") is not (name == workspace)):
            return False
        rows.append(matches[0]["rect"])
    # The Settings preview must keep all six rows, while the
    # Dashboard requires its independent chart control as well.
    if workspace != "Dashboard":
        return all(a[1] + a[3] <= b[1] for a, b in zip(rows, rows[1:]))
    # Independently require a real Dashboard chart control in the main workspace.
    chart = [node for node in nodes if node.get("kind") == "ControlType.Button"
             and node.get("name") == DASHBOARD_CONTROL]
    return (len(chart) == 1 and valid_bounds(chart[0], client) and chart[0].get("enabled") is True
            and all(row[0] + row[2] <= chart[0]["rect"][0] for row in rows)
            and all(a[1] + a[3] <= b[1] for a, b in zip(rows, rows[1:])))


def navigation_summary(nodes, client):
    rows = [node for node in nodes if node.get("kind") == "ControlType.TreeItem"
            and node.get("name") in NAVIGATION]
    chart = [node for node in nodes if node.get("kind") == "ControlType.Button"
             and node.get("name") == DASHBOARD_CONTROL]
    return (f"{len(rows)} matching rows, {sum(valid_bounds(row, client) for row in rows)} in client, "
            f"{sum(row.get('selected') is True for row in rows)} selected; "
            f"{len(chart)} chart controls, {sum(valid_bounds(node, client) for node in chart)} in client")


def fixed_style(style):
    return bool(style & WS_MINIMIZEBOX) and not (style & (WS_THICKFRAME | WS_MAXIMIZEBOX))


def compact_client(width, height, dpi):
    # Width/height are physical pixels on a per-monitor-v2 observation thread.
    # Allow a fractional-pixel rounding difference, not a title bar or frame.
    return dpi > 0 and all(abs(physical - logical * dpi / 96) <= 1
                           for physical, logical in ((width, 960), (height, 560)))


def unavailable_caption_control(state):
    # STATE_SYSTEM_UNAVAILABLE | STATE_SYSTEM_INVISIBLE | STATE_SYSTEM_OFFSCREEN.
    return bool(state & 0x18001)


def pack_screen_point(x, y):
    require(-32768 <= x <= 32767 and -32768 <= y <= 32767, "hosted hit-test range invalid")
    return ((y & 0xffff) << 16) | (x & 0xffff)



def preset_preview_self_test(presets):
    for fits_large, fits_extra_large in ((True, True), (True, False), (False, False)):
        client = [0, 0, 1280, 720]
        steps = []
        api = Mock()
        api.GetDpiForWindow.return_value = 96
        api.IsZoomed.return_value = False
        smoke = Mock()
        smoke.client_box.side_effect = lambda *_: tuple(client)
        smoke.uia_client.return_value = Mock(returncode=0, stdout=b"")
        smoke.navigation_ready.return_value = True

        def action(step, *_):
            steps.append(step)
            if step == "extra-large":
                client[2:] = [1920, 1080]
            elif step == "large":
                client[2:] = [1600, 900]
            elif step == "cancel":
                client[2:] = [1280, 720]

        with patch.object(presets, "client_can_fit", side_effect=[True, fits_large, fits_extra_large]), \
                patch.object(presets, "perform_action", side_effect=action), patch("builtins.print"):
            changed = presets.verify(api, 123, Mock(), smoke, None, {}, tuple(client))
        expected = ["settings", "appearance", "expand", "check-standard-option",
                    "check-large-option" if fits_large else "check-no-large",
                    "check-extra-large-option" if fits_extra_large else "check-no-extra-large"]
        if fits_large:
            choice = "extra-large" if fits_extra_large else "large"
            expected.extend([choice, f"check-{choice}", "cancel"])
        else:
            expected.append("dismiss")
        expected.extend(["check-standard", "dashboard"])
        require(changed is fits_large and client[2:] == [1280, 720] and steps == expected and
                smoke.verify_fixed_native_frame.call_count == (2 if fits_large else 0),
                "preview/cancel did not preserve intended choice, available options and actual geometry")

    with patch.object(presets, "client_can_fit", return_value=False), \
            patch.object(presets, "perform_action") as action, patch("builtins.print"):
        require(presets.verify(Mock(), 123, Mock(), Mock(), None, {}, (0, 0, 960, 560)) is None
                and not action.called, "unavailable Standard should not attempt a native preset journey")


def self_test():
    presets = load_preset_journey()
    preset_preview_self_test(presets)
    def display_mode(width, height, bits=32, frequency=60):
        mode = presets.DisplayMode()
        mode.width, mode.height, mode.bits, mode.frequency = width, height, bits, frequency
        return mode

    original = display_mode(1024, 768)
    modes = [display_mode(1366, 768), display_mode(1600, 900),
             display_mode(1440, 900), display_mode(1920, 1080),
             display_mode(1920, 1080, bits=16)]
    fits, candidates = presets.display_mode_candidates(modes, original, (1024, 728), 96)
    require(not fits and [(mode.width, mode.height) for mode in candidates] ==
            [(1440, 900), (1600, 900), (1920, 1080)], "did not include supported intermediate display sizes")
    fits, candidates = presets.display_mode_candidates(modes, original, (1024, 728), 120)
    require(not fits and [(mode.width, mode.height) for mode in candidates] == [(1920, 1080)],
            "display selection failed to reserve frame, DPI and work area")
    fits, candidates = presets.display_mode_candidates(modes, display_mode(1600, 900), (1600, 860), 96)
    require(fits and not candidates, "current fitting display must remain unchanged")
    fits, candidates = presets.display_mode_candidates(modes, original, (1024, 728), 96, (1600, 900))
    require(not fits and [(mode.width, mode.height) for mode in candidates] == [(1920, 1080)],
            "Large display selection must reserve frame and work area")
    fits, candidates = presets.display_mode_candidates(modes, display_mode(1600, 900), (1600, 860), 96, (1600, 900))
    require(not fits and [(mode.width, mode.height) for mode in candidates] == [(1920, 1080)],
            "the desktop's nominal pixel size alone cannot prove Large fits")
    fits, candidates = presets.display_mode_candidates(
        [*modes, display_mode(2560, 1440)], display_mode(1920, 1080), (1920, 1040), 96, (1920, 1080))
    require(not fits and [(mode.width, mode.height) for mode in candidates] == [(2560, 1440)],
            "Full HD work area must not offer Extra Large")
    require(presets.fits_client((1536, 832), (16, 48), 96, (1280, 720))
            and not presets.fits_client((1280, 693), (16, 48), 96, (1280, 720))
            and not presets.fits_client((1536, 832), (16, 48), 120, (1280, 720))
            and presets.matches_client((0, 0, 1600, 900), 120, (1280, 720)),
            "preset fixture fit or DPI geometry predicate rejected expected behavior")
    require(pack_screen_point(-2, 3) == 0x0003fffe and pack_screen_point(2, -3) == 0xfffd0002,
            "native screen point did not preserve signed coordinates")
    require(all(unavailable_caption_control(state) for state in (1, 0x8000, 0x10000, 0x100001))
            and not unavailable_caption_control(0) and not unavailable_caption_control(0x100000),
            "caption availability predicate accepted an enabled maximize button")
    # Stand-in uses the same caption routine; no WinDLL, HWND or native input.
    def title_bar(_, info):
        info._obj.rect = w.RECT(122, 48, 1060, 72)
        info._obj.state[3] = 1
        return True

    def hit_test(_, message, _wparam, point, _flags, _timeout, result):
        hits = {pack_screen_point(1040, 60): 20, pack_screen_point(1000, 60): 8, pack_screen_point(120, 60): 2}
        result._obj.value = hits.get(point, 1) if message == 0x84 else 0
        return 1

    api = Mock()
    api.GetTitleBarInfo.side_effect = title_bar
    api.GetDpiForWindow.return_value = 96
    api.IsZoomed.return_value = False
    api.SendMessageTimeoutW.side_effect = hit_test
    owned = Mock()
    with patch(f"{__name__}.client_box", return_value=[100, 40, 960, 560]), patch.object(
            time, "monotonic", side_effect=[0., 0.5]):
        verify_caption_double_click(api, 123, owned, [100, 40, 960, 560])
    messages = [call.args[:4] for call in api.SendMessageTimeoutW.call_args_list]
    expected = []
    for x in (940, 900, 20):
        expected.extend([(123, 0x200, 0, pack_screen_point(x, 20)),
                         (123, 0x84, 0, pack_screen_point(x + 100, 60))])
    require(messages == [*expected, (123, 0xA3, 2, pack_screen_point(120, 60))],
            "caption sequence must contain exactly one targeted double-click on a proven hit")
    api.SendMessageTimeoutW.reset_mock()
    owned.side_effect = [None, None, RuntimeError("lost owner")]
    try:
        verify_caption_double_click(api, 123, owned, [100, 40, 960, 560])
    except RuntimeError as error:
        require(str(error) == "lost owner", "unexpected stand-in caption safety failure")
    else:
        raise RuntimeError("caption probe accepted a lost owner")
    require(api.SendMessageTimeoutW.call_count == 1, "caption double-click sent after ownership changed")
    require(fixed_style(WS_MINIMIZEBOX) and not any(fixed_style(style) for style in
            (0, WS_MAXIMIZEBOX, WS_MINIMIZEBOX | WS_THICKFRAME, WS_MINIMIZEBOX | WS_MAXIMIZEBOX)),
            "native style predicate accepted absent minimize or an unlocked window")
    require(compact_client(960, 560, 96) and compact_client(1200, 700, 120) and compact_client(1440, 840, 144)
            and not compact_client(1280, 720, 96) and not compact_client(1200, 700, 96)
            and not compact_client(0, 0, 0), "physical compact preset predicate did not respect DPI")
    rows = [dict(kind="ControlType.TreeItem", name=name, visible=True, enabled=True,
                 selected=name == "Dashboard", rect=[12, 40 + index * 30, 120, 28])
            for index, name in enumerate(NAVIGATION)]
    chart = dict(kind="ControlType.Button", name=DASHBOARD_CONTROL, visible=True, enabled=True,
                 rect=[180, 280, 100, 30])
    nodes = rows + [chart]
    client = [0, 0, 900, 600]
    ready = lambda nodes: navigation_ready(nodes, client)
    require(ready(nodes), "valid stand-in navigation rejected")
    compact_settings = [dict(row, selected=row["name"] == "Settings") for row in rows]
    require(navigation_ready(compact_settings, client, "Settings")
            and not navigation_ready(rows, client, "Settings")
            and not navigation_ready(compact_settings[:-1], client, "Settings"),
            "Compact Settings navigation predicate accepted wrong or missing row")
    require(not ready(nodes[1:]), "missing row accepted")
    require(not ready(nodes + rows[:1]), "duplicate row accepted")
    require(not ready([dict(rows[0], visible=False)] + nodes[1:]), "hidden row accepted")
    require(not ready([dict(rows[0], rect=[0, 0, 0, 0])] + nodes[1:]), "empty row accepted")
    require(not ready([dict(rows[0], rect=rows[1]["rect"])] + nodes[1:]),
            "overlapping rows accepted")
    require(not ready([dict(rows[0], selected=False)] + nodes[1:]), "unselected Dashboard accepted")
    require(not ready(rows), "missing independent Dashboard chart accepted")
    require(not ready([dict(row, rect=[-10000, row["rect"][1], 120, 28]) for row in rows] + [chart]),
            "off-client rows accepted")
    require(not ready(rows + [dict(chart, rect=[910, 300, 100, 30])]), "off-client chart accepted")
    require("FromHandle(" not in UIA_PREFLIGHT and "FindAll(" not in UIA_PREFLIGHT
            and "UIA_PREFLIGHT_OK" in UIA_PREFLIGHT, "assembly preflight must not query an application")
    require("Add-Type -AssemblyName" not in READ_UIA and "[Reflection.Assembly]::LoadFrom" in READ_UIA,
            "UIA query did not use the explicit local assembly loader")
    require("ConvertFrom-Json" not in READ_UIA and "ConvertTo-Json" not in READ_UIA,
            "UIA query still autoloads Utility module JSON cmdlets")
    records = [f"UIA_ROW|{i}|ControlType.TreeItem|1|1|{int(i == 0)}|12|{40 + i * 30}|120|28"
               for i in range(len(NAVIGATION))]
    records += ["UIA_ROW|6|ControlType.Button|1|1|-1|180|280|100|30"]
    response = lambda rows: ("\n".join(rows + ["UIA_OK"]) + "\n").encode("utf-8")
    require(ready(parse_uia_rows(response(records))), "valid fixed UIA response rejected")

    def rejected(output):
        try:
            parse_uia_rows(output)
        except (RuntimeError, UnicodeError):
            return True
        return False

    for invalid in (response(records + records[:1]), response(["UIA_ROW|8|ControlType.Button|1|1|-1|0|0|4|4"]),
                    response([records[0].replace("|12|", "|nan|")]), response(["UIA_ROW|0|unknown|1|1|1|0|0|4|4"]),
                    response(["UIA_ROW|0|ControlType.TreeItem|2|1|1|0|0|4|4"]), response(["UIA_ROW|0|partial"]),
                    response([records[0].replace("|12|", "|1,2|")]), records[0].encode("utf-8"), b"raw\xffdata"):
        require(rejected(invalid), "malformed, duplicate, unknown or non-finite UIA response accepted")
    require(uia_failure(b"UIA_ERROR:framework:MissingInstalledAssembly") == "UIA framework: MissingInstalledAssembly",
            "missing local assembly diagnostic not preserved")
    require(uia_failure(b"UIA_ERROR:nodes:MethodInvocationException") == "UIA nodes: MethodInvocationException",
            "sanitized UIA type was not preserved")
    with tempfile.TemporaryDirectory(prefix="w2g-stage-marker-test-") as temp:
        marker = Path(temp) / "uia-stage"
        require(uia_timeout_stage(marker) == "startup", "missing marker did not identify client startup")
        marker.write_text("find_all", encoding="utf-8")
        require(uia_timeout_stage(marker) == "find_all", "known UIA stage not preserved")
        marker.write_text("unrecognized provider output", encoding="utf-8")
        require(uia_timeout_stage(marker) == "unknown", "unrecognized UIA stage exposed")
    require(uia_failure(b"unexpected raw provider output") == "UIA query exited nonzero",
            "unrecognized provider output was exposed")
    attempts = []

    def transient(timeout):
        attempts.append(timeout)
        if len(attempts) == 1:
            raise subprocess.TimeoutExpired("stand-in", timeout)
        return "ready"

    with patch.object(time, "monotonic", side_effect=[10., 11.]):
        require(probe_before_deadline(12., 20., transient) is None, "transient timeout counted as ready")
        require(probe_before_deadline(12., 20., transient) == "ready", "transient timeout not retried")
    require(attempts == [2., 1.], "probe exceeded remaining deadline")
    attempts.clear()

    def permanent(timeout):
        attempts.append(timeout)
        raise subprocess.TimeoutExpired("stand-in", timeout)

    with patch.object(time, "monotonic", side_effect=[0., 20., 30.]):
        require(all(probe_before_deadline(30., 20., permanent) is None for _ in range(3)),
                "permanent timeout counted as ready")
    require(attempts == [20., 10.], "permanent timeout launched a probe after deadline")
    print("Stand-in navigation predicate and bounded polling passed (no native application or desktop access).")


class MonitorInfo(c.Structure):
    _fields_ = (("size", w.DWORD), ("screen", w.RECT), ("work", w.RECT), ("flags", w.DWORD))


class TitleBarInfo(c.Structure):
    _fields_ = (("size", w.DWORD), ("rect", w.RECT), ("state", w.DWORD * 6))


def native_api():
    api = c.WinDLL("user32", use_last_error=True)
    callback = c.WINFUNCTYPE(w.BOOL, w.HWND, w.LPARAM)
    for name, result, args in (
        ("EnumWindows", w.BOOL, (callback, w.LPARAM)),
        ("GetWindowThreadProcessId", w.DWORD, (w.HWND, c.POINTER(w.DWORD))),
        ("GetWindowTextW", c.c_int, (w.HWND, w.LPWSTR, c.c_int)),
        ("IsWindowVisible", w.BOOL, (w.HWND,)),
        ("IsIconic", w.BOOL, (w.HWND,)),
        ("IsZoomed", w.BOOL, (w.HWND,)),
        ("GetTitleBarInfo", w.BOOL, (w.HWND, c.POINTER(TitleBarInfo))),
        ("GetWindowLongW", w.LONG, (w.HWND, c.c_int)),
        ("GetWindowRect", w.BOOL, (w.HWND, c.POINTER(w.RECT))),
        ("MonitorFromWindow", w.HANDLE, (w.HWND, w.DWORD)),
        ("GetMonitorInfoW", w.BOOL, (w.HANDLE, c.POINTER(MonitorInfo))),
        ("SendMessageTimeoutW", c.c_ssize_t, (w.HWND, w.UINT, w.WPARAM, w.LPARAM, w.UINT, w.UINT, c.POINTER(c.c_size_t))),
        ("GetClientRect", w.BOOL, (w.HWND, c.POINTER(w.RECT))),
        ("ClientToScreen", w.BOOL, (w.HWND, c.POINTER(w.POINT))),
        ("SetThreadDpiAwarenessContext", w.HANDLE, (w.HANDLE,)),
        ("GetDpiForWindow", w.UINT, (w.HWND,)),
    ):
        function = getattr(api, name)
        function.restype, function.argtypes = result, args
    # UIA screen bounds are physical pixels; query Win32 corners in the same
    # coordinate system without changing any desktop-wide setting.
    require(api.SetThreadDpiAwarenessContext(w.HANDLE(-4)), "cannot establish per-monitor-v2 probe DPI")
    return api, callback


def client_box(api, hwnd):
    rect = w.RECT()
    require(api.GetClientRect(hwnd, c.byref(rect)), "restored client rectangle unavailable")
    origin, end = w.POINT(rect.left, rect.top), w.POINT(rect.right, rect.bottom)
    require(api.ClientToScreen(hwnd, c.byref(origin)) and api.ClientToScreen(hwnd, c.byref(end))
            and end.x > origin.x and end.y > origin.y, "restored client screen bounds unavailable")
    return [origin.x, origin.y, end.x - origin.x, end.y - origin.y]


def verify_fixed_native_frame(api, hwnd):
    require(fixed_style(api.GetWindowLongW(hwnd, -16)), "Studio must retain Minimize without Maximize or resizing frame")
    rect = w.RECT()
    require(api.GetWindowRect(hwnd, c.byref(rect)) and rect.left < rect.right and rect.top < rect.bottom,
            "restored window rectangle unavailable")
    monitor = MonitorInfo()
    monitor.size = c.sizeof(monitor)
    nearest = api.MonitorFromWindow(hwnd, 2)  # MONITOR_DEFAULTTONEAREST
    require(nearest and api.GetMonitorInfoW(nearest, c.byref(monitor)), "owned window monitor work area unavailable")
    work = monitor.work
    require(work.left <= rect.left and rect.right <= work.right and work.top <= rect.top and rect.bottom <= work.bottom,
            "restored outer window extends beyond its monitor work area")
    # Ask only our owned window how it would handle its perimeter. These
    # synchronous WM_NCHITTEST queries inject no pointer or keyboard input.
    left, top, right, bottom = rect.left, rect.top, rect.right - 1, rect.bottom - 1
    for x in (left, (left + right) // 2, right):
        for y in (top, (top + bottom) // 2, bottom):
            if x not in (left, right) and y not in (top, bottom):
                continue
            result = c.c_size_t()
            point = pack_screen_point(x, y)
            require(api.SendMessageTimeoutW(hwnd, 0x84, 0, point, 2, 500, c.byref(result)),
                    "owned native frame hit test timed out")
            require(result.value not in range(10, 18), "native window edge still advertises dragging to resize")


def verify_caption_double_click(api, hwnd, assert_owned, client):
    assert_owned()
    require(not api.IsZoomed(hwnd), "Studio maximized before caption double-click")
    title = TitleBarInfo()
    title.size = c.sizeof(title)
    require(api.GetTitleBarInfo(hwnd, c.byref(title)), "native title bar information unavailable")
    require(not unavailable_caption_control(title.state[2]) and unavailable_caption_control(title.state[3]),
            "native caption must permit Minimize but not Maximize")
    area = title.rect
    require(area.left < area.right and area.top < area.bottom, "native caption has no screen area")
    # GPUI tests the last client mouse position for its custom caption. Send
    # WM_MOUSEMOVE only to this HWND before WM_NCHITTEST, without moving the
    # desktop pointer. Probe both controls without pressing either of them.
    left, top, width, height = client
    dpi = api.GetDpiForWindow(hwnd)
    require(dpi > 0, "title bar DPI unavailable")
    inset = round(20 * dpi / 96)

    def caption_hit(x, expected):
        require(0 <= x < width and 0 <= inset < height, "caption probe outside Studio")
        point = pack_screen_point(left + x, top + inset)
        result = c.c_size_t()
        assert_owned()
        require(api.SendMessageTimeoutW(hwnd, 0x200, 0, pack_screen_point(x, inset), 2, 500, c.byref(result)),
                "owned caption hover timed out")
        assert_owned()
        require(api.SendMessageTimeoutW(hwnd, 0x84, 0, point, 2, 500, c.byref(result)),
                "native title bar hit test timed out")
        require(result.value == expected, "unexpected native caption hit target")
        return point

    caption_hit(width - inset, 20)  # HTCLOSE
    caption_hit(width - 3 * inset, 8)  # HTMINBUTTON
    caption = caption_hit(inset, 2)  # HTCAPTION on the logo instead of the search field
    assert_owned()
    result = c.c_size_t()
    # A real WM_NCLBUTTONDBLCLK at HTCAPTION, not global pointer injection.
    require(api.SendMessageTimeoutW(hwnd, 0xA3, 2, caption, 2, 1000, c.byref(result)),
            "owned caption double-click timed out")
    # Do not retry the input. Allow the native window message queue to settle
    # while refusing even an intermediate maximized state or changed bounds.
    deadline = time.monotonic() + 0.5
    while True:
        assert_owned()
        require(not api.IsZoomed(hwnd) and client_box(api, hwnd) == client,
                "caption double-click maximized or resized Studio")
        if time.monotonic() >= deadline:
            return
        time.sleep(0.05)


def owned_window(api, callback, pid, *, expected_title=TITLE):
    windows = []

    @callback
    def inspect(hwnd, _):
        owner = w.DWORD()
        if api.GetWindowThreadProcessId(hwnd, c.byref(owner)) and owner.value == pid:
            title = c.create_unicode_buffer(128)
            if api.GetWindowTextW(hwnd, title, len(title)) and title.value == expected_title:
                windows.append(hwnd)
        return True

    require(api.EnumWindows(inspect, 0), "could not enumerate owned native window")
    require(len(windows) <= 1, "ambiguous owned Studio windows")
    return windows[0] if windows else None


def snapshot(home):
    config, preferences, db = (home / name for name in ("config.toml", "studio-preferences.json", "state.sqlite3"))
    with closing(sqlite3.connect(db.as_uri() + "?mode=ro", uri=True, timeout=2)) as conn:
        conn.execute("BEGIN")
        require(conn.execute("SELECT name FROM albums WHERE configured=1").fetchall() == [(ALBUM,)]
                and conn.execute("SELECT count(*) FROM photos").fetchone() == (0,),
                "unexpected synthetic fixture")
        schema = conn.execute("PRAGMA user_version").fetchone()[0]
        digest = hashlib.sha256()
        for line in conn.iterdump():
            digest.update(line.encode("utf-8") + b"\n")
    return config.read_bytes(), preferences.read_bytes(), schema, digest.digest()


def fixture_environment(home):
    env = {key: os.environ[key] for key in ("SystemRoot", "WINDIR", "PATH") if key in os.environ}
    env.update(dict.fromkeys(("TEMP", "TMP", "TMPDIR", "HOME", "USERPROFILE", "APPDATA", "LOCALAPPDATA"), str(home)))
    return env


def uia_client(home, env, script, timeout):
    powershell = str(Path(env["SystemRoot"]) / "System32/WindowsPowerShell/v1.0/powershell.exe")
    return subprocess.run([powershell, "-Mta", "-NoProfile", "-NonInteractive", "-Command", script],
                          env=env, cwd=home, stdin=subprocess.DEVNULL, stdout=subprocess.PIPE, stderr=subprocess.DEVNULL,
                          creationflags=subprocess.CREATE_NO_WINDOW, timeout=timeout, check=False)


def uia_preflight():
    print("Phase: preflight installed local Framework UIA assemblies in MTA (no app launch)", flush=True)
    with tempfile.TemporaryDirectory(prefix="w2g-uia-preflight-") as temp:
        home = Path(temp).resolve()
        marker = home / "uia-stage"
        env = dict(fixture_environment(home), W2G_UIA_STAGE_PATH=str(marker))
        try:
            result = uia_client(home, env, UIA_PREFLIGHT, 20.)
        except subprocess.TimeoutExpired:
            raise RuntimeError(f"local UIA assembly preflight timed out at {uia_timeout_stage(marker)}; no app launched") from None
        require(result.returncode == 0 and result.stdout.decode("utf-8-sig", errors="replace").strip() == "UIA_PREFLIGHT_OK",
                f"local UIA assembly preflight failed ({uia_failure(result.stdout)}); no app launched")
    print("Local Framework UIA assembly preflight passed (no app launch).", flush=True)


def run(binary, presets, launcher=None):
    uia_preflight()
    print("Phase: establish native probe", flush=True)
    api, callback = native_api()
    with tempfile.TemporaryDirectory(prefix="w2g-minimized-") as temp:
        home = Path(temp).resolve()
        env = fixture_environment(home)
        env["W2G_HOME"] = str(home)
        args = [str(binary), "--home", str(home)]
        options = dict(cwd=home, env=env, stdin=subprocess.DEVNULL, stderr=subprocess.DEVNULL,
                       creationflags=subprocess.CREATE_NO_WINDOW)

        def cli(*command, timeout=12):
            result = subprocess.run(args + list(command), stdout=subprocess.PIPE, timeout=timeout, **options)
            require(result.returncode == 0, "synthetic CLI command failed")
            return result.stdout

        def public_launch(*command):
            result = subprocess.run([str(binary), *command], stdout=subprocess.PIPE,
                                    timeout=20, **dict(options, creationflags=0))
            require(result.returncode == 0, "public single-EXE launch failed")

        def check_auth():
            auth = json.loads(cli("auth", "status", "--json"))
            require(auth["ok"] is True and auth["writable"] is True and all(
                auth[service]["source"] == "unset" and auth[service]["keyring_configured"] is False
                and auth[service]["status"] != "read_error" for service in ("weibo", "google_photos")),
                "hosted Credential Manager was not proven empty; refusing live Studio launch")

        (home / "config.toml").write_text("[desktop]\nclose_to_tray = true\nauto_sync_enabled = false\n"
                                          "auto_trash_enabled = false\nlive_watch_enabled = false\n", encoding="utf-8")
        (home / "studio-preferences.json").write_text(json.dumps(dict(
            version=7, color_scheme="dark", light_theme="default", dark_theme="default",
            language="en", font="sans", size=18, reduce_motion=True, window_size="standard")), encoding="utf-8")
        print("Phase: verify empty Credential Manager", flush=True)
        check_auth()  # Production Windows uses Credential Manager, not the Linux credential-file backend.
        print("Phase: seed and snapshot synthetic fixture", flush=True)
        cli("album", "set", "--name", ALBUM, "--uids", "99000001", "--json")
        before = snapshot(home)
        # Exact GUI-host argv used by the Windows launcher, with known child PID.
        print("Phase: launch and await the hidden owned Studio", flush=True)
        child = subprocess.Popen(args + ["app", "--gui-host", "--minimized"], stdout=subprocess.DEVNULL, **options)
        try:
            deadline = time.monotonic() + 45
            hwnd = None
            last_startup = "owned hidden window not yet found"
            while time.monotonic() < deadline:
                require(child.poll() is None, "Studio exited before hidden IPC readiness")
                hwnd = owned_window(api, callback, child.pid)
                if hwnd is not None:
                    require(not api.IsWindowVisible(hwnd), "minimized launch already showed the window")
                    result = probe_before_deadline(deadline, 5., lambda timeout: cli("status", "--json", timeout=timeout))
                    if result is None:
                        last_startup = "authenticated status probe timed out"
                        continue
                    state = json.loads(result).get("desktop_app")
                    last_startup = "authenticated status not yet published"
                    if isinstance(state, dict):
                        require(state["album_count"] == 1 and state["active_job"] is None
                                and not state.get("active_jobs") and state["maintenance_job"] is None
                                and state["last_outcome"] is None, "unexpected authenticated fixture state")
                        require(Path(state["db_path"]).resolve() == home / "state.sqlite3"
                                and Path(state["config_path"]).resolve() == home / "config.toml",
                                "authenticated Studio state points outside fixture")
                        break
                time.sleep(0.2)
            else:
                raise RuntimeError(f"hidden owned Studio window and authenticated IPC never became ready ({last_startup})")

            require(owned_window(api, callback, child.pid) == hwnd and not api.IsWindowVisible(hwnd),
                    "Studio is not the same hidden owned window before Show")
            # Execute the public host directly with no arguments, as when opened
            # in Explorer. W2G_HOME and cwd isolate it in our disposable library.
            # The ordinary entrypoint must route to the existing Studio, not
            # launch a second instance or require the legacy sibling executable.
            print("Phase: hidden IPC ready; send Show through bare single-EXE launch", flush=True)
            public_launch()
            print("Phase: Show returned; await owned visible UIA navigation", flush=True)
            deadline = time.monotonic() + 30
            last_uia = "window not yet presented"
            stage_path = home / "uia-stage"
            uia_env = dict(env, W2G_UIA_HWND=str(hwnd), W2G_UIA_PID=str(child.pid),
                           W2G_UIA_NAMES="|".join(UIA_NAMES),
                           W2G_UIA_STAGE_PATH=str(stage_path))
            while time.monotonic() < deadline:
                require(child.poll() is None and owned_window(api, callback, child.pid) == hwnd,
                        "Show did not preserve the original owned Studio window")
                if api.IsWindowVisible(hwnd) and not api.IsIconic(hwnd):
                    client = client_box(api, hwnd)
                    stage_path.unlink(missing_ok=True)
                    # Windows UI Automation clients should use MTA on a thread
                    # without windows; allow a transaction up to 20 seconds,
                    # still bounded by the original 30-second readiness budget.
                    result = probe_before_deadline(deadline, 20., lambda timeout: uia_client(
                        home, uia_env, READ_UIA, timeout))
                    if result is None:
                        last_uia = f"UIA query timed out at {uia_timeout_stage(stage_path)}"
                        print(last_uia, flush=True)
                    elif result.returncode != 0:
                        last_uia = uia_failure(result.stdout)
                    elif client_box(api, hwnd) != client:
                        last_uia = "client geometry changed during query"
                    else:
                        nodes = parse_uia_rows(result.stdout)
                        last_uia = navigation_summary(nodes, client)
                        if navigation_ready(nodes, client):
                            require(owned_window(api, callback, child.pid) == hwnd and api.IsWindowVisible(hwnd)
                                    and not api.IsIconic(hwnd), "Studio visibility changed during UIA assertion")
                            dpi = api.GetDpiForWindow(hwnd)
                            expected = ((1280, 720) if presets.client_can_fit(api, hwnd, sys.modules[__name__], dpi)
                                        else (960, 560))
                            require(presets.matches_client(client, dpi, expected),
                                    "hosted window did not restore the expected Standard or automatic small-screen fallback")
                            verify_fixed_native_frame(api, hwnd)
                            print(f"Restored hosted Studio client {client[2]}x{client[3]}, DPI={dpi}", flush=True)
                            break
                time.sleep(0.2)
            else:
                raise RuntimeError(f"restored owned Studio did not expose six visible navigation rows and Dashboard ({last_uia})")

            print("Phase: verify caption double-click cannot maximize the owned window", flush=True)

            def assert_owned_normal():
                require(child.poll() is None and owned_window(api, callback, child.pid) == hwnd
                        and api.IsWindowVisible(hwnd) and not api.IsIconic(hwnd),
                        "caption probe lost ownership or normal visibility")

            verify_caption_double_click(api, hwnd, assert_owned_normal, client)
            stage_path.unlink(missing_ok=True)
            after = uia_client(home, uia_env, READ_UIA, 20.)
            assert_owned_normal()
            require(after.returncode == 0 and navigation_ready(parse_uia_rows(after.stdout), client)
                    and not api.IsZoomed(hwnd) and client_box(api, hwnd) == client,
                    "native caption double-click changed client geometry or navigation")
            # This checks caption and resize-frame paths, not global Snap
            # shortcuts/desktop drag gestures; never inject global input here.
            print("Phase: verify runtime preset selection and cancellation", flush=True)
            changed = presets.verify(api, hwnd, assert_owned_normal, sys.modules[__name__], home, uia_env, client)
            if changed is not None:
                stage_path.unlink(missing_ok=True)
                after = uia_client(home, uia_env, READ_UIA, 20.)
                assert_owned_normal()
                final_client = client_box(api, hwnd)
                require(after.returncode == 0 and navigation_ready(parse_uia_rows(after.stdout), final_client)
                        and not api.IsZoomed(hwnd) and presets.matches_client(final_client, dpi, (1280, 720)),
                        "native preset cancellation did not restore Standard and Dashboard navigation")
                if changed:
                    print("Native Settings preset transition PASS: Standard → larger available preset → Cancel → Standard, "
                          "same HWND/DPI, all six navigation rows preserved at 18px.", flush=True)
                else:
                    print("Native Settings picker PASS: unavailable larger presets hidden at the observed DPI "
                          "(resize not tested).", flush=True)
            print("Phase: invoke caption buttons through Windows UI Automation", flush=True)

            def wait_for_window(visible, iconic):
                deadline = time.monotonic() + 8
                while True:
                    require(child.poll() is None and owned_window(api, callback, child.pid) == hwnd,
                            "caption action lost the owned window")
                    if bool(api.IsWindowVisible(hwnd)) == visible and bool(api.IsIconic(hwnd)) == iconic:
                        return
                    require(time.monotonic() < deadline, "caption action did not reach expected window state")
                    time.sleep(0.1)

            # Minimize keeps a visible, iconic window. Guarded Close hides it to the tray.
            for step, visible, iconic in (("minimize", True, True), ("close", False, False)):
                assert_owned_normal()
                presets.perform_action(step, sys.modules[__name__], home, uia_env, client_box(api, hwnd))
                wait_for_window(visible, iconic)
                if step == "minimize":
                    public_launch("app")
                else:
                    if launcher is None:
                        cli("app", "--gui-host", timeout=20)
                    else:
                        # Only after completing the modern one-EXE journeys,
                        # restore the compatibility sibling and launch it for real.
                        staged_launcher = binary.with_name(launcher.name)
                        require(not staged_launcher.exists(), "modern stage already contains legacy launcher")
                        shutil.copyfile(launcher, staged_launcher)
                        result = subprocess.run([str(staged_launcher), "--home", str(home)],
                                                stdout=subprocess.DEVNULL, timeout=20,
                                                **dict(options, creationflags=0))
                        require(result.returncode == 0, "legacy launcher could not open Studio")
                wait_for_window(True, False)
            print("Phase: UIA Minimize, guarded Close and Show verified; request authenticated Quit", flush=True)
            quit_reply = json.loads(cli("quit", "--json", timeout=20))
            require(quit_reply["ok"] is True and quit_reply["exited"] is True, "authenticated Quit failed")
            require(child.wait(timeout=15) == 0, "Studio did not exit cleanly")
            print("Phase: verify unchanged synthetic fixture and no tray fallback", flush=True)
            require(snapshot(home) == before, "Studio changed the synthetic configuration or database")
            check_auth()
            # A failed tray initialization shows the window as a fallback; that
            # is not evidence of an actual hidden-start/Show journey.
            log = (home / "logs/weibo2gphotos.log").read_bytes()
            require(b"event=desktop_started" in log and b"event=tray_start_failed" not in log,
                    "tray startup fallback or missing native start marker")
        finally:
            if child.poll() is None:
                child.kill()  # Only our disposable fixture's known process.
                child.wait(timeout=10)
    print("Native Windows Studio base smoke passed: hidden start, real duplicate-launch Show, same HWND/PID, fixed effective client preset with native resizing and Maximize unavailable, unchanged geometry and navigation after caption double-click, six visible navigation rows and Dashboard, clean Quit, unchanged synthetic data.")
    print("Runtime Settings preset transition: " + ("PASS" if changed else "UNSUPPORTED (not tested)."))


if __name__ == "__main__":
    if sys.argv[1:] == ["--self-test"]:
        self_test()
        raise SystemExit(0)
    if (sys.platform != "win32" or os.environ.get("GITHUB_ACTIONS") != "true"
            or os.environ.get("RUNNER_ENVIRONMENT") != "github-hosted" or os.environ.get("RUNNER_OS") != "Windows"):
        raise SystemExit("Refusing native Studio test outside a GitHub-hosted Windows runner")
    try:
        if sys.argv[1:] == ["--uia-preflight"]:
            uia_preflight()
        else:
            require(len(sys.argv) in (2, 3), "expected path to built host and optional legacy launcher")
            binary = Path(sys.argv[1]).resolve(strict=True)
            require(binary.is_file() and binary.name == "weibo2gphotos.exe", "expected weibo2gphotos.exe")
            launcher = None
            if len(sys.argv) == 3:
                launcher = Path(sys.argv[2]).resolve(strict=True)
                require(launcher.is_file() and launcher.name == "weibo2gphotos-studio.exe"
                        and launcher.parent != binary.parent, "expected separately built compatibility launcher")
                require(not binary.with_name(launcher.name).exists(), "modern stage already contains legacy launcher")
            presets = load_preset_journey()
            with presets.roomy_hosted_desktop():
                run(binary, presets, launcher)
    except RuntimeError as error:
        raise SystemExit(f"Native minimized Studio smoke failed: {error}") from None
    except (OSError, ValueError, KeyError, TypeError, AttributeError, c.ArgumentError, sqlite3.Error, subprocess.TimeoutExpired) as error:
        # Only the exception class, never raw CLI/status/log/query output or values.
        raise SystemExit(f"Native minimized Studio smoke failed: {type(error).__name__}") from None
