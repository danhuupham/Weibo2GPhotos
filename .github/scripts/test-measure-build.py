#!/usr/bin/env python3
"""Resource reporting fixtures: no Rust build, native runner or actual cache."""

import importlib.util
import json
import os
from pathlib import Path
import stat
import subprocess
import sys
import tempfile
import unittest
from unittest.mock import patch

SCRIPT = Path(__file__).with_name("measure-build.py")
SPEC = importlib.util.spec_from_file_location("measure_build", SCRIPT)
metrics = importlib.util.module_from_spec(SPEC)
SPEC.loader.exec_module(metrics)


class BuildResources(unittest.TestCase):
    def test_target_size_and_bound(self):
        with tempfile.TemporaryDirectory() as temp:
            root = Path(temp) / "target"
            self.assertEqual(metrics.target_size(root), {"logical_bytes": 0, "complete": True})
            root.mkdir()
            (root / "a").write_bytes(b"123")
            (root / "sub").mkdir()
            (root / "sub" / "b").write_bytes(b"45")
            self.assertEqual(metrics.target_size(root), {"logical_bytes": 5, "complete": True})
            self.assertEqual(metrics.target_size(root, entry_limit=0), {"logical_bytes": 0, "complete": False})
            with patch.object(metrics.time, "monotonic", side_effect=[0, 2]):
                self.assertEqual(metrics.target_size(root), {"logical_bytes": 0, "complete": False})
            with patch.object(metrics.os, "scandir", side_effect=OSError):
                self.assertEqual(metrics.target_size(root), {"logical_bytes": None, "complete": False})

    def test_links_and_reparse_points_not_followed(self):
        info = type("Stat", (), {"st_mode": stat.S_IFDIR, "st_file_attributes": stat.FILE_ATTRIBUTE_REPARSE_POINT})()
        self.assertTrue(metrics.linked(info))
        with tempfile.TemporaryDirectory() as temp:
            root = Path(temp) / "target"
            root.mkdir()
            outside = Path(temp) / "outside"
            outside.mkdir()
            (outside / "large").write_bytes(b"x" * 100)
            (root / "owned").write_bytes(b"123")
            try:
                (root / "link").symlink_to(outside, target_is_directory=True)
            except OSError:
                self.skipTest("creating symlinks requires Windows privileges")
            self.assertEqual(metrics.target_size(root), {"logical_bytes": 3, "complete": True})
            self.assertEqual(metrics.target_size(root / "link"), {"logical_bytes": None, "complete": False})

    def test_cli_preserves_child_output_exact_exit_and_summary(self):
        with tempfile.TemporaryDirectory() as temp:
            summary = Path(temp) / "summary"
            env = os.environ | {"GITHUB_STEP_SUMMARY": str(summary)}
            for value, expected, code in [("true", "exact", 0), ("false", "not-exact", 7), ("", "unknown", 8)]:
                with self.subTest(cache_hit=value):
                    env["W2G_CARGO_CACHE_HIT"] = value
                    child = ("from pathlib import Path; "
                             "Path('target').mkdir(exist_ok=True); "
                             "Path('target/result').write_bytes(b'12345'); "
                             f"print('child output'); raise SystemExit({code})")
                    proc = subprocess.run([sys.executable, "-I", "-B", SCRIPT, "windows-modern", sys.executable,
                                           "-c", child], cwd=temp, env=env, capture_output=True, text=True, check=False)
                    self.assertEqual(proc.returncode, code, proc.stderr)
                    self.assertIn("child output", proc.stdout)
                    line = next(line for line in proc.stdout.splitlines() if line.startswith("CI_BUILD_METRICS "))
                    record = json.loads(line.removeprefix("CI_BUILD_METRICS "))
                    self.assertEqual(record["cache_exact_match"], expected)
                    self.assertEqual(record["exit_code"], code)
                    self.assertGreaterEqual(record["build_elapsed_seconds"], 0)
                    self.assertEqual(record["after"]["target"]["logical_bytes"], 5)
                    self.assertGreater(record["after"]["workspace_free_bytes"], 0)
                    self.assertNotIn(temp, line)
                    self.assertIn(line.removeprefix("CI_BUILD_METRICS "), summary.read_text())

    def test_missing_executable_fails_and_reports(self):
        with tempfile.TemporaryDirectory() as temp:
            proc = subprocess.run([sys.executable, "-I", "-B", SCRIPT, "linux-cli", str(Path(temp) / "absent")],
                                  cwd=temp, env=os.environ | {"GITHUB_STEP_SUMMARY": ""},
                                  capture_output=True, text=True, check=False)
            self.assertEqual(proc.returncode, 1)
            self.assertIn("CI_BUILD_METRICS ", proc.stdout)
            self.assertNotIn(temp, proc.stdout)

    def test_summary_unavailable_does_not_mask_build(self):
        with tempfile.TemporaryDirectory() as temp:
            proc = subprocess.run([sys.executable, "-I", "-B", SCRIPT, "linux-cli", sys.executable,
                                   "-c", "raise SystemExit(9)"], cwd=temp,
                                  env=os.environ | {"GITHUB_STEP_SUMMARY": temp},
                                  capture_output=True, text=True, check=False)
            self.assertEqual(proc.returncode, 9)
            self.assertIn("CI_BUILD_METRICS ", proc.stdout)


if __name__ == "__main__":
    unittest.main()
