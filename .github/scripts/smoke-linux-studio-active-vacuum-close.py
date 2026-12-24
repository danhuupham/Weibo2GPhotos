#!/usr/bin/env python3
"""Native WM Close with a real, deliberately blocked offline Vacuum job."""

import os
import signal
import sqlite3
import subprocess
import sys
import time
from concurrent.futures import ThreadPoolExecutor
from contextlib import closing, contextmanager
from pathlib import Path
from threading import Event

TITLE = "Weibo2GPhotos Studio - Offline active VACUUM fixture"
DIAGNOSTIC_LIMIT = 8192


def command(*args):
    return subprocess.run(args, stdout=subprocess.PIPE, stderr=subprocess.DEVNULL,
                          check=True, timeout=5, encoding="utf-8").stdout


def wait(description, probe, children, seconds=10):
    deadline = time.monotonic() + seconds
    while time.monotonic() < deadline:
        for child in children:
            if child.poll() is not None:
                raise RuntimeError(f"process exited ({child.returncode}) before {description}")
        try:
            if result := probe():
                return result
        except subprocess.SubprocessError:
            pass
        time.sleep(0.05)
    raise RuntimeError(f"did not observe {description}")


def managed_windows(pid):
    return [fields for line in command("wmctrl", "-lp").splitlines()
            if len(fields := line.split(maxsplit=4)) == 5 and fields[2] == str(pid)]


def mapped_window(pid):
    ids = command("xdotool", "search", "--all", "--onlyvisible", "--pid",
                  str(pid), "--name", "^" + TITLE + "$").split()
    if len(ids) != 1:
        return None
    window = int(ids[0])
    matches = managed_windows(pid)
    if len(matches) == 1 and int(matches[0][0], 16) == window and matches[0][4] == TITLE:
        return matches[0][0]
    return None


def job_id(path):
    if not path.is_file():
        return None
    value = path.read_text()
    # The observer may have just created the file before writing the ID.
    if value.isascii() and value.isdecimal() and int(value) > 0:
        return int(value)
    return None


def stop(child):
    if child is not None and child.poll() is None:
        child.kill()
        child.wait(timeout=5)


def drain_output(pipe, tail, finished):
    os.set_blocking(pipe.fileno(), False)
    drain_deadline = None
    while True:
        if finished.is_set():
            if drain_deadline is None:
                # A descendant may still hold the write end after the fixture exits.
                drain_deadline = time.monotonic() + 1
            elif time.monotonic() >= drain_deadline:
                return
        chunk = pipe.read(4096)
        if chunk is None:
            if drain_deadline is not None:
                return
            finished.wait(0.02)
            continue
        if not chunk:
            return
        overflow = len(tail) + len(chunk) - DIAGNOSTIC_LIMIT
        if overflow > 0:
            del tail[:overflow]
        tail.extend(chunk)


@contextmanager
def capture_output(app, tail):
    if app.stdout is None:
        raise RuntimeError("fixture output pipe is unavailable")
    finished = Event()
    with app.stdout as pipe, ThreadPoolExecutor(max_workers=1) as executor:
        reader = executor.submit(drain_output, pipe, tail, finished)
        try:
            yield
        finally:
            try:
                stop(app)
            finally:
                finished.set()
                reader.result()


def interrupted(_signum, _frame):
    raise RuntimeError("active Vacuum close fixture timed out")


def run_fixture(child_output):
    signal.signal(signal.SIGTERM, interrupted)
    wm = app = None
    try:
        wm = subprocess.Popen(["openbox", "--sm-disable"],
                              stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
        wait("Openbox readiness", lambda: "Name: Openbox" in command("wmctrl", "-m"), (wm,))
        # Drain continuously so a noisy fixture neither blocks nor fills disk.
        app = subprocess.Popen([sys.argv[1]], stdout=subprocess.PIPE, stderr=subprocess.STDOUT,
                               bufsize=0)
        with capture_output(app, child_output):
            children = (app, wm)
            xid = wait("managed offline fixture window", lambda: mapped_window(app.pid), children, 45)
            paths = list(Path(os.environ["TMPDIR"]).glob("w2g-active-close-*/state.sqlite3"))
            if len(paths) != 1:
                raise RuntimeError("expected one isolated developer fixture database")
            db = paths[0]
            home = db.parent
            # This is not a fabricated job or a mutation of a real state.sqlite3.
            # A private SQLite IMMEDIATE transaction blocks the actual worker's VACUUM.
            with closing(sqlite3.connect(db.as_uri() + "?mode=rw", uri=True, timeout=5)) as conn:
                conn.execute("BEGIN IMMEDIATE")
                if not conn.in_transaction:
                    raise RuntimeError("fixture writer transaction is not held")
                (home / "writer-held").touch(exist_ok=False)
                active = wait("real Vacuum phase and run lock",
                              lambda: job_id(home / "vacuum-active"), children)
                if mapped_window(app.pid) != xid:
                    raise RuntimeError("fixture window changed before native Close")
                # Request WM_DELETE_WINDOW through Openbox, not destroying the X window.
                command("wmctrl", "-i", "-c", xid)
                wait("closed window and same actual Vacuum stopping",
                     lambda: not managed_windows(app.pid)
                     and job_id(home / "vacuum-stopping") == active, children)
                try:
                    app.wait(timeout=0.25)
                except subprocess.TimeoutExpired:
                    pass
                else:
                    raise RuntimeError("fixture exited while the actual Vacuum was still blocked")
                if (home / "shutdown-returned").exists():
                    raise RuntimeError("shutdown returned while the actual Vacuum was still blocked")
                conn.rollback()
            exit_code = app.wait(timeout=10)
            if exit_code != 0:
                raise RuntimeError(f"fixture exited with code {exit_code}")
            if home.exists():
                raise RuntimeError("fixture home still exists after process exit")
            if managed_windows(app.pid):
                raise RuntimeError("fixture window is still managed after process exit")
            print("Native X11 WM Close held for an active real Vacuum, then drained, verified "
                  "the disposable database/config and released the run lock.")
    finally:
        stop(app)
        stop(wm)


def main():
    child_output = bytearray()
    try:
        run_fixture(child_output)
    except (OSError, RuntimeError, ValueError, sqlite3.Error, subprocess.SubprocessError):
        tail = child_output.decode("utf-8", errors="replace").strip()
        if tail:
            print(f"Synthetic fixture output (last {DIAGNOSTIC_LIMIT} bytes):\n{tail}", file=sys.stderr)
        raise


if __name__ == "__main__":
    try:
        main()
    except (OSError, RuntimeError, ValueError, sqlite3.Error, subprocess.SubprocessError) as error:
        raise SystemExit(f"Native active Vacuum close: {error}") from None
