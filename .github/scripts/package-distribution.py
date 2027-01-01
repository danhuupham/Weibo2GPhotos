#!/usr/bin/env python3
"""Make one portable payload from explicitly named release binaries and repository files."""

import argparse
import hashlib
import json
import os
from pathlib import Path
import re
import shutil
import subprocess
import sys
import tarfile
import tempfile
import tomllib
from zipfile import ZIP_DEFLATED, ZipFile

PACKAGES = {
    "windows": "weibo2gphotos-windows-x86_64",
    "windows-legacy": "weibo2gphotos-windows-legacy-x86_64",
    "linux-studio": "weibo2gphotos-studio-linux-x86_64",
    "linux-cli": "weibo2gphotos-linux-x86_64",
}
ROOT = Path(__file__).resolve().parents[2]
DAWN_LICENSE = Path("crates/w2g-native-webgpu/include/LICENSE")
# ort-sys rc.15 WebGPU archive for x86_64-unknown-linux-gnu, SHA256 28903773…52f959.
DAWN_LINUX_SHA256 = "c8f5d561f502b40a119fba5091d45174dcb8940c4685cd1607c6ee035de4fc42"


def file_digest(path):
    with path.open("rb") as stream:
        return hashlib.file_digest(stream, "sha256").hexdigest()


def finalize_windows_host(root, source, output):
    subprocess.run([sys.executable, "-I", "-B", str(root / ".github/scripts/check-windows-distribution.py"),
                    "--finalize", str(source), str(output)], check=True)


