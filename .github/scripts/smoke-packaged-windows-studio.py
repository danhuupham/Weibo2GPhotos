#!/usr/bin/env python3
"""Open each Windows package through its own entry point on a disposable hosted runner."""

import ctypes as c
from contextlib import suppress
import hashlib
import importlib.util
import json
import os
from pathlib import Path
import re
import shutil
import sqlite3
import subprocess
import sys
import tempfile
import time


def sibling(name, filename):
    spec = importlib.util.spec_from_file_location(name, Path(__file__).with_name(filename))
    module = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(module)
    return module


native = sibling("minimized_smoke", "smoke-windows-studio-minimized.py")
desktop = sibling("desktop_probe", "check-windows-desktop.py")
require = native.require
PACKAGE = "weibo2gphotos-windows-x86_64"
LEGACY_PACKAGE = "weibo2gphotos-windows-legacy-x86_64"
LAUNCHER = "weibo2gphotos-studio.exe"


def hosted_package_run(platform, env):
    ref, event = env.get("GITHUB_REF", ""), env.get("GITHUB_EVENT_NAME")
    return (platform == "win32" and env.get("RUNNER_OS") == "Windows"
            and env.get("GITHUB_ACTIONS") == "true" and env.get("RUNNER_ENVIRONMENT") == "github-hosted"
            and env.get("GITHUB_REPOSITORY") == "danhuupham/Weibo2GPhotos"
            and ((ref == "refs/heads/main" and event in ("push", "workflow_dispatch"))
                 or (event == "push" and re.fullmatch(r"refs/tags/v[0-9]+\.[0-9]+\.[0-9]+", ref) is not None)
                 or (event == "pull_request" and re.fullmatch(r"refs/pull/[1-9][0-9]*/merge", ref) is not None)))


def validate_package(path, commit, version):
    require(re.fullmatch(r"[0-9a-f]{40}", commit)
            and re.fullmatch(r"(0|[1-9]\d*)\.(0|[1-9]\d*)\.(0|[1-9]\d*)", version, re.ASCII),
            "invalid candidate identity")
    require(path.is_file() and not path.is_symlink() and path.name == "weibo2gphotos.exe"
            and path.parent.name in (PACKAGE, LEGACY_PACKAGE), "expected extracted Windows release host")
    launcher = path.with_name(LAUNCHER)
    if path.parent.name == LEGACY_PACKAGE:
        # The packager checks identity against the modern carrier, and the ZIP
        # comment records it. The compatibility package contains only two EXEs.
        require(launcher.is_file() and not launcher.is_symlink()
                and set(path.parent.iterdir()) == {path, launcher}, "expected only the compatibility EXEs")
    else:
        require((path.parent / "BUILD-INFO.txt").read_text(encoding="utf-8") ==
                f"version={version}\ncommit={commit}\npackage={PACKAGE}\n", "packaged build identity mismatch")
        require(not launcher.exists() and not any(p.suffix.lower() == ".dll" for p in path.parent.iterdir()),
                "modern release must not have compatibility siblings")


def digest(path):
    with path.open("rb") as stream:
        return hashlib.file_digest(stream, "sha256").digest()


def empty_credentials(report):
    require(report["ok"] is True and report["writable"] is True and all(
        report[service]["source"] == "unset" and report[service]["keyring_configured"] is False
        and report[service]["status"] == expected
        for service, expected in (("weibo", "visitor"), ("google_photos", "missing"))),
        "hosted Credential Manager was not proven empty")


def ready_state(report, home):
    app = report["desktop_app"]
    if app is None:
        return False  # A local database report is not authenticated IPC evidence.
    require(app["db_exists"] is True and app["config_error"] is None and type(app["album_count"]) is int
            and app["album_count"] == 1 and app["active_job"] is None
            and app["maintenance_job"] is None and not app.get("active_jobs") and app["last_outcome"] is None,
            "unexpected authenticated fixture state")
    require(Path(app["db_path"]).resolve() == home / "state.sqlite3"
            and Path(app["config_path"]).resolve() == home / "config.toml",
            "authenticated state points outside fixture")
    require(all(app["schedule"][key] is False for key in (
        "auto_sync_enabled", "auto_trash_enabled", "live_watch_enabled", "run_at_login"))
        and app["live_watch"]["enabled"] is False, "automatic actions were not disabled")
    return True


