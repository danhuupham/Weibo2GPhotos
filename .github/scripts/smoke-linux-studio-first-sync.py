#!/usr/bin/env python3
"""Send real X11 input on an isolated X server; read only the owned AT-SPI tree."""

import importlib.util
import os
from pathlib import Path
import signal
import subprocess
import sys

import first_sync_journey as sync

spec = importlib.util.spec_from_file_location(
    "keyboard", Path(__file__).with_name("smoke-linux-studio-keyboard-journey.py"))
keyboard = importlib.util.module_from_spec(spec)
spec.loader.exec_module(keyboard)
Atspi = keyboard.Atspi


def review_detail_ready(labels, title, detail):
    # The scope must be the one visible Kit dialog with exactly one actual
    # Label carrying its complete reviewed detail, not a lookalike control.
    return ([entry for entry in labels if entry[1] == Atspi.Role.DIALOG]
            == [(title, Atspi.Role.DIALOG, title)]
            and [role for scope, role, name in labels if scope == title and name == detail]
            == [Atspi.Role.LABEL])


def target_ready(target, review, labels, controls, focus):
    dialog = target[0]
    return (labels.count(target) == controls.count(target) == 1
            and (dialog is not None or not any(r == Atspi.Role.DIALOG for _, r, _ in labels))
            and (review is None or (review_detail_ready(labels, dialog, review)
                                    and focus is not None and focus[0] == dialog)))


