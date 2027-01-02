#!/usr/bin/env python3
"""Stand-ins for the owned native album roster and scoped review guards."""

import importlib.util
from pathlib import Path
import sys
from types import SimpleNamespace
import unittest
from unittest.mock import Mock, patch


# The checks do not need a native display or a Python AT-SPI installation.
spec = importlib.util.spec_from_file_location(
    "menu_journey", Path(__file__).with_name("smoke-linux-studio-keyboard-journey.py"))
driver = importlib.util.module_from_spec(spec)
contract_spec = importlib.util.spec_from_file_location(
    "first_sync_journey", Path(__file__).with_name("first_sync_journey.py"))
contract = importlib.util.module_from_spec(contract_spec)
contract_spec.loader.exec_module(contract)
sync_spec = importlib.util.spec_from_file_location(
    "first_sync_guard", Path(__file__).with_name("smoke-linux-studio-first-sync.py"))
sync_driver = importlib.util.module_from_spec(sync_spec)
dirty_spec = importlib.util.spec_from_file_location(
    "dirty_close_guard", Path(__file__).with_name("smoke-linux-studio-dirty-close.py"))
dirty_driver = importlib.util.module_from_spec(dirty_spec)
with patch.dict(sys.modules, {
    "first_sync_journey": contract,
    "gi": Mock(),
    "gi.repository.Atspi": SimpleNamespace(
        Role=SimpleNamespace(PUSH_BUTTON=1, DIALOG=2, LIST=3, LABEL=4, STATUS_BAR=5, HEADING=6), Accessible=object),
    "gi.repository.GLib": Mock(Error=type("SnapshotReadError", (Exception,), {})),
}):
    spec.loader.exec_module(driver)
    sync_spec.loader.exec_module(sync_driver)
    dirty_spec.loader.exec_module(dirty_driver)


class RosterCursorTests(unittest.TestCase):
    def test_exact_roster_focus_and_single_selected_identity(self):
        first, second = driver.FIRST_ROSTER_ITEM, driver.SECOND_ROSTER_ITEM
        path = (1, 2)
        rows = [(first, False), (second, True)]
        snapshot = driver.Snapshot(driver.Focus((3, ""), path), set(), set(), {path: rows})
        self.assertTrue(driver.roster_cursor(snapshot, second))
        self.assertFalse(driver.roster_cursor(snapshot, first))
        for invalid in (
            snapshot._replace(focus=None),
            snapshot._replace(focus=driver.Focus((3, ""), (2, 1))),
            snapshot._replace(focus=driver.Focus((1, second), path)),
            snapshot._replace(list_rows={path: [(first, False), (second, True), (second, False)]}),
            snapshot._replace(list_rows={path: [(first, True), (second, True)]}),
            snapshot._replace(list_rows={path: [(second, True)]}),
            snapshot._replace(list_rows={path: rows, (2, 1): rows}),
        ):
            with self.subTest(invalid=invalid):
                self.assertFalse(driver.roster_cursor(invalid, second))


