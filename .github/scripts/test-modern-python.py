#!/usr/bin/env python3
"""Static extraction regression: never evaluate dynamic Python expressions."""

import ast
import importlib.util
import json
import subprocess
import sys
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


if __name__ == "__main__":
    unittest.main()
