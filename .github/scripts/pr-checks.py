#!/usr/bin/env python3
"""Select PR suites and main snapshots from exact Git trees; validate required outcomes."""

import json
import os
from pathlib import PurePosixPath
import re
import subprocess
import sys

LANES = ("headless", "studio", "windows")
WINDOWS_DETAILS = ("windows_gpu", "windows_updater", "windows_packaging")
PLAN = (*LANES, *WINDOWS_DETAILS)
# Changing a known platform-neutral crate is not by itself a reason to pay for
# MSVC. Unknown crates, manifests/build scripts and unclassified paths fail wide.
PORTABLE = {
    "w2g-db", "w2g-gphotos", "w2g-media", "w2g-motion-photo", "w2g-sync",
    "w2g-weibo", "xtask", "w2g-studio", "w2g-studio-albums", "w2g-studio-core",
    "w2g-studio-monitor", "w2g-studio-photos", "w2g-studio-settings",
}
NATIVE_CRATES = {"w2g-core", "w2g-platform", "w2g-desktop", "w2g-native-time",
                 "w2g-native-webgpu", "w2g-guard-hook", "weibo2gphotos"}
# GPU/runtime profiles are compiled for every selected Windows check; run the
# slower offline inference exercise only for its owners and shared inputs.
GPU_PATH = re.compile(
    r"^crates/(?:w2g-native-webgpu/|w2g-media/(?:src/(?:yunet|inference_check)|tests/it/main\.rs)"
    r"|w2g-sync/src/(?:cpu|models|ports|screen)"
    r"|weibo2gphotos/src/cli/inference\.rs)"
)
# A desktop job, lock or platform change can affect the update reservation,
# not only the files named updates. The full native handoff runs after merge.
UPDATER_PATH = re.compile(
    r"^crates/(?:w2g-desktop/|w2g-platform/|weibo2gphotos/src/main\.rs)"
    r"|/(?:updates?[/.]|update_|windows-update)"
)
# Building and smoke-testing both actual release packages is deliberately
# restricted to their entry points and build/verification inputs. Other wide
# changes still receive the normal native checks and full main snapshot.
PACKAGING_PATH = re.compile(
    r"(?:\.github/(?:scripts/(?:package-distribution\.py|check-windows-distribution\.py"
    r"|smoke-packaged-windows-studio\.py|packaged-studio-config\.toml"
    r"|smoke-windows-studio-minimized\.py|check-windows-desktop\.py|pr-checks\.py)"
    r"|workflows/(?:ci|snapshot)\.yml)"
    r"|crates/weibo2gphotos/(?:Cargo\.toml|build\.rs|src/main\.rs"
    r"|assets/(?:windows-host\.manifest|w2g_logo\.ico)"
    r"|src/bin/(?:weibo2gphotos-studio\.rs|studio/.+)))"
)
GPU_CODE = r"native[_-]webgpu|InferenceDevice"
WINDOWS_NAME = re.compile(r"(windows|win32|\.ps1$|\.manifest$|/updates?[/.]|/update_|/tray[/.]|/shell/window)")
# Either side of a platform cfg can behave differently on Windows, including
# cfg(unix), cfg(not(unix)) and multi-line target OS/family predicates.
WINDOWS_CODE = (
    r"(^|[^[:alnum:]_])(windows|unix)([^[:alnum:]_]|$)"
    r"|target_(family|os)|windows(_sys)?::|winreg::"
)
# Extend these lists when new Markdown is embedded in code or read by Rust tests.
CLI_CONTRACT_DOCS = {"README.md", "docs/cli-and-automation.md"}
HEADLESS_CONTRACT_DOCS = {"docs/reference/gphotos-rpc.md", "docs/agent-integration.md"}


def source_matches(rev, pattern):
    # Read both immutable trees. An edit inside an existing cfg(windows) block
    # may not mention Windows on a changed line; deletions must also count.
    result = subprocess.run(["git", "grep", "-Ilz", "-E", pattern, rev, "--", "*.rs"],
                            stdout=subprocess.PIPE, check=False)
    if result.returncode not in (0, 1):
        result.check_returncode()
    return {os.fsdecode(row.split(b":", 1)[1]) for row in result.stdout.split(b"\0") if row}


def classify(paths, native_sources, gpu_sources=()):
    result = dict.fromkeys(PLAN, False)
    for name in paths:
        p = PurePosixPath(name)
        parts = p.parts
        # The Windows host embeds these repository inputs via build.rs, not
        # just the Markdown docs or fonts in the release archive.
        if (name == "THIRD_PARTY_NOTICES.md"
                or (p.parent.as_posix() == "crates/w2g-studio-core/assets/fonts"
                    and p.name.endswith("OFL.txt"))):
            result.update(dict.fromkeys(LANES, True))
            continue
        if name in CLI_CONTRACT_DOCS:
            result["headless"] = result["studio"] = True
            continue
        if name in HEADLESS_CONTRACT_DOCS:
            result["headless"] = True
            continue
        if p.suffix == ".md" and (len(parts) == 1 or parts[0] == "docs"):
            continue
        result["headless"] = True
        # CLI integration and dispatch can exercise the gpui-studio feature.
        # Only xtask's implementation has no Studio entry point.
        if not name.startswith("crates/xtask/src/"):
            result["studio"] = True
        cli = name.startswith(("crates/weibo2gphotos/src/cli/", "crates/weibo2gphotos/tests/it/"))
        wide = (len(parts) < 3 or parts[0] != "crates" or parts[1] not in PORTABLE | NATIVE_CRATES
                or p.name in {"Cargo.toml", "build.rs"} or p.suffix in {".c", ".cpp", ".h", ".hpp", ".rc"})
        gpu = bool(GPU_PATH.search(name)) or (name in gpu_sources and parts[:2] != ("crates", "xtask"))
        updater = bool(UPDATER_PATH.search(name))
        packaging = bool(PACKAGING_PATH.fullmatch(name))
        if (wide or (parts[1] not in PORTABLE and not cli)
                or WINDOWS_NAME.search(name) or name in native_sources or gpu or updater or packaging):
            result["windows"] = True
            result["windows_gpu"] |= wide or gpu
            result["windows_updater"] |= wide or updater
            result["windows_packaging"] |= packaging
    return result