class PhotoPreviewDisclosureTests(unittest.TestCase):
    filename = "demo-7000002-00042.jpg"
    pid = filename.rsplit(".", 1)[0]
    opener = (driver.BUTTON, f"Inspect {filename} {driver.ALBUM}")
    technical = (driver.BUTTON, "Technical details")
    copy_pid = (driver.BUTTON, "Copy PID: " + pid)
    required = {
        driver.DIALOG, (driver.Atspi.Role.HEADING, driver.ALBUM), (driver.BUTTON, "View album"),
        (driver.Atspi.Role.LABEL, filename), technical,
    }

    def preview(self, *, disclosed=False, focus=None, labels=None):
        visible = set(self.required if labels is None else labels)
        if disclosed:
            visible.add(self.copy_pid)
        return driver.Snapshot(focus, visible | {self.opener}, visible, {})

    def focused(self, label, *, inside=True):
        return driver.Focus(label, (2, 1), inside)

    def closed(self):
        return driver.Snapshot(self.focused(self.opener, inside=False), {self.opener}, set(), {})

    def test_exact_filename_album_and_hidden_copy_controls_are_required(self):
        collapsed = self.preview()
        disclosed = self.preview(disclosed=True)
        self.assertTrue(driver.photo_preview_ready(collapsed, self.filename))
        self.assertTrue(driver.photo_preview_ready(disclosed, self.filename, disclosed=True))
        self.assertFalse(driver.photo_preview_ready(disclosed, self.filename))
        self.assertFalse(driver.photo_preview_ready(collapsed, self.filename, disclosed=True))
        for item in self.required:
            with self.subTest(missing=item):
                absent = self.preview(labels=self.required - {item})
                self.assertFalse(driver.photo_preview_ready(absent, self.filename))
                # Matching text outside the actual preview is not an identity.
                self.assertFalse(driver.photo_preview_ready(absent._replace(labels=absent.labels | {item}), self.filename))
        for label in ((driver.BUTTON, "Copy PID: wrong"), (driver.BUTTON, "Copy Post ID: wrong"),
                      (driver.BUTTON, "Copy Media key: wrong")):
            with self.subTest(unexpected=label):
                self.assertFalse(driver.photo_preview_ready(self.preview(labels=self.required | {label}), self.filename))
        wrong_pid = self.preview(labels=self.required | {(driver.BUTTON, "Copy PID: wrong")})
        self.assertFalse(driver.photo_preview_ready(wrong_pid, self.filename, disclosed=True))
        duplicate_identity = self.preview(disclosed=True, labels=wrong_pid.dialog_labels)
        self.assertFalse(driver.photo_preview_ready(duplicate_identity, self.filename, disclosed=True))

    def run_preview(self, observations, clipboard_reads, expected_keys, *, succeeds):
        ui = object.__new__(driver.Journey)
        ui.children = ()
        ui.keys = Mock()
        snapshots, tabs, reads = iter(observations), iter((self.technical, self.copy_pid)), iter(clipboard_reads)

        def observe(description, predicate):
            state = next(snapshots)
            if not predicate(state):
                raise RuntimeError(description)
            return state

        def tab_to(_description, match):
            label = next(tabs)
            self.assertTrue(match(label))
            return label

        def clipboard(*args, data=None):
            if data is not None:
                self.assertEqual(args, ("xclip", "-selection", "clipboard", "-in"))
                self.assertEqual(data, "before copying fixture PID")
                return None
            self.assertEqual(args, ("xclip", "-selection", "clipboard", "-out"))
            return next(reads)

        def poll(description, probe, _children):
            if result := probe():
                return result
            raise RuntimeError(description)

        ui.observe, ui.tab_to = observe, tab_to
        with patch.object(driver, "command", side_effect=clipboard), patch.object(driver, "wait", side_effect=poll):
            if succeeds:
                ui.inspect_photo_preview(self.opener)
            else:
                with self.assertRaises(RuntimeError):
                    ui.inspect_photo_preview(self.opener)
        self.assertEqual([call.args for call in ui.keys.call_args_list], [(key,) for key in expected_keys])

    def test_keyboard_disclosure_copy_escape_and_new_session_reset(self):
        technical_focus = self.focused(self.technical)
        copy_focus = self.focused(self.copy_pid)
        observations = [self.preview(), self.preview(focus=technical_focus),
                        self.preview(disclosed=True, focus=technical_focus),
                        self.preview(disclosed=True, focus=copy_focus),
                        self.preview(disclosed=True, focus=copy_focus), self.closed(), self.preview(), self.closed()]
        self.run_preview(observations, ["before copying fixture PID", self.pid],
                         ["Return", "Return", "Return", "Escape", "Return", "Escape"], succeeds=True)

        # The old always-visible fixture would accept this state; the new
        # default contract requires the user to actually disclose the fields.
        self.run_preview([self.preview(disclosed=True)], [], ["Return"], succeeds=False)

        outside = self.preview(focus=self.focused(self.technical, inside=False))
        self.run_preview([self.preview(), outside], [], ["Return"], succeeds=False)
        self.run_preview([*observations[:2], self.preview(focus=technical_focus)], [],
                         ["Return", "Return"], succeeds=False)
        self.run_preview([*observations[:3], self.preview(disclosed=True, focus=self.focused(self.copy_pid, inside=False))],
                         ["before copying fixture PID"], ["Return", "Return"], succeeds=False)
        self.run_preview(observations[:4], ["wrong sentinel"], ["Return", "Return"], succeeds=False)
        self.run_preview(observations[:4], ["before copying fixture PID", "wrong PID"],
                         ["Return", "Return", "Return"], succeeds=False)
        self.run_preview([*observations[:6], self.preview(disclosed=True)], ["before copying fixture PID", self.pid],
                         ["Return", "Return", "Return", "Escape", "Return"], succeeds=False)


