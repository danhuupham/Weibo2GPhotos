#!/usr/bin/env python3
"""Timed, scoped developer checks; full hosted validation runs automatically."""

import argparse
import hashlib
import json
import os
from pathlib import Path
import platform
import re
import shutil
import subprocess
import sys
import time
import tomllib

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
NEXTEST_SUMMARY = re.compile(r"^Summary \[[^\]]+\] (\d+) tests? run: (\d+) passed(?: \(\d+ slow\))?, (\d+) skipped$")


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
    lint = commands.add_parser("lint", help="Clippy all targets with warnings denied (one package or Studio CI)")
    lint.add_argument("package", nargs="?", type=cargo_name)
    lint.add_argument("--studio", action="store_true", help="use Studio CI features; omit package for all seven packages")
    doctor = commands.add_parser("doctor", help="read-only development prerequisites check")
    doctor.add_argument("--studio", action="store_true", help="also check Studio native dependencies")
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
    studio.add_argument("--nextest", action="store_true", help="explicitly opt into Nextest process isolation (Cargo remains default)")
    args = parser.parse_args(argv)
    if args.mode == "lint" and args.package is None and not args.studio:
        parser.error("lint requires a package or --studio")
    if args.mode in ("check", "test", "lint") and args.studio and args.package is not None and args.package not in STUDIO_FEATURE_PACKAGES:
        parser.error("--studio requires a w2g-studio* crate or weibo2gphotos")
    return args


def cargo_command(args):
    if args.mode == "studio" and args.nextest:
        return nextest_command(args, "run")
    action = {"check": "check", "lint": "clippy"}.get(args.mode, "test")
    command = ["cargo", action, "--locked"]
    if args.mode == "studio":
        packages = STUDIO_PACKAGES
    elif args.mode == "lint" and args.package is None:
        packages = STUDIO_FEATURE_PACKAGES
    else:
        packages = (args.package,)
    for pkg in packages:
        command += ["-p", pkg]
    command += ["--color", "never"]
    if args.mode == "studio" or args.studio:
        command += ["--features", STUDIO]
    if args.mode == "check":
        if args.tests:
            command.append("--tests")
    elif args.mode == "lint":
        command += ["--all-targets", "--", "-D", "warnings"]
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


def nextest_command(args, action):
    command = ["cargo", "nextest", action, "--locked"]
    for pkg in STUDIO_PACKAGES:
        command += ["-p", pkg]
    command += ["--color", "never", "--features", STUDIO, "--lib", "--tests",
                "--run-ignored", "default", "--ignore-default-filter"]
    if action == "list":
        command += ["--message-format", "json"]
    else:
        command += ["--no-tests", "fail", "--retries", "0", "--no-fail-fast"]
    if args.filter is not None:
        command.append(args.filter)
    return command


def nextest_scope(listing, full):
    """Require the same seven targets and count matched, non-ignored tests."""
    suites = listing["rust-suites"]
    identities = {(suite["package-name"], suite["kind"], suite["binary-name"])
                  for suite in suites.values()}
    expected = {(pkg, "lib", pkg.replace("-", "_")) for pkg in STUDIO_PACKAGES}
    expected.add(("w2g-studio", "test", "ui"))
    if len(suites) != STUDIO_ALL_TARGET_COUNT or identities != expected:
        raise ValueError("Nextest must list every Studio crate and the UI suite.")
    matched = ignored = total = 0
    for suite in suites.values():
        suite_matched = 0
        for case in suite["testcases"].values():
            match = case["filter-match"]["status"]
            if case["ignored"] is True:
                if match == "matches":
                    raise ValueError("Nextest unexpectedly selected an ignored test.")
                ignored += 1
            elif case["ignored"] is False and match == "matches":
                suite_matched += 1
            elif case["ignored"] is not False or match != "mismatch" or full:
                raise ValueError("Nextest test selection is incomplete or invalid.")
            total += 1
        if full and (suite["status"] != "listed" or not suite_matched):
            raise ValueError("Full Nextest scope must match tests in every suite.")
        matched += suite_matched
    if not matched or (full and total != listing["test-count"]):
        raise ValueError("No non-ignored tests matched or inconsistent Nextest listing.")
    return matched, ignored


def probe(command, *, stdin=None):
    """Run only short, non-mutating version/dependency probes."""
    try:
        return subprocess.run(command, input=stdin, capture_output=True, text=True,
                              encoding="utf-8", errors="replace", cwd=ROOT,
                              env={**os.environ, "RUSTUP_AUTO_INSTALL": "0"},
                              timeout=10, check=False)
    except (OSError, subprocess.TimeoutExpired):
        return None


def successful(result):
    return result is not None and result.returncode == 0