def responsive_window(api, callback, pid):
    hwnd = native.owned_window(api, callback, pid)
    if hwnd is None or not api.IsWindowVisible(hwnd) or api.IsIconic(hwnd):
        return None
    rect = native.w.RECT()
    if not api.GetClientRect(hwnd, c.byref(rect)) or rect.right <= rect.left or rect.bottom <= rect.top:
        return None
    # WM_NULL tests the owned message loop without sending input or changing any
    # application state. SMTO_BLOCK | SMTO_ABORTIFHUNG, bounded to one second.
    result = c.c_size_t()
    if not api.SendMessageTimeoutW(hwnd, 0, 0, 0, 3, 1000, c.byref(result)):
        return None
    return hwnd if (native.owned_window(api, callback, pid) == hwnd
                    and api.IsWindowVisible(hwnd) and not api.IsIconic(hwnd)) else None


def child_host_ids(parent_pid, host_name):
    """Find only the launcher's host in a native process snapshot, without WMI."""
    w = native.w

    class ProcessEntry(c.Structure):
        # PROCESSENTRY32W, including the pointer-sized ULONG_PTR field.
        _fields_ = [("dwSize", w.DWORD), ("cntUsage", w.DWORD),
                    ("th32ProcessID", w.DWORD), ("th32DefaultHeapID", c.c_size_t),
                    ("th32ModuleID", w.DWORD), ("cntThreads", w.DWORD),
                    ("th32ParentProcessID", w.DWORD), ("pcPriClassBase", w.LONG),
                    ("dwFlags", w.DWORD), ("szExeFile", w.WCHAR * 260)]

    api = c.WinDLL("kernel32", use_last_error=True)
    api.CreateToolhelp32Snapshot.argtypes = [w.DWORD, w.DWORD]
    api.CreateToolhelp32Snapshot.restype = w.HANDLE
    for read in (api.Process32FirstW, api.Process32NextW):
        read.argtypes = [w.HANDLE, c.POINTER(ProcessEntry)]
        read.restype = w.BOOL
    api.CloseHandle.argtypes = [w.HANDLE]
    api.CloseHandle.restype = w.BOOL
    # TH32CS_SNAPPROCESS snapshots local kernel metadata, with no WMI service,
    # child shell, COM startup or dependency on the runner's profile.
    snapshot = api.CreateToolhelp32Snapshot(2, 0)
    require(snapshot not in (None, c.c_void_p(-1).value),
            f"compatibility child snapshot failed (Win32 {c.get_last_error()})")
    ids = []
    try:
        row = ProcessEntry()
        row.dwSize = c.sizeof(row)
        found = api.Process32FirstW(snapshot, c.byref(row))
        while found:
            if (row.th32ParentProcessID == parent_pid
                    and row.szExeFile.casefold() == host_name.casefold()):
                ids.append(row.th32ProcessID)
            found = api.Process32NextW(snapshot, c.byref(row))
        error = c.get_last_error()
        require(error == 18, f"compatibility child enumeration failed (Win32 {error})")  # ERROR_NO_MORE_FILES
        return ids
    finally:
        api.CloseHandle(snapshot)


class ForwardedHost:
    """Observe/clean up the launcher's real child through one path-verified Win32 handle."""

    def __init__(self, pid, exe):
        import _winapi as win
        self.win, self.pid = win, pid
        # SYNCHRONIZE | PROCESS_QUERY_LIMITED_INFORMATION | PROCESS_TERMINATE.
        try:
            self.handle = win.OpenProcess(win.SYNCHRONIZE | 0x1000 | 0x0001, False, pid)
        except OSError as error:
            raise RuntimeError(f"compatibility child open failed (Win32 {error.winerror})") from None
        try:
            query = c.WinDLL("kernel32", use_last_error=True).QueryFullProcessImageNameW
            query.argtypes = [c.c_void_p, native.w.DWORD, native.w.LPWSTR, c.POINTER(native.w.DWORD)]
            query.restype = native.w.BOOL
            path = c.create_unicode_buffer(32768)
            size = native.w.DWORD(len(path))
            require(query(self.handle, 0, path, c.byref(size)),
                    f"compatibility child image query failed (Win32 {c.get_last_error()})")
            try:
                same_image = Path(path.value).samefile(exe)
            except OSError:
                same_image = False
            require(same_image, "forwarded process does not own the isolated host image")
        except BaseException:
            self.close()
            raise

    def poll(self):
        if self.win.WaitForSingleObject(self.handle, 0) == self.win.WAIT_TIMEOUT:
            return None
        return self.win.GetExitCodeProcess(self.handle)

    def wait(self, timeout):
        require(self.win.WaitForSingleObject(self.handle, int(timeout * 1000)) == self.win.WAIT_OBJECT_0,
                "forwarded host did not exit")
        return self.win.GetExitCodeProcess(self.handle)

    def kill(self):
        self.win.TerminateProcess(self.handle, 1)

    def close(self):
        self.win.CloseHandle(self.handle)


