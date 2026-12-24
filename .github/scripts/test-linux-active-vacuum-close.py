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
import sys
import tempfile
from threading import Event, Thread, Timer
import unittest
from unittest.mock import Mock, patch

SPEC = importlib.util.spec_from_file_location(
    "vacuum_close", Path(__file__).with_name("smoke-linux-studio-active-vacuum-close.py")
)
driver = importlib.util.module_from_spec(SPEC)
SPEC.loader.exec_module(driver)


class MeasuredTail(bytearray):
    peak = 0

    def extend(self, chunk):
        super().extend(chunk)
        self.peak = max(self.peak, len(self))


class ExitDiagnosticsTests(unittest.TestCase):
    def exercise(self, *, exit_code=0, keep_home=False, remaining_window=False, diagnostic=b""):
        self.capture_spooled_bytes = 0
        with tempfile.TemporaryDirectory() as temp:
            home = Path(temp) / "w2g-active-close-fixture"
            home.mkdir()
            with contextlib.closing(sqlite3.connect(home / "state.sqlite3")) as conn:
                conn.execute("CREATE TABLE fixture (value TEXT)")

            app = Mock(pid=10001, returncode=exit_code)
            app.poll.return_value = exit_code
            wm = Mock(pid=10002)
            wm.poll.return_value = 0
            producer = None
            producer_errors = []

            def wait_for_app(*, timeout):
                if timeout == 0.25:
                    raise subprocess.TimeoutExpired("synthetic app", timeout)
                self.assertEqual(timeout, 10)
                if producer is not None:
                    producer.join(timeout=5)
                    self.assertFalse(producer.is_alive(), "noisy fixture output blocked")
                if not keep_home:
                    shutil.rmtree(home)
                return exit_code

            app.wait.side_effect = wait_for_app

            def spawn(args, *, stdout, stderr, bufsize=-1):
                nonlocal producer
                if args[0] == "openbox":
                    return wm
                if stdout == subprocess.PIPE:
                    self.assertEqual(stderr, subprocess.STDOUT)
                    self.assertEqual(bufsize, 0)
                    read_fd, write_fd = os.pipe()
                    app.stdout = os.fdopen(read_fd, "rb", buffering=0)

                    def write_output():
                        try:
                            with os.fdopen(write_fd, "wb") as writer:
                                writer.write(diagnostic)
                        except OSError as error:
                            producer_errors.append(error)

                    producer = Thread(target=write_output, daemon=True)
                    producer.start()
                elif stdout != subprocess.DEVNULL:
                    stdout.write(diagnostic)
                    stdout.flush()
                    self.capture_spooled_bytes = stdout.tell()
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
                error = None
                try:
                    driver.main()
                except RuntimeError as exc:
                    error = str(exc)
                finally:
                    if producer is not None:
                        self.assertTrue(app.stdout.closed, "fixture pipe was not closed")
                        producer.join(timeout=5)
                        self.assertFalse(producer.is_alive())
                        self.assertEqual(producer_errors, [])
            return error, stderr.getvalue()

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
        body = b"discarded prefix\n" + b"a" * 1_000_000 + b"\nlatest synthetic error\n"
        error, stderr = self.exercise(exit_code=9, diagnostic=body)
        self.assertIsNotNone(error)
        self.assertIn("latest synthetic error", stderr)
        self.assertNotIn("discarded prefix", stderr)
        self.assertLess(len(stderr), 8500)
        self.assertEqual(self.capture_spooled_bytes, 0,
                         "driver retained noisy child output in a temporary file")

    def test_real_noisy_child_is_drained_with_a_fixed_memory_bound(self):
        script = "import sys; sys.stdout.buffer.write(b'x' * 1_000_000 + b'\\nlatest real child error\\n'); sys.exit(7)"
        env = {name: os.environ[name] for name in ("SYSTEMROOT", "WINDIR") if name in os.environ}
        app = subprocess.Popen([sys.executable, "-I", "-B", "-c", script], stdout=subprocess.PIPE,
                               stderr=subprocess.STDOUT, bufsize=0, env=env)
        tail = MeasuredTail()
        with driver.capture_output(app, tail):
            self.assertEqual(app.wait(timeout=5), 7)
        self.assertTrue(app.stdout.closed)
        self.assertLessEqual(tail.peak, driver.DIAGNOSTIC_LIMIT)
        self.assertTrue(tail.endswith(b"latest real child error\n"))
        self.assertEqual(len(tail), driver.DIAGNOSTIC_LIMIT)

    def test_reader_and_running_child_are_stopped_on_early_failure(self):
        env = {name: os.environ[name] for name in ("SYSTEMROOT", "WINDIR") if name in os.environ}
        app = subprocess.Popen([sys.executable, "-I", "-B", "-c", "import time; time.sleep(30)"],
                               stdout=subprocess.PIPE, stderr=subprocess.STDOUT, bufsize=0, env=env)
        with self.assertRaisesRegex(RuntimeError, "synthetic fixture failed"):
            with driver.capture_output(app, bytearray()):
                self.assertIsNone(app.poll())
                raise RuntimeError("synthetic fixture failed")
        self.assertIsNotNone(app.poll())
        self.assertTrue(app.stdout.closed)

    def test_reader_stops_when_a_descendant_keeps_the_write_end_open(self):
        read_fd, write_fd = os.pipe()
        app = Mock(stdout=os.fdopen(read_fd, "rb", buffering=0))
        app.poll.return_value = 0
        closed_by_deadline = Event()
        with os.fdopen(write_fd, "wb", buffering=0) as writer:
            writer.write(b"last buffered diagnostic\n")

            def close_writer():
                closed_by_deadline.set()
                writer.close()

            deadline = Timer(5, close_writer)
            deadline.start()
            try:
                tail = bytearray()
                with driver.capture_output(app, tail):
                    pass
                self.assertFalse(closed_by_deadline.is_set(), "reader waited for inherited pipe EOF")
                self.assertTrue(app.stdout.closed)
                self.assertEqual(tail, b"last buffered diagnostic\n")
            finally:
                deadline.cancel()
                deadline.join()

    def test_success_does_not_emit_child_noise(self):
        error, stderr = self.exercise(diagnostic=b"synthetic startup noise\n")
        self.assertIsNone(error)
        self.assertEqual(stderr, "")


if __name__ == "__main__":
    unittest.main(verbosity=1)