def installed_tool(name, channel, host):
    """Bypass rustup shims: a version probe must not auto-install a toolchain."""
    executable = shutil.which(name)
    if executable is None:
        return None
    path = Path(executable)
    rustup = shutil.which("rustup")
    if rustup is not None:
        cargo_bin = Path(os.environ.get("CARGO_HOME", Path.home() / ".cargo")) / "bin"
        try:
            shim = path.samefile(rustup) or path.parent.resolve() == cargo_bin.resolve()
        except OSError:
            return None
        if shim:
            if host is None:
                return None
            home = Path(os.environ.get("RUSTUP_HOME", Path.home() / ".rustup"))
            path = home / "toolchains" / f"{channel}-{host}" / "bin" / path.name
            if not path.is_file():
                return None
    return str(path)


def windows_msvc_ready():
    if shutil.which("cl.exe"):
        return True
    # A normal PowerShell session may not have cl on PATH. Query VS Installer
    # for its actual C++ workload instead of trusting Git Bash's link.exe.
    program_files = os.environ.get("ProgramFiles(x86)")
    vswhere = shutil.which("vswhere.exe")
    if vswhere is None and program_files:
        candidate = Path(program_files) / "Microsoft Visual Studio/Installer/vswhere.exe"
        if candidate.is_file():
            vswhere = str(candidate)
    if vswhere is None:
        return False
    result = probe([vswhere, "-latest", "-products", "*", "-requires",
                    "Microsoft.VisualStudio.Component.VC.Tools.x86.x64",
                    "-property", "installationPath"])
    return successful(result) and bool(result.stdout.strip())


# Same synthetic model and pinned digest as ensure-yunet.sh.
YUNET_FILE = Path("models/face_detection_yunet_2026may.onnx")
YUNET_SHA256 = "ebafce4e3c118d6554634be5c27ab333b4c047a9a8c3faf1d7cf93101c22f0f0"


def yunet_ready():
    model = ROOT / YUNET_FILE
    try:
        # Do not follow a checkout model path into an application home or
        # read an unbounded replacement file.
        if model.resolve() != model or not model.is_file() or model.stat().st_size > 1024 * 1024:
            return False
        with model.open("rb") as stream:
            return hashlib.sha256(stream.read(1024 * 1024 + 1)).hexdigest() == YUNET_SHA256
    except (OSError, RuntimeError):
        return False


def run_doctor(studio):
    failures = 0

    def report(label, ready, hint="", *, required=True):
        nonlocal failures
        status = "OK" if ready else "MISSING" if required else "INFO"
        print(f"{status:7} {label}")
        if not ready:
            if required:
                failures += 1
            if hint:
                print(f"        {hint}")

    with (ROOT / "rust-toolchain.toml").open("rb") as stream:
        channel = tomllib.load(stream)["toolchain"]["channel"]
    system = platform.system()
    machine = platform.machine().lower()
    host = None
    if machine in ("amd64", "x86_64"):
        host = {"Linux": "x86_64-unknown-linux-gnu",
                "Windows": "x86_64-pc-windows-msvc"}.get(system)
    print(f"Read-only doctor: {system} {machine}; repository Rust {channel}")
    print("Rustup shims are bypassed; directory overrides are not resolved.")
    override = os.environ.get("RUSTUP_TOOLCHAIN")
    report("No conflicting RUSTUP_TOOLCHAIN override", not override or override in (channel, f"{channel}-{host}"),
           "Use the repository toolchain, not an override.")
    rust_hint = (f"Use matching pinned tools on PATH; install explicitly: rustup toolchain install {channel}"
                 " --profile minimal --component rustfmt,clippy")
    compiler_revision = None
    for name in ("rustc", "cargo", "rustfmt", "cargo-clippy"):
        path = installed_tool(name, channel, host)
        result = probe([path, "--version"]) if path else None
        version = result.stdout.splitlines()[0] if successful(result) and result.stdout else ""
        match = re.search(r"\(([0-9a-f]{7,40})(?: |\))", version)
        revision = match.group(1) if match else None
        if name == "rustc":
            version_ok = version.startswith(f"rustc {channel} ") and revision is not None
            compiler_revision = revision if version_ok else None
        elif name == "cargo":
            version_ok = version.startswith(f"cargo {channel} ")
        else:
            # Cargo has its own revision; rustfmt and Clippy shipped with Rust
            # identify the compiler revision, sometimes abbreviated differently.
            version_ok = bool(compiler_revision and revision
                              and version.startswith(f"{name.removeprefix('cargo-')} ")
                              and (revision.startswith(compiler_revision) or compiler_revision.startswith(revision)))
        report(f"{name}: {version or 'not available'}", version_ok, rust_hint)
    for name in ("cargo-nextest", "cargo-deny", "cargo-machete"):
        report(f"{name} (optional local full-gate tool)", shutil.which(name) is not None,
               f"Install {name} only for the checks that need it.", required=False)

    if system == "Linux":
        pkg_config = shutil.which("pkg-config")
        compiler = shutil.which("cc")
        report("pkg-config and C compiler", bool(pkg_config and compiler),
               "Install build-essential and pkg-config for the Linux build.")
        openssl = (pkg_config and compiler
                   and successful(probe([pkg_config, "--exists", "openssl"]))
                   and successful(probe([compiler, "-E", "-x", "c", "-"], stdin="#include <openssl/ssl.h>\n")))
        report("OpenSSL build headers", bool(openssl),
               "See bash .github/scripts/ensure-linux-cli-dependencies.sh (installs missing packages).")
        if studio:
            packages = ("fontconfig", "freetype2", "wayland-client", "xcb", "xkbcommon", "xkbcommon-x11")
            missing = [name for name in packages
                       if not pkg_config or not successful(probe([pkg_config, "--exists", name]))]
            report("Studio development libraries" + (f": missing {', '.join(missing)}" if missing else ""),
                   not missing, "See docs/linux.md#build-linux-studio for dependency installation.")
            loader = probe(["ldconfig", "-p"])
            vulkan = successful(loader) and "libvulkan.so.1" in loader.stdout
            drivers = any(Path("/usr/share/vulkan/icd.d").glob("*.json"))
            report("Vulkan loader and standard ICD (native Studio)", vulkan and drivers,
                   "Install libvulkan1 and the appropriate Vulkan driver for native smoke tests; "
                   "this does not measure GPU availability.", required=False)

        if os.environ.get("ORT_CACHE_DIR"):
            bash = shutil.which("bash")
            result = probe([bash, str(ROOT / ".github/scripts/ensure-linux-ort-cache.sh"), "--check"]) if bash else None
            report("Configured ORT cache (cold allowed)", successful(result),
                   "Inspect ORT_CACHE_DIR/CARGO_TARGET_DIR and run the existing repair helper only if appropriate; "
                   "it removes incomplete cache artifacts. Doctor made no changes.")
        else:
            report("ORT_CACHE_DIR explicitly configured (optional)", False,
                   "No configured cache inspected; the first build may need the pinned ORT download.", required=False)
    elif system == "Windows":
        report("MSVC C++ x64 build tools (cl or VS Installer)", windows_msvc_ready(),
               "Install MSVC C++ x64 build tools and the Windows SDK; use a developer shell if needed.")
        print("INFO    ORT cache inspection is supported for the Linux static archive only.")
    else:
        print("INFO    No native dependency checks for this unsupported host.")
    report("Pinned checkout YuNet test model (SHA-256)", yunet_ready(),
           "Fetch and verify the synthetic model with bash .github/scripts/ensure-yunet.sh.")
    print("Doctor checked development prerequisites only; no installs, repairs, builds or application data access.")
    return int(failures > 0)