def stage(root, binaries, folder, kind, commit, version):
    """Never recurse through target, user home, database, model, or configuration paths."""
    if not re.fullmatch(r"[0-9a-f]{40}", commit) or not re.fullmatch(r"(0|[1-9]\d*)\.(0|[1-9]\d*)\.(0|[1-9]\d*)", version, re.ASCII):
        raise ValueError("invalid release commit/version")
    windows = kind.startswith("windows")
    files = [(root / name, Path(name), False) for name in ("LICENSE", "CHANGELOG.md", "config.example.toml")]
    entries = ["weibo2gphotos.exe" if windows else "weibo2gphotos"]
    if kind == "windows-legacy":
        entries.append("weibo2gphotos-studio.exe")
    files.extend((binaries / name, Path(name), True) for name in entries)
    if kind == "windows-legacy":
        # ort-sys 2.0.0-rc.15 links ONNX Runtime 1.31 statically; its signed
        # DirectML 1.15.4 x64 DLL is identical to Microsoft's NuGet binary.
        # Cargo may create a symlink to its verified runtime cache; pin content
        # before following it. Reject a runtime upgrade until notices are checked.
        runtime = binaries / "DirectML.dll"
        if file_digest(runtime) != "9c9e6d822561c6c41b90e6994b3e8857cf1d66dbfb1e0c4c799c7c89b4e92da1":
            raise ValueError("unexpected DirectML.dll; check pinned Microsoft runtime and notices")
        files.append((runtime.resolve(strict=True), Path("DirectML.dll"), False))
    runtime_notices = ["onnxruntime/LICENSE.txt", "onnxruntime/ThirdPartyNotices.txt"]
    if kind != "windows-legacy":
        files.append((root / DAWN_LICENSE, DAWN_LICENSE, False))
    if windows:
        runtime_notices += ["directml/LICENSE.txt", "directml/LICENSE-CODE.txt", "directml/ThirdPartyNotices.txt",
                            "dxc/LICENSE.txt", "dxc/ThirdPartyNotices.txt"]
    else:
        dawn = binaries / "libwebgpu_dawn.so"
        if file_digest(dawn) != DAWN_LINUX_SHA256:
            raise ValueError("unexpected libwebgpu_dawn.so; check the pinned ORT archive and notices")
        files.append((dawn.resolve(strict=True), Path("lib/libwebgpu_dawn.so"), False))
    for rel in runtime_notices:
        path = Path("licenses/runtime") / rel
        files.append((root / path, path, False))
    if kind != "linux-cli":
        for pattern in ("licenses/*.txt", "licenses/themes/*.txt", "crates/w2g-studio-core/assets/fonts/*OFL.txt"):
            notices = sorted(root.glob(pattern))
            if not notices:
                raise ValueError(f"missing Studio license notices: {pattern}")
            files.extend((p, p.relative_to(root), False) for p in notices)
    folder.mkdir()
    for src, rel, executable in files:
        if not src.is_file() or src.is_symlink():
            raise ValueError(f"expected a regular build input: {rel}")
        dest = folder / rel
        dest.parent.mkdir(parents=True, exist_ok=True)
        if windows and rel == Path("weibo2gphotos.exe"):
            finalize_windows_host(root, src, dest)
        else:
            shutil.copyfile(src, dest)
        dest.chmod(0o755 if executable else 0o644)
    docs = f"https://github.com/danhuupham/Weibo2GPhotos/blob/{commit}"
    # The source README assumes a checkout. Ship usable offline instructions and
    # pin supplementary links to this build, not moving main or missing files.
    entry = {
        "windows": "Double-click `weibo2gphotos.exe` for Studio, or run `.\\weibo2gphotos.exe --help` in a terminal. Windows 11 24H2 / Server 2025 (build 26100) or later. For GPU inference, the EXE unpacks its verified WebGPU runtime into your local app-data cache. It does not download DLLs. Run `weibo2gphotos.exe --licenses` for the embedded notices.",
        "windows-legacy": "Double-click `weibo2gphotos-studio.exe` for Studio, or run `.\\weibo2gphotos.exe --help` for the CLI. Keep both EXEs and DirectML.dll together.",
        "linux-studio": "Run `./weibo2gphotos app` for Studio and `./weibo2gphotos --help` for the CLI. A graphical X11 or Wayland session and working Vulkan driver are required.",
        "linux-cli": "Run `./weibo2gphotos --help`. This headless package does not include Studio. Keep the lib directory beside the binary.",
    }[kind]
    readme = (f"# Weibo2GPhotos {version}\n\n{entry}\n\n"
              "Extract into a new program folder, not over your library. To update, quit Studio "
              "(also quit the Windows tray) and stop CLI jobs. Back up your app home and original "
              "binaries; replace only program files. Keep the same app home, installation path, "
              "configuration, database and credentials. config.example.toml is not an update.\n\n"
              f"[Install, update and back up]({docs}/docs/distributions.md) · "
              f"[Linux runtime and setup]({docs}/docs/linux.md) · "
              "[Build identity](BUILD-INFO.txt) · [Changelog](CHANGELOG.md) · [Notices](THIRD_PARTY_NOTICES.md)\n")
    (folder / "README.md").write_text(readme, encoding="utf-8", newline="\n")
    # Keep included license links usable offline; point source references and
    # notices for other platforms to their exact upstream tree instead.
    notices = (root / "THIRD_PARTY_NOTICES.md").read_text(encoding="utf-8")
    def resolve_link(match):
        rel = match[1]
        return match[0] if (folder / rel).is_file() else f"]({docs}/{rel})"
    notices = re.sub(r"\]\(((?:crates|licenses)/[^)\s]+)\)", resolve_link, notices)
    (folder / "THIRD_PARTY_NOTICES.md").write_text(notices, encoding="utf-8", newline="\n")
    (folder / "BUILD-INFO.txt").write_text(f"version={version}\ncommit={commit}\npackage={PACKAGES[kind]}\n", encoding="utf-8", newline="\n")


