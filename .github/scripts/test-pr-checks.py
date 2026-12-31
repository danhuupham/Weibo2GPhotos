#!/usr/bin/env python3
"""Test the same selector and aggregate that hosted CI invokes, with no GitHub/network."""

from itertools import product
import json
import os
from pathlib import Path
import subprocess
import sys
import tempfile
import unittest

GUARD = Path(__file__).with_name("pr-checks.py").resolve()


class Checks(unittest.TestCase):
    def invoke(self, cmd, *, repo=None, **env):
        return subprocess.run([sys.executable, "-I", "-B", str(GUARD), cmd], cwd=repo,
                              env=os.environ | env, capture_output=True, text=True)

    def test_merge_tree_selects_both_rename_sides_and_conditional_native_code(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)

            def git(*args):
                return subprocess.check_output(["git", "-c", "user.name=CI Fixture", "-c",
                                                "user.email=ci@example.invalid", *args],
                                               cwd=root, text=True).strip()

            def put(path, content):
                dest = root / path
                dest.parent.mkdir(parents=True, exist_ok=True)
                dest.write_text(content, encoding="utf-8")

            def commit():
                git("add", "-A")
                git("commit", "-qm", "fixture")
                return git("rev-parse", "HEAD")

            def verify(base, head, lanes):
                run = self.invoke("select", repo=tmp, GITHUB_EVENT_NAME="pull_request",
                                  BASE_SHA=base, GITHUB_SHA=head)
                self.assertEqual(run.returncode, 0, run.stderr)
                actual = dict(line.split("=") for line in run.stdout.splitlines())
                self.assertEqual(actual, {lane: str(lane in lanes).lower()
                                          for lane in ("headless", "studio", "windows")})

            git("init", "-qb", "main", "--template=")
            put("README.md", "# Fixture")
            prev = commit()
            # This is a local merge base / PR tree diff; no fork ref, API, changed
            # file count limit or name interpolation. Weird names stay one path.
            cases = [
                ("docs/two\nlines.md", "notes", ()),
                ("crates/xtask/src/test.rs", "fn test() {}", ("headless",)),
                ("crates/w2g-db/src/state.rs", "fn test() {}", ("headless", "studio")),
                ("crates/w2g-studio-core/src/toasts.rs", "fn test() {}", ("headless", "studio")),
                ("crates/w2g-desktop/src/updates.rs", "fn offer() {}", ("headless", "studio", "windows")),
                ("crates/weibo2gphotos/tests/windows_system_directml.rs", "test", ("headless", "studio", "windows")),
                ("Cargo.lock", "lock", ("headless", "studio", "windows")),
                ("crates/unknown/src/lib.rs", "new", ("headless", "studio", "windows")),
                (".github/workflows/other.yml", "new", ("headless", "studio", "windows")),
            ]
            for path, contents, expected in cases:
                put(path, contents)
                after = commit()
                verify(prev, after, expected)
                prev = after
            conditional = "crates/w2g-studio-core/src/adapter.rs"
            put(conditional, "#[cfg(windows)]\nfn f() {}")
            win = commit()
            verify(prev, win, ("headless", "studio", "windows"))
            put(conditional, "fn f() {}")
            new = commit()
            verify(win, new, ("headless", "studio", "windows"))  # removed cfg in old blob
            git("mv", conditional, "docs/adapter.md")
            removed = commit()
            verify(new, removed, ("headless", "studio"))  # deleted source still counts
            verify(removed, removed, ())
            for base, head in [("not-a-sha", removed), ("0" * 40, removed), (removed, new)]:
                run = self.invoke("select", repo=tmp, GITHUB_EVENT_NAME="pull_request",
                                  BASE_SHA=base, GITHUB_SHA=head)
                self.assertNotEqual(run.returncode, 0)

    def test_windows_lane_exercises_feature_only_tests_not_just_a_host_build(self):
        workflow = (GUARD.parents[1] / "workflows" / "ci.yml").read_text(encoding="utf-8")
        lane = workflow.split("\n  windows:\n", 1)[1].split("\n  fast:\n", 1)[0]
        for command in [
            "cargo test --locked -p w2g-platform --features system-directml --lib system_directml::tests",
            "cargo test --locked -p weibo2gphotos --features system-directml --test windows_system_directml",
            "python -I -B .github/scripts/dev-check.py studio --all",
        ]:
            self.assertIn("run: " + command, lane)
        self.assertIn("if: needs.secrets.outputs.studio == 'true'", lane)

    def test_no_duplicate_trusted_push_or_candidate_analysis(self):
        for event, ref in [("push", "refs/heads/main"), ("push", "refs/tags/v1.2.3"),
                           ("workflow_dispatch", "refs/heads/main"), ("workflow_call", "refs/heads/main")]:
            for base in ["", "0" * 40, "unavailable"]:
                run = self.invoke("select", GITHUB_EVENT_NAME=event, BASE_SHA=base, GITHUB_REF=ref)
                self.assertEqual((run.returncode, run.stdout),
                                 (0, "headless=false\nstudio=false\nwindows=false\n"))
        self.assertNotEqual(self.invoke("select", GITHUB_EVENT_NAME="unexpected").returncode, 0)

    def test_aggregate_rejects_skipped_selected_or_invalid_results(self):
        lanes = ("headless", "studio", "windows")
        for flags in product((False, True), repeat=3):
            plan = dict(zip(lanes, (str(f).lower() for f in flags), strict=True))
            needs = {"secrets": {"result": "success", "outputs": plan}, "portable": {"result": "success"},
                     **{key: {"result": "success" if flag else "skipped"} for key, flag in zip(lanes, flags, strict=True)}}
            self.assertEqual(self.invoke("accept", RESULTS=json.dumps(needs)).returncode, 0)
        for key in needs:
            for invalid in ("failure", "cancelled", "skipped"):
                broken = needs | {key: needs[key] | {"result": invalid}}
                self.assertNotEqual(self.invoke("accept", RESULTS=json.dumps(broken)).returncode, 0)
            self.assertNotEqual(self.invoke("accept", RESULTS=json.dumps({k: v for k, v in needs.items()
                                                                           if k != key})).returncode, 0)
        for bad in [{}, {"headless": "false"}, plan | {"studio": "bogus"}]:
            broken = needs | {"secrets": {"result": "success", "outputs": bad}}
            self.assertNotEqual(self.invoke("accept", RESULTS=json.dumps(broken)).returncode, 0)


if __name__ == "__main__":
    unittest.main()
