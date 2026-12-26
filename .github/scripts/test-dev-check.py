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


class DevCheckTests(unittest.TestCase):
    def test_explicit_targets_and_features(self):
        cases = [
            (["check", "w2g-db"], ["cargo", "check", "--locked", "-p", "w2g-db", "--color", "never"]),
            (["check", "weibo2gphotos", "--studio", "--tests"],
             ["cargo", "check", "--locked", "-p", "weibo2gphotos", "--color", "never",
              "--features", "gpui-ui-test,studio-demo", "--tests"]),
            (["test", "w2g-sync", "retry", "--test", "destination_bindings"],
             ["cargo", "test", "--locked", "-p", "w2g-sync", "--color", "never",
              "--test", "destination_bindings", "--", "retry", "--format", "pretty", "--color", "never"]),
            (["test", "xtask", "gate", "--bin", "xtask"],
             ["cargo", "test", "--locked", "-p", "xtask", "--color", "never",
              "--bin", "xtask", "--", "gate", "--format", "pretty", "--color", "never"]),
            (["studio", "desktop::gpui_ui::albums"],
             ["cargo", "test", "--locked", "-p", "weibo2gphotos", "--color", "never",
              "--features", "gpui-ui-test,studio-demo", "--lib", "--",
              "desktop::gpui_ui::albums", "--format", "pretty", "--color", "never"]),
            (["studio", "--all"],
             ["cargo", "test", "--locked", "-p", "weibo2gphotos", "--color", "never",
              "--features", "gpui-ui-test,studio-demo", "--lib", "--",
              "--format", "pretty", "--color", "never"]),
        ]
        for argv, expected in cases:
            with self.subTest(argv=argv):
                self.assertEqual(dev.cargo_command(dev.parse_args(argv)), expected)

    def test_ambiguous_or_flag_filters_rejected(self):
        for argv in (["test", "w2g-db", "query"], ["studio", ""], ["studio"],
                     ["studio", "--all", "desktop::"], ["studio", "desktop::", "--all"],
                     ["studio", "--", "--ignored"], ["check", "w2g-db", "--studio"],
                     ["test", "w2g-db", "query", "--lib", "--test", "db_tests"]):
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
        self.assertEqual(self.run_stand_in(case, summary + summary, 0, "Scoped tests passed: 1\n"), 0)
        self.assertEqual(self.run_stand_in(case, summary, 101), 101)
        self.assertEqual(self.run_stand_in(["check", "w2g-db"], "", 0), 0)

    def test_studio_requires_a_workspace_test(self):
        summary = "test result: ok. 1 passed; 0 failed; 0 ignored; 20 filtered out\n"
        argv = ["studio", "albums"]
        self.assertEqual(self.run_stand_in(argv, "test util::albums ... ok\n" + summary, 0), 1)
        self.assertEqual(self.run_stand_in(argv, "test desktop::gpui_ui::albums::retains ... ok\n" + summary, 0), 0)

    def test_full_studio_requires_unfiltered_library_and_workspace_pass(self):
        argv = ["studio", "--all"]
        studio = "test desktop::gpui_ui::albums::retains ... ok\n"
        outside = "test cli::tests::parses_command ... ok\n"
        summary = "test result: ok. 2 passed; 0 failed; 1 ignored; 0 measured; 0 filtered out; finished in 0.1s\n"
        self.assertEqual(self.run_stand_in(argv, studio + outside + summary, 0), 0)
        self.assertEqual(self.run_stand_in(argv, outside + summary, 0), 1)
        self.assertEqual(self.run_stand_in(argv, studio + summary.replace("0 filtered out", "43 filtered out"), 0), 1)
        self.assertEqual(self.run_stand_in(argv, studio + "test result: ok. 1 passed;\n", 0), 1)
        self.assertEqual(self.run_stand_in(argv, studio + summary.replace("2 passed", "0 passed"), 0), 1)
        self.assertEqual(self.run_stand_in(argv, studio + summary, 101), 101)


if __name__ == "__main__":
    unittest.main()
