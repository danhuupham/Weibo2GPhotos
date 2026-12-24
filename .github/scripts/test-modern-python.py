#!/usr/bin/env python3
"""Static extraction regression: never evaluate dynamic Python expressions."""

import ast
import importlib.util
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


if __name__ == "__main__":
    unittest.main()
