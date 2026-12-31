#!/usr/bin/env python3
"""Select automatic PR suites from the tested merge tree; validate their exact outcomes."""

import json
import os
from pathlib import PurePosixPath
import re
import subprocess
import sys

LANES = ("headless", "studio", "windows")
# Changing a known platform-neutral crate is not by itself a reason to pay for
# MSVC. Unknown crates, manifests/build scripts and unclassified paths fail wide.
PORTABLE = {
    "w2g-db", "w2g-gphotos", "w2g-media", "w2g-motion-photo", "w2g-sync",
    "w2g-weibo", "xtask", "w2g-studio", "w2g-studio-albums", "w2g-studio-core",
    "w2g-studio-monitor", "w2g-studio-photos", "w2g-studio-settings",
}
WINDOWS_NAME = re.compile(r"(windows|win32|\.ps1$|\.manifest$|/updates?[/.]|/update_|/tray[/.]|/shell/window)")
WINDOWS_CODE = r"cfg[^;]*(windows|target_family.*windows)|std::os::windows|windows(_sys)?::|winreg::"


def windows_sources(rev):
    # Read both immutable trees. An edit inside an existing cfg(windows) block
    # may not mention Windows on a changed line; deletions must also count.
    result = subprocess.run(["git", "grep", "-Ilz", "-E", WINDOWS_CODE, rev, "--", "*.rs"],
                            stdout=subprocess.PIPE, check=False)
    if result.returncode not in (0, 1):
        result.check_returncode()
    return {os.fsdecode(row.split(b":", 1)[1]) for row in result.stdout.split(b"\0") if row}


def classify(paths, native_sources):
    result = dict.fromkeys(LANES, False)
    for name in paths:
        p = PurePosixPath(name)
        parts = p.parts
        if p.suffix == ".md" and (len(parts) == 1 or parts[0] == "docs"):
            continue
        result["headless"] = True
        # Tooling/CLI-only changes still get workspace lint and tests.
        cli = name.startswith(("crates/weibo2gphotos/src/cli/", "crates/weibo2gphotos/tests/it/"))
        if not (cli or name.startswith("crates/xtask/src/")):
            result["studio"] = True
        if (len(parts) < 3 or parts[0] != "crates" or (parts[1] not in PORTABLE and not cli)
                or p.name in {"Cargo.toml", "build.rs"} or p.suffix in {".c", ".cpp", ".h", ".hpp", ".rc"}
                or WINDOWS_NAME.search(name)
                or name in native_sources):
            result["windows"] = True
    return result


def select(event, base, head):
    # CI called from a snapshot retains the caller's push/tag or manual event.
    # Ordinary main pushes (including initial or forced pushes) need no diff:
    # protection checked the PR; a release validates its own complete matrix.
    if event in {"push", "workflow_dispatch", "workflow_call"}:
        return dict.fromkeys(LANES, False)
    if event != "pull_request":
        raise ValueError("unexpected CI trigger")
    if not all(re.fullmatch(r"[0-9a-f]{40}", rev or "") for rev in (base, head)):
        raise ValueError("invalid pull request merge/base SHA")
    # Compare base to the exact synthetic merge SHA used by Actions, not the
    # fork branch or the remote's latest state. Fail closed on missing history.
    subprocess.run(["git", "merge-base", "--is-ancestor", base, head], check=True)
    raw = subprocess.check_output(["git", "diff", "--no-renames", "--name-only", "-z", base, head, "--"])
    paths = [os.fsdecode(name) for name in raw.split(b"\0") if name]
    return classify(paths, windows_sources(base) | windows_sources(head))


def accepted(needs):
    if set(needs) != {"secrets", "portable", *LANES}:
        return False
    if any(needs[j].get("result") != "success" for j in ("secrets", "portable")):
        return False
    plan = needs["secrets"].get("outputs", {})
    for lane in LANES:
        expected = {"true": "success", "false": "skipped"}.get(plan.get(lane))
        if expected is None or needs[lane].get("result") != expected:
            return False
    return True


if __name__ == "__main__":
    if sys.argv[1:] == ["select"]:
        for key, run in select(os.environ["GITHUB_EVENT_NAME"], os.getenv("BASE_SHA"), os.getenv("GITHUB_SHA")).items():
            print(f"{key}={str(run).lower()}")
    elif sys.argv[1:] == ["accept"]:
        if not accepted(json.loads(os.environ["RESULTS"])):
            sys.exit("Required checks were missing, skipped, cancelled or unsuccessful.")
    else:
        sys.exit("Usage: pr-checks.py select|accept")