def smoke_inference(run, home, model, kind):
    """Exercise the shipped executable, actual pinned model, and only generated pixels."""
    def infer(device):
        result = run("inference", "check", "--model", str(model), "--device", device, "--json")
        if result.returncode:
            raise ValueError(f"packaged offline {device} inference failed ({result.returncode})")
        row = json.loads(result.stdout)
        if (row.get("requested_device") != device or row.get("effective_backend") not in {"cpu", "webgpu"}
                or type(row.get("face_count")) is not int or row["face_count"] < 1):
            raise ValueError("unexpected offline inference diagnostic")
        backend, actual = row["effective_backend"], row.get("effective_device")
        known_gpu = isinstance(actual, str) and actual.startswith("gpu:") and len(actual) > 4
        # Auto can use a physical GPU that has no trustworthy persistent identity.
        valid = (actual == "cpu" if backend == "cpu" else known_gpu or (device == "auto" and actual is None))
        if "effective_device" not in row or not valid:
            raise ValueError("inconsistent effective inference device")
        return backend, actual, row["face_count"]

    cache = Path(home) / "Weibo2GPhotos-WebGPU"
    if kind == "windows":
        for dll in ("webgpu_dawn.dll", "dxcompiler.dll"):
            (Path(home) / dll).write_bytes(b"invalid CWD decoy")
    cpu, cpu_key, count = infer("cpu")
    if (cpu, cpu_key) != ("cpu", "cpu") or cache.exists():
        raise ValueError("forced CPU unexpectedly initialized WebGPU")
    auto_backend, _, auto_count = infer("auto")
    if count != auto_count:
        raise ValueError("CPU and automatic inference disagreed on the synthetic input")
    inventory = run("inference", "list", "--json")
    if inventory.returncode:
        raise ValueError("packaged offline GPU enumeration failed")
    devices = json.loads(inventory.stdout)
    if not isinstance(devices, list):
        raise ValueError("unexpected packaged GPU inventory")
    for item in devices:
        if (not isinstance(item, dict) or not item.get("name") or not isinstance(item.get("device"), str)
                or not item["device"].startswith("gpu:")
                or infer(item["device"]) != ("webgpu", item["device"], count)):
            raise ValueError("advertised adapter did not run real WebGPU inference")
    if not devices and auto_backend == "cpu":
        print("No usable physical GPU. Verified CPU and automatic fallback; hardware parity NOT TESTED.")
    elif not devices:
        print("Auto used an unnamed physical GPU; per-device selection NOT TESTED.")
    if kind == "windows":
        staged = cache / "ort-1.31-e52287a4"
        for name, expected in (("webgpu_dawn.dll", "e894993b3a840f358862d2d71ecf39cdc4c3cef9e8fccc9777ccfac2fb955525"),
                               ("dxcompiler.dll", "c38231ce775691d23b69771bff3b46c47cd1c54ebb4da926f4f5aec4dea4b314")):
            path = staged / name
            if file_digest(path) != expected:
                raise ValueError("portable WebGPU payload does not match the upstream archive")
        (staged / "webgpu_dawn.dll").write_bytes(b"invalid cache decoy")
        if infer("auto") != ("cpu", "cpu", count) or infer("cpu") != ("cpu", "cpu", count):
            raise ValueError("CPU fallback failed with a damaged WebGPU cache")
    return bool(devices) or auto_backend == "webgpu"


