#!/usr/bin/env python3
"""Exercise the native Close driver's ownership and held-writer protocol without Windows input."""

from contextlib import closing, redirect_stderr
import importlib.util
import io
import os
from pathlib import Path
import shutil
import sqlite3
import subprocess
import sys
import tempfile
from threading import Thread, Timer
import unittest
from unittest.mock import Mock, patch

spec = importlib.util.spec_from_file_location("vacuum", Path(__file__).with_name("smoke-windows-active-vacuum-close.py"))
driver = importlib.util.module_from_spec(spec)
spec.loader.exec_module(driver)


class CloseTests(unittest.TestCase):
    def test_fixture_output_is_bounded_and_only_reported_on_failure(self):
        for body in (b"x" * (2 * driver.DIAGNOSTIC_LIMIT),
                     b"\n" * (2 * driver.DIAGNOSTIC_LIMIT),
                     b"\xff" * (2 * driver.DIAGNOSTIC_LIMIT),
                     "漢字".encode() * driver.DIAGNOSTIC_LIMIT,
                     b"::error::test\n##[error]test\x1b\x00"):
            for exit_code in (0, 19):
                with self.subTest(body=body[:24], exit_code=exit_code):
                    output = b"discarded-start\n" + b"x" * driver.DIAGNOSTIC_LIMIT + body + b"\nlast synthetic detail\n"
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
                        rendered = diagnostic.split("\n", 1)[1]
                        self.assertLessEqual(len(rendered), driver.DIAGNOSTIC_LIMIT)
                        # Account conservatively for Windows text-mode CRLF as well.
                        self.assertLessEqual(len(rendered.replace("\n", "\r\n").encode("utf-8")),
                                             driver.DIAGNOSTIC_LIMIT)
                        self.assertTrue(all(line.startswith("Fixture | ") for line in rendered.splitlines()))
                        self.assertLessEqual(len(diagnostic.replace("\n", "\r\n").encode("utf-8")),
                                             driver.DIAGNOSTIC_LIMIT + 100)
                        self.assertTrue(all(char == "\n" or " " <= char <= "~" for char in rendered))
                        self.assertNotIn("::error::", rendered)
                        self.assertNotIn("##[error]", rendered)
                        self.assertNotIn("\x1b", rendered)
                        self.assertNotIn("\x00", rendered)
                        if body.startswith(b"::error::"):
                            self.assertIn(r"\x3a\x3aerror\x3a\x3atest", rendered)
                            self.assertIn(r"\x23\x23[error]test", rendered)
                    else:
                        self.assertEqual(log.getvalue(), "")
                    self.assertTrue(child.stdout.closed)
                    child.kill.assert_not_called()

    def test_live_failed_child_is_killed_and_pipe_drained_without_losing_original_error(self):
        with tempfile.TemporaryDirectory() as temp:
            root = Path(temp).resolve()
            ready = root / "writer-ready"
            script = (
                "import pathlib, sys, time\n"
                "sys.stdout.buffer.write(b'stale synthetic prefix\\n' + b'x' * 8192 + b'\\nlast live detail\\n')\n"
                "sys.stdout.buffer.flush()\n"
                "pathlib.Path(sys.argv[1]).touch()\n"
                "time.sleep(60)\n"
            )
            child = subprocess.Popen([sys.executable, "-I", "-B", "-c", script, str(ready)], cwd=root,
                                     env=driver.studio.uia.fixture_environment(root),
                                     stdin=subprocess.DEVNULL, stdout=subprocess.PIPE, stderr=subprocess.STDOUT,
                                     bufsize=0)
            failure = RuntimeError("synthetic lifecycle failure")
            log = io.StringIO()
            try:
                with (patch.object(child, "kill", wraps=child.kill) as kill,
                      patch.object(child, "wait", wraps=child.wait) as wait,
                      redirect_stderr(log), self.assertRaises(RuntimeError) as raised,
                      driver.capture_output(child)):
                    driver.wait_for(child, "synthetic writer readiness", ready.is_file, 10)
                    self.assertIsNone(child.poll())
                    raise failure
                self.assertIs(raised.exception, failure)
                kill.assert_called_once_with()
                wait.assert_called_once_with(timeout=10)
                self.assertIsNotNone(child.poll())
                self.assertTrue(child.stdout.closed)
                diagnostic = log.getvalue()
                self.assertIn("Fixture | last live detail", diagnostic)
                self.assertNotIn("stale synthetic prefix", diagnostic)
                self.assertLessEqual(len(diagnostic.replace("\n", "\r\n").encode("utf-8")),
                                     driver.DIAGNOSTIC_LIMIT + 100)
            finally:
                if child.poll() is None:
                    child.kill()
                child.wait(timeout=5)
                child.stdout.close()

    def test_retained_real_pipe_writer_fails_closed_at_bounded_join(self):
        read_fd, write_fd = os.pipe()
        with os.fdopen(read_fd, "rb", buffering=0) as pipe, os.fdopen(write_fd, "wb", buffering=0) as writer:
            child = Mock(stdout=pipe, returncode=0)
            child.poll.return_value = 0
            threads = []
            log = io.StringIO()

            def tracked_thread(*args, **kwargs):
                thread = Thread(*args, **kwargs)
                thread.join = Mock(wraps=thread.join)
                threads.append((thread, kwargs["args"][1]))
                return thread

            # If the tested join loses its timeout, release the intentionally
            # retained writer later so the regression fails rather than hangs.
            watchdog = Timer(10, writer.close)
            watchdog.daemon = True
            try:
                writer.write(b"do not expose captured partial fixture output\n")
                watchdog.start()
                with (patch.object(driver, "Thread", side_effect=tracked_thread), redirect_stderr(log),
                      self.assertRaisesRegex(RuntimeError, "output capture did not finish"),
                      driver.capture_output(child)):
                    pass
                self.assertEqual(len(threads), 1)
                thread, tail = threads[0]
                thread.join.assert_called_once_with(timeout=5)
                self.assertTrue(thread.is_alive())
                self.assertIn(b"captured partial fixture output", tail)
                self.assertIn("Synthetic fixture output capture incomplete.", log.getvalue())
                self.assertNotIn("captured partial fixture output", log.getvalue())
                child.kill.assert_not_called()
            finally:
                watchdog.cancel()
                if watchdog.ident is not None:
                    watchdog.join(timeout=1)
                writer.close()
                for thread, _ in threads:
                    thread.join(timeout=5)
                    self.assertFalse(thread.is_alive())
                self.assertTrue(pipe.closed)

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
