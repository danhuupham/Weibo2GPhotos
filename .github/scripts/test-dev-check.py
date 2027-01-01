#!/usr/bin/env python3
"""Stand-ins for scoped developer-check command and result handling."""

from contextlib import redirect_stderr, redirect_stdout
import importlib.util
import hashlib
import io
import json
import os
from pathlib import Path
import subprocess
import tempfile
import unittest
from unittest.mock import MagicMock, patch

spec = importlib.util.spec_from_file_location("dev_check", Path(__file__).with_name("dev-check.py"))
dev = importlib.util.module_from_spec(spec)
spec.loader.exec_module(dev)

STUDIO_PKG_FLAGS = [flag for pkg in dev.STUDIO_PACKAGES for flag in ("-p", pkg)]
STUDIO_LINT_FLAGS = [flag for pkg in dev.STUDIO_FEATURE_PACKAGES for flag in ("-p", pkg)]


class DevCheckTests(unittest.TestCase):
    def test_explicit_targets_and_features(self):
        cases = [
            (["check", "w2g-db"], ["cargo", "check", "--locked", "-p", "w2g-db", "--color", "never"]),
            (["lint", "w2g-db"], ["cargo", "clippy", "--locked", "-p", "w2g-db", "--color", "never",
                                   "--all-targets", "--", "-D", "warnings"]),
            (["lint", "w2g-studio-settings", "--studio"],
             ["cargo", "clippy", "--locked", "-p", "w2g-studio-settings", "--color", "never",
              "--features", dev.STUDIO, "--all-targets", "--", "-D", "warnings"]),
            (["lint", "--studio"], ["cargo", "clippy", "--locked", *STUDIO_LINT_FLAGS,
                                    "--color", "never", "--features", dev.STUDIO,
                                    "--all-targets", "--", "-D", "warnings"]),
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
            (["studio", "--all", "--nextest"],
             ["cargo", "nextest", "run", "--locked", *STUDIO_PKG_FLAGS, "--color", "never",
              "--features", dev.STUDIO, "--lib", "--tests", "--run-ignored", "default",
              "--ignore-default-filter", "--no-tests", "fail", "--retries", "0", "--no-fail-fast"]),
            (["studio", "gallery", "--nextest"],
             ["cargo", "nextest", "run", "--locked", *STUDIO_PKG_FLAGS, "--color", "never",
              "--features", dev.STUDIO, "--lib", "--tests", "--run-ignored", "default",
              "--ignore-default-filter", "--no-tests", "fail", "--retries", "0", "--no-fail-fast", "gallery"]),
        ]
        for argv, expected in cases:
            with self.subTest(argv=argv):
                self.assertEqual(dev.cargo_command(dev.parse_args(argv)), expected)

    def test_ambiguous_or_flag_filters_rejected(self):
        for argv in (["lint"], ["lint", "w2g-db", "--studio"], ["doctor", "w2g-db"],
                     ["test", "w2g-db", "query"], ["studio", ""], ["studio"],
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
        self.assertEqual(self.run_stand_in(["lint", "--studio"], "", 0, "Clippy passed; no tests were executed."), 0)
        self.assertEqual(self.run_stand_in(["lint", "--studio"], "", 101), 101)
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


class NextestTests(unittest.TestCase):
    def listing(self):
        suites = {
            pkg: {"package-name": pkg, "kind": "lib", "binary-name": pkg.replace("-", "_"),
                  "status": "listed", "testcases": {"unit": {"ignored": False, "filter-match": {"status": "matches"}}}}
            for pkg in dev.STUDIO_PACKAGES
        }
        suites["w2g-studio::ui"] = {
            "package-name": "w2g-studio", "kind": "test", "binary-name": "ui", "status": "listed",
            "testcases": {"rendered": {"ignored": False, "filter-match": {"status": "matches"}},
                          "native": {"ignored": True, "filter-match": {"status": "mismatch"}}},
        }
        return {"rust-suites": suites, "test-count": dev.STUDIO_ALL_TARGET_COUNT + 1}

    def test_full_listing_requires_exact_suites_and_nonignored_coverage(self):
        listing = self.listing()
        self.assertEqual(dev.nextest_scope(listing, True), (7, 1))
        del listing["rust-suites"]["w2g-studio::ui"]
        with self.assertRaises(ValueError):
            dev.nextest_scope(listing, True)
        listing = self.listing()
        case = listing["rust-suites"]["w2g-studio-core"]["testcases"]["unit"]
        case["filter-match"]["status"] = "mismatch"
        self.assertEqual(dev.nextest_scope(listing, False), (6, 1))
        with self.assertRaises(ValueError):
            dev.nextest_scope(listing, True)
        listing = self.listing()
        listing["test-count"] += 1
        with self.assertRaises(ValueError):
            dev.nextest_scope(listing, True)
        listing = self.listing()
        for suite in listing["rust-suites"].values():
            for case in suite["testcases"].values():
                case["filter-match"]["status"] = "mismatch"
        with self.assertRaises(ValueError):
            dev.nextest_scope(listing, False)

    def test_nextest_run_requires_list_and_exact_success_summary(self):
        args = dev.parse_args(["studio", "--all", "--nextest"])
        listing = self.listing()
        expected_list = ["cargo", "nextest", "list", "--locked", *STUDIO_PKG_FLAGS,
                         "--color", "never", "--features", dev.STUDIO, "--lib", "--tests",
                         "--run-ignored", "default", "--ignore-default-filter", "--message-format", "json"]
        result = subprocess.CompletedProcess([], 0, stdout=json.dumps(listing))
        for summary, status, expected in (
            (" Summary [  1.234s] 7 tests run: 7 passed (1 slow), 1 skipped\n", 0, 0),
            ("Summary [  1.234s] 7 tests run: 7 passed, 1 skipped\n", 100, 100),
            ("Summary [  1.234s] 6 tests run: 6 passed, 2 skipped\n", 0, 1),
            ("Summary [  1.234s] 7 tests run: 7 passed, 0 skipped\n", 0, 1),
            ("", 0, 1),
        ):
            process = MagicMock()
            process.__enter__.return_value = process
            process.stdout = io.StringIO(summary)
            process.wait.return_value = status
            with (patch.object(dev.subprocess, "run", return_value=result) as list_run,
                  patch.object(dev.subprocess, "Popen", return_value=process) as popen,
                  redirect_stdout(io.StringIO()), redirect_stderr(io.StringIO())):
                self.assertEqual(dev.run(args), expected)
                self.assertEqual(list_run.call_args.args[0], expected_list)
                self.assertEqual(popen.call_args.args[0], dev.cargo_command(args))
        result.stdout = "{}"
        with (patch.object(dev.subprocess, "run", return_value=result),
              patch.object(dev.subprocess, "Popen") as popen, redirect_stderr(io.StringIO())):
            self.assertEqual(dev.run(args), 1)
            popen.assert_not_called()


class DoctorTests(unittest.TestCase):
    def test_pinned_yunet_digest_matches_existing_helper(self):
        source = (dev.ROOT / ".github/scripts/ensure-yunet.sh").read_text()
        self.assertIn(f"model={dev.YUNET_FILE.name}", source)
        self.assertIn(f"sha256={dev.YUNET_SHA256}", source)

    def test_model_check_is_bounded_and_refuses_linked_model(self):
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory).resolve()
            model = root / dev.YUNET_FILE
            model.parent.mkdir()
            payload = b"synthetic fixture"
            digest = hashlib.sha256(payload).hexdigest()
            with patch.object(dev, "ROOT", root), patch.object(dev, "YUNET_SHA256", digest):
                self.assertFalse(dev.yunet_ready())
                self.assertFalse(model.exists())
                model.write_bytes(payload)
                self.assertTrue(dev.yunet_ready())
                model.write_bytes(b"x" * (1024 * 1024 + 1))
                self.assertFalse(dev.yunet_ready())
                # Creating real links on Windows may require developer mode.
                if os.name != "nt":
                    model.unlink()
                    outside = root / "not-a-model"
                    outside.write_bytes(payload)
                    model.symlink_to(outside)
                    self.assertFalse(dev.yunet_ready())
                    self.assertEqual(outside.read_bytes(), payload)

    def test_rustup_proxy_without_installed_pin_is_not_executed(self):
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            cargo_bin = root / "cargo/bin"
            cargo_bin.mkdir(parents=True)
            rustup, proxy = cargo_bin / "rustup", cargo_bin / "rustc"
            rustup.touch()
            proxy.touch()
            env = {"CARGO_HOME": str(cargo_bin.parent), "RUSTUP_HOME": str(root / "rustup-home")}
            which = {"rustup": str(rustup), "rustc": str(proxy)}
            with patch.dict(os.environ, env), patch.object(dev.shutil, "which", side_effect=which.get):
                self.assertIsNone(dev.installed_tool("rustc", "1.101.0", "x86_64-unknown-linux-gnu"))
                self.assertFalse(Path(env["RUSTUP_HOME"]).exists())
                installed = Path(env["RUSTUP_HOME"]) / "toolchains/1.101.0-x86_64-unknown-linux-gnu/bin/rustc"
                installed.parent.mkdir(parents=True)
                installed.touch()
                self.assertEqual(dev.installed_tool("rustc", "1.101.0", "x86_64-unknown-linux-gnu"), str(installed))

    def test_probe_disables_rustup_install_without_changing_environment(self):
        result = subprocess.CompletedProcess([], 0, stdout="fixture", stderr="")
        with (patch.dict(os.environ, {"RUSTUP_AUTO_INSTALL": "1"}),
              patch.object(dev.subprocess, "run", return_value=result) as run):
            self.assertIs(dev.probe(["rustc", "--version"]), result)
            self.assertEqual(run.call_args.kwargs["env"]["RUSTUP_AUTO_INSTALL"], "0")
            self.assertEqual(os.environ["RUSTUP_AUTO_INSTALL"], "1")

    def test_windows_msvc_query_does_not_trust_generic_link(self):
        result = subprocess.CompletedProcess([], 0, stdout="C:/VS", stderr="")
        which = {"vswhere.exe": "C:/vswhere.exe", "link.exe": "C:/Git/usr/bin/link.exe"}
        with patch.object(dev.shutil, "which", side_effect=which.get), patch.object(dev, "probe", return_value=result) as probe:
            self.assertTrue(dev.windows_msvc_ready())
            self.assertEqual(probe.call_args.args[0], ["C:/vswhere.exe", "-latest", "-products", "*",
                             "-requires", "Microsoft.VisualStudio.Component.VC.Tools.x86.x64", "-property", "installationPath"])
            result.stdout = ""
            self.assertFalse(dev.windows_msvc_ready())

    def tool_versions(self):
        channel = dev.tomllib.loads((dev.ROOT / "rust-toolchain.toml").read_text())["toolchain"]["channel"]
        return {"rustc": f"rustc {channel} (4fe83d837 2026-12-22)",
                "cargo": f"cargo {channel} (6b5fa4792 2026-12-16)",
                "rustfmt": "rustfmt 1.12.0-stable (4fe83d837d 2026-12-22)",
                "cargo-clippy": "clippy 0.1.101 (4fe83d837d 2026-12-22)"}

    def test_doctor_rejects_mismatched_rustfmt_and_clippy(self):
        versions = self.tool_versions()
        versions.update(rustfmt="rustfmt 1.8.0-stable (8dd93e201 2025-01-09)",
                        **{"cargo-clippy": "clippy 0.1.84 (9fc6b4312 2025-01-09)"})

        def probe(command, *, stdin=None):
            return subprocess.CompletedProcess(command, 0, stdout=versions.get(command[0], ""), stderr="")

        with (
            patch.dict(os.environ, {}, clear=True),
            patch.object(dev.platform, "system", return_value="Linux"),
            patch.object(dev.platform, "machine", return_value="x86_64"),
            patch.object(dev, "installed_tool", side_effect=lambda name, *_: name),
            patch.object(dev.shutil, "which", side_effect=lambda name: name),
            patch.object(dev, "yunet_ready", return_value=True),
            patch.object(dev, "probe", side_effect=probe),
            redirect_stdout(io.StringIO()) as stdout,
        ):
            self.assertEqual(dev.run(dev.parse_args(["doctor"])), 1)
            self.assertIn("MISSING rustfmt: rustfmt 1.8.0", stdout.getvalue())
            self.assertIn("MISSING cargo-clippy: clippy 0.1.84", stdout.getvalue())
            versions.update(self.tool_versions())
            self.assertEqual(dev.run(dev.parse_args(["doctor"])), 0)
            self.assertIn("OK      rustfmt: rustfmt 1.12.0", stdout.getvalue())

    def test_doctor_uses_read_only_ort_mode_and_fails_on_stale_records(self):
        def probe(command, *, stdin=None):
            self.assertNotIn("install", command)
            self.assertNotIn("clean", command)
            if command[-1] == "--version":
                return subprocess.CompletedProcess(command, 0, stdout=self.tool_versions()[command[0]], stderr="")
            if command[-1] == "--check":
                self.assertEqual(Path(command[1]).name, "ensure-linux-ort-cache.sh")
                return subprocess.CompletedProcess(command, 1, stdout="Stale fixture", stderr="")
            return subprocess.CompletedProcess(command, 0, stdout="", stderr="")
        with (
            patch.dict(os.environ, {"ORT_CACHE_DIR": "/synthetic/ort-cache"}, clear=True),
            patch.object(dev.platform, "system", return_value="Linux"),
            patch.object(dev.platform, "machine", return_value="x86_64"),
            patch.object(dev, "installed_tool", side_effect=lambda name, *_: name),
            patch.object(dev.shutil, "which", side_effect=lambda name: name),
            patch.object(dev, "yunet_ready", return_value=True),
            patch.object(dev, "probe", side_effect=probe) as run_probe,
            redirect_stdout(io.StringIO()) as stdout,
        ):
            self.assertEqual(dev.run(dev.parse_args(["doctor", "--studio"])), 1)
            self.assertIn("Doctor made no changes", stdout.getvalue())
            self.assertTrue(any(call.args[0][-1] == "--check" for call in run_probe.call_args_list))


if __name__ == "__main__":
    unittest.main()