def smoke_workflow(run, home):
    """Exercise the packaged CLI without opening a library or sharing private data."""
    home = Path(home).resolve()
    initial = set(home.iterdir())
    library = home / "workflow fixture"
    workspace = home / "agent instructions"
    default = library / "agent"
    marker = "W2G_PRIVATE_WORKFLOW_SMOKE_MARKER"
    latest = f"# Synthetic private workflow\n{marker} explicit workspace\n"
    default_latest = f"# Synthetic private workflow\n{marker} default workspace\n"

    def request(command, directory=None):
        args = ["--home", str(library), "workflow", command]
        if directory is not None:
            args.append(str(directory))
        return run(*args, "--json")

    def response(result):
        if result.returncode:
            raise ValueError("packaged workflow command failed")
        return json.loads(result.stdout)

    def setup(directory, selected, created):
        result = request("setup", directory)
        if (response(result) != {"ok": True, "created": created, "directory": str(selected),
                                 "instructions": str(selected / "AGENTS.md")}
                or marker in result.stderr):
            raise ValueError("packaged workflow returned an invalid setup receipt")

    def current(directory, selected, expected):
        result = request("show", directory)
        if (response(result) != {"ok": True, "markdown": expected}
                or (selected / "AGENTS.md").read_bytes() != expected.encode("utf-8")):
            raise ValueError("packaged workflow did not return the latest unchanged instructions")

    if request("show", workspace).returncode == 0 or workspace.exists() or library.exists():
        raise ValueError("packaged workflow read created a workspace or library")
    setup(workspace, workspace, True)
    note = workspace / "AGENTS.md"
    starter = note.read_text(encoding="utf-8")
    if "workflow show" not in starter or "skills show library-ops" not in starter:
        raise ValueError("packaged workflow did not install the operational instructions")
    current(workspace, workspace, starter)
    note.write_text(latest, encoding="utf-8", newline="\n")
    setup(workspace, workspace, False)
    current(workspace, workspace, latest)
    if library.exists() or list(workspace.iterdir()) != [note]:
        raise ValueError("packaged workflow touched the library or wrote unexpected files")

    setup(None, default, True)
    default_note = default / "AGENTS.md"
    default_text = default_note.read_text(encoding="utf-8")
    current(None, default, default_text)
    if marker in default_text:
        raise ValueError("packaged workflow copied a private note to another workspace")
    default_note.write_text(default_latest, encoding="utf-8", newline="\n")
    setup(None, default, False)
    current(None, default, default_latest)
    current(workspace, workspace, latest)
    guide = run("--home", str(library), "skills", "guide")
    if guide.returncode or marker in guide.stdout or marker in guide.stderr:
        raise ValueError("packaged public guide leaked private instructions")
    if (set(home.iterdir()) != initial | {library, workspace} or list(library.iterdir()) != [default]
            or list(default.iterdir()) != [default_note] or list(workspace.iterdir()) != [note]):
        raise ValueError("packaged workflow initialized library state or wrote unexpected files")


def smoke(extracted, kind, version, model=None):
    windows = kind.startswith("windows")
    binary = extracted / ("weibo2gphotos.exe" if windows else "weibo2gphotos")
    with tempfile.TemporaryDirectory() as home:
        if kind == "windows":
            # Smoke the actual deliverable alone, not the CI carrier's files.
            solo = Path(home) / "program"
            solo.mkdir()
            binary = Path(shutil.copyfile(binary, solo / binary.name))
        env = dict(W2G_HOME=home, HOME=home, LOCALAPPDATA=home, USERPROFILE=home,
                   XDG_CONFIG_HOME=home, TMP=home, TEMP=home, LC_ALL="C")
        if windows:
            # Don't accidentally find a developer/build-only DLL in PATH.
            env["SystemRoot"] = os.environ["SystemRoot"]
            env["WINDIR"] = env["SystemRoot"]
            env["PATH"] = str(Path(env["SystemRoot"]) / "System32")
        else:
            env["PATH"] = os.defpath
        def run(*args):
            return subprocess.run([binary, *args], cwd=home, env=env, capture_output=True, encoding="utf-8",
                                  timeout=120 if args[:1] == ("inference",) else 30)
        result = run("--version")
        if result.returncode != 0 or result.stdout.strip().split()[-1:] != [version]:
            raise ValueError("extracted CLI version disagrees with package version")
        for args in (("--help",), ("watch", "--help"), ("app", "--help"), ("workflow", "--help")):
            if run(*args).returncode != 0:
                raise ValueError(f"extracted CLI failed: {args}")
        if run("mcp", "--help").returncode == 0:
            raise ValueError("extracted CLI still exposes the removed MCP command")
        smoke_workflow(run, home)
        print("Packaged CLI: offline agent workspace setup and latest-note read passed.")
        physical = (smoke_inference(run, home, model, kind)
                    if model is not None and kind != "windows-legacy" else False)
        if kind == "windows":
            # Verify actual text in the smoke-tested EXE without relying on any
            # relative notice paths or a developer checkout at runtime.
            result = run("--licenses")
            license_files = [extracted / "LICENSE", extracted / DAWN_LICENSE, *sorted((extracted / "licenses").rglob("*.txt")),
                             *sorted((extracted / "crates").rglob("*OFL.txt"))]
            if result.returncode or any(
                f"===== {p.relative_to(extracted).as_posix()} =====\n{p.read_text(encoding='utf-8')}"
                not in result.stdout for p in license_files
            ):
                raise ValueError("portable EXE did not print its complete offline license notices")
        if not windows:
            empty = Path(home) / "no-credentials"
            empty.mkdir(mode=0o700)
            env["W2G_CREDENTIALS_DIR"] = str(empty)
            if run("--home", home, "auth", "status", "--json").returncode:
                raise ValueError("extracted CLI failed offline account status")
        invalid = run("--not-a-weibo2gphotos-option")
        if invalid.returncode == 0 or not invalid.stderr.strip():
            raise ValueError("extracted CLI did not return a parse error on stderr")
        return physical