class FocusConfirmationTests(unittest.TestCase):
    target = (None, 1, "Sync Album")

    def snapshot(self, path=(1,), *, target=None, controls=None, labels=None, focus=True):
        t = target or self.target
        return ([t] if labels is None else labels,
                [t] if controls is None else controls, (*t, path) if focus else None)

    def press(self, observations, *, expect_key, label="Sync Album", review=None, owner_error=None):
        # Drive the real focus/press path; a finite poll budget replaces elapsed time.
        ui = object.__new__(sync_driver.Inputs)
        ui.children = ()
        ui.tree = Mock(side_effect=observations)
        ui.owner = Mock(side_effect=owner_error)
        def poll(description, read, _children, _seconds=10):
            for _ in range(10):
                try:
                    result = read()
                except StopIteration:
                    break
                if result:
                    return result
            raise RuntimeError(description)
        with patch.object(sync_driver.keyboard, "wait", side_effect=poll), patch.object(
            sync_driver.keyboard, "command"
        ) as send:
            if expect_key:
                ui.press_button(label, review)
                send.assert_called_once_with("xdotool", "key", "--clearmodifiers", "Return")
                ui.owner.assert_called_once_with()
            else:
                with self.assertRaises(RuntimeError):
                    ui.press_button(label, review)
                send.assert_not_called()
                if owner_error is not None:
                    ui.owner.assert_called_once_with()
        return ui.tree.call_count

    def test_moving_tree_requires_two_consecutive_exact_focused_reads_without_more_input(self):
        a, b = self.snapshot(), self.snapshot((2,))
        # Previously the second read alone aborted. Never authorize a moving path.
        self.assertEqual(self.press([a, b, None, b, b], expect_key=True), 5)
        self.assertEqual(self.press([a, a], expect_key=True), 2)

    def test_inconsistent_or_wrong_focus_never_dispatches(self):
        a, b = self.snapshot(), self.snapshot((2,))
        other = self.snapshot(target=(None, 1, "Check Weibo photos"))
        for bad in (None, self.snapshot(focus=False), self.snapshot(controls=[]),
                    self.snapshot(controls=[self.target, self.target]), other,
                    self.snapshot(labels=[self.target, self.target]),
                    self.snapshot(labels=[self.target, ("other", 2, "other")])):
            with self.subTest(bad=bad):
                self.press([a, bad, a, bad, a, bad], expect_key=False)
        self.press([a, b, a, b, a, b], expect_key=False)


    def test_review_rechecks_the_same_enabled_identity_immediately_before_input(self):
        review = sync_driver.sync.BIND
        scope = sync_driver.sync.REVIEW_TITLES[review]
        target, dialog, detail = (scope, 1, "Confirm"), (scope, 2, scope), (scope, 4, review)
        labels = [dialog, detail, target]
        valid = (labels, [target], (*target, (1,)))
        moved = (labels, [target], (*target, (2,)))
        self.assertEqual(self.press([valid, valid, valid], expect_key=True, label="Confirm", review=review), 3)
        # A path-only shift after the initial stable pair needs a fresh triple,
        # with no Tab or Return while the tree moves.
        self.assertEqual(self.press([valid, valid, moved, moved, moved],
                                    expect_key=True, label="Confirm", review=review), 5)
        self.assertEqual(self.press([valid, valid, moved, moved, moved],
                                    expect_key=False, label="Confirm", review=review,
                                    owner_error=RuntimeError("synthetic foreground lost")), 5)
        for unstable in ([moved], [moved, moved], [moved, valid, moved, valid]):
            with self.subTest(unstable=unstable):
                self.press([valid, valid, *unstable], expect_key=False, label="Confirm", review=review)

        invalid = (
            None, (labels, [], valid[2]), (labels, [target], None),
            (labels, [target], (scope, 1, "Cancel", (2,))),
            ([*labels, target], [target], valid[2]), (labels, [target, target], valid[2]),
            ([dialog, target], [target], valid[2]),
            ([dialog, (scope, 4, "Wrong destination"), target], [target], valid[2]),
            ([*labels, ("other", 2, "other")], [target], valid[2]),
            sync_driver.keyboard.GLib.Error("synthetic invalidated tree"),
        )
        for last in invalid:
            with self.subTest(last=last):
                self.assertEqual(self.press([valid, valid, last, valid, valid, valid],
                                            expect_key=False, label="Confirm", review=review), 3)
                # Even after an authorized path-only shift, semantic loss is
                # terminal, not a retry that eventually reaches a good tree.
                self.assertEqual(self.press([valid, valid, moved, last, moved, moved, moved],
                                            expect_key=False, label="Confirm", review=review), 4)

    def test_hidden_or_disabled_focused_lookalike_invalidates_owned_tree(self):
        types = SimpleNamespace(DEFUNCT=0, VISIBLE=1, SHOWING=2, ENABLED=3, FOCUSED=4)
        def node(states, role, name, children=()):
            item = Mock()
            item.get_state_set.return_value.contains.side_effect = states.__contains__
            item.get_role.return_value, item.get_name.return_value = role, name
            item.get_child_count.return_value = len(children)
            item.get_child_at_index.side_effect = lambda i: children[i]
            return item
        ui = object.__new__(sync_driver.Inputs)
        ui.app = SimpleNamespace(pid=15)
        with patch.object(sync_driver.Atspi, "StateType", types, create=True):
            for flags in ({1, 2, 4}, {1, 3, 4}, {2, 3, 4}):
                visible = node({1, 2, 3}, 1, "Sync Album")
                stale = node(flags, 1, "Sync Album")
                app = node({1, 2}, 9, "Owned", (visible, stale))
                app.get_process_id.return_value = ui.app.pid
                desktop = node(set(), 9, "desktop", (app,))
                with self.subTest(flags=flags), patch.object(
                    sync_driver.Atspi, "get_desktop", return_value=desktop, create=True
                ):
                    self.assertIsNone(ui.tree())


