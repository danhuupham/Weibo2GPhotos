#!/usr/bin/env python3
"""Experimental Wayland Close, keyboard/clipboard, fractional typography and dirty Close trials."""

import hashlib
import json
import os
import re
import signal
import sqlite3
import stat
import subprocess
import sys
import tempfile
import time
from contextlib import closing
from pathlib import Path


TITLE = "Weibo2GPhotos Studio"
APP_ID = "weibo2gphotos-studio"
ALBUM = "Synthetic Studio smoke"
DRAFT = b"61"
FRACTIONAL_MODES = {"125": (1.25, 1280, 800), "150": (1.5, 1536, 960)}
TYPOGRAPHY_REPORT_LIMIT = 128
LABELS = {
    "en": ("Sync & schedules", "Live Feed Watch interval in minutes", "Discard unsaved changes?",
           "Your edits in this work area have not been saved.", "Keep editing", "Discard changes and close"),
    "vi": ("Đồng bộ và lịch chạy", "Khoảng theo dõi bảng tin, tính bằng phút", "Bỏ thay đổi chưa lưu?",
           "Bạn chưa lưu các chỉnh sửa trong mục này.", "Tiếp tục sửa", "Bỏ thay đổi và đóng"),
}


class FixtureError(RuntimeError):
    """Errors containing only fixture descriptions, never command output."""


def command(*args, env=None):
    return subprocess.run(
        args, env=env, stdout=subprocess.PIPE, stderr=subprocess.DEVNULL,
        check=True, timeout=5,
    ).stdout


def exit_category(stderr):
    # Diagnostic codes only, never raw process messages, paths or IPC output.
    # The caller supplies a private fixture stderr file, not a user's logs.
    stderr.seek(0, os.SEEK_END)
    stderr.seek(max(0, stderr.tell() - 65536), os.SEEK_SET)
    suffix = stderr.read(65536).lower()
    if b"protocol error" in suffix or b"protocolerror" in suffix:
        return "protocol-error"
    if b"panicked at" in suffix:
        return "rust-panic"
    return "unclassified"


def report_unexpected_exit(name, process, stderr=None):
    if process is None:
        return
    code = process.poll()
    if code is not None:
        category = "unclassified"
        if stderr is not None:
            try:
                category = exit_category(stderr)
            except OSError:
                pass  # A diagnostic must not replace the actual fixture failure.
        print(f"Wayland fixture exit: {name}, status={code}, category={category}", flush=True)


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


def request_close(app, view, sway):
    print("Wayland experiment: requesting normal Close on the owned xdg-shell view", flush=True)
    if app.poll() is not None or studio_view(sway("-t", "get_tree"), app.pid) != view:
        raise FixtureError("the original Studio view disappeared before Close")
    # Sway kill sends xdg_toplevel.close for an xdg-shell view, not an OS signal.
    if not accepted_close(sway(f"[con_id={view}] kill")):
        raise FixtureError("the compositor rejected the targeted Close")


def exact_rect(value):
    if not isinstance(value, dict) or any(type(value.get(key)) is not int
                                          for key in ("x", "y", "width", "height")):
        raise FixtureError("invalid private compositor rectangle")
    return tuple(value[key] for key in ("x", "y", "width", "height"))


def fractional_capabilities(outputs, globals_, percent):
    expected, width, height = FRACTIONAL_MODES[percent]
    if not isinstance(outputs, list) or len(outputs) != 1 or not isinstance(outputs[0], dict):
        raise FixtureError("expected exactly one private fractional output")
    output = outputs[0]
    mode = output.get("current_mode")
    if (output.get("active") is not True
            or not isinstance(output.get("name"), str) or not output["name"].startswith("HEADLESS-")
            or type(output.get("scale")) not in (int, float) or output["scale"] != expected
            or not isinstance(mode, dict) or (mode.get("width"), mode.get("height")) != (width, height)
            or exact_rect(output.get("rect")) != (0, 0, 1024, 640)):
        raise FixtureError("private output did not have the required physical mode, fractional scale and logical size")
    if any(globals_.get(name, 0) < 1 for name in ("wp_fractional_scale_manager_v1", "wp_viewporter")):
        raise FixtureError("required fractional-scale and viewporter protocols are missing")


