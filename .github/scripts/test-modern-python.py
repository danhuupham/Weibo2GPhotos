#!/usr/bin/env python3
"""Static extraction regression: never evaluate dynamic Python expressions."""

import ast
import importlib.util
from contextlib import closing
import json
import sqlite3
import subprocess
import sys
from tempfile import TemporaryDirectory
from pathlib import Path
import unittest

spec = importlib.util.spec_from_file_location(
    "modern_python", Path(__file__).with_name("check-modern-python.py"))
modern = importlib.util.module_from_spec(spec)
spec.loader.exec_module(modern)


class LiteralProbeTests(unittest.TestCase):
    def test_composes_only_known_fragments(self):
        tree = ast.parse('READ_UIA = uia.UIA_INIT + "body" + UIA_END')
        self.assertEqual(modern.literal_assignment(tree, "READ_UIA", {
            "uia.UIA_INIT": "begin ", "UIA_END": " end",
        }), "begin body end")

    def test_rejects_dynamic_or_reassigned_probes(self):
        for source in (
            "READ_UIA = run_command()",
            'READ_UIA = f"{value}"',
            "READ_UIA = unknown",
            "READ_UIA = other.UIA_INIT",
            'READ_UIA = "first"\nREAD_UIA = "second"',
            'READ_UIA = "first"\nif condition:\n    READ_UIA = "second"',
        ):
            with self.subTest(source=source), self.assertRaises(ValueError):
                modern.literal_assignment(ast.parse(source), "READ_UIA", {})


class ExtractedReportTests(unittest.TestCase):
    def invoke(self, script, *args, report=None):
        return subprocess.run(
            [sys.executable, "-I", "-B", str(Path(__file__).with_name(script)), *args],
            input=json.dumps(report), capture_output=True, text=True, check=False,
        )

    def test_studio_readiness_requires_authenticated_fixture_count(self):
        for report, code in [
            ({"desktop_app": {"album_count": 1}}, 0),
            ({"desktop_app": {"album_count": 2}}, 1),
            ({"desktop_app": None}, 1),
        ]:
            with self.subTest(report=report):
                result = self.invoke("check-linux-studio-report.py", "ready", report=report)
                self.assertEqual(result.returncode, code)
        report = {"desktop_app": None, "private": "must-not-leak"}
        result = self.invoke("check-linux-studio-report.py", "diagnose", report=report)
        self.assertEqual(result.returncode, 0)
        self.assertEqual(result.stderr.strip(), "IPC status: no authenticated desktop state")

    def test_studio_quit_requires_both_confirmations(self):
        for report, code in [
            ({"ok": True, "exited": True}, 0),
            ({"ok": True, "exited": False}, 1),
            ({"ok": False, "exited": True}, 1),
        ]:
            result = self.invoke("check-linux-studio-report.py", "quit", report=report)
            self.assertEqual(result.returncode, code)

    def test_rollback_reports_and_schema_require_exact_expected_results(self):
        script = "check-schema-rollback.py"
        with TemporaryDirectory() as tmp:
            root = Path(tmp)
            db = root / "state.sqlite3"
            with closing(sqlite3.connect(db)) as conn:
                conn.execute("PRAGMA user_version = 21")
            (root / "check.json").write_text(json.dumps({
                "ok": True, "integrity_ok": True, "issues": [],
            }))
            albums = [
                {"name": "Synthetic rollback Alpha", "uids": ["10001", "10002"]},
                {"name": "Synthetic rollback Beta", "uids": ["10003"]},
            ]
            stats = {"albums_count": 2, "users_count": 3}
            (root / "albums.json").write_text(json.dumps({
                "ok": True, "total": 2, "count": 2, "albums": albums,
            }))
            (root / "stats.json").write_text(json.dumps(stats))
            target = root / "snapshot.json"
            args = ("snapshot", str(root), str(db), "21", str(target))
            self.assertEqual(self.invoke(script, *args).returncode, 0)
            self.assertEqual(json.loads(target.read_text()), {"albums": albums, "stats": stats})
            self.assertNotEqual(self.invoke(script, *args[:3], "20", str(target)).returncode, 0)

            seed_paths = [root / f"seed-{count}.json" for count in (1, 2)]
            for count, path in enumerate(seed_paths, 1):
                path.write_text(json.dumps({
                    "ok": True, "count": count, "remote_rename": {"attempted": False},
                }))
            args = ("seed", *(str(path) for path in seed_paths))
            self.assertEqual(self.invoke(script, *args).returncode, 0)
            seed_paths[1].write_text(json.dumps({
                "ok": True, "count": 2, "remote_rename": {"attempted": True},
            }))
            self.assertNotEqual(self.invoke(script, *args).returncode, 0)

        report = {"ok": False, "error": "Database uses schema v21; this build requires v20"}
        self.assertEqual(self.invoke(script, "refusal", report=report).returncode, 0)
        report["ok"] = True
        self.assertNotEqual(self.invoke(script, "refusal", report=report).returncode, 0)


if __name__ == "__main__":
    unittest.main()