class RetryRefusalTests(unittest.TestCase):
    def test_second_attempt_waits_for_the_rendered_refusal(self):
        class RefusalBarrier(Exception):
            pass

        ui = Mock()
        stages = []
        def barrier(attached):
            self.assertIs(attached, ui)
            self.assertEqual(stages, ["cancelled", "bound", "preview", "refused"])
            self.assertEqual(sum(c.args == ("Sync Album",) for c in ui.press_button.call_args_list), 1)
            raise RefusalBarrier

        with self.assertRaises(RefusalBarrier):
            contract.run_journey(ui, stages.append, after_refusal=barrier)

    def test_delayed_presentation_uses_no_input_until_exact_retry_is_reachable(self):
        target = (None, 1, "Sync Album")
        receipt = (None, 5, "Another weibo2gphotos run is already active (fixture).")
        pane = (None, 9, "", (1,))
        old = ([target], [target], (*target, (2,)))
        stale_focus = ([target, receipt], [target], old[2])
        moved = ([target, receipt], [target], pane)
        reached = ([target, receipt], [target], (*target, (3,)))
        ui = object.__new__(sync_driver.Inputs)
        ui.children, ui.owner = (), Mock()
        ui.tree = Mock(side_effect=[old, stale_focus, moved, moved, reached, reached])
        keys = []
        with patch.object(sync_driver.keyboard.time, "sleep"), patch.object(
            sync_driver.keyboard, "command",
            side_effect=lambda *args: keys.append((args[-1], ui.tree.call_count)),
        ):
            ui.wait_for_refusal()
            self.assertEqual(keys, [])
            ui.press_button("Sync Album")
        self.assertEqual(keys, [("Tab", 4), ("Return", 6)])

    def test_refusal_requires_new_status_focus_departure_and_enabled_retry(self):
        target = (None, 1, "Sync Album")
        notice = (None, 5, "Another weibo2gphotos run is already active (synthetic holder).")
        labels = [target, notice]
        previous = (*target, (2,))
        pane = (None, 9, "", (1,))
        def observed(labels, controls, focus):
            ui = object.__new__(sync_driver.Inputs)
            passed = []
            ui.observe = lambda _, matches: passed.append(matches(labels, controls, focus))
            with patch.object(sync_driver.keyboard, "command") as send:
                ui.wait_for_refusal()
                send.assert_not_called()
            return passed == [True]

        for focus in (pane, None):
            self.assertTrue(observed(labels, [target], focus))
        invalid = (
            ([target], [target], pane),  # stale pre-refusal frame
            (labels, [target], previous),  # late focus transition despite the new status
            (labels, [target], ("Hidden review", 1, "Cancel", (1,))),
            ([target, (None, 4, notice[2])], [target], pane),  # lookalike text, not Status
            ([target, ("wrong", 5, notice[2])], [target], pane),
            ([*labels, notice], [target], pane), (labels, [], pane),
            ([*labels, target], [target], pane), (labels, [target, target], pane),
            ([*labels, ("Review", 2, "Review")], [target], pane),
        )
        for args in invalid:
            with self.subTest(args=args):
                self.assertFalse(observed(*args))


