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
        Role=SimpleNamespace(PUSH_BUTTON=1, DIALOG=2, LIST=3, LABEL=4), Accessible=object),
    "gi.repository.GLib": Mock(),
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
        dialog = (2, "Remove local profile")
        detail = (4, "Exact local removal scope")
        cancel = (1, "Cancel")
        commit = (1, "Remove local profile")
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