def run(args):
    if args.mode == "doctor":
        return run_doctor(args.studio)
    command = cargo_command(args)
    tests = args.mode in ("test", "studio")
    nextest = args.mode == "studio" and args.nextest
    started = time.monotonic()
    expected_count = expected_ignored = 0
    nextest_summaries = []
    if nextest:
        try:
            listed = subprocess.run(nextest_command(args, "list"), cwd=ROOT, stdout=subprocess.PIPE,
                                    text=True, encoding="utf-8", errors="replace", check=False)
            if listed.returncode:
                return listed.returncode if listed.returncode > 0 else 128 - listed.returncode
            expected_count, expected_ignored = nextest_scope(json.loads(listed.stdout), args.all)
        except FileNotFoundError:
            print("Cargo is not available on PATH.", file=sys.stderr)
            return 127
        except (ValueError, KeyError, TypeError, AttributeError) as error:
            print(f"Invalid Nextest test listing: {error}", file=sys.stderr)
            return 1
    print("Scoped developer check (not the full gate):", *command, flush=True)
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
                if nextest:
                    match = NEXTEST_SUMMARY.fullmatch(line.strip())
                    if match:
                        nextest_summaries.append(tuple(map(int, match.groups())))
                elif tests:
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
    if nextest:
        if len(nextest_summaries) != 1:
            print("Nextest did not report one successful test summary.", file=sys.stderr)
            return 1
        ran, passed, skipped = nextest_summaries[0]
        if ran != expected_count or passed != expected_count or (args.all and skipped != expected_ignored):
            print("Nextest result did not match the listed test scope.", file=sys.stderr)
            return 1
    if tests and not passed:
        print("No passing tests matched this scope; check the filter and target.", file=sys.stderr)
        return 1
    if args.mode == "test" and zero_passed_summary:
        print("A test target in this scope ran zero passing tests; check the filter.", file=sys.stderr)
        return 1
    if args.mode == "studio" and not nextest and not studio_test_passed:
        print("No Studio workspace tests passed; check the filter.", file=sys.stderr)
        return 1
    if args.mode == "studio" and not nextest and args.all and (
        summaries < STUDIO_ALL_TARGET_COUNT or zero_passed_summary or not all_unfiltered
    ):
        print("Full Studio tests must report every Studio crate and the UI suite with zero filtered-out tests.", file=sys.stderr)
        return 1
    if args.mode == "check":
        print("Type-check passed; no tests were executed.")
    elif args.mode == "lint":
        print("Clippy passed; no tests were executed.")
    else:
        print(f"Scoped tests passed: {passed}")
    print("Scoped result only; required hosted CI still applies.")
    return 0


if __name__ == "__main__":
    sys.exit(run(parse_args(sys.argv[1:])))
