#!/usr/bin/env python3
"""Timed, scoped developer checks; full hosted validation runs automatically."""

import argparse
from pathlib import Path
import re
import subprocess
import sys
import time

ROOT = Path(__file__).resolve().parents[2]
STUDIO = "gpui-ui-test,studio-demo"  # Match Windows synthetic Studio CI.
STUDIO_PACKAGES = (
    "w2g-studio-core",
    "w2g-studio-albums",
    "w2g-studio-photos",
    "w2g-studio-settings",
    "w2g-studio-monitor",
    "w2g-studio",
)
STUDIO_FEATURE_PACKAGES = (*STUDIO_PACKAGES, "weibo2gphotos")
# Six Studio crate --lib targets plus the cross-workspace w2g-studio --test ui binary.
STUDIO_ALL_TARGET_COUNT = len(STUDIO_PACKAGES) + 1
SUMMARY = re.compile(r"^test result: ok\. (\d+) passed;")
UNFILTERED_SUMMARY = re.compile(r"; 0 filtered out(?:;|$)")
PASSING_TEST = re.compile(r"^test .+ \.\.\. ok$")


def cargo_name(value):
    if not re.fullmatch(r"[A-Za-z0-9][A-Za-z0-9_-]*", value):
        raise argparse.ArgumentTypeError("expected a Cargo package or target name")
    return value


def test_filter(value):
    if not value.strip() or value.startswith("-"):
        raise argparse.ArgumentTypeError("expected a nonempty test-name filter, not a flag")
    return value


def parse_args(argv):
    parser = argparse.ArgumentParser(description=__doc__)
    commands = parser.add_subparsers(dest="mode", required=True)
    check = commands.add_parser("check", help="type-check one package without linking final binaries")
    check.add_argument("package", type=cargo_name)
    check.add_argument("--tests", action="store_true", help="also type-check test targets")
    check.add_argument("--studio", action="store_true", help="use Studio CI features (Studio crates or weibo2gphotos)")
    test = commands.add_parser("test", help="execute a filtered test in exactly one target")
    test.add_argument("package", type=cargo_name)
    test.add_argument("filter", type=test_filter)
    test.add_argument("--studio", action="store_true", help="use Studio CI features for this test target")
    target = test.add_mutually_exclusive_group(required=True)
    target.add_argument("--lib", action="store_true")
    target.add_argument("--bin", type=cargo_name, metavar="NAME")
    target.add_argument("--test", type=cargo_name, metavar="NAME")
    studio = commands.add_parser("studio", help="execute filtered or all Studio crate library and UI integration tests with the Studio CI feature set")
    scope = studio.add_mutually_exclusive_group(required=True)
    scope.add_argument("filter", nargs="?", type=test_filter)
    scope.add_argument("--all", action="store_true", help="execute the entire Studio library and UI integration test suite")
    args = parser.parse_args(argv)
    if args.mode != "studio" and args.studio and args.package not in STUDIO_FEATURE_PACKAGES:
        parser.error("--studio requires a w2g-studio* crate or weibo2gphotos")
    return args


def cargo_command(args):
    action = "check" if args.mode == "check" else "test"
    command = ["cargo", action, "--locked"]
    if args.mode == "studio":
        for pkg in STUDIO_PACKAGES:
            command += ["-p", pkg]
    else:
        command += ["-p", args.package]
    command += ["--color", "never"]
    if args.mode == "studio" or args.studio:
        command += ["--features", STUDIO]
    if args.mode == "check":
        if args.tests:
            command.append("--tests")
    else:
        if args.mode == "studio":
            command += ["--lib", "--tests"]
        elif args.lib:
            command.append("--lib")
        elif args.bin:
            command += ["--bin", args.bin]
        else:
            command += ["--test", args.test]
        command.append("--")
        if args.filter is not None:
            command.append(args.filter)
        command += ["--format", "pretty", "--color", "never"]
    return command


def run(args):
    command = cargo_command(args)
    print("Scoped developer check (not the full gate):", *command, flush=True)
    started = time.monotonic()
    passed = 0
    summaries = 0
    zero_passed_summary = False
    all_unfiltered = True
    studio_test_passed = False
    try:
        with subprocess.Popen(command, cwd=ROOT, stdout=subprocess.PIPE, stderr=subprocess.STDOUT,
                              text=True, encoding="utf-8", errors="replace") as process:
            for line in process.stdout:
                print(line, end="", flush=True)
                if args.mode != "check":
                    stripped = line.strip()
                    match = SUMMARY.match(stripped)
                    if match:
                        count = int(match.group(1))
                        passed += count
                        summaries += 1
                        if count == 0:
                            zero_passed_summary = True
                        if not UNFILTERED_SUMMARY.search(stripped):
                            all_unfiltered = False
                    if PASSING_TEST.fullmatch(stripped):
                        studio_test_passed = True
            code = process.wait()
    except FileNotFoundError:
        print("Cargo is not available on PATH.", file=sys.stderr)
        return 127
    print(f"Scoped command elapsed: {time.monotonic() - started:.2f}s", flush=True)
    if code:
        return code if code > 0 else 128 - code
    if args.mode != "check" and not passed:
        print("No passing tests matched this scope; check the filter and target.", file=sys.stderr)
        return 1
    if args.mode == "test" and zero_passed_summary:
        print("A test target in this scope ran zero passing tests; check the filter.", file=sys.stderr)
        return 1
    if args.mode == "studio" and not studio_test_passed:
        print("No Studio workspace tests passed; check the filter.", file=sys.stderr)
        return 1
    if args.mode == "studio" and args.all and (
        summaries < STUDIO_ALL_TARGET_COUNT or zero_passed_summary or not all_unfiltered
    ):
        print("Full Studio tests must report every Studio crate and the UI suite with zero filtered-out tests.", file=sys.stderr)
        return 1
    if args.mode == "check":
        print("Type-check passed; no tests were executed.")
    else:
        print(f"Scoped tests passed: {passed}")
    print("Scoped result only; required hosted CI still applies.")
    return 0


if __name__ == "__main__":
    sys.exit(run(parse_args(sys.argv[1:])))