def fractional_dialog_bounds(scope, matches, atspi):
    nodes = []
    for label in scope:
        matching = [(inside, node) for candidate, inside, node in matches if candidate == label]
        if len(matching) != 1 or not matching[0][0]:
            raise FixtureError("fractional dialog and actions must each be unique within the owned dialog")
        nodes.append(matching[0][1])
    bounds = []
    for node in nodes:
        # AT-SPI only defines meaningful component extents when both flags hold.
        states = node.get_state_set()
        if not (states.contains(atspi.StateType.VISIBLE) and states.contains(atspi.StateType.SHOWING)):
            return None
        component = node.get_component_iface()
        rect = component.get_extents(atspi.CoordType.WINDOW) if component is not None else None
        if rect is None:
            raise FixtureError("fractional dialog requires native accessibility component bounds")
        bounds.append((rect.x, rect.y, rect.width, rect.height))
    return tuple(bounds)


def verify_fractional_dialog(percent, tree, pid, view, bounds):
    scale, _, _ = FRACTIONAL_MODES[percent]
    if (studio_view(tree, pid) != view
            or [node["id"] for node in tree_nodes(tree) if node.get("focused") is True] != [view]):
        raise FixtureError("original native dialog view is not the owned focused view")
    node = next(node for node in tree_nodes(tree) if node["id"] == view)
    x, y, outer_width, outer_height = exact_rect(node.get("rect"))
    content_x, content_y, width, height = exact_rect(node.get("window_rect"))
    if (x < 0 or y < 0 or x + outer_width > 1024 or y + outer_height > 640
            or content_x < 0 or content_y < 0
            or content_x + width > outer_width or content_y + height > outer_height
            or not 960 <= width <= 1024 or not 560 <= height <= 640):
        raise FixtureError("fractional dialog requires a compact owned compositor client")
    if len(bounds) != 4 or any(len(rect) != 4 or any(type(part) is not int for part in rect)
                               or rect[2] <= 0 or rect[3] <= 0 for rect in bounds):
        raise FixtureError("fractional dialog requires positive device-pixel accessibility bounds")
    host, content, keep, discard = bounds

    def contains(outer, inner):
        x, y, w, h = outer
        i, j, iw, ih = inner
        return x <= i and y <= j and i + iw <= x + w and j + ih <= y + h

    # The Kit host spans the view; only the named content Group measures
    # the popup. The 540px surface has two 1px borders and 16px left/right
    # padding. Its title and gap add 1.75rem above this Group (18px fixture
    # rem). Preserve absolute physical-pixel tolerances despite fractional DPI.
    client = (0, 0, width * scale, height * scale)
    cx = content[0] + content[2] / 2
    cy = content[1] + content[3] / 2 - 0.875 * 18 * scale
    if (abs(content[2] - 506 * scale) > 1
            or any(abs(a - b) > 1 for a, b in zip(host, client, strict=True))
            or not contains(host, content)
            or abs(cx - client[2] / 2) > 2 or abs(cy - client[3] / 2) > 2
            or not contains(content, keep) or not contains(content, discard)):
        raise FixtureError("fractional dialog device bounds do not match the required scale and client")
    if (keep[0] < discard[0] + discard[2] and discard[0] < keep[0] + keep[2]
            and keep[1] < discard[1] + discard[3] and discard[1] < keep[1] + keep[3]):
        raise FixtureError("fractional dialog action device bounds overlap")
    return width, height, content[2]


