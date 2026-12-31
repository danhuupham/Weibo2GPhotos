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
# Either side of a platform cfg can behave differently on Windows, including
# cfg(unix), cfg(not(unix)) and multi-line target OS/family predicates.
WINDOWS_CODE = (
    r"(^|[^[:alnum:]_])(windows|unix)([^[:alnum:]_]|$)"
    r"|target_(family|os)|windows(_sys)?::|winreg::"
)
# Extend these lists when new Markdown is embedded in code or read by Rust tests.
CLI_CONTRACT_DOCS = {"README.md", "docs/cli-and-automation.md"}
HEADLESS_CONTRACT_DOCS = {"docs/reference/gphotos-rpc.md", "docs/agent-integration.md"}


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
            return dict.fromkeys(LANES, True)
        paths.append(os.fsdecode(name))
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