def pack(root, binaries, output, kind, commit, version, *, verify=True, model=None, hardware_gate=False):
    name = PACKAGES[kind]
    windows = kind.startswith("windows")
    output.mkdir(parents=True, exist_ok=True)
    archive = output / (name + (".zip" if windows else ".tar.gz"))
    with tempfile.TemporaryDirectory() as scratch:
        base = Path(scratch)
        folder = base / name
        stage(root, binaries, folder, kind, commit, version)
        paths = sorted(p for p in folder.rglob("*") if p.is_file())
        # Read only the known stage. Archive links or unrelated runner files cannot leak in.
        if windows:
            with ZipFile(archive, "w", compression=ZIP_DEFLATED, compresslevel=6) as out:
                for p in paths:
                    out.write(p, p.relative_to(base).as_posix())
        else:
            with tarfile.open(archive, "w:gz", compresslevel=6) as out:
                for p in paths:
                    out.add(p, arcname=p.relative_to(base).as_posix(), recursive=False)
        if verify:
            target = base / "smoke"
            if windows:
                with ZipFile(archive) as src:
                    src.extractall(target)
            else:
                with tarfile.open(archive) as src:
                    src.extractall(target, filter="data")
            physical = smoke(target / name, kind, version, model)
            if physical and hardware_gate:
                # Gated by real device creation in the shipped entry point; no software
                # adapter or CPU fallback can turn an untested machine into a hardware PASS.
                subprocess.run(["cargo", "test", "--locked", "-p", "w2g-media", "--features", "native-webgpu",
                                "--lib", "--test", "it", "physical_",
                                "--", "--ignored", "--nocapture"], cwd=root, check=True, timeout=2400,
                               env={**os.environ, "W2G_YUNET_MODEL_PATH": str(model)})
            if windows:
                mode = ["--legacy-imports"] if kind == "windows-legacy" else []
                subprocess.run([sys.executable, "-I", "-B", str(root / ".github/scripts/check-windows-distribution.py"),
                                *mode, str(target / name / "weibo2gphotos.exe")], check=True)
            if kind == "windows":
                subprocess.run([sys.executable, "-I", "-B",
                                str(root / ".github/scripts/smoke-packaged-windows-studio.py"),
                                str(target / name / "weibo2gphotos.exe"), commit, version],
                               check=True, timeout=180)
    archive.with_suffix(archive.suffix + ".sha256").write_text(f"{file_digest(archive)}  {archive.name}\n", encoding="ascii", newline="\n")
    return archive


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("kind", choices=PACKAGES)
    parser.add_argument("binary_directory", type=Path)
    parser.add_argument("output_directory", type=Path)
    parser.add_argument("--hardware-gate", action="store_true", help="run physical parity tests when a real GPU is present")
    args = parser.parse_args()
    commit = subprocess.check_output(["git", "-C", str(ROOT), "rev-parse", "HEAD"], text=True).strip()
    with (ROOT / "Cargo.toml").open("rb") as manifest:
        version = tomllib.load(manifest)["workspace"]["package"]["version"]
    model = None if args.kind == "windows-legacy" else (ROOT / "models/face_detection_yunet_2026may.onnx").resolve(strict=True)
    print(pack(ROOT, args.binary_directory.resolve(), args.output_directory.resolve(), args.kind, commit, version,
               model=model, hardware_gate=args.hardware_gate))


if __name__ == "__main__":
    main()
