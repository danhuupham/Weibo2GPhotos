#!/usr/bin/env python3
"""Exercise the release check with isolated, generated CodeQL-shaped reports."""

import copy
import json
from pathlib import Path
import subprocess
import sys
from tempfile import TemporaryDirectory
import unittest


SCRIPT = Path(__file__).with_name("check-codeql-sarif.py")


def rule(name, score):
    return {"id": f"rust/{name}", "properties": {"tags": ["security"], "security-severity": score}}


def report():
    # The action emits --sarif-group-rules-by-pack. Include a driver rule at
    # the same index as a pack rule to guard against mixing their namespaces.
    return {"version": "2.1.0", "runs": [{
        "tool": {
            "driver": {"name": "CodeQL", "rules": [rule("medium", "6.9")]},
            "extensions": [{"name": "codeql/rust-queries", "rules": [rule("high", "7.0")]}],
        },
        "invocations": [{"executionSuccessful": True}],
        "results": [],
    }]}


class CodeQLReleaseGate(unittest.TestCase):
    def invoke(self, value, *, language="rust", filename="rust.sarif"):
        with TemporaryDirectory() as tmp:
            if value is not None:
                Path(tmp, filename).write_text(
                    value if isinstance(value, str) else json.dumps(value), encoding="utf-8")
            return subprocess.run([sys.executable, "-I", "-B", SCRIPT, tmp, language],
                                  capture_output=True, text=True, check=False)

    def test_complete_empty_report_and_driver_rule(self):
        data = report()
        self.assertEqual(self.invoke(data).returncode, 0)
        data["runs"][0]["results"] = [{"ruleId": "rust/medium", "ruleIndex": 0, "level": "error"}]
        self.assertEqual(self.invoke(data).returncode, 0)

    def test_extension_security_score_not_result_level_or_dismissal(self):
        data = report()
        data["runs"][0]["results"] = [{
            "ruleId": "rust/high", "rule": {"id": "rust/high", "index": 0, "toolComponent": {"index": 0}},
            "level": "note", "suppressions": [{"kind": "inSource"}],
        }]
        self.assertIn("High/Critical", self.invoke(data).stderr)
        data["runs"][0]["tool"]["extensions"][0]["rules"][0]["properties"]["security-severity"] = "9.8"
        self.assertIn("High/Critical", self.invoke(data).stderr)

    def test_nonsecurity_finding_and_unscored_security(self):
        data = report()
        data["runs"][0]["tool"]["driver"]["rules"][0]["properties"] = {"tags": ["maintainability"]}
        data["runs"][0]["results"] = [{"ruleId": "rust/medium"}]
        self.assertEqual(self.invoke(data).returncode, 0)
        for tags in ([], ["security"], ["external/cwe/cwe-999"]):
            with self.subTest(tags=tags):
                data["runs"][0]["tool"]["driver"]["rules"][0]["properties"] = {"tags": tags}
                self.assertNotEqual(self.invoke(data).returncode, 0)

    def test_unresolved_reference_and_invalid_severity_fail_closed(self):
        for ref in ({"ruleId": "rust/unknown"}, {"ruleId": "rust/medium", "ruleIndex": 1},
                    {"ruleId": "rust/high", "rule": {"id": "rust/medium"}},
                    {"ruleId": "rust/high", "rule": {"toolComponent": {"name": "wrong-pack"}}}):
            with self.subTest(ref=ref):
                data = report()
                data["runs"][0]["results"] = [ref]
                self.assertNotEqual(self.invoke(data).returncode, 0)
        for severity in ("bogus", "NaN", "Infinity", -1, 11, True):
            with self.subTest(severity=severity):
                data = report()
                data["runs"][0]["results"] = [{"ruleId": "rust/medium"}]
                data["runs"][0]["tool"]["driver"]["rules"][0]["properties"]["security-severity"] = severity
                self.assertNotEqual(self.invoke(data).returncode, 0)

    def test_missing_partial_failed_or_wrong_analysis(self):
        for value in (None, "not JSON", {}, {"version": "2.1.0", "runs": []}):
            with self.subTest(value=value):
                self.assertNotEqual(self.invoke(value).returncode, 0)
        data = report()
        self.assertNotEqual(self.invoke(data, filename="actions.sarif").returncode, 0)
        self.assertNotEqual(self.invoke(data, filename="cpp.sarif", language="cpp").returncode, 0)
        for key, value in (("invocations", [{"executionSuccessful": False}]),
                           ("tool", {"driver": {"name": "Scorecard", "rules": [rule("high", 9)]}}),
                           ("results", {})):
            with self.subTest(key=key):
                invalid = copy.deepcopy(data)
                invalid["runs"][0][key] = value
                self.assertNotEqual(self.invoke(invalid).returncode, 0)
        del data["runs"][0]["results"]
        self.assertNotEqual(self.invoke(data).returncode, 0)


if __name__ == "__main__":
    unittest.main()