def read_typography_report(pipe, buffer):
    chunk = pipe.read(TYPOGRAPHY_REPORT_LIMIT + 1 - len(buffer))
    if chunk is None:
        return None
    if not chunk:
        raise FixtureError("native typography child closed its report pipe")
    buffer.extend(chunk)
    if len(buffer) > TYPOGRAPHY_REPORT_LIMIT:
        raise FixtureError("native typography report exceeded its bound")
    if b"\n" not in buffer:
        return None
    match = re.fullmatch(
        rb"W2G_NATIVE_TYPOGRAPHY_OK ([0-9]{1,2}\.[0-9]{2}) ([0-9]{1,4}\.[0-9]{2}) "
        rb"([0-9]{1,4}\.[0-9]{2}) ([0-9]{1,4}\.[0-9]{3}) ([0-9]{1,4}\.[0-9]{3})\n",
        buffer,
    )
    if match is None:
        raise FixtureError("invalid native typography report")
    return tuple(float(value) for value in match.groups())


def verify_typography_report(report, percent, tree, pid, view):
    scale, width, height, before, after = report
    expected, _, _ = FRACTIONAL_MODES[percent]
    if (scale != expected or not 960 <= width <= 1024 or not 560 <= height <= 640
            or before <= 0.1 or not 0 <= after <= 0.1):
        raise FixtureError("native typography report did not prove the requested scale, viewport and digit spread")
    if studio_view(tree, pid) != view:
        raise FixtureError("original native typography view disappeared")
    node = next(node for node in tree_nodes(tree) if node["id"] == view)
    x, y, outer_width, outer_height = exact_rect(node.get("rect"))
    _, _, content_width, content_height = exact_rect(node.get("window_rect"))
    if (x < 0 or y < 0 or outer_width <= 0 or outer_height <= 0
            or x + outer_width > 1024 or y + outer_height > 640
            or abs(width - content_width) > 1 or abs(height - content_height) > 1):
        raise FixtureError("native typography viewport did not match its owned compositor geometry")


def fractional_typography(binary, compositor, sway, env, percent, globals_):
    print(f"Wayland fractional typography trial: required native {percent}% scale", flush=True)
    fractional_capabilities(sway("-t", "get_outputs"), globals_, percent)
    app = subprocess.Popen(
        [str(binary), "--check-typography", "Cabin", "--expect-native-scale", percent],
        env=env, stdout=subprocess.PIPE, stderr=subprocess.DEVNULL, bufsize=0,
    )
    try:
        if app.stdout is None:
            raise FixtureError("native typography report pipe is unavailable")
        with app.stdout as pipe:
            os.set_blocking(pipe.fileno(), False)
            children = (app, compositor)
            view = wait_for("owned native typography view",
                            lambda: studio_view(sway("-t", "get_tree"), app.pid), children, 35)
            buffer = bytearray()
            report = wait_for("native typography report", lambda: read_typography_report(pipe, buffer),
                              children, 20)
            fractional_capabilities(sway("-t", "get_outputs"), globals_, percent)
            verify_typography_report(report, percent, sway("-t", "get_tree"), app.pid, view)
            request_close(app, view, sway)
            if app.wait(timeout=10) != 0 or pipe.read(1) != b"":
                raise FixtureError("native typography child did not close cleanly with exactly one report")
        wait_for("closed typography view removal", lambda: not any(
            node.get("id") == view or node.get("pid") == app.pid
            for node in tree_nodes(sway("-t", "get_tree"))), (compositor,), 5)
    finally:
        stop(app)
    scale, width, height, before, after = report
    print(f"Native Wayland typography passed: actual scale={scale:.2f}, "
          f"logical viewport={width:.2f}x{height:.2f}, digit spread {before:.3f}px -> {after:.3f}px, "
          "Vietnamese/Han glyphs and Han fallback, owned native view and clean compositor Close.", flush=True)


def database_snapshot(path):
    digest = hashlib.sha256()
    with closing(sqlite3.connect(path.as_uri() + "?mode=ro", uri=True, timeout=5)) as db:
        db.execute("BEGIN")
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



def keyboard_seat(sway):
    seats = sway("-t", "get_seats")
    if (not isinstance(seats, list) or len(seats) != 1 or not isinstance(seats[0], dict)
            or seats[0].get("name") != "seat0"):
        raise FixtureError("expected one private seat0 for virtual keyboard and clipboard")
    seat = seats[0]
    if (type(seat.get("capabilities")) is not int or not isinstance(seat.get("devices"), list)
            or not all(isinstance(device, dict) for device in seat["devices"])):
        raise FixtureError("invalid private input seat capability reply")
    # The Wayland keyboard capability is bit 1 (value 2).
    return bool(seat["capabilities"] & 2) and any(
        device.get("type") == "keyboard" for device in seat["devices"])


