#!/usr/bin/env python3
"""Close one owned native Windows fixture while its actual offline VACUUM is blocked."""

import ctypes
import importlib.util
import os
from contextlib import closing, contextmanager
from pathlib import Path
import sqlite3
import subprocess
import sys
import tempfile
from threading import Thread
import time

spec = importlib.util.spec_from_file_location("windows_studio", Path(__file__).with_name("smoke-windows-studio.py"))
studio = importlib.util.module_from_spec(spec)
spec.loader.exec_module(studio)
require = studio.require
TITLE = "Weibo2GPhotos Studio - Offline active VACUUM fixture"
DIAGNOSTIC_LIMIT = 4096


def drain_output(pipe, tail, errors):
    # A Windows anonymous pipe is blocking. Drain it on one worker so a
    # verbose fixture cannot block the lifecycle or fill a temporary file.
    try:
        with pipe:
            while chunk := pipe.read(DIAGNOSTIC_LIMIT):
                tail.extend(chunk)
                del tail[:-DIAGNOSTIC_LIMIT]
    except (OSError, ValueError):
        errors.append(True)


def report_tail(tail):
    # Retention and emission are both bounded: prefixes, escaped bytes and
    # Windows CRLF count toward the rendered limit, not just the raw tail.
    prefix = "Fixture | "
    remaining = DIAGNOSTIC_LIMIT
    rendered = []
    for line in reversed(tail.decode("utf-8", errors="replace").splitlines()):
        available = remaining - len(prefix) - 2
        if available < 0:
            break
        line = line.encode("unicode_escape").decode("ascii")
        # Treat fixture text as data, including legacy CI command markers.
        line = line.replace("::", r"\x3a\x3a").replace("##[", r"\x23\x23[")
        if len(line) > available:
            if available:
                rendered.append(prefix + line[-available:])
            break
        rendered.append(prefix + line)
        remaining -= len(prefix) + len(line) + 2
    for line in reversed(rendered):
        print(line, file=sys.stderr)


@contextmanager
def capture_output(child):
    tail = bytearray()
    errors = []
    reader = None
    succeeded = False
    try:
        require(child.stdout is not None, "synthetic fixture output pipe is unavailable")
        reader = Thread(target=drain_output, args=(child.stdout, tail, errors), daemon=True)
        reader.start()
        yield
        succeeded = True
    finally:
        try:
            if child.poll() is None:
                child.kill()
                child.wait(timeout=10)
        finally:
            if reader is not None and reader.ident is not None:
                reader.join(timeout=5)
            drained = reader is not None and reader.ident is not None and not reader.is_alive() and not errors
            if not succeeded or not drained:
                print(f"Synthetic fixture exit code: {child.returncode}", file=sys.stderr)
                if drained:
                    report_tail(tail)
                else:
                    print("Synthetic fixture output capture incomplete.", file=sys.stderr)
        if succeeded:
            require(drained, "synthetic fixture output capture did not finish")


def wait_for(child, description, probe, seconds):
    deadline = time.monotonic() + seconds
    while time.monotonic() < deadline:
        require(child.poll() is None, f"fixture exited before {description} (code {child.returncode})")
        if value := probe():
            return value
        time.sleep(0.05)
    raise RuntimeError(f"timed out waiting for {description}")


def job_id(path):
    if path.is_file():
        value = path.read_bytes()
        # fs::write can create the file before its ID is visible.
        if value and value.isdigit() and 0 < int(value) < 2**64:
            return int(value)
    return None


def database(root):
    paths = list(root.glob("w2g-active-close-*/state.sqlite3"))
    require(len(paths) == 1 and paths[0].is_file() and paths[0].resolve() == paths[0],
            "expected one database directly inside the private fixture")
    return paths[0]


