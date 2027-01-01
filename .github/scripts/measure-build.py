#!/usr/bin/env python3
"""Measure an existing hosted Cargo build; do not alter its result or cache."""

import argparse
import json
import os
from pathlib import Path
import shutil
import stat
import subprocess
import time

# Bound observation work on large warm targets. Size counts regular-file
# logical bytes, not unique allocated disk blocks; never follow links/junctions.
ENTRY_LIMIT = 50_000
SCAN_SECONDS = 1.0


def linked(info):
    return stat.S_ISLNK(info.st_mode) or bool(
        getattr(info, "st_file_attributes", 0) & stat.FILE_ATTRIBUTE_REPARSE_POINT
    )


def target_size(root, *, entry_limit=ENTRY_LIMIT, seconds=SCAN_SECONDS):
    deadline = time.monotonic() + seconds
    size = count = 0
    try:
        try:
            info = root.lstat()
        except FileNotFoundError:
            return {"logical_bytes": 0, "complete": True}
        if linked(info) or not stat.S_ISDIR(info.st_mode):
            return {"logical_bytes": None, "complete": False}

        pending = [root]
        while pending:
            if time.monotonic() >= deadline:
                return {"logical_bytes": size, "complete": False}
            with os.scandir(pending.pop()) as entries:
                for entry in entries:
                    if count >= entry_limit or time.monotonic() >= deadline:
                        return {"logical_bytes": size, "complete": False}
                    count += 1
                    info = entry.stat(follow_symlinks=False)
                    if linked(info):
                        continue
                    if stat.S_ISDIR(info.st_mode):
                        pending.append(entry.path)
                    elif stat.S_ISREG(info.st_mode):
                        size += info.st_size
    except OSError:
        return {"logical_bytes": None, "complete": False}
    return {"logical_bytes": size, "complete": True}


def snapshot():
    try:
        free = shutil.disk_usage(".").free
    except OSError:
        free = None
    return {"workspace_free_bytes": free, "target": target_size(Path("target"))}


def cache_match(value):
    # Pinned Swatinem/rust-cache reports false for a prefix match, miss,
    # unavailable cache service or restore error. It is NOT a miss counter.
    return {"true": "exact", "false": "not-exact"}.get(value, "unknown")


def measure(profile, command):
    before = snapshot()
    started = time.monotonic()
    try:
        result = subprocess.run(command, check=False).returncode
    except OSError:
        print("Could not start the build command.", flush=True)
        result = 1
    elapsed = round(time.monotonic() - started, 3)
    record = {
        "profile": profile,
        "cache_exact_match": cache_match(os.getenv("W2G_CARGO_CACHE_HIT")),
        "build_elapsed_seconds": elapsed,
        "exit_code": result,
        "before": before,
        "after": snapshot(),
    }
    encoded = json.dumps(record, separators=(",", ":"))
    print(f"CI_BUILD_METRICS {encoded}", flush=True)
    # The only write is the runner-provided job summary. Do not store paths
    # or build output in our diagnostics or let a failed append mask Cargo.
    if summary := os.getenv("GITHUB_STEP_SUMMARY"):
        try:
            with open(summary, "a", encoding="utf-8") as handle:
                handle.write(f"\nBuild resources ({profile}):\n\n```json\n{encoded}\n```\n")
        except OSError:
            print("Could not append build resource summary.", flush=True)
    return result if result >= 0 else 128 - result


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("profile", choices=("windows-legacy", "windows-modern", "linux-cli", "linux-studio"))
    parser.add_argument("command", nargs=argparse.REMAINDER)
    args = parser.parse_args()
    if not args.command:
        parser.error("expected a build command")
    return measure(args.profile, args.command)


if __name__ == "__main__":
    raise SystemExit(main())
