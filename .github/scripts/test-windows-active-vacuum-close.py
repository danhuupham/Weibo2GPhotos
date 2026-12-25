#!/usr/bin/env python3
"""Exercise the native Close driver's ownership and held-writer protocol without Windows input."""

from contextlib import closing, redirect_stderr
import importlib.util
import io
from pathlib import Path
import shutil
import sqlite3
import subprocess
import tempfile
import unittest
from unittest.mock import Mock, patch

spec = importlib.util.spec_from_file_location("vacuum", Path(__file__).with_name("smoke-windows-active-vacuum-close.py"))
driver = importlib.util.module_from_spec(spec)
spec.loader.exec_module(driver)


class CloseTests(unittest.TestCase):
    def test_fixture_output_is_bounded_and_only_reported_on_failure(self):
        for exit_code in (0, 19):
            output = b"discarded-start\n" + b"x" * (2 * driver.DIAGNOSTIC_LIMIT) + b"\nlast synthetic detail\n"
            child = Mock(stdout=io.BytesIO(output), returncode=exit_code)
            child.poll.return_value = exit_code
            log = io.StringIO()
            with redirect_stderr(log):
                if exit_code:
                    with self.assertRaisesRegex(RuntimeError, "synthetic failure"), driver.capture_output(child):
                        raise RuntimeError("synthetic failure")
                else:
                    with driver.capture_output(child):
                        pass
            if exit_code:
                diagnostic = log.getvalue()
                self.assertIn("Synthetic fixture exit code: 19", diagnostic)
                self.assertIn("Fixture | last synthetic detail", diagnostic)
                self.assertNotIn("discarded-start", diagnostic)
                self.assertLess(len(diagnostic), driver.DIAGNOSTIC_LIMIT + 100)
            else:
                self.assertEqual(log.getvalue(), "")
            child.kill.assert_not_called()

    def test_fixture_output_failure_is_bounded_and_does_not_expose_raw_error(self):
        class BrokenOutput(io.BytesIO):
            def read(self, _size):
                raise OSError("do not expose this raw fixture pipe error")

        child = Mock(stdout=BrokenOutput(), returncode=0)
        child.poll.return_value = 0
        log = io.StringIO()
        with (redirect_stderr(log),
              self.assertRaisesRegex(RuntimeError, "output capture did not finish"), driver.capture_output(child)):
            pass
        self.assertIn("Synthetic fixture output capture incomplete.", log.getvalue())
        self.assertNotIn("do not expose", log.getvalue())
        child.kill.assert_not_called()

    def test_enumeration_scopes_title_to_exact_child_and_rejects_ambiguity(self):
        api = Mock()
        handles = {3: (7, driver.TITLE), 5: (8, "other"), 9: (8, driver.TITLE)}

        def enum(inspect, _):
            return all(inspect(hwnd, 0) for hwnd in handles)

        def owner(hwnd, ptr):
            ptr._obj.value = handles[hwnd][0]
            return 1

        def title(hwnd, buf, _):
            self.assertEqual(handles[hwnd][0], 8, "read a title outside the fixture process")
            buf.value = handles[hwnd][1]
            return len(buf.value)

        api.EnumWindows.side_effect, api.GetWindowThreadProcessId.side_effect, api.GetWindowTextW.side_effect = (
            enum, owner, title)
        def find():
            return driver.studio.uia.owned_window(api, lambda fn: fn, 8, expected_title=driver.TITLE)

        self.assertEqual(find(), 9)
        handles[9] = (8, "renamed")
        self.assertIsNone(find())
        handles[5] = handles[9] = (8, driver.TITLE)
        with self.assertRaisesRegex(RuntimeError, "ambiguous"):
            find()

    def exercise(self, *, original=True, foreground=31, sent=True, close=True, next_id=73, active=True,
                 early_shutdown=False, early_exit=False, exit_code=0):
        with tempfile.TemporaryDirectory() as temp:
            home = Path(temp).resolve() / "w2g-active-close-synthetic"
            home.mkdir()
            db = home / "state.sqlite3"
            with closing(sqlite3.connect(db)) as connection:
                connection.execute("CREATE TABLE proof (v)")
            self.assertEqual(driver.database(home.parent), db)
            child = Mock(pid=5, returncode=None)
            api = Mock()
            api.GetForegroundWindow.return_value = foreground
            clock = 0.0
            calls = []

            def sleep(seconds):
                nonlocal clock
                clock += seconds

            def poll():
                if active and (home / "writer-held").exists() and not (home / "vacuum-active").exists():
                    (home / "vacuum-active").write_bytes(b"73")
                return None

            def post(hwnd, msg, wp, lp):
                calls.append((hwnd, msg, wp, lp))
                self.assertEqual(calls, [(31, 0x10, 0, 0)])
                if next_id is not None:
                    (home / "vacuum-stopping").write_text(str(next_id))
                if early_shutdown:
                    (home / "shutdown-returned").touch()
                return sent

            def wait(*, timeout):
                with closing(sqlite3.connect(db, timeout=0)) as reader:
                    if timeout == 0.25:
                        with self.assertRaisesRegex(sqlite3.OperationalError, "locked"):
                            reader.execute("BEGIN IMMEDIATE")
                        if early_exit:
                            return 0
                        raise subprocess.TimeoutExpired("fixture", timeout)
                    self.assertEqual(timeout, 15)
                    reader.execute("BEGIN IMMEDIATE")
                    self.assertEqual(reader.execute("SELECT * FROM proof").fetchall(), [])
                shutil.rmtree(home)
                return exit_code

            child.poll.side_effect, child.wait.side_effect, api.PostMessageW.side_effect = poll, wait, post
            owned = lambda: None if calls and close else 31 if original else 32
            gone = lambda: bool(calls and close)
            with (patch.object(driver.studio.probe, "active_session"),
                  patch.object(driver.time, "monotonic", side_effect=lambda: clock),
                  patch.object(driver.time, "sleep", side_effect=sleep)):
                try:
                    driver.close_while_blocked(child, api, 31, owned, gone, home)
                finally:
                    self.sent, self.elapsed = len(calls), clock

    def test_same_job_and_native_close_remain_blocked_until_connection_closes(self):
        self.exercise()
        self.assertEqual(self.sent, 1)

    def test_bad_ownership_or_no_job_never_posts(self):
        for kwargs, reason in ((dict(original=False), "foreground"), (dict(foreground=99), "foreground"),
                               (dict(active=False), "timed out")):
            with self.subTest(kwargs=kwargs), self.assertRaisesRegex(RuntimeError, reason):
                self.exercise(**kwargs)
            self.assertEqual(self.sent, 0)

    def test_wrong_phase_window_or_early_shutdown_cannot_pass(self):
        for kwargs, reason in ((dict(sent=False), "WM_CLOSE failed"), (dict(next_id=74), "different VACUUM"),
                               (dict(next_id=None), "timed out"), (dict(close=False), "timed out"),
                               (dict(early_exit=True), "before the writer"), (dict(early_shutdown=True), "blocked"),
                               (dict(exit_code=2), "post-shutdown.*code 2")):
            with self.subTest(kwargs=kwargs), self.assertRaisesRegex(RuntimeError, reason):
                self.exercise(**kwargs)
            self.assertEqual(self.sent, 1)
            self.assertLessEqual(self.elapsed, 10.1)


if __name__ == "__main__":
    unittest.main()
