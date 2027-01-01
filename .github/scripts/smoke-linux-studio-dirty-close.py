#!/usr/bin/env python3
"""Drive the localized X11 dirty-close guard in a disposable home."""

import importlib
import os
import subprocess
import sys
import time
from pathlib import Path

import gi

gi.require_version("Atspi", "2.0")
Atspi = importlib.import_module("gi.repository.Atspi")
GLib = importlib.import_module("gi.repository.GLib")


DRAFT = b"61"
SEED = b"60"
ALBUM = "Synthetic Studio smoke"
PROFILE_LABELS = {
    "en": (
        "Cover",
        "Profile",
        "Remove album profile…",
        f"Remove album profile “{ALBUM}”? Upload history and photos on Google Photos will be kept.",
        "Cancel",
        "Remove album profile",
    ),
    "vi": (
        "Ảnh bìa",
        "Hồ sơ",
        "Xóa hồ sơ album…",
        f"Xóa hồ sơ album “{ALBUM}”? Lịch sử tải lên và ảnh trên Google Photos sẽ được giữ lại.",
        "Hủy",
        "Xóa hồ sơ album",
    ),
}
LABELS = {
    "en": (
        "Sync & schedules",
        "Live Feed Watch interval in minutes",
        "Discard unsaved changes?",
        "Your edits in this work area have not been saved.",
        "Keep editing",
        "Discard changes and close",
    ),
    "vi": (
        "Đồng bộ và lịch chạy",
        "Khoảng theo dõi bảng tin, tính bằng phút",
        "Bỏ thay đổi chưa lưu?",
        "Bạn chưa lưu các chỉnh sửa trong mục này.",
        "Tiếp tục sửa",
        "Bỏ thay đổi và đóng",
    ),
}


def command(*args, data=None):
    return subprocess.run(
        args,
        input=data,
        # xclip's writer forks and would keep an inherited output pipe open.
        stdout=subprocess.PIPE if data is None else subprocess.DEVNULL,
        stderr=subprocess.DEVNULL,
        check=True,
        timeout=5,
    ).stdout


def removal_review_ready(scopes, focused_count, dialog, detail, cancel, commit):
    # Scope rows contain only showing, visible descendants. Refuse a hidden
    # label, an outside/duplicate action, or focus outside the exact review.
    if len(scopes) != 1 or scopes[0][0] != dialog or focused_count != 1:
        return False
    rows = scopes[0][1]
    labels = [label for label, _ in rows]
    return ([label for label in labels if label[1] == detail[1]] == [detail]
            and labels.count(cancel) == 1 and labels.count(commit) == 1
            and [label for label, focused in rows if focused] == [cancel])


