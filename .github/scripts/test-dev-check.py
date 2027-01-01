#!/usr/bin/env python3
"""Stand-ins for scoped developer-check command and result handling."""

from contextlib import redirect_stderr, redirect_stdout
import importlib.util
import io
from pathlib import Path
import unittest
from unittest.mock import MagicMock, patch

spec = importlib.util.spec_from_file_location("dev_check", Path(__file__).with_name("dev-check.py"))
dev = importlib.util.module_from_spec(spec)
spec.loader.exec_module(dev)

STUDIO_PKG_FLAGS = [flag for pkg in dev.STUDIO_PACKAGES for flag in ("-p", pkg)]


class DevCheckTests(unittest.TestCase):
    def test_explicit_targets_and_features(self):
        cases = [
            (["check", "w2g-db"], ["cargo", "check", "--locked", "-p", "w2g-db", "--color", "never"]),
            (["check", "weibo2gphotos", "--studio", "--tests"],
             ["cargo", "check", "--locked", "-p", "weibo2gphotos", "--color", "never",
              "--features", "gpui-ui-test,studio-demo", "--tests"]),
            (["check", "w2g-studio-albums", "--studio", "--tests"],
             ["cargo", "check", "--locked", "-p", "w2g-studio-albums", "--color", "never",
              "--features", "gpui-ui-test,studio-demo", "--tests"]),
            (["test", "w2g-sync", "retry", "--test", "it"],
             ["cargo", "test", "--locked", "-p", "w2g-sync", "--color", "never",
              "--test", "it", "--", "retry", "--format", "pretty", "--color", "never"]),
            (["test", "w2g-studio-albums", "draft::", "--lib", "--studio"],
             ["cargo", "test", "--locked", "-p", "w2g-studio-albums", "--color", "never",
              "--features", "gpui-ui-test,studio-demo", "--lib", "--", "draft::", "--format", "pretty", "--color", "never"]),
            (["test", "xtask", "gate", "--bin", "xtask"],
             ["cargo", "test", "--locked", "-p", "xtask", "--color", "never",
              "--bin", "xtask", "--", "gate", "--format", "pretty", "--color", "never"]),
            (["studio", "ui_tests::albums"],
             ["cargo", "test", "--locked", *STUDIO_PKG_FLAGS, "--color", "never",
              "--features", "gpui-ui-test,studio-demo", "--lib", "--tests", "--",
              "ui_tests::albums", "--format", "pretty", "--color", "never"]),
            (["studio", "--all"],
             ["cargo", "test", "--locked", *STUDIO_PKG_FLAGS, "--color", "never",
              "--features", "gpui-ui-test,studio-demo", "--lib", "--tests", "--",
              "--format", "pretty", "--color", "never"]),
        ]
        for argv, expected in cases:
            with self.subTest(argv=argv):
                self.assertEqual(dev.cargo_command(dev.parse_args(argv)), expected)

    def test_ambiguous_or_flag_filters_rejected(self):
        for argv in (["test", "w2g-db", "query"], ["studio", ""], ["studio"],
                     ["studio", "--all", "ui_tests::"], ["studio", "ui_tests::", "--all"],
                     ["studio", "--", "--ignored"], ["check", "w2g-db", "--studio"],
                     ["test", "w2g-db", "query", "--lib", "--test", "it"],
                     ["test", "w2g-db", "query", "--lib", "--studio"]):
            with self.subTest(argv=argv), redirect_stderr(io.StringIO()), self.assertRaises(SystemExit):
                dev.parse_args(argv)

    def run_stand_in(self, argv, output, code, expected=None):
        args = dev.parse_args(argv)
        process = MagicMock()
        process.__enter__.return_value = process
        process.stdout = io.StringIO(output)
        process.wait.return_value = code
        with patch.object(dev.subprocess, "Popen", return_value=process) as popen:
            with redirect_stdout(io.StringIO()) as stdout, redirect_stderr(io.StringIO()):
                result = dev.run(args)
            if expected is not None:
                self.assertIn(expected, stdout.getvalue())
            self.assertEqual(popen.call_args.args[0], dev.cargo_command(args))
            self.assertEqual(popen.call_args.kwargs["cwd"], dev.ROOT)
            self.assertFalse(popen.call_args.kwargs.get("shell", False))
        return result

    def test_exit_codes_and_empty_test_rejection(self):
        summary = "test result: ok. 1 passed; 0 failed; 0 ignored; 20 filtered out\n"
        empty = "test result: ok. 0 passed; 0 failed; 0 ignored; 20 filtered out\n"
        case = ["test", "w2g-db", "query", "--lib"]
        self.assertEqual(self.run_stand_in(case, summary, 0), 0)
        self.assertEqual(self.run_stand_in(case, empty, 0), 1)
        self.assertEqual(self.run_stand_in(case, summary + empty, 0), 1)
        self.assertEqual(self.run_stand_in(case, summary + summary, 0, "Scoped tests passed: 2\n"), 0)
        self.assertEqual(self.run_stand_in(case, summary, 101), 101)
        self.assertEqual(self.run_stand_in(["check", "w2g-db"], "", 0), 0)
        studio = ["test", "w2g-studio-albums", "draft::", "--lib", "--studio"]
        self.assertEqual(self.run_stand_in(studio, summary, 0), 0)
        self.assertEqual(self.run_stand_in(studio, empty, 0), 1)

    def test_studio_filtered_allows_zero_in_other_studio_crates(self):
        summary = "test result: ok. 1 passed; 0 failed; 0 ignored; 20 filtered out\n"
        empty = "test result: ok. 0 passed; 0 failed; 0 ignored; 10 filtered out\n"
        argv = ["studio", "albums"]
        self.assertEqual(self.run_stand_in(argv, summary, 0), 1)
        self.assertEqual(
            self.run_stand_in(argv, "test ui_tests::albums::retains ... ok\n" + summary + empty, 0, "Scoped tests passed: 1\n"),
            0,
        )

    def test_full_studio_requires_every_studio_crate_unfiltered(self):
        argv = ["studio", "--all"]
        studio_line = "test ui_tests::albums::retains ... ok\n"
        summary = "test result: ok. 2 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out; finished in 0.1s\n"
        all_summaries = summary * dev.STUDIO_ALL_TARGET_COUNT
        self.assertEqual(self.run_stand_in(argv, studio_line + all_summaries, 0, "Scoped tests passed: 14\n"), 0)
        self.assertEqual(self.run_stand_in(argv, studio_line + summary * len(dev.STUDIO_PACKAGES), 0), 1)
        self.assertEqual(self.run_stand_in(argv, all_summaries, 0), 1)
        filtered = summary.replace("0 filtered out", "43 filtered out") + summary * (dev.STUDIO_ALL_TARGET_COUNT - 1)
        self.assertEqual(self.run_stand_in(argv, studio_line + filtered, 0), 1)
        zero = summary.replace("2 passed", "0 passed") + summary * (dev.STUDIO_ALL_TARGET_COUNT - 1)
        self.assertEqual(self.run_stand_in(argv, studio_line + zero, 0), 1)
        self.assertEqual(self.run_stand_in(argv, studio_line + all_summaries, 101), 101)


if __name__ == "__main__":
    unittest.main()