def prepare_keyboard(globals_, sway, env):
    required = {"zwp_virtual_keyboard_manager_v1": 1, "zwlr_data_control_manager_v1": 1,
                "wl_data_device_manager": 3}
    missing = [name for name, version in required.items() if globals_.get(name, 0) < version]
    if missing:
        raise FixtureError("required input/clipboard protocol globals are missing: " + ", ".join(missing))
    if keyboard_seat(sway):
        raise FixtureError("unexpected keyboard on the fresh headless seat before the fixture")
    status = ("gdbus", "call", "--address", env["DBUS_SESSION_BUS_ADDRESS"],
              "--dest", "org.a11y.Bus", "--object-path", "/org/a11y/bus")
    command(*status, "--method", "org.freedesktop.DBus.Properties.Set",
            "org.a11y.Status", "IsEnabled", "<true>", env=env)
    enabled = command(*status, "--method", "org.freedesktop.DBus.Properties.Get",
                      "org.a11y.Status", "IsEnabled", env=env)
    if enabled.strip() != b"(<true>,)":
        raise FixtureError("could not enable accessibility on the private bus")


def keyboard_probe(app, compositor, keyboard_holder, view, sway, env, dirty_language=None, unchanged=None,
                   fractional_percent=None, globals_=None):
    import gi
    gi.require_version("Atspi", "2.0")
    from gi.repository import Atspi, GLib

    try:
        Atspi.init()
        Atspi.set_timeout(1500, 3000)
    except GLib.Error as error:
        raise FixtureError("could not initialize accessibility on the private bus") from error
    children = (app, compositor, keyboard_holder)
    schedule_label, field_label, dialog_label, content_label, keep_label, discard_label = LABELS[dirty_language or "en"]
    accounts = (Atspi.Role.TREE_ITEM, "Tài khoản" if dirty_language == "vi" else "Accounts")
    schedule = (Atspi.Role.TREE_ITEM, schedule_label)
    field = (Atspi.Role.ENTRY, field_label)

    def foreground():
        tree = sway("-t", "get_tree")
        return (studio_view(tree, app.pid) == view
                and [node["id"] for node in tree_nodes(tree) if node.get("focused") is True] == [view])

    def state(scope=None):
        try:
            desktop = Atspi.get_desktop(0)
            if desktop is None:
                return None
            desktop.clear_cache()
            matches = [child for i in range(desktop.get_child_count())
                       if (child := desktop.get_child_at_index(i)) is not None
                       and child.get_process_id() == app.pid]
            if not matches:
                return None
            if len(matches) != 1:
                raise FixtureError("ambiguous Studio accessibility application")
            visible = set()
            focused = []
            scope_matches = []
            buttons = []
            stack = [(node, False, False) for node in matches]
            while stack:
                node, in_host, in_content = stack.pop()
                states = node.get_state_set()
                if states.contains(Atspi.StateType.DEFUNCT):
                    continue
                label = (node.get_role(), node.get_name())
                in_host = in_host or (scope is not None and label == scope[0])
                in_content = in_content or (scope is not None and in_host and label == scope[1])
                inside = in_host if scope is not None and label == scope[0] else in_content
                if in_host and label[0] == Atspi.Role.PUSH_BUTTON:
                    buttons.append(label)
                if scope is not None and label in scope:
                    scope_matches.append((label, inside, node))
                visible.add(label)
                if states.contains(Atspi.StateType.FOCUSED):
                    focused.append((label, inside))
                stack.extend((child, in_host, in_content) for i in range(node.get_child_count())
                             if (child := node.get_child_at_index(i)) is not None)
            # The close actions must both belong to the unique named dialog,
            # not another subtree containing similar labels.
            if scope is not None and (
                    len(scope_matches) != len(scope) or len(buttons) != 2
                    or set(buttons) != set(scope[2:])
                    or any(sum(candidate == label and inside for candidate, inside, _ in scope_matches) != 1
                           for label in scope)):
                return None
            focus = (focused[0][0] if len(focused) == 1
                     and (scope is None or focused[0][1]) else None)
            return focus, visible, scope_matches
        except GLib.Error:
            # A view/frame transition may temporarily retire an accessible node.
            return None

    def observe(description, predicate, scope=None):
        def probe():
            current = state(scope)
            if not current or not predicate(*current[:2]):
                return None
            if fractional_percent is not None and scope is not None:
                try:
                    bounds = fractional_dialog_bounds(scope, current[2], Atspi)
                except GLib.Error:
                    return None  # Wait for the accessibility frame to settle.
                if bounds is None:
                    return None
                fractional_capabilities(sway("-t", "get_outputs"), globals_, fractional_percent)
                width, height, dialog_width = verify_fractional_dialog(
                    fractional_percent, sway("-t", "get_tree"), app.pid, view, bounds)
                print(f"Wayland fractional dirty-close geometry: compositor scale={FRACTIONAL_MODES[fractional_percent][0]:.2f}, "
                      f"owned logical client={width}x{height}, accessible device content width={dialog_width}, "
                      "both action bounds inside the centered popup content without overlap.", flush=True)
            return current[:2]

        return wait_for(description, probe, children, 10)

    def keys(*args):
        if keyboard_holder.poll() is not None or not keyboard_seat(sway):
            raise FixtureError("the private virtual keyboard holder is not attached")
        if any(child.poll() is not None for child in children) or not foreground():
            raise FixtureError("the owned Studio view is not focused before virtual input")
        try:
            command("wtype", *args, env=env)
        except subprocess.SubprocessError as error:
            raise FixtureError("virtual keyboard command failed on the private Wayland seat") from error

    def tab_to(target):
        focus, _ = observe(target[1] + " to mount", lambda _, shown: target in shown)
        print("Wayland keyboard trial: mounted " + target[1], flush=True)
        for index in range(48):
            if focus == target:
                print("Wayland keyboard trial: focused " + target[1], flush=True)
                return
            previous = focus
            keys("-k", "Tab")
            try:
                focus, _ = observe(f"keyboard focus to advance toward {target[1]} (Tab {index + 1})",
                                   lambda current, _: current is not None and current != previous)
            except FixtureError:
                # Diagnostic probes must not turn the original missed focus into a pass.
                try:
                    current = state()
                    outcome = ("absent" if not current or current[0] is None
                               else "same" if current[0] == previous else "different")
                    print("Wayland keyboard trial: focus after failed Tab: " + outcome, flush=True)
                except Exception:
                    print("Wayland keyboard trial: focus after failed Tab unavailable", flush=True)
                print("Wayland keyboard trial: keyboard holder alive: "
                      + ("yes" if keyboard_holder.poll() is None else "no"), flush=True)
                try:
                    print("Wayland keyboard trial: seat keyboard attached: "
                          + ("yes" if keyboard_seat(sway) else "no"), flush=True)
                except Exception:
                    print("Wayland keyboard trial: seat keyboard status unavailable", flush=True)
                raise
        raise FixtureError("Tab did not reach " + target[1])

    wait_for("focused owned Wayland view", foreground, children, 10)
    observe("initial Studio accessibility tree outside Settings",
            lambda _, shown: bool(shown) and schedule not in shown)
    print("Wayland keyboard trial: navigating to Settings with actual virtual keys", flush=True)
    keys("-M", "alt", "-k", "6", "-m", "alt")
    tab_to(accounts)
    keys("-k", "Down")
    observe("focused schedule page", lambda focus, _: focus == schedule)
    keys("-k", "Return")
    tab_to(field)

    def read_timer(expected, description):
        sentinel = "before copying fixture times"
        paste = ("wl-paste", "--seat", "seat0", "--no-newline")
        clipboard = subprocess.Popen(
            ["wl-copy", "--foreground", "--seat", "seat0", "--type", "text/plain", sentinel],
            env=env, stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL,
        )
        try:
            wait_for("isolated clipboard sentinel",
                     lambda: command(*paste, env=env) == sentinel.encode("ascii"),
                     (*children, clipboard), 5)
            observe("focus on daily sync times before Copy", lambda focus, _: focus == field)
            keys("-M", "ctrl", "-k", "a", "-k", "c", "-m", "ctrl")
            wait_for(description, lambda: command(*paste, env=env) == expected, children, 5)
            observe("focus on daily sync times after Copy", lambda focus, _: focus == field)
            if not foreground():
                raise FixtureError("the owned Studio view lost focus after Copy")
        finally:
            stop(clipboard)

    print("Wayland keyboard trial: copying the seeded schedule through the private clipboard", flush=True)
    read_timer(b"60", "seeded schedule copied by actual Ctrl+C")
    if dirty_language is None:
        return

    dialog = (Atspi.Role.DIALOG, dialog_label)
    keep = (Atspi.Role.PUSH_BUTTON, keep_label)
    discard = (Atspi.Role.PUSH_BUTTON, discard_label)
    scope = (dialog, (Atspi.Role.PANEL, content_label), keep, discard)

    def close_prompt():
        observe("draft field focused before compositor Close without a dialog",
                lambda focus, shown: focus == field and not set(scope) & shown)
        if keyboard_holder.poll() is not None or not keyboard_seat(sway) or not foreground():
            raise FixtureError("the private keyboard or owned focused view was lost before dirty Close")
        request_close(app, view, sway)
        observe("localized close dialog with both actions and Keep editing focused",
                lambda focus, shown: focus == keep and dialog in shown, scope)
        unchanged()
        print("Wayland dirty-close trial: localized dialog defaults to Keep editing", flush=True)

    print("Wayland dirty-close trial: typing unsaved synthetic schedule", flush=True)
    keys("-M", "ctrl", "-k", "a", "-m", "ctrl")
    keys(DRAFT.decode("ascii"))
    read_timer(DRAFT, "draft schedule copied by actual Ctrl+C")
    unchanged()
    close_prompt()
    observe("Keep editing remains focused after fixture verification",
            lambda focus, shown: focus == keep and dialog in shown, scope)
    keys("-k", "Return")
    observe("Keep editing to restore the draft field without the dialog",
            lambda focus, shown: focus == field and not set(scope) & shown)
    read_timer(DRAFT, "retained draft schedule copied after Keep editing")
    unchanged()
    print("Wayland dirty-close trial: Keep editing restores field focus and unsaved draft", flush=True)
    close_prompt()
    keys("-k", "Tab")
    observe("explicit Discard to receive focus in the localized close dialog",
            lambda focus, shown: focus == discard and dialog in shown, scope)
    unchanged()
    print("Wayland dirty-close trial: explicit Discard focused in the localized dialog", flush=True)
    observe("Discard remains focused after fixture verification",
            lambda focus, shown: focus == discard and dialog in shown, scope)
    keys("-k", "Return")


