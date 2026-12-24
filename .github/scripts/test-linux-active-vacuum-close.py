#!/usr/bin/env python3
"""Exercise the actual Vacuum driver failure reporting without native input."""

import contextlib
import importlib.util
import io
import os
from pathlib import Path
import shutil
import sqlite3
import subprocess
import tempfile
import unittest
from unittest.mock import Mock, patch

SPEC = importlib.util.spec_from_file_location(
    "vacuum_close", Path(__file__).with_name("smoke-linux-studio-active-vacuum-close.py")
)
driver = importlib.util.module_from_spec(SPEC)
SPEC.loader.exec_module(driver)


class ExitDiagnosticsTests(unittest.TestCase):
    def exercise(self, *, exit_code=0, keep_home=False, remaining_window=False, diagnostic=b""):
        with tempfile.TemporaryDirectory() as temp:
            home = Path(temp) / "w2g-active-close-fixture"
            home.mkdir()
            with contextlib.closing(sqlite3.connect(home / "state.sqlite3")) as conn:
                conn.execute("CREATE TABLE fixture (value TEXT)")

            app = Mock(pid=10001, returncode=exit_code)
            app.poll.return_value = exit_code
            wm = Mock(pid=10002)
            wm.poll.return_value = 0

            def wait_for_app(*, timeout):
                if timeout == 0.25:
                    raise subprocess.TimeoutExpired("synthetic app", timeout)
                self.assertEqual(timeout, 10)
                if not keep_home:
                    shutil.rmtree(home)
                return exit_code

            app.wait.side_effect = wait_for_app

            def spawn(args, *, stdout, stderr):
                if args[0] == "openbox":
                    return wm
                if stdout != subprocess.DEVNULL:
                    stdout.write(diagnostic)
                    stdout.flush()
                return app

            stderr = io.StringIO()
            with (
                patch.dict(os.environ, {"TMPDIR": temp}),
                patch.object(driver.sys, "argv", ["driver", "synthetic-app"]),
                patch.object(driver.signal, "signal"),
                patch.object(driver.subprocess, "Popen", side_effect=spawn),
                patch.object(driver, "wait", side_effect=[True, "0x1", 7, True]),
                patch.object(driver, "mapped_window", return_value="0x1"),
                patch.object(driver, "command", return_value=""),
                patch.object(driver, "managed_windows", return_value=["0x1"] if remaining_window else []),
                contextlib.redirect_stderr(stderr),
                contextlib.redirect_stdout(io.StringIO()),
            ):
                try:
                    driver.main()
                except RuntimeError as error:
                    return str(error), stderr.getvalue()
            return None, stderr.getvalue()

    def test_failure_modes_are_distinct_and_child_error_is_visible(self):
        cases = (
            ({"exit_code": 7, "diagnostic": b"synthetic Vacuum failed\n"}, "fixture exited with code 7"),
            ({"keep_home": True}, "fixture home still exists"),
            ({"remaining_window": True}, "fixture window is still managed"),
        )
        for options, expected in cases:
            with self.subTest(expected=expected):
                error, stderr = self.exercise(**options)
                self.assertIsNotNone(error)
                self.assertIn(expected, error)
                if options.get("diagnostic"):
                    self.assertIn("synthetic Vacuum failed", stderr)

    def test_failure_diagnostics_are_bounded_and_keep_the_latest_line(self):
        body = b"discarded prefix\n" + b"a" * 20_000 + b"\nlatest synthetic error\n"
        error, stderr = self.exercise(exit_code=9, diagnostic=body)
        self.assertIsNotNone(error)
        self.assertIn("latest synthetic error", stderr)
        self.assertNotIn("discarded prefix", stderr)
        self.assertLess(len(stderr), 8500)

    def test_success_does_not_emit_child_noise(self):
        error, stderr = self.exercise(diagnostic=b"synthetic startup noise\n")
        self.assertIsNone(error)
        self.assertEqual(stderr, "")


if __name__ == "__main__":
    unittest.main(verbosity=1)
