#!/usr/bin/env python3
"""Experimental Wayland launch and clean compositor Close; no keyboard or dirty-draft proof."""

import hashlib
import json
import os
import re
import signal
import sqlite3
import stat
import subprocess
import sys
import time
from contextlib import closing
from pathlib import Path


TITLE = "Weibo2GPhotos Studio"
APP_ID = "weibo2gphotos-studio"
ALBUM = "Synthetic Studio smoke"


class FixtureError(RuntimeError):
    """Errors containing only fixture descriptions, never command output."""


def command(*args, env=None):
    return subprocess.run(
        args, env=env, stdout=subprocess.PIPE, stderr=subprocess.DEVNULL,
        check=True, timeout=5,
    ).stdout


def wait_for(description, probe, children, seconds):
    deadline = time.monotonic() + seconds
    while time.monotonic() < deadline:
        if any(child.poll() is not None for child in children):
            raise FixtureError("a fixture process exited during " + description)
        try:
            if result := probe():
                return result
        except (subprocess.SubprocessError, json.JSONDecodeError):
            # The private compositor or IPC server may still be starting.
            pass
        time.sleep(0.2)
    raise FixtureError("timed out during " + description)


def nodes(tree):
    if (not isinstance(tree, dict) or type(tree.get("id")) is not int
            or not isinstance(tree.get("nodes"), list)
            or not isinstance(tree.get("floating_nodes"), list)):
        raise FixtureError("invalid compositor node reply")
    yield tree
    for key in ("nodes", "floating_nodes"):
        for child in tree[key]:
            yield from nodes(child)


def tree_nodes(tree):
    if not isinstance(tree, dict) or tree.get("type") != "root":
        raise FixtureError("invalid compositor tree reply")
    return list(nodes(tree))


def studio_view(tree, pid):
    owned = [node for node in tree_nodes(tree) if node.get("pid") == pid]
    if len(owned) > 1:
        raise FixtureError("multiple compositor views owned by the Studio child")
    if not owned:
        return None
    node = owned[0]
    if node.get("shell") != "xdg_shell" or "window" not in node or node["window"] is not None:
        raise FixtureError("the Studio child did not map a native Wayland view")
    if (node.get("type") in ("con", "floating_con")
            and not node.get("nodes") and not node.get("floating_nodes")
            and type(node.get("id")) is int and node["id"] > 0
            and node.get("name") == TITLE and node.get("app_id") == APP_ID
            and node.get("visible") is True):
        return node["id"]
    return None


def authenticated_status(report):
    desktop = report.get("desktop_app") if isinstance(report, dict) else None
    return (isinstance(desktop, dict) and type(desktop.get("album_count")) is int
            and desktop["album_count"] == 1)


def accepted_close(reply):
    return (isinstance(reply, list) and len(reply) == 1
            and isinstance(reply[0], dict) and reply[0].get("success") is True)


def database_snapshot(path):
    digest = hashlib.sha256()
    with closing(sqlite3.connect(path.as_uri() + "?mode=ro", uri=True, timeout=5)) as db:
        if db.execute("PRAGMA integrity_check").fetchall() != [("ok",)]:
            raise FixtureError("fixture database integrity check failed")
        albums = db.execute("SELECT name, configured, uids FROM albums").fetchall()
        if (len(albums) != 1 or albums[0][:2] != (ALBUM, 1)
                or json.loads(albums[0][2]) != ["123456"]):
            raise FixtureError("expected exactly one configured synthetic album and source")
        # The schema gate uses user_version, which SQLite's SQL dump does not include.
        digest.update(f"user_version={db.execute('PRAGMA user_version').fetchone()[0]}\n".encode("ascii"))
        for line in db.iterdump():
            digest.update((line + "\n").encode("utf-8"))
    return digest.digest()


def stop(child):
    if child is not None and child.poll() is None:
        child.kill()
        child.wait(timeout=5)


def interrupt(_signum, _frame):
    raise FixtureError("experiment interrupted")


