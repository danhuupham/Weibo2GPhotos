#!/usr/bin/env python3
"""Stand-ins for the owned native browse fixture's accessible menu action."""

import importlib.util
from pathlib import Path
import sys
from types import SimpleNamespace
import unittest
from unittest.mock import Mock, patch
import warnings


# The checks do not need a native display or a Python AT-SPI installation.
spec = importlib.util.spec_from_file_location(
    "menu_journey", Path(__file__).with_name("smoke-linux-studio-keyboard-journey.py"))
driver = importlib.util.module_from_spec(spec)
with patch.dict(sys.modules, {
    "gi": Mock(),
    "gi.repository.Atspi": SimpleNamespace(
        Role=SimpleNamespace(PUSH_BUTTON=1, DIALOG=2), Accessible=object),
    "gi.repository.GLib": Mock(),
}):
    spec.loader.exec_module(driver)


def action(count=1, name="click", result=True):
    def deprecated(index):
        warnings.warn("old AT-SPI binding", DeprecationWarning, stacklevel=2)
        return name

    return Mock(get_n_actions=Mock(return_value=count),
                get_action_name=Mock(side_effect=deprecated),
                get_localized_name=Mock(return_value=name),
                do_action=Mock(return_value=result))


class MenuActionTests(unittest.TestCase):
    def test_click_is_invoked_with_supported_api(self):
        click = action()
        driver.invoke_menu_click(click)
        click.get_action_name.assert_not_called()
        click.get_localized_name.assert_called_once_with(0)
        click.do_action.assert_called_once_with(0)

    def test_missing_action_is_rejected(self):
        with self.assertRaisesRegex(RuntimeError, "no working accessible Click"):
            driver.invoke_menu_click(None)

    def test_wrong_action_count_does_not_invoke(self):
        for count in (0, 2):
            with self.subTest(count=count):
                invalid = action(count=count)
                with self.assertRaisesRegex(RuntimeError, "no working accessible Click"):
                    driver.invoke_menu_click(invalid)
                invalid.get_localized_name.assert_not_called()
                invalid.do_action.assert_not_called()

    def test_wrong_action_name_does_not_invoke(self):
        invalid = action(name="other")
        with self.assertRaisesRegex(RuntimeError, "no working accessible Click"):
            driver.invoke_menu_click(invalid)
        invalid.do_action.assert_not_called()

    def test_failed_click_is_rejected(self):
        failing = action(result=False)
        with self.assertRaisesRegex(RuntimeError, "no working accessible Click"):
            driver.invoke_menu_click(failing)
        failing.do_action.assert_called_once_with(0)


if __name__ == "__main__":
    unittest.main()
