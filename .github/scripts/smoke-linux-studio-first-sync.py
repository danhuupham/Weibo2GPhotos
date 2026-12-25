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
        labels, controls, focused = set(), [], []
        stack = [(matches[0], None, ())]
        while stack:
            node, scope, path = stack.pop()
            state = node.get_state_set()
            if state.contains(Atspi.StateType.DEFUNCT):
                continue
            role, name = node.get_role(), node.get_name() or ""
            if role == Atspi.Role.DIALOG:
                scope = name
            if state.contains(Atspi.StateType.VISIBLE) and state.contains(Atspi.StateType.SHOWING):
                labels.add((scope, name))
                if state.contains(Atspi.StateType.ENABLED):
                    controls.append((scope, role, name))
            if state.contains(Atspi.StateType.FOCUSED):
                focused.append((scope, role, name, path))
            for i in range(node.get_child_count()):
                if child := node.get_child_at_index(i):
                    stack.append((child, scope, (*path, i)))
        if len(focused) > 1:
            return None
        return labels, controls, focused[0] if focused else None

    def observe(self, description, condition):
        def probe():
            if (tree := self.tree()) and condition(*tree):
                return tree
            return None
        return keyboard.wait(description, probe, self.children, 12)

    def show(self, text, dialog=None):
        self.observe(text, lambda labels, _controls, _focus: (dialog, text) in labels)

    def gone(self, dialog):
        self.observe("review to dismiss", lambda labels, _c, _f: (dialog, dialog) not in labels)

    def focus(self, label, role, dialog):
        target = (dialog, role, label)
        mounted = self.observe(f"enabled {label}", lambda _l, controls, _f: controls.count(target) == 1)
        for _ in range(96):
            _, _, prior = mounted
            if prior and prior[:3] == target:
                fresh = self.tree()
                if fresh and fresh[1].count(target) == 1 and fresh[2] == prior:
                    return
                raise RuntimeError(f"focused {label} changed before input")
            self.owner()
            keyboard.command("xdotool", "key", "--clearmodifiers", "Tab")
            mounted = self.observe("Tab to advance", lambda _l, _c, current: current and current != prior)
        raise RuntimeError(f"Tab did not reach {label}")

    def shortcut(self, name):
        self.owner()
        keyboard.command("xdotool", "key", "--clearmodifiers", {"albums": "alt+5", "activity": "ctrl+j"}[name])

    def press_button(self, label, dialog=None):
        self.focus(label, Atspi.Role.PUSH_BUTTON, dialog)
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
        sync.run_fixture(Path(sys.argv[1]), os.environ, lambda app: Inputs(app, wm))
    finally:
        keyboard.stop(wm)


if __name__ == "__main__":
    main()