def start_legacy_host(launcher, exe, options):
    # Real cold launch: no app subcommand, GUI-host override or startup flags.
    # W2G_HOME already selects the isolated fixture. Keep the launcher's process
    # handle open during discovery so its PID cannot be recycled under us.
    with subprocess.Popen([launcher], stdout=subprocess.DEVNULL, **dict(options, creationflags=0)) as entry:
        try:
            status = entry.wait(timeout=15)
        except subprocess.TimeoutExpired:
            entry.kill()  # Do not let Popen.__exit__ wait indefinitely on a broken launcher.
            raise RuntimeError("compatibility launcher did not exit within 15s") from None
        require(status == 0, f"packaged compatibility launcher exited with status {status}")
        print("Packaged Studio: launcher returned; find its host.", flush=True)
        # The launcher returns only after spawning the child. Its process handle
        # remains open, so parent PID reuse cannot select an unrelated child.
        ids = child_host_ids(entry.pid, exe.name)
        require(len(ids) == 1 and ids[0] > 0,
                f"expected one forwarded compatibility host, found {len(ids)}")
        child = ForwardedHost(ids[0], exe)
        print("Packaged Studio: forwarded host verified.", flush=True)
        return child


def launch(binary, commit, version):
    validate_package(binary, commit, version)
    desktop_api = desktop.native_api()
    desktop.active_session(desktop_api, os.getpid())
    api, callback = native.native_api()
    before_digest = digest(binary)
    with tempfile.TemporaryDirectory(prefix="w2g-packaged-studio-") as temp:
        root = Path(temp).resolve()
        home, program = root / "home", root / "program"
        home.mkdir()
        program.mkdir()
        exe = Path(shutil.copyfile(binary, program / binary.name))
        require(digest(exe) == before_digest, "isolated executable differs from extracted host")
        launcher = None
        if binary.parent.name == LEGACY_PACKAGE:
            source = binary.with_name(LAUNCHER)
            launcher = Path(shutil.copyfile(source, program / LAUNCHER))
            require(digest(launcher) == digest(source), "isolated launcher differs from extracted package")
        # Production Windows uses its native Credential Manager, not a mounted
        # credential directory. Require empty credentials on the fresh VM;
        # never clear credentials, inherit local provider settings, or start sync.
        env = dict(native.fixture_environment(home), W2G_HOME=str(home))
        env["PATH"] = str(Path(env["SystemRoot"]) / "System32")
        args = [str(exe), "--home", str(home)]
        options = dict(cwd=home, env=env, stdin=subprocess.DEVNULL, stderr=subprocess.DEVNULL,
                       creationflags=subprocess.CREATE_NO_WINDOW)

        def cli(*command, timeout=12):
            result = subprocess.run(args + list(command), stdout=subprocess.PIPE, timeout=timeout, **options)
            require(result.returncode == 0, "synthetic CLI command failed")
            return json.loads(result.stdout)

        # The core integration suite parses this same fixture using the real
        # config schema; do not add OS startup-registration fields to TOML.
        shutil.copyfile(Path(__file__).with_name("packaged-studio-config.toml"), home / "config.toml")
        (home / "studio-preferences.json").write_text(json.dumps(dict(
            version=7, color_scheme="dark", light_theme="default", dark_theme="default",
            language="en", font="sans", size=18, reduce_motion=True, window_size="standard")), encoding="utf-8")
        print("Packaged Studio: verify empty Credential Manager and seed fixture.", flush=True)
        empty_credentials(cli("auth", "status", "--json"))
        cli("album", "set", "--create-only", "--name", native.ALBUM, "--uids", "99000001", "--json")
        before = native.snapshot(home)
        print("Packaged Studio: cold launch " + (LAUNCHER if launcher else exe.name), flush=True)
        if launcher:
            try:
                child = start_legacy_host(launcher, exe, options)
            except BaseException:
                # The launcher may already have spawned a Studio we could not
                # identify. Ask only this fixture's authenticated endpoint to
                # quit; never terminate a process by an unverified PID.
                for _ in range(3):
                    with suppress(OSError, RuntimeError, ValueError, subprocess.TimeoutExpired):
                        if cli("quit", "--json", timeout=3).get("exited") is True:
                            break
                    time.sleep(0.2)
                raise
        else:
            child = subprocess.Popen(args + ["app", "--gui-host"], stdout=subprocess.DEVNULL, **options)
        try:
            deadline = time.monotonic() + 45
            while time.monotonic() < deadline:
                require(child.poll() is None, "packaged Studio exited during startup")
                hwnd = responsive_window(api, callback, child.pid)
                if hwnd is not None:
                    report = native.probe_before_deadline(deadline, 5., lambda timeout: cli(
                        "status", "--json", timeout=timeout))
                    if report is not None and ready_state(report, home):
                        require(child.poll() is None and responsive_window(api, callback, child.pid) == hwnd,
                                "packaged Studio stopped responding during authenticated status")
                        break
                time.sleep(0.2)
            else:
                raise RuntimeError("owned responsive window and authenticated IPC never became ready")
            desktop.active_session(desktop_api, child.pid)
            # Only the CLI authenticates IPC. Never read or log the loopback
            # token. No keyboard/mouse input or unrelated window operations.
            require(child.poll() is None, "packaged Studio exited before Quit")
            print("Packaged Studio: responsive owned window and authenticated fixture; request Quit.", flush=True)
            reply = cli("quit", "--json", timeout=20)
            require(reply["ok"] is True and reply["exited"] is True, "authenticated Quit failed")
            require(child.wait(timeout=15) == 0, "packaged Studio did not exit cleanly")
            require((home / ".weibo2gphotos.app.lock").stat().st_size == 0, "Studio left occupied lock metadata")
            require(native.snapshot(home) == before, "Studio changed synthetic config, preferences or database")
            require(digest(exe) == before_digest and digest(binary) == before_digest,
                    "packaged executable changed during smoke")
            if launcher:
                require(digest(launcher) == digest(source), "packaged launcher changed during smoke")
            empty_credentials(cli("auth", "status", "--json"))
        finally:
            try:
                if child.poll() is None:
                    child.kill()  # Only our process in the disposable program directory.
                    child.wait(timeout=10)
            finally:
                if launcher:
                    child.close()
    print("Finalized Windows package: responsive Studio, authenticated fixture, clean Quit and unchanged data/EXE passed.")


def main(argv):
    require(hosted_package_run(sys.platform, os.environ),
            "requires official GitHub-hosted Windows main/release or PR merge check; refuses local execution")
    require(sys.getwindowsversion().build >= 26100, "requires Windows build 26100 or later")
    require(len(argv) == 3, "expected extracted EXE path, commit and version")
    # Main/tag snapshots already validate the exact checkout in snapshot-guard
    # (peeling annotated tags). PR package tests bind the merge SHA directly.
    if os.environ.get("GITHUB_EVENT_NAME") == "pull_request":
        require(argv[1] == os.environ.get("GITHUB_SHA"),
                "packaged build does not match the exact hosted candidate commit")
    launch(Path(argv[0]).absolute(), argv[1], argv[2])


if __name__ == "__main__":
    try:
        main(sys.argv[1:])
    except RuntimeError as error:
        raise SystemExit(f"Packaged Windows Studio smoke failed: {error}") from None
    except (OSError, ValueError, KeyError, TypeError, AttributeError, c.ArgumentError, sqlite3.Error,
            subprocess.TimeoutExpired) as error:
        raise SystemExit(f"Packaged Windows Studio smoke failed: {type(error).__name__}") from None