def exercise(binary, keyboard=False, dirty_language=None, fractional_percent=None):
    # The workflow creates a fresh home, private bus and runtime with no inherited display.
    if dirty_language is not None:
        if not keyboard or dirty_language not in LABELS:
            raise FixtureError("dirty Close requires keyboard mode and a supported fixture language")
        print(f"Wayland dirty-close trial: language {dirty_language}", flush=True)
    if fractional_percent is not None:
        dirty = dirty_language is not None
        if (fractional_percent not in FRACTIONAL_MODES or keyboard != dirty
                or binary.name != ("weibo2gphotos" if dirty else "studio-demo") or not binary.is_file()):
            raise FixtureError("fractional trials require the matching fixture binary, mode and supported scale")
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
                      "live_watch_enabled = false\n"
                      + ('live_watch_interval_minutes = 60\n' if keyboard else ""), encoding="utf-8")
    preferences = fixture / "studio-preferences.json"
    preferences.write_text(
        '{"version":7,"color_scheme":"dark","light_theme":"default","dark_theme":"default","language":"'
        + (dirty_language or "en") + '","font":"sans",'
        '"size":18,"reduce_motion":true,"window_size":"standard"}\n', encoding="utf-8")
    sway_config = fixture / "sway.conf"
    if fractional_percent is None:
        sway_config.write_text("xwayland disable\noutput * mode --custom 1600x900@60Hz\n",
                               encoding="utf-8")
    else:
        scale, width, height = FRACTIONAL_MODES[fractional_percent]
        sway_config.write_text(
            f"xwayland disable\noutput * mode --custom {width}x{height}@60Hz\n"
            f"output * pos 0 0\noutput * scale {scale}\n"
            "default_border none\n", encoding="utf-8")

    # Do not expose app logs or IPC reports, even on failure. Retain stderr
    # only in anonymous private fixture files and report fixed categories
    # when a process has already exited unexpectedly.
    with (tempfile.TemporaryFile(dir=fixture) as app_stderr,
          tempfile.TemporaryFile(dir=fixture) as compositor_stderr):
        return run_fixture(binary, keyboard, dirty_language, fractional_percent, runtime, sway_config,
                           fixture, config, preferences, app_stderr, compositor_stderr)