class Inputs:
    def __init__(self, app, wm):
        self.app = app
        self.children = (app, wm)
        self.xid = keyboard.wait("owned fixture window",
                                 lambda: keyboard.mapped_window(app.pid, sync.TITLE), self.children, 45)
        keyboard.command("xdotool", "windowactivate", "--sync", str(self.xid))

    def owner(self):
        if (keyboard.mapped_window(self.app.pid, sync.TITLE) != self.xid
                or int(keyboard.command("xdotool", "getactivewindow")) != self.xid):
            raise RuntimeError("fixture is not the owned foreground window")

    def tree(self):
        desktop = Atspi.get_desktop(0)
        desktop.clear_cache()
        matches = [child for i in range(desktop.get_child_count())
                   if (child := desktop.get_child_at_index(i)) and child.get_process_id() == self.app.pid]
        if len(matches) != 1:
            return None
        labels, controls, focused, dialogs = [], [], [], []
        stack = [(matches[0], None, ())]
        while stack:
            node, scope, path = stack.pop()
            state = node.get_state_set()
            if state.contains(Atspi.StateType.DEFUNCT):
                continue
            role, name = node.get_role(), node.get_name() or ""
            if role == Atspi.Role.DIALOG:
                scope = name
                dialogs.append(name)
            visible = state.contains(Atspi.StateType.VISIBLE) and state.contains(Atspi.StateType.SHOWING)
            enabled = visible and state.contains(Atspi.StateType.ENABLED)
            if visible:
                labels.append((scope, role, name))
            if enabled:
                controls.append((scope, role, name))
            if state.contains(Atspi.StateType.FOCUSED):
                if not enabled:
                    return None  # a visible lookalike cannot authorize a hidden/disabled focus
                focused.append((scope, role, name, path))
            for i in range(node.get_child_count()):
                if child := node.get_child_at_index(i):
                    stack.append((child, scope, (*path, i)))
        if len(focused) > 1 or len(dialogs) > 1:
            return None
        return labels, controls, focused[0] if focused else None

    def observe(self, description, condition):
        def probe():
            if (tree := self.tree()) and condition(*tree):
                return tree
            return None
        return keyboard.wait(description, probe, self.children, 12)

    def show(self, text, dialog=None):
        self.observe(text, lambda labels, _controls, _focus:
                     any(scope == dialog and name == text for scope, _, name in labels))

    def gone(self, dialog):
        title = sync.REVIEW_TITLES.get(dialog, dialog)
        self.observe("review to dismiss", lambda labels, _c, _f:
                     (title, Atspi.Role.DIALOG, title) not in labels)

    def wait_for_refusal(self):
        # The Rust checkpoint confirms the refusal, but AT-SPI may still show the
        # first activation's focused button. Albums deliberately transfers focus
        # to its pane before disabling Sync; wait for that rendered generation.
        target = (None, Atspi.Role.PUSH_BUTTON, "Sync Album")
        def settled(labels, controls, focus):
            return (target_ready(target, None, labels, controls, focus)
                    and (focus is None or (focus[0] is None and focus[:3] != target))
                    and sum(scope is None and role == Atspi.Role.STATUS_BAR
                            and "Another weibo2gphotos run is already active" in name
                            for scope, role, name in labels) == 1)
        self.observe("visible lock refusal and focus departure before retry", settled)

    def focus(self, label, role, dialog, review=None):
        target = (dialog, role, label)
        def ready(*tree):
            return target_ready(target, review, *tree)
        mounted = self.observe(f"enabled {label}", ready)
        for _ in range(96):
            _, _, prior = mounted
            if prior and prior[:3] == target:
                # A refusal notification can alter paths while the button stays
                # focused. Do not send another key: require the same unique,
                # enabled, scoped target AND path on two consecutive reads.
                previous = prior
                changes = set()
                def confirmed():
                    nonlocal previous
                    last, previous = previous, None  # a failed tree read also breaks the pair
                    fresh = self.tree()
                    if not fresh or not ready(*fresh):
                        changes.add("tree-or-target-unavailable")
                    elif not fresh[2] or fresh[2][:3] != target:
                        changes.add("focus-not-on-target")
                    else:
                        previous = fresh[2]
                        if previous == last:
                            return True
                        changes.add("path-changed" if last else "focus-reacquired")
                    return False
                try:
                    keyboard.wait(f"stable exact focus on {label}", confirmed, self.children, 12)
                except RuntimeError as error:
                    # Only fixed categories: never print arbitrary status text or paths.
                    seen = ", ".join(sorted(changes)) or "no completed snapshot"
                    raise RuntimeError(f"{error}; observed: {seen}") from error
                if changes:
                    print(f"Confirmed {label} after: {', '.join(sorted(changes))}", flush=True)
                return previous
            self.owner()
            keyboard.command("xdotool", "key", "--clearmodifiers", "Tab")
            mounted = self.observe("Tab to advance", lambda labels, controls, current:
                                   current and current != prior and ready(labels, controls, current))
        raise RuntimeError(f"Tab did not reach {label}")

    def shortcut(self, name):
        self.owner()
        keyboard.command("xdotool", "key", "--clearmodifiers", {"albums": "alt+3", "activity": "ctrl+j"}[name])

    def default_cancel(self, dialog):
        if dialog != sync.BIND:
            raise RuntimeError("unknown first-sync review")
        title = sync.REVIEW_TITLES[dialog]
        cancel = (title, Atspi.Role.PUSH_BUTTON, "Cancel")
        confirm = (title, Atspi.Role.PUSH_BUTTON, "Confirm")
        self.observe("review initially focused Cancel", lambda labels, controls, focus:
                     review_detail_ready(labels, title, dialog)
                     and controls.count(cancel) == 1 and controls.count(confirm) == 1
                     and focus and focus[:3] == cancel)

    def recheck_review(self, target, review, identity):
        def exact():
            try:
                tree = self.tree()
            except (keyboard.GLib.Error, subprocess.SubprocessError):
                raise RuntimeError("exact scoped review unavailable before keyboard input: tree-read-failed") from None
            if not tree:
                raise RuntimeError("exact scoped review unavailable before keyboard input: tree-unavailable")
            if not tree[2] or tree[2][:3] != target:
                raise RuntimeError("exact scoped review changed before keyboard input: focus-changed")
            if not target_ready(target, review, *tree):
                raise RuntimeError("exact scoped review changed before keyboard input: scope-or-target-changed")
            return tree[2]

        previous = exact()
        if previous == identity:
            return  # the third consecutive exact observation of the original index path

        # A child-index path can move when another part of the owned tree
        # changes. Re-authorize only this still-exact review from three
        # consecutive observations of one path. Never move focus or retry a
        # key, and any missing/ambiguous/wrong semantic snapshot is terminal.
        count = 1
        def settled():
            nonlocal previous, count
            current = exact()
            count = count + 1 if current == previous else 1
            previous = current
            return count == 3

        keyboard.wait("stable exact scoped review after path change", settled, self.children, 12)
        print("Confirmed scoped review after: path-changed", flush=True)

    def press_button(self, label, dialog=None):
        title = sync.REVIEW_TITLES.get(dialog, dialog)
        review = dialog if dialog in sync.REVIEW_TITLES else None
        identity = self.focus(label, Atspi.Role.PUSH_BUTTON, title, review)
        if review is not None:
            self.recheck_review((title, Atspi.Role.PUSH_BUTTON, label), review, identity)
        self.owner()
        keyboard.command("xdotool", "key", "--clearmodifiers", "Return")

    def fill(self, label):
        value = sync.TEXT_FIELDS[label]
        self.focus(label, Atspi.Role.ENTRY, None)
        self.owner()
        keyboard.command("xdotool", "type", "--clearmodifiers", value)


def main():
    if os.environ.get("W2G_PRIVATE_FIRST_SYNC_DESKTOP") != "xvfb":
        raise RuntimeError("use the isolated Xvfb wrapper")
    keyboard.enable_accessibility()
    signal.signal(signal.SIGTERM, keyboard.interrupted)
    wm = subprocess.Popen(["openbox", "--sm-disable"], stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
    try:
        keyboard.wait("private Openbox", lambda: "Name: Openbox" in keyboard.command("wmctrl", "-m"), (wm,))
        sync.run_fixture(Path(sys.argv[1]), os.environ, lambda app: Inputs(app, wm),
                         after_refusal=Inputs.wait_for_refusal)
    finally:
        keyboard.stop(wm)


if __name__ == "__main__":
    main()
