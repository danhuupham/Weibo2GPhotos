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
LANES = ("headless", "studio", "windows")
BROAD = (*LANES, "windows_gpu", "windows_updater")
PLAN = (*BROAD, "windows_packaging")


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
                                          for lane in PLAN})

            git("init", "-qb", "main", "--template=")
            put("README.md", "# Fixture")
            prev = commit()
            # This is a local merge base / PR tree diff; no fork ref, API, changed
            # file count limit or name interpolation. Weird names stay one path.
            cases = [
                ("docs/two\nlines.md", "notes", ()),
                ("README.md", "# CLI guide", ("headless", "studio")),
                ("docs/cli-and-automation.md", "CLI contract", ("headless", "studio")),
                ("docs/reference/gphotos-rpc.md", "RPC contract", ("headless",)),
                ("docs/agent-integration.md", "embedded guide", ("headless",)),
                ("THIRD_PARTY_NOTICES.md", "embedded notices", ("headless", "studio", "windows")),
                ("crates/w2g-studio-core/assets/fonts/OFL.txt", "embedded font license", ("headless", "studio", "windows")),
                ("crates/w2g-studio-core/assets/fonts/BeVietnamPro-OFL.txt", "embedded family license", ("headless", "studio", "windows")),
                ("crates/xtask/src/test.rs", "fn test() {}", ("headless",)),
                ("crates/weibo2gphotos/tests/it/main.rs", "mod linux_cli;", ("headless", "studio")),
                ("crates/weibo2gphotos/tests/it/linux_cli.rs", "#[cfg(feature = \"gpui-studio\")]\nfn test() {}", ("headless", "studio")),
                ("crates/weibo2gphotos/src/cli/dispatch/ipc_control.rs", "#[cfg(all(feature = \"gpui-studio\", target_os = \"linux\"))]\nfn launch() {}", ("headless", "studio", "windows")),
                ("crates/weibo2gphotos/src/cli/agent_skills.rs", "#[cfg(not(unix))]\nfn export() {}", ("headless", "studio", "windows")),
                ("crates/w2g-platform/src/workflow.rs", "#[cfg(unix)]\nfn private_workspace() {}", (*LANES, "windows_updater")),
                ("crates/weibo2gphotos/src/cli/platform.rs", "#[cfg(\n    not(unix)\n)]\nfn native() {}", ("headless", "studio", "windows")),
                ("crates/w2g-db/src/state.rs", "fn test() {}", ("headless", "studio")),
                ("crates/w2g-studio-core/src/toasts.rs", "fn test() {}", ("headless", "studio")),
                ("crates/w2g-desktop/src/updates.rs", "fn offer() {}", (*LANES, "windows_updater")),
                ("crates/w2g-media/src/yunet/new_adapter.rs", "fn detect() {}", (*LANES, "windows_gpu")),
                ("crates/w2g-media/src/phash.rs", "fn hash() {}", ("headless", "studio")),
                ("crates/w2g-media/src/new_adapter.rs", '#[cfg(feature = "native-webgpu")]\nfn f() {}', (*LANES, "windows_gpu")),
                ("crates/w2g-native-webgpu/src/windows_loader.rs", "fn load() {}", (*LANES, "windows_gpu")),
                ("crates/w2g-core/src/core.rs", "fn core() {}", LANES),
                ("crates/weibo2gphotos/src/cli/inference.rs", "fn list() {}", (*LANES, "windows_gpu")),
                ("crates/w2g-core/src/config_profiles.rs", "pub enum InferenceDevice {}", (*LANES, "windows_gpu")),
                ("Cargo.lock", "lock", BROAD),
                ("crates/unknown/src/lib.rs", "new", BROAD),
                (".github/workflows/other.yml", "new", BROAD),
                (".github/workflows/ci.yml", "package change", PLAN),
                (".github/workflows/snapshot.yml", "package change", PLAN),
                (".github/scripts/package-distribution.py", "package change", PLAN),
                (".github/scripts/check-windows-distribution.py", "native proof", PLAN),
                (".github/scripts/smoke-packaged-windows-studio.py", "launcher proof", PLAN),
                (".github/scripts/packaged-studio-config.toml", "fixture", PLAN),
                ("crates/weibo2gphotos/src/bin/weibo2gphotos-studio.rs", "launcher", (*LANES, "windows_packaging")),
                ("crates/weibo2gphotos/src/bin/studio/windows.rs", "launcher", (*LANES, "windows_packaging")),
                ("crates/weibo2gphotos/src/main.rs", "startup", (*LANES, "windows_updater", "windows_packaging")),
                ("crates/weibo2gphotos/assets/windows-host.manifest", "console policy", (*LANES, "windows_packaging")),
                ("crates/weibo2gphotos/assets/w2g_logo.ico", "embedded icon", (*LANES, "windows_packaging")),
                ("crates/weibo2gphotos/assets/runtime-skills/example.md", "skill", LANES),
            ]
            for path, contents, expected in cases:
                put(path, contents)
                after = commit()
                verify(prev, after, expected)
                prev = after

            # A file-mode change can alter the build/runtime contract even
            # if no Markdown bytes changed. A symlink replacement also fails wide.
            (root / "README.md").chmod(0o755)
            mode = commit()
            verify(prev, mode, PLAN)
            (root / "README.md").chmod(0o644)
            unmode = commit()
            verify(mode, unmode, PLAN)
            document = root / "docs/two\nlines.md"
            document.unlink()
            document.symlink_to("../README.md")
            link = commit()
            verify(unmode, link, PLAN)
            document.unlink()
            deleted = commit()
            verify(link, deleted, PLAN)

            platform = "crates/weibo2gphotos/src/cli/platform.rs"
            put(platform, "fn native() {}")
            removed_unix_cfg = commit()
            verify(deleted, removed_unix_cfg, ("headless", "studio", "windows"))
            put("crates/w2g-media/src/new_adapter.rs", "fn f() {}")
            removed_gpu = commit()
            verify(removed_unix_cfg, removed_gpu, (*LANES, "windows_gpu"))
            prev = removed_gpu
            # Both notices and font licenses are Windows build inputs. A
            # rename out of the embedded source location still counts.
            for path, archive in [
                ("THIRD_PARTY_NOTICES.md", "docs/archived-notices.md"),
                ("crates/w2g-studio-core/assets/fonts/OFL.txt", "docs/archived-font-license.md"),
                ("crates/w2g-studio-core/assets/fonts/BeVietnamPro-OFL.txt", "docs/archived-family-license.md"),
            ]:
                put(path, "updated license")
                edited = commit()
                verify(prev, edited, ("headless", "studio", "windows"))
                git("mv", path, archive)
                renamed = commit()
                verify(edited, renamed, ("headless", "studio", "windows"))
                git("mv", archive, path)
                restored = commit()
                verify(renamed, restored, ("headless", "studio", "windows"))
                (root / path).unlink()
                prev = commit()
                verify(restored, prev, ("headless", "studio", "windows"))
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

    def test_studio_lane_exercises_the_feature_dependent_cli_integration_target(self):
        workflow = (GUARD.parents[1] / "workflows" / "ci.yml").read_text(encoding="utf-8")
        lane = workflow.split("\n  studio:\n", 1)[1].split("\n  windows:\n", 1)[0]
        self.assertIn(
            "run: cargo test --locked -p weibo2gphotos --features gpui-studio,gpui-ui-test,studio-demo --test it",
            {line.strip() for line in lane.splitlines()},
        )

    def test_windows_lane_checks_all_targets_and_only_runs_scoped_native_tests(self):
        workflow = (GUARD.parents[1] / "workflows" / "ci.yml").read_text(encoding="utf-8")
        lane = workflow.split("\n  windows:\n", 1)[1].split("\n  fast:\n", 1)[0]
        lines = {line.strip() for line in lane.splitlines()}
        for command in [
            "cargo check --locked --workspace --all-targets --features weibo2gphotos/gpui-ui-test,weibo2gphotos/studio-demo,weibo2gphotos/native-webgpu",
            "cargo test --locked -p w2g-core -p w2g-platform -p w2g-desktop --features w2g-desktop/demo,w2g-desktop/test-support --lib --tests",
        ]:
            self.assertIn("run: " + command, lines)
        for flag, command in [
            ("windows_gpu", "cargo test --locked -p w2g-media --features native-webgpu --test it"),
            ("windows_updater", "cargo test --locked -p w2g-desktop --example windows-update-fixture"),
        ]:
            self.assertIn(f"if: needs.secrets.outputs.{flag} == 'true'\n        run: {command}\n", lane)
        package = lane.split("      - name: Verify actual modern and compatibility Windows packages", 1)[1]
        self.assertIn("if: needs.secrets.outputs.windows_packaging == 'true'", package)
        self.assertIn('RUSTFLAGS: "-C target-cpu=x86-64-v2"', package)
        self.assertIn("cargo build --locked --release -p weibo2gphotos --features native-webgpu --bins", package)
        self.assertIn("check-windows-distribution.py --finalize target/release/weibo2gphotos.exe", package)
        self.assertIn("package-distribution.py windows ", package)
        self.assertIn("package-distribution.py windows-legacy ", package)
        self.assertNotIn("--hardware-gate", package)  # Hardware parity stays in full snapshot.
        self.assertNotIn("upload-artifact", package)
        self.assertNotIn("cargo test --locked --workspace", lane)
        self.assertNotIn("studio --all", lane)
        self.assertNotIn("--hosted-safety-controls", lane)

    def test_main_scope_uses_exact_changes_and_fails_wide_on_unknown_history(self):
        with tempfile.TemporaryDirectory() as tmp:
            def git(*args):
                return subprocess.check_output(["git", "-c", "user.name=Fixture", "-c",
                                                "user.email=fixture@example.invalid", *args],
                                               cwd=tmp, text=True).strip()

            def put(path):
                target = Path(tmp, path)
                target.parent.mkdir(parents=True, exist_ok=True)
                target.write_text(target.read_text() + "x" if target.exists() else "x", encoding="utf-8")
                git("add", "-A")
                git("commit", "-qm", "fixture")
                return git("rev-parse", "HEAD")

            def verify(before, head, expected):
                actual = self.invoke("main", repo=tmp, GITHUB_EVENT_NAME="push", GITHUB_REF="refs/heads/main",
                                     BASE_SHA=before, GITHUB_SHA=head)
                self.assertEqual((actual.returncode, actual.stdout), (0, f"{str(expected).lower()}\n"), actual.stderr)

            git("init", "-qb", "main", "--template=")
            base = put("docs/ordinary.md")
            prose = put("docs/ordinary.md")
            verify(base, prose, False)
            verify("0" * 40, prose, True)
            verify("a" * 40, prose, True)
            verify("", prose, True)
            verify(prose, base, True)  # divergent/forced history
            contract = put("docs/agent-integration.md")
            verify(prose, contract, True)
            changelog = put("CHANGELOG.md")
            verify(contract, changelog, True)
            notice = put("THIRD_PARTY_NOTICES.md")
            verify(changelog, notice, True)
            verify(notice, notice, False)
            verify(base, notice, True)
            for event, ref in [("pull_request", "refs/heads/main"), ("push", "refs/tags/v1.2.3")]:
                self.assertNotEqual(self.invoke("main", repo=tmp, GITHUB_EVENT_NAME=event, GITHUB_REF=ref,
                                                BASE_SHA=base, GITHUB_SHA=notice).returncode, 0)

    def test_no_duplicate_trusted_push_or_candidate_analysis(self):
        for event, ref in [("push", "refs/heads/main"), ("push", "refs/tags/v1.2.3"),
                           ("workflow_dispatch", "refs/heads/main"), ("workflow_call", "refs/heads/main")]:
            for base in ["", "0" * 40, "unavailable"]:
                run = self.invoke("select", GITHUB_EVENT_NAME=event, BASE_SHA=base, GITHUB_REF=ref)
                self.assertEqual((run.returncode, run.stdout),
                                 (0, "".join(f"{key}=false\n" for key in PLAN)))
        self.assertNotEqual(self.invoke("select", GITHUB_EVENT_NAME="unexpected").returncode, 0)

    def test_aggregate_rejects_skipped_selected_or_invalid_results(self):
        for flags in product((False, True), repeat=len(PLAN)):
            plan = dict(zip(PLAN, (str(f).lower() for f in flags), strict=True))
            needs = {"secrets": {"result": "success", "outputs": plan}, "portable": {"result": "success"},
                     **{key: {"result": "success" if plan[key] == "true" else "skipped"} for key in LANES}}
            expected = 0 if flags[2] or not any(flags[3:]) else 1
            self.assertEqual(self.invoke("accept", RESULTS=json.dumps(needs)).returncode, expected)
        for key in needs:
            for invalid in ("failure", "cancelled", "skipped"):
                broken = needs | {key: needs[key] | {"result": invalid}}
                self.assertNotEqual(self.invoke("accept", RESULTS=json.dumps(broken)).returncode, 0)
            self.assertNotEqual(self.invoke("accept", RESULTS=json.dumps({k: v for k, v in needs.items()
                                                                           if k != key})).returncode, 0)
        for bad in [{}, {"headless": "false"}, plan | {"studio": "bogus"},
                    {k: v for k, v in plan.items() if k != "windows_gpu"},
                    plan | {"windows_updater": "bogus"}]:
            broken = needs | {"secrets": {"result": "success", "outputs": bad}}
            self.assertNotEqual(self.invoke("accept", RESULTS=json.dumps(broken)).returncode, 0)


if __name__ == "__main__":
    unittest.main()
