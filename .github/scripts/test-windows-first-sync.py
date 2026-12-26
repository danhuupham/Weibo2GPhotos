"""Guard the dedicated hosted first-sync driver; these stand-ins are not native evidence."""

import importlib.util
from pathlib import Path
import tempfile
import unittest
from types import SimpleNamespace
from unittest.mock import Mock, patch

spec = importlib.util.spec_from_file_location("first_sync_windows", Path(__file__).with_name("smoke-windows-first-sync.py"))
driver = importlib.util.module_from_spec(spec)
spec.loader.exec_module(driver)


def node(kind, name, identity, *, focused=False):
    return dict(kind=kind, name=name, id=identity, focused=focused, enabled=True, visible=True)


class GuardTests(unittest.TestCase):
    def setUp(self):
        self.dialog = node(driver.WINDOW, driver.journey.REVIEW_TITLES[driver.journey.BIND], "dialog")
        self.detail = node(50020, driver.journey.BIND, "detail")
        self.confirm = node(driver.BUTTON, "Confirm", "confirm", focused=True)
        self.state = {"all": [self.dialog, self.confirm, self.detail], "inside": [self.confirm, self.detail]}

    def test_confirm_requires_same_unique_focused_button_inside_exact_dialog(self):
        driver.approve("enter", "Confirm", driver.journey.BIND, self.state)
        impostor = {**self.confirm, "id": "lookalike"}
        for state in (
            {**self.state, "inside": []}, {**self.state, "inside": [impostor, self.detail]},
            {**self.state, "all": [self.dialog, self.confirm, self.detail, impostor]},
            {**self.state, "all": [{**self.dialog, "name": driver.journey.REVIEW_TITLES[driver.journey.PREVIEW]}, self.confirm, self.detail]},
            {**self.state, "all": [{**self.dialog, "visible": False}, self.confirm, self.detail]},
            {**self.state, "all": [self.dialog, {**self.confirm, "enabled": False}, self.detail]},
            {**self.state, "all": [self.dialog, {**self.confirm, "focused": False}, self.detail]},
            {**self.state, "inside": [self.confirm]},
            {**self.state, "inside": [self.confirm, {**self.detail, "id": "outside"}]},
            {**self.state, "all": [self.dialog, self.confirm, {**self.detail, "name": driver.journey.PREVIEW}]},
            {**self.state, "all": [*self.state["all"], {**self.detail, "id": "duplicate"}]},
            {**self.state, "inside": [self.confirm, {**self.detail, "visible": False}]},
        ):
            with self.subTest(state=state), self.assertRaises(RuntimeError):
                driver.approve("enter", "Confirm", driver.journey.BIND, state)
        with self.assertRaises(RuntimeError):
            driver.approve("enter", "Confirm", None, {"all": [self.confirm], "inside": []})

    def test_default_cancel_requires_exact_owned_modal_and_no_tab_navigation(self):
        cancel = node(driver.BUTTON, "Cancel", "cancel", focused=True)
        confirm = {**self.confirm, "focused": False}
        for dialog in (driver.journey.BIND, driver.journey.PREVIEW):
            actual = {**self.dialog, "name": driver.journey.REVIEW_TITLES[dialog]}
            detail = {**self.detail, "name": dialog}
            state = {"all": [actual, cancel, confirm, detail], "inside": [cancel, confirm, detail]}
            with self.subTest(dialog=dialog):
                self.assertTrue(driver.default_cancel_ready(state, dialog))
                wrong = {**cancel, "id": "outside"}
                for blocked in (
                    {**state, "inside": [wrong, confirm, detail]},
                    {**state, "inside": [cancel, detail]},
                    {**state, "all": [actual, {**cancel, "focused": False}, self.confirm, detail]},
                    {**state, "all": [actual, cancel, confirm, detail, {**actual, "id": "other"}]},
                    {**state, "inside": [cancel, confirm]},
                ):
                    self.assertFalse(driver.default_cancel_ready(blocked, dialog))
                self.assertFalse(driver.default_cancel_ready(state, "Activity"))

    def test_workspace_sync_enter_never_targets_modal_peer_or_hidden_input(self):
        sync = node(driver.BUTTON, "Sync Album", "sync", focused=True)
        state = {"all": [sync], "inside": []}
        driver.approve("enter", "Sync Album", None, state)
        for blocked in ([sync, self.dialog], [{**sync, "name": "Sync all albums"}], [{**sync, "visible": False}]):
            with self.subTest(blocked=blocked), self.assertRaises(RuntimeError):
                driver.approve("enter", "Sync Album", None, {**state, "all": blocked})

    def test_typing_is_confined_to_fixed_fixture_values_and_exact_edit_focus(self):
        for label, value in driver.journey.TEXT_FIELDS.items():
            edit = node(driver.EDIT, label, "input", focused=True)
            state = {"all": [edit], "inside": []}
            driver.approve("fill", label, None, state)
            seq = driver.sequence("fill", label)
            self.assertEqual(seq, [(0, ord(ch), flag) for ch in value for flag in (4, 6)])
            for wrong in ({**edit, "kind": driver.BUTTON}, {**edit, "enabled": False},
                          {**edit, "focused": False}, {**edit, "name": "Authentication token"}):
                with self.subTest(wrong=wrong), self.assertRaises(RuntimeError):
                    driver.approve("fill", label, None, {**state, "all": [wrong]})

    def test_refuse_unrequested_keys_and_stray_modal_tab_focus(self):
        with self.assertRaises(RuntimeError):
            driver.approve("backspace", "Confirm", driver.journey.BIND, self.state)
        with self.assertRaises(RuntimeError):
            driver.approve("tab", None, driver.journey.BIND, {**self.state, "inside": []})

    def test_modal_tab_rejects_different_runtime_focus_across_snapshots(self):
        stale = {**self.confirm, "id": "other"}
        with self.assertRaises(RuntimeError):
            driver.approve("tab", None, driver.journey.BIND, {**self.state, "inside": [stale, self.detail]})

    def test_foreground_change_and_wrong_title_never_send_input(self):
        ui = object.__new__(driver.Windows)
        ui.app = SimpleNamespace(pid=1023, poll=lambda: None)
        ui.hwnd = 7
        def thread(_hwnd, owner):
            owner._obj.value = ui.app.pid
            return 3
        def caption(_hwnd, value, _size):
            value.value = title
            return len(title)
        def focused(_thread, info):
            info._obj.active = info._obj.focus = ui.hwnd
            return True
        ui.api = SimpleNamespace(GetWindowThreadProcessId=thread, GetWindowTextW=caption,
                                 GetGUIThreadInfo=focused, SendInput=Mock())
        for title, focus_events in ((driver.journey.TITLE, [ui.hwnd, 8]), ("unrelated", [])):
            ui.api.GetForegroundWindow = Mock(side_effect=focus_events)
            with self.subTest(title=title), patch.object(driver.probe, "active_desktop"), self.assertRaises(RuntimeError):
                ui.emit(driver.sequence("enter", None))
            ui.api.SendInput.assert_not_called()

    def test_cargo_artifact_accepts_both_layouts_and_rejects_unmatched_paths(self):
        with tempfile.TemporaryDirectory() as temp:
            target = Path(temp).resolve() / "target"
            fingerprint = "89c8fee98fba1ab6"
            name = f"weibo2gphotos-{fingerprint}.exe"
            for parent in (target / "debug/deps", target / "debug/build/weibo2gphotos" / fingerprint / "out"):
                path = parent / name
                parent.mkdir(parents=True)
                path.touch()
                with self.subTest(path=path):
                    self.assertEqual(driver.cargo_artifact(path, target), path)
            for path in (
                target / "debug/build/other-crate" / fingerprint / "out" / name,
                target / "debug/build/weibo2gphotos" / "deadbeefdeadbeef" / "out" / name,
                target / "debug/build/weibo2gphotos" / fingerprint / "bin" / name,
                target / "debug/deps/weibo2gphotos-not-a-fingerprint.exe",
                target / "release/deps" / name,
                target.parent / "elsewhere/deps" / name,
            ):
                path.parent.mkdir(parents=True, exist_ok=True)
                path.touch()
                with self.subTest(path=path), self.assertRaises(RuntimeError):
                    driver.cargo_artifact(path, target)

    def test_exact_ignored_test_identity_is_required_before_launch(self):
        binary = Path("synthetic.exe")
        env = {"HOME": "synthetic-home"}
        expected = f"{driver.journey.TEST}: test\n\n1 test, 0 benchmarks\n"
        with (patch.object(driver.subprocess, "CREATE_NO_WINDOW", 0x08000000, create=True),
              patch.object(driver.subprocess, "run") as run):
            run.return_value = SimpleNamespace(returncode=0, stdout=expected)
            driver.verify_fixture_test(binary, env)
            args, kwargs = run.call_args
            self.assertEqual(args[0], [binary, "--ignored", "--exact", "--list", driver.journey.TEST])
            self.assertEqual(kwargs["env"], env)
            self.assertEqual(kwargs["cwd"], env["HOME"])
            for code, listing in ((1, expected), (0, "0 tests, 0 benchmarks\n"),
                                  (0, expected.replace(driver.journey.TEST, "other::test")),
                                  (0, expected.replace("1 test", "2 tests"))):
                with self.subTest(code=code, listing=listing), self.assertRaises(RuntimeError):
                    run.return_value = SimpleNamespace(returncode=code, stdout=listing)
                    driver.verify_fixture_test(binary, env)

    def test_partial_chord_and_text_release_only_pressed_keys(self):
        alt = driver.sequence("albums", None)
        self.assertEqual(driver.missing_releases(alt[:2]), alt[2:])
        self.assertEqual(driver.missing_releases(alt[:3]), alt[3:])
        text = driver.sequence("fill", "Album name")
        self.assertEqual(driver.missing_releases(text[:3]), [text[3]])
        self.assertEqual(driver.missing_releases(text), [])


if __name__ == "__main__":
    unittest.main()