def close_while_blocked(child, api, hwnd, owned, gone, home):
    # Holding a writer changes no rows; no initial marker or stale close counts.
    with closing(sqlite3.connect((home / "state.sqlite3").as_uri() + "?mode=rw", uri=True, timeout=5)) as conn:
        conn.execute("BEGIN IMMEDIATE")
        require(conn.in_transaction, "fixture writer is not held")
        for marker in ("vacuum-active", "vacuum-stopping", "shutdown-returned"):
            require(not (home / marker).exists(), "stale fixture lifecycle marker")
        (home / "writer-held").touch(exist_ok=False)
        active = wait_for(child, "real active VACUUM and run lock", lambda: job_id(home / "vacuum-active"), 10)
        studio.probe.active_session(api, child.pid)
        require(not (home / "vacuum-stopping").exists() and not (home / "shutdown-returned").exists(),
                "VACUUM was already stopping before native Close")
        require(child.poll() is None and owned() == hwnd and api.GetForegroundWindow() == hwnd,
                "original owned foreground fixture window changed before native Close")
        require(api.PostMessageW(hwnd, 0x0010, 0, 0), "targeted native WM_CLOSE failed")  # One request, no retry.
        print("Requested Close of the owned window with the writer still held.", flush=True)

        def stopped():
            stopping = job_id(home / "vacuum-stopping")
            require(stopping is None or stopping == active, "different VACUUM entered Stopping")
            return stopping == active and gone() and owned() is None

        wait_for(child, "closed HWND and same VACUUM stopping", stopped, 10)
        try:
            child.wait(timeout=0.25)
        except subprocess.TimeoutExpired:
            pass
        else:
            raise RuntimeError("fixture exited before the writer was released")
        require(not (home / "shutdown-returned").exists(), "shutdown returned with a blocked VACUUM")
        # Close the Python SQLite handle as we release the writer. Windows must
        # not see a surviving test-driver handle during the Rust fixture's cleanup.
    exit_code = child.wait(timeout=15)
    require(exit_code == 0, f"fixture failed its post-shutdown database or cleanup checks (exit code {exit_code})")
    require(not home.exists(), "private fixture home remains after exit")


def run(binary):
    api = studio.native_api()
    windows, callback = studio.uia.native_api()
    studio.probe.active_session(api, os.getpid())
    with tempfile.TemporaryDirectory(prefix="w2g-windows-vacuum-") as temp:
        root = Path(temp).resolve()
        child = subprocess.Popen([str(binary)], env=studio.uia.fixture_environment(root), cwd=root,
                                 stdin=subprocess.DEVNULL, stdout=subprocess.PIPE, stderr=subprocess.STDOUT, bufsize=0,
                                 creationflags=subprocess.CREATE_NO_WINDOW)
        with capture_output(child):
            def owned():
                return studio.uia.owned_window(windows, callback, child.pid, expected_title=TITLE)

            def foreground():
                hwnd = owned()
                return hwnd if hwnd and windows.IsWindowVisible(hwnd) and api.GetForegroundWindow() == hwnd else None

            hwnd = wait_for(child, "owned foreground fixture window", foreground, 35)

            def gone():
                owner = studio.probe.DWORD()
                return not api.GetWindowThreadProcessId(hwnd, ctypes.byref(owner)) or owner.value != child.pid

            close_while_blocked(child, api, hwnd, owned, gone, database(root).parent)
    print("Native Windows owned WM_CLOSE drained the actual offline VACUUM after writer release. "
          "No production tray, live provider, or DPI claim.")


if __name__ == "__main__":
    if (sys.platform != "win32" or os.environ.get("GITHUB_ACTIONS") != "true"
            or os.environ.get("RUNNER_ENVIRONMENT") != "github-hosted" or os.environ.get("RUNNER_OS") != "Windows"
            or os.environ.get("GITHUB_REPOSITORY", "").lower() != "danhuupham/weibo2gphotos"):
        raise SystemExit("Refusing active VACUUM smoke outside a first-party GitHub-hosted Windows runner")
    try:
        require(len(sys.argv) == 2, "expected the offline active VACUUM fixture executable")
        binary = Path(sys.argv[1]).resolve(strict=True)
        require(binary.is_file() and binary.name == "studio-active-vacuum-close.exe", "unexpected fixture executable")
        run(binary)
    except RuntimeError as error:
        raise SystemExit(f"Native Windows active VACUUM smoke: {error}") from None
    except (OSError, ValueError, ctypes.ArgumentError, sqlite3.Error, subprocess.SubprocessError) as error:
        raise SystemExit(f"Native Windows active VACUUM smoke: {type(error).__name__}") from None