def run_fixture(binary, keyboard, dirty_language, fractional_percent, runtime, sway_config,
                fixture, config, preferences, app_stderr, compositor_stderr):
    compositor = app = keyboard_holder = None
    try:
        print("Wayland experiment: starting private headless compositor", flush=True)
        compositor = subprocess.Popen(
            ["sway", "-c", str(sway_config)],
            env={**os.environ, "WLR_BACKENDS": "headless", "WLR_HEADLESS_OUTPUTS": "1",
                 "WLR_RENDERER": "pixman", "WLR_LIBINPUT_NO_DEVICES": "1"},
            stdout=subprocess.DEVNULL, stderr=compositor_stderr,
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

        if fractional_percent is not None:
            if dirty_language is None:
                fractional_typography(binary, compositor, sway, env, fractional_percent, globals_)
                return
            fractional_capabilities(sway("-t", "get_outputs"), globals_, fractional_percent)

        if keyboard:
            print("Wayland keyboard trial: checking virtual input and clipboard capabilities", flush=True)
            prepare_keyboard(globals_, sway, env)
            # wtype creates the device and uploads its keymap before executing commands.
            # A sleep-only invocation sends no keys and outlives the outer 180s limit.
            # Keeping a device attached prevents capability removal and keyboard Leave
            # between the short wtype invocations on a headless seat.
            keyboard_holder = subprocess.Popen(
                ["wtype", "-s", "240000"], env=env,
                stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL,
            )
            wait_for("stable virtual keyboard on private seat0", lambda: keyboard_seat(sway),
                     (compositor, keyboard_holder), 10)
            print("Wayland keyboard trial: private virtual keyboard attached", flush=True)

        print("Wayland experiment: seeding disposable state", flush=True)
        cli = (str(binary), "--home", str(fixture))
        command(*cli, "album", "set", "--name", ALBUM, "--uids", "123456", "--json", env=env)

        def snapshot():
            return (config.read_bytes(), preferences.read_bytes(),
                    database_snapshot(fixture / "state.sqlite3"))

        before = snapshot()

        print("Wayland experiment: waiting for the native view", flush=True)
        app = subprocess.Popen([*cli, "app"], env=env,
                               stdout=subprocess.DEVNULL, stderr=app_stderr)
        children = (app, compositor, keyboard_holder) if keyboard else (app, compositor)
        view = wait_for("native Wayland view",
                        lambda: studio_view(sway("-t", "get_tree"), app.pid), children, 45)
        print("Wayland experiment: owned xdg-shell view, waiting for authenticated IPC", flush=True)
        wait_for("authenticated synthetic album",
                 lambda: authenticated_status(json.loads(command(*cli, "status", "--json", env=env))),
                 children, 10)
        lock = fixture / ".weibo2gphotos.app.lock"
        if stat.S_IMODE(lock.stat().st_mode) != 0o600 or lock.stat().st_size == 0:
            raise FixtureError("the app did not hold the private fixture lock")

        if dirty_language is not None:
            def unchanged():
                if (app.poll() is not None or stat.S_IMODE(lock.stat().st_mode) != 0o600
                        or lock.stat().st_size == 0 or before != snapshot()):
                    raise FixtureError("dirty Settings draft changed the fixture or released its lock")
            keyboard_probe(app, compositor, keyboard_holder, view, sway, env, dirty_language, unchanged,
                           fractional_percent, globals_)
        else:
            if keyboard:
                keyboard_probe(app, compositor, keyboard_holder, view, sway, env)
                if keyboard_holder.poll() is not None or not keyboard_seat(sway):
                    raise FixtureError("the private virtual keyboard holder was lost before Close")
            request_close(app, view, sway)
        if app.wait(timeout=10) != 0:
            raise FixtureError("Studio did not exit cleanly after Close")
        wait_for("closed view removal", lambda: not any(
            node.get("id") == view or node.get("pid") == app.pid
            for node in tree_nodes(sway("-t", "get_tree"))), children[1:], 5)

        if keyboard and (keyboard_holder.poll() is not None or not keyboard_seat(sway)):
            raise FixtureError("the private virtual keyboard holder was lost before verification")
        if compositor.poll() is not None:
            raise FixtureError("the private compositor exited before verification")
        if (lock.exists() and lock.stat().st_size != 0) or before != snapshot():
            raise FixtureError("fixture lock, config, preferences or database changed after Close")
    except Exception:
        report_unexpected_exit("Studio", app, app_stderr)
        report_unexpected_exit("compositor", compositor, compositor_stderr)
        report_unexpected_exit("keyboard holder", keyboard_holder)
        raise
    finally:
        try:
            stop(app)
        finally:
            try:
                stop(keyboard_holder)
            finally:
                stop(compositor)
    if dirty_language is not None:
        trial = dirty_language if fractional_percent is None else f"{dirty_language}, {fractional_percent}%"
        print(f"Native Wayland dirty Close passed ({trial}): actual localized Keep editing "
              "retained the draft and focus, explicit Discard closed Studio, unchanged fixture.", flush=True)
    elif keyboard:
        print("Native Wayland keyboard/clipboard capability passed: actual Settings navigation, "
              "focused schedule Copy replaced the sentinel, clean Close and unchanged fixture.", flush=True)
    else:
        print("Native Wayland experiment passed: owned xdg-shell view, authenticated album status, "
              "compositor Close, orderly exit and unchanged fixture.", flush=True)


if __name__ == "__main__":
    signal.signal(signal.SIGTERM, interrupt)
    try:
        args = sys.argv[2:]
        if len(sys.argv) < 2:
            raise FixtureError("expected a Studio binary")
        binary = Path(sys.argv[1]).resolve(strict=True)
        if args in ([], ["--keyboard"]):
            exercise(binary, bool(args))
        elif len(args) == 2 and args[0] == "--dirty-close" and args[1] in LABELS:
            exercise(binary, keyboard=True, dirty_language=args[1])
        elif len(args) == 2 and args[0] == "--fractional-typography" and args[1] in FRACTIONAL_MODES:
            exercise(binary, fractional_percent=args[1])
        elif (len(args) == 3 and args[0] == "--fractional-dirty-close"
              and args[1] in FRACTIONAL_MODES and args[2] in LABELS):
            exercise(binary, keyboard=True, dirty_language=args[2], fractional_percent=args[1])
        else:
            raise FixtureError("expected optional --keyboard, --dirty-close en|vi, "
                               "--fractional-typography 125|150 or --fractional-dirty-close 125|150 en|vi")
    except FixtureError as error:
        raise SystemExit(f"Native Wayland experiment failed: {error}.") from None
    except (RuntimeError, OSError, ValueError, KeyError, TypeError, IndexError, AttributeError, ImportError,
            sqlite3.Error, subprocess.SubprocessError) as error:
        # Exception payloads may contain local paths, IPC JSON or command output.
        raise SystemExit(f"Native Wayland experiment failed ({type(error).__name__}).") from None