class ExactReviewDetailTests(unittest.TestCase):
    def test_review_requires_one_visible_correct_role_in_the_exact_dialog(self):
        for detail, title in sync_driver.sync.REVIEW_TITLES.items():
            dialog = (title, 2, title)
            text = (title, 4, detail)
            self.assertTrue(sync_driver.review_detail_ready([dialog, text], title, detail))
            for invalid in (
                [dialog],  # absent or hidden Label
                [dialog, ("other dialog", 4, detail)],
                [dialog, (title, 1, detail)],  # same text on a PushButton
                [dialog, text, text],
                [dialog, text, (title, 1, detail)],
                [dialog, dialog, text],
                [dialog, (title, 4, detail + " different destination")],
            ):
                with self.subTest(invalid=invalid):
                    self.assertFalse(sync_driver.review_detail_ready(invalid, title, detail))


    def test_removal_requires_only_visible_scoped_detail_and_focused_action(self):
        dialog = (2, "Remove album profile")
        detail = (4, "Exact local removal scope")
        cancel = (1, "Cancel")
        commit = (1, "Remove album profile")
        rows = [(detail, False), (cancel, True), (commit, False)]

        def ready(scopes, focus_count=1):
            return dirty_driver.removal_review_ready(scopes, focus_count, dialog, detail, cancel, commit)

        self.assertTrue(ready([(dialog, rows)]))
        # Hidden/outside detail or controls are not present in the exact scope.
        for invalid in (
            [(dialog, rows[1:])],
            [(dialog, [(detail, False)])],
            [(dialog, [(detail, False), (cancel, False), (commit, False)])],
            [(dialog, [(detail, False), (cancel, False), (commit, True)])],
            [(dialog, [((1, detail[1]), False), *rows[1:]])],
            [(dialog, [*rows, (detail, False)])],
            [(dialog, [*rows, (cancel, False)])],
            [((2, "Other dialog"), rows)],
            [(dialog, rows), (dialog, rows)],
        ):
            with self.subTest(invalid=invalid):
                self.assertFalse(ready(invalid))
        self.assertFalse(ready([(dialog, rows)], focus_count=2))


if __name__ == "__main__":
    unittest.main()
