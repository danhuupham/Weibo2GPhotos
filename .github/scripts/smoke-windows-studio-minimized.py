#!/usr/bin/env python3
"""Hosted-only real Studio minimized startup and single-instance Show smoke."""

import ctypes as c
from ctypes import wintypes as w
from contextlib import closing
import hashlib
import json
import math
import os
from pathlib import Path
import sqlite3
import subprocess
import sys
import tempfile
import time
from unittest.mock import patch

TITLE = "Weibo2GPhotos Studio"
ALBUM = "Synthetic Studio smoke"
NAVIGATION = ("Dashboard", "Issues", "History", "Photos", "Albums", "Settings")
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


def navigation_ready(nodes, client):
    rows = []
    for name in NAVIGATION:
        matches = [node for node in nodes if node.get("kind") == "ControlType.TreeItem"
                   and node.get("name") == name]
        if (len(matches) != 1 or not valid_bounds(matches[0], client) or matches[0].get("enabled") is not True
                or matches[0].get("selected") is not (name == "Dashboard")):
            return False
        rows.append(matches[0]["rect"])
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


def self_test():
    rows = [dict(kind="ControlType.TreeItem", name=name, visible=True, enabled=True,
                 selected=name == "Dashboard", rect=[12, 40 + index * 30, 120, 28])
            for index, name in enumerate(NAVIGATION)]
    chart = dict(kind="ControlType.Button", name=DASHBOARD_CONTROL, visible=True, enabled=True,
                 rect=[180, 280, 100, 30])
    nodes = rows + [chart]
    client = [0, 0, 900, 600]
    ready = lambda nodes: navigation_ready(nodes, client)
    require(ready(nodes), "valid stand-in navigation rejected")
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


def native_api():
    api = c.WinDLL("user32", use_last_error=True)
    callback = c.WINFUNCTYPE(w.BOOL, w.HWND, w.LPARAM)
    for name, result, args in (
        ("EnumWindows", w.BOOL, (callback, w.LPARAM)),
        ("GetWindowThreadProcessId", w.DWORD, (w.HWND, c.POINTER(w.DWORD))),
        ("GetWindowTextW", c.c_int, (w.HWND, w.LPWSTR, c.c_int)),
        ("IsWindowVisible", w.BOOL, (w.HWND,)),
        ("IsIconic", w.BOOL, (w.HWND,)),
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


def run(binary, hidden_probe=None):
    uia_preflight()
    print("Phase: establish native probe", flush=True)
    api, callback = native_api()
    with tempfile.TemporaryDirectory(prefix="w2g-minimized-") as temp:
        home = Path(temp).resolve()
        env = fixture_environment(home)
        args = [str(binary), "--home", str(home)]
        options = dict(cwd=home, env=env, stdin=subprocess.DEVNULL, stderr=subprocess.DEVNULL,
                       creationflags=subprocess.CREATE_NO_WINDOW)

        def cli(*command, timeout=12):
            result = subprocess.run(args + list(command), stdout=subprocess.PIPE, timeout=timeout, **options)
            require(result.returncode == 0, "synthetic CLI command failed")
            return result.stdout

        def check_auth():
            auth = json.loads(cli("auth", "status", "--json"))
            require(auth["ok"] is True and auth["writable"] is True and all(
                auth[service]["source"] == "unset" and auth[service]["keyring_configured"] is False
                and auth[service]["status"] != "read_error" for service in ("weibo", "google_photos")),
                "hosted Credential Manager was not proven empty; refusing live Studio launch")

        (home / "config.toml").write_text("[desktop]\nauto_sync_enabled = false\nauto_trash_enabled = false\nlive_watch_enabled = false\n", encoding="utf-8")
        (home / "studio-preferences.json").write_text(json.dumps(dict(
            version=4, theme="dark", palette="classic", language="en", font="sans", size=16,
            compact=False, contrast=False, reduce_motion=True)), encoding="utf-8")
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

            def still_hidden():
                return (child.poll() is None and owned_window(api, callback, child.pid) == hwnd
                        and not api.IsWindowVisible(hwnd))

            require(still_hidden(), "Studio is not the same hidden owned window before Show")
            if hidden_probe is not None:
                hidden_probe(home, env, child.pid, still_hidden)
                require(still_hidden() and snapshot(home) == before,
                        "tray capability observation changed the synthetic fixture or window")
                check_auth()
                return  # Dispose only this known idle fixture in finally; no IPC Show/Quit.

            # This is a real duplicate GUI-host launch, exactly as the launcher
            # forwards it. Its contended instance lock sends authenticated Show.
            print("Phase: hidden IPC ready; send Show through duplicate launch", flush=True)
            cli("app", "--gui-host", timeout=20)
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
                            require(dpi > 0, "restored client DPI unavailable")
                            print(f"Restored hosted Studio client {client[2]}x{client[3]}, DPI={dpi}", flush=True)
                            break
                time.sleep(0.2)
            else:
                raise RuntimeError(f"restored owned Studio did not expose six visible navigation rows and Dashboard ({last_uia})")

            print("Phase: native navigation verified; request authenticated Quit", flush=True)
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
    print("Native Windows Studio passed: hidden start, real duplicate-launch Show, same HWND/PID, six visible navigation rows and Dashboard, clean Quit, unchanged synthetic data.")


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
            require(len(sys.argv) == 2, "expected path to built host binary")
            binary = Path(sys.argv[1]).resolve(strict=True)
            require(binary.is_file() and binary.name == "weibo2gphotos.exe", "expected weibo2gphotos.exe")
            run(binary)
    except RuntimeError as error:
        raise SystemExit(f"Native minimized Studio smoke failed: {error}") from None
    except (OSError, ValueError, KeyError, TypeError, AttributeError, c.ArgumentError, sqlite3.Error, subprocess.TimeoutExpired) as error:
        # Only the exception class, never raw CLI/status/log/query output or values.
        raise SystemExit(f"Native minimized Studio smoke failed: {type(error).__name__}") from None