class DirtyClose:
    def __init__(self, pid, xid, home, language):
        self.pid = pid
        self.xid = xid
        self.config = home / "config.toml"
        self.original = (home / "config.before").read_bytes()
        self.preferences = home / "studio-preferences.json"
        self.original_preferences = (home / "preferences.before").read_bytes()
        schedule, field, dialog, content, keep, discard = LABELS[language]
        self.accounts = (Atspi.Role.TREE_ITEM, "Tài khoản" if language == "vi" else "Accounts")
        self.schedule = (Atspi.Role.TREE_ITEM, schedule)
        self.field = (Atspi.Role.ENTRY, field)
        self.dialog = (Atspi.Role.DIALOG, dialog)
        self.content = (Atspi.Role.PANEL, content)
        self.keep = (Atspi.Role.PUSH_BUTTON, keep)
        self.discard = (Atspi.Role.PUSH_BUTTON, discard)
        cover, profile, opener, review, cancel, remove = PROFILE_LABELS[language]
        self.cover = (Atspi.Role.PAGE_TAB, cover)
        self.profile = (Atspi.Role.PAGE_TAB, profile)
        self.remove_opener = (Atspi.Role.PUSH_BUTTON, opener)
        self.remove_review = (Atspi.Role.DIALOG, remove)
        self.remove_detail = (Atspi.Role.LABEL, review)
        self.remove_ready = ("scoped removal review ready",)
        self.remove_cancel = (Atspi.Role.PUSH_BUTTON, cancel)
        self.remove_commit = (Atspi.Role.PUSH_BUTTON, remove)

    def state(self):
        # Reset traversal after views are swapped, rather than holding stale accessible nodes.
        desktop = Atspi.get_desktop(0)
        if desktop is None:
            return None
        desktop.clear_cache()
        for i in range(desktop.get_child_count()):
            app = desktop.get_child_at_index(i)
            if app and app.get_process_id() == self.pid:
                break
        else:
            return None

        visible = set()
        focused, dialog_nodes, buttons, removal_scopes = [], [], [], []
        discard_scope = (self.dialog, self.content, self.keep, self.discard)
        stack = [(app, False, False, None)]
        while stack:
            node, in_host, in_content, removal_scope = stack.pop()
            states = node.get_state_set()
            if states.contains(Atspi.StateType.DEFUNCT):
                continue
            label = (node.get_role(), node.get_name())
            showing = (states.contains(Atspi.StateType.VISIBLE)
                       and states.contains(Atspi.StateType.SHOWING))
            has_focus = states.contains(Atspi.StateType.FOCUSED)
            if label[0] == Atspi.Role.DIALOG:
                removal_scope = (label, []) if showing else None
                if removal_scope is not None:
                    removal_scopes.append(removal_scope)
            elif removal_scope is not None and showing:
                removal_scope[1].append((label, has_focus))
            visible.add(label)
            in_host = in_host or label == self.dialog
            in_content = in_content or (in_host and label == self.content)
            if label in discard_scope:
                dialog_nodes.append((label, in_host if label == self.dialog else in_content))
            if in_host and label[0] == Atspi.Role.PUSH_BUTTON:
                buttons.append(label)
            if has_focus:
                focused.append(label)
            stack.extend(
                (child, in_host, in_content, removal_scope)
                for i in range(node.get_child_count())
                if (child := node.get_child_at_index(i)) is not None
            )
        if self.dialog in visible and (
                len(dialog_nodes) != len(discard_scope)
                or set(dialog_nodes) != {(label, True) for label in discard_scope}
                or len(buttons) != 2 or set(buttons) != {self.keep, self.discard}
                or len(focused) != 1 or focused[0] not in (self.keep, self.discard)):
            return None
        if removal_review_ready(removal_scopes, len(focused), self.remove_review,
                                self.remove_detail, self.remove_cancel, self.remove_commit):
            visible.add(self.remove_ready)
        return focused[0] if len(focused) == 1 else None, visible

    def wait(self, description, predicate):
        deadline = time.monotonic() + 10
        while time.monotonic() < deadline:
            os.kill(self.pid, 0)
            try:
                state = self.state()
                if state and predicate(*state):
                    return state
            except GLib.Error:
                # A renderer/frame transition can retire an AT-SPI node mid-traversal.
                pass
            time.sleep(0.1)
        raise RuntimeError(f"did not observe {description}")

    def keys(self, *keys):
        if int(command("xdotool", "getactivewindow")) != int(self.xid, 16):
            raise RuntimeError("Studio is not the foreground X11 window")
        command("xdotool", "key", "--clearmodifiers", *keys)

    def tab_to(self, target):
        focus, _ = self.wait(f"{target[1]} to mount", lambda _, shown: target in shown)
        for _ in range(48):
            if focus == target:
                return
            previous = focus
            self.keys("Tab")
            focus, _ = self.wait(
                "keyboard focus to advance",
                lambda current, _: current is not None and current != previous,
            )
        raise RuntimeError(f"Tab did not reach {target[1]}")

    def read_timer(self, expected):
        self.wait("focus on live feed interval", lambda focus, _: focus == self.field)
        # Verify the actual non-secret text through a real Copy on this private
        # Xvfb clipboard instead of depending on AT-SPI text ranges.
        sentinel = b"before copying fixture interval"
        clipboard = ("xclip", "-selection", "clipboard")
        command(*clipboard, "-in", data=sentinel)
        if command(*clipboard, "-out") != sentinel:
            raise RuntimeError("could not prime the isolated X11 clipboard")
        self.keys("ctrl+a", "ctrl+c")
        deadline = time.monotonic() + 5
        while time.monotonic() < deadline:
            if command(*clipboard, "-out") == expected:
                return
            time.sleep(0.1)
        raise RuntimeError("copied schedule text did not match the fixture")

    def unchanged(self):
        if self.config.read_bytes() != self.original:
            raise RuntimeError("dirty Settings draft changed the fixture config")
        if self.preferences.read_bytes() != self.original_preferences:
            raise RuntimeError("dirty Settings draft changed the fixture appearance")

    def close_prompt(self):
        command("wmctrl", "-i", "-c", self.xid)
        self.wait(
            "localized close dialog with both actions and Keep editing focused",
            lambda focus, shown: {self.dialog, self.content, self.keep, self.discard} <= shown
            and focus == self.keep,
        )
        self.unchanged()

    def cancel_profile_removal(self):
        self.keys("alt+3")
        self.tab_to(self.cover)
        self.keys("Right")
        self.wait(
            "focused Albums Profile tab after Right arrow",
            lambda focus, _: focus == self.profile,
        )
        self.keys("Return")
        self.tab_to(self.remove_opener)
        heading = (Atspi.Role.HEADING, ALBUM)
        for dismissal in ("Escape", "Return"):
            self.keys("Return")
            self.wait(
                "scoped local removal review with Cancel focused",
                lambda focus, shown: {
                    heading, self.remove_ready
                } <= shown and focus == self.remove_cancel,
            )
            self.unchanged()
            self.keys(dismissal)
            self.wait(
                "removal review to close and restore focus to its opener",
                lambda focus, shown: self.remove_review not in shown
                and heading in shown and focus == self.remove_opener,
            )
            self.unchanged()

        # A review left behind by keyboard navigation must not reappear.
        self.keys("Return")
        self.wait(
            "removal review reopened",
            lambda focus, shown: self.remove_ready in shown and focus == self.remove_cancel,
        )
        self.keys("alt+6")
        self.wait(
            "Settings to replace the review",
            lambda _, shown: self.schedule in shown and self.remove_review not in shown,
        )
        self.keys("alt+3")
        self.wait(
            "Album profile to return without a stale review",
            lambda _, shown: heading in shown and self.remove_opener in shown
            and self.remove_review not in shown,
        )
        self.tab_to(self.remove_opener)
        self.unchanged()

    def run(self):
        command("xdotool", "windowactivate", "--sync", str(int(self.xid, 16)))
        self.cancel_profile_removal()
        self.keys("alt+6")
        self.tab_to(self.accounts)
        self.keys("Down")
        self.wait("focused schedule page", lambda focus, _: focus == self.schedule)
        self.keys("Return")
        self.tab_to(self.field)
        self.read_timer(SEED)
        self.keys("ctrl+a")
        command("xdotool", "type", "--clearmodifiers", DRAFT.decode("ascii"))
        self.read_timer(DRAFT)
        self.close_prompt()
        self.keys("Return")
        self.wait(
            "Keep editing to restore the field",
            lambda focus, shown: self.dialog not in shown and focus == self.field,
        )
        self.read_timer(DRAFT)
        self.unchanged()
        self.close_prompt()
        self.keys("Tab")
        self.wait(
            "explicit Discard to receive focus",
            lambda focus, shown: self.dialog in shown and focus == self.discard,
        )
        self.keys("Return")


def main():
    pid, xid, home, language = sys.argv[1:]
    Atspi.init()
    Atspi.set_timeout(1500, 3000)
    DirtyClose(int(pid), xid, Path(home), language).run()


if __name__ == "__main__":
    try:
        main()
    except (RuntimeError, OSError, subprocess.SubprocessError, GLib.Error) as error:
        raise SystemExit(f"Native keyboard and dirty Settings close: {error}") from None