def select(event, base, head):
    # CI called from a snapshot retains the caller's push/tag or manual event.
    # Those callers own the native matrix; docs-only main calls just the fast checks.
    if event in {"push", "workflow_dispatch", "workflow_call"}:
        return dict.fromkeys(PLAN, False)
    if event != "pull_request":
        raise ValueError("unexpected CI trigger")
    if not all(re.fullmatch(r"[0-9a-f]{40}", rev or "") for rev in (base, head)):
        raise ValueError("invalid pull request merge/base SHA")
    # Compare base to the exact synthetic merge SHA used by Actions, not the
    # fork branch or the remote's latest state. Fail closed on missing history.
    subprocess.run(["git", "merge-base", "--is-ancestor", base, head], check=True)
    return select_changes(base, head)


def select_changes(base, head, *, snapshot=False):
    raw = subprocess.check_output(["git", "diff", "--no-renames", "--raw", "-z", base, head, "--"])
    # --no-renames produces one metadata/path pair per changed entry. Keep
    # names NUL-separated (a Markdown path may contain tabs/newlines) and
    # fail wide for executable/link/submodule metadata instead of calling
    # such a diff documentation-only.
    if raw and not raw.endswith(b"\0"):
        raise ValueError("unterminated Git diff metadata")
    entries = raw.split(b"\0")[:-1]
    paths = []
    for meta, name in zip(entries[::2], entries[1::2], strict=True):
        old_mode, new_mode, _, _, status = meta.removeprefix(b":").split()
        if not meta.startswith(b":") or not name or status not in {b"A", b"D", b"M", b"T"}:
            raise ValueError("unexpected Git diff metadata")
        if (status == b"T" or old_mode not in {b"000000", b"100644"}
                or new_mode not in {b"000000", b"100644"}):
            return dict.fromkeys(PLAN, True)
        paths.append(os.fsdecode(name))
    if snapshot and "CHANGELOG.md" in paths:
        # Every package binds the changelog, including the compatibility ZIP digest.
        return dict.fromkeys(PLAN, True)
    native = source_matches(base, WINDOWS_CODE) | source_matches(head, WINDOWS_CODE)
    gpu = source_matches(base, GPU_CODE) | source_matches(head, GPU_CODE)
    return classify(paths, native, gpu)


def main_changed(before, head):
    if not re.fullmatch(r"[0-9a-f]{40}", head or ""):
        raise ValueError("invalid main SHA")
    # Initial pushes, missing history and divergent histories cannot prove a
    # documentation-only change. Select the complete snapshot conservatively.
    if not re.fullmatch(r"[0-9a-f]{40}", before or "") or before == "0" * 40:
        return True
    if subprocess.run(["git", "merge-base", "--is-ancestor", before, head], check=False).returncode:
        return True
    return any(select_changes(before, head, snapshot=True).values())


def accepted(needs):
    if set(needs) != {"secrets", "portable", *LANES}:
        return False
    if any(needs[j].get("result") != "success" for j in ("secrets", "portable")):
        return False
    plan = needs["secrets"].get("outputs", {})
    if set(plan) != set(PLAN) or any(value not in {"true", "false"} for value in plan.values()):
        return False
    if plan["windows"] == "false" and any(plan[key] == "true" for key in WINDOWS_DETAILS):
        return False
    for lane in LANES:
        expected = {"true": "success", "false": "skipped"}.get(plan.get(lane))
        if expected is None or needs[lane].get("result") != expected:
            return False
    return True


if __name__ == "__main__":
    if sys.argv[1:] == ["select"]:
        for key, run in select(os.environ["GITHUB_EVENT_NAME"], os.getenv("BASE_SHA"), os.getenv("GITHUB_SHA")).items():
            print(f"{key}={str(run).lower()}")
    elif sys.argv[1:] == ["main"]:
        if os.environ["GITHUB_EVENT_NAME"] != "push" or os.environ["GITHUB_REF"] != "refs/heads/main":
            raise ValueError("main snapshot requires a main push")
        print(str(main_changed(os.getenv("BASE_SHA"), os.getenv("GITHUB_SHA"))).lower())
    elif sys.argv[1:] == ["accept"]:
        if not accepted(json.loads(os.environ["RESULTS"])):
            sys.exit("Required checks were missing, skipped, cancelled or unsuccessful.")
    else:
        sys.exit("Usage: pr-checks.py select|main|accept")
