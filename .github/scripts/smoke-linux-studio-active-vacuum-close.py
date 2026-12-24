#!/usr/bin/env python3
"""Native WM Close with a real, deliberately blocked offline Vacuum job."""

import os
import signal
import sqlite3
import subprocess
import sys
import time
from contextlib import closing
from pathlib import Path

TITLE = "Weibo2GPhotos Studio - Offline active VACUUM fixture"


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


def interrupted(_signum, _frame):
    raise RuntimeError("active Vacuum close fixture timed out")


def main():
    signal.signal(signal.SIGTERM, interrupted)
    wm = app = None
    try:
        wm = subprocess.Popen(["openbox", "--sm-disable"],
                              stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
        wait("Openbox readiness", lambda: "Name: Openbox" in command("wmctrl", "-m"), (wm,))
        app = subprocess.Popen([sys.argv[1]], stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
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
        if app.wait(timeout=10) != 0 or home.exists() or managed_windows(app.pid):
            raise RuntimeError("fixture did not drain, verify its state and exit cleanly")
        print("Native X11 WM Close held for an active real Vacuum, then drained, verified "
              "the disposable database/config and released the run lock.")
    finally:
        stop(app)
        stop(wm)


if __name__ == "__main__":
    try:
        main()
    except (OSError, RuntimeError, ValueError, sqlite3.Error, subprocess.SubprocessError) as error:
        raise SystemExit(f"Native active Vacuum close: {error}") from None