def exercise(binary):
    # The workflow creates a fresh home, private bus and runtime with no inherited display.
    home = Path(os.environ["HOME"])
    runtime = Path(os.environ["XDG_RUNTIME_DIR"])
    private_dirs = {"XDG_RUNTIME_DIR": "runtime", "XDG_CONFIG_HOME": "config",
                    "XDG_CACHE_HOME": "cache", "XDG_DATA_HOME": "data", "TMPDIR": "tmp",
                    "W2G_CREDENTIALS_DIR": "no-credentials"}
    if (not home.is_absolute() or not os.getuid()
            or any(Path(os.environ[name]) != home / relative for name, relative in private_dirs.items())
            or any(name in os.environ for name in
                   ("DISPLAY", "WAYLAND_DISPLAY", "WAYLAND_SOCKET", "SWAYSOCK", "I3SOCK",
                    "XAUTHORITY", "GP_AUTH_DATA", "WEIBO_COOKIE"))
            or not os.environ.get("DBUS_SESSION_BUS_ADDRESS")):
        raise FixtureError("expected the isolated fixture environment")
    for directory in (home, *(home / name for name in private_dirs.values())):
        if (directory.is_symlink() or not directory.is_dir()
                or stat.S_IMODE(directory.stat().st_mode) != 0o700
                or directory.stat().st_uid != os.getuid()):
            raise FixtureError("fixture directories must be private and owned by this user")
    if (any((home / "no-credentials").iterdir())
            or any(runtime.glob("wayland-*")) or any(runtime.glob("sway-ipc.*"))):
        raise FixtureError("fixture credentials and compositor directories must be unused")
    fixture = home / "app"
    fixture.mkdir(mode=0o700)
    config = fixture / "config.toml"
    config.write_text("[desktop]\nauto_sync_enabled = false\nauto_trash_enabled = false\n"
                      "live_watch_enabled = false\n", encoding="utf-8")
    preferences = fixture / "studio-preferences.json"
    preferences.write_text(
        '{"version":4,"theme":"dark","palette":"classic","language":"en","font":"sans",'
        '"size":18,"compact":false,"contrast":false,"reduce_motion":true}\n', encoding="utf-8")
    sway_config = fixture / "sway.conf"
    sway_config.write_text("xwayland disable\noutput * mode --custom 1600x900@60Hz\n",
                           encoding="utf-8")

    # Do not expose app logs or IPC reports, even on failure.
    compositor = app = None
    try:
        print("Wayland experiment: starting private headless compositor", flush=True)
        compositor = subprocess.Popen(
            ["sway", "-c", str(sway_config)],
            env={**os.environ, "WLR_BACKENDS": "headless", "WLR_HEADLESS_OUTPUTS": "1",
                 "WLR_RENDERER": "pixman", "WLR_LIBINPUT_NO_DEVICES": "1"},
            stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL,
        )
        ipc_socket = runtime / f"sway-ipc.{os.getuid()}.{compositor.pid}.sock"

        def sockets():
            displays = [path for path in runtime.glob("wayland-*") if path.is_socket()]
            if len(displays) == 1 and ipc_socket.is_socket():
                if all(path.stat().st_uid == os.getuid() for path in (*displays, ipc_socket)):
                    return displays[0]
            return None

        display = wait_for("private Wayland and compositor sockets", sockets, (compositor,), 10)
        env = {**os.environ, "WAYLAND_DISPLAY": display.name}

        def sway(*args):
            return json.loads(command("swaymsg", "-s", str(ipc_socket), "-r", *args, env=env))

        outputs = wait_for("active headless output",
                           lambda: [out for out in sway("-t", "get_outputs") if out.get("active") is True],
                           (compositor,), 10)
        if len(outputs) != 1 or not outputs[0]["name"].startswith("HEADLESS-"):
            raise FixtureError("expected exactly one active headless output")
        info = command("wayland-info", env=env).decode("utf-8")
        required = {"wl_compositor": 3, "wl_shm": 1, "xdg_wm_base": 1, "wl_seat": 5,
                    "wl_output": 2}
        globals_ = {name: int(version) for name, version in re.findall(
            r"^\s*interface:\s*'([^']+)',\s*version:\s*(\d+),", info, re.MULTILINE)}
        missing = [name for name, version in required.items() if globals_.get(name, 0) < version]
        if missing:
            raise FixtureError("required Wayland protocol globals are missing: " + ", ".join(missing))

        print("Wayland experiment: seeding disposable state", flush=True)
        cli = (str(binary), "--home", str(fixture))
        command(*cli, "album", "set", "--name", ALBUM, "--uids", "123456", "--json", env=env)

        def snapshot():
            return (config.read_bytes(), preferences.read_bytes(),
                    database_snapshot(fixture / "state.sqlite3"))

        before = snapshot()

        print("Wayland experiment: waiting for the native view", flush=True)
        app = subprocess.Popen([*cli, "app"], env=env,
                               stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
        view = wait_for("native Wayland view",
                        lambda: studio_view(sway("-t", "get_tree"), app.pid),
                        (app, compositor), 45)
        print("Wayland experiment: owned xdg-shell view, waiting for authenticated IPC", flush=True)
        wait_for("authenticated synthetic album",
                 lambda: authenticated_status(json.loads(command(*cli, "status", "--json", env=env))),
                 (app, compositor), 10)
        lock = fixture / ".weibo2gphotos.app.lock"
        if stat.S_IMODE(lock.stat().st_mode) != 0o600 or lock.stat().st_size == 0:
            raise FixtureError("the app did not hold the private fixture lock")

        print("Wayland experiment: requesting normal Close on the owned xdg-shell view", flush=True)
        if app.poll() is not None or studio_view(sway("-t", "get_tree"), app.pid) != view:
            raise FixtureError("the original Studio view disappeared before Close")
        # Sway kill sends xdg_toplevel.close for an xdg-shell view, not an OS signal.
        if not accepted_close(sway(f"[con_id={view}] kill")):
            raise FixtureError("the compositor rejected the targeted Close")
        if app.wait(timeout=10) != 0:
            raise FixtureError("Studio did not exit cleanly after Close")
        wait_for("closed view removal", lambda: not any(
            node.get("id") == view or node.get("pid") == app.pid
            for node in tree_nodes(sway("-t", "get_tree"))), (compositor,), 5)

        if compositor.poll() is not None:
            raise FixtureError("the private compositor exited before verification")
        if (lock.exists() and lock.stat().st_size != 0) or before != snapshot():
            raise FixtureError("fixture lock, config, preferences or database changed after Close")
    finally:
        try:
            stop(app)
        finally:
            stop(compositor)
    print("Native Wayland experiment passed: owned xdg-shell view, authenticated album status, "
          "compositor Close, orderly exit and unchanged fixture.", flush=True)


if __name__ == "__main__":
    signal.signal(signal.SIGTERM, interrupt)
    try:
        exercise(Path(sys.argv[1]).resolve(strict=True))
    except FixtureError as error:
        raise SystemExit(f"Native Wayland experiment failed: {error}.") from None
    except (RuntimeError, OSError, ValueError, KeyError, TypeError, IndexError, AttributeError,
            sqlite3.Error, subprocess.SubprocessError) as error:
        # Exception payloads may contain local paths, IPC JSON or command output.
        raise SystemExit(f"Native Wayland experiment failed ({type(error).__name__}).") from None
