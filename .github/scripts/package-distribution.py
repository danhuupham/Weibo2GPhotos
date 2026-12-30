#!/usr/bin/env python3
"""Make one portable payload from explicitly named release binaries and repository files."""

import argparse
import hashlib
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
    sdk_notice = Path("licenses/runtime/rmcp/LICENSE.txt")
    files.append((root / sdk_notice, sdk_notice, False))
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
    if windows:
        for rel in ("directml/LICENSE.txt", "directml/LICENSE-CODE.txt", "directml/ThirdPartyNotices.txt",
                    "onnxruntime/LICENSE.txt", "onnxruntime/ThirdPartyNotices.txt"):
            path = Path("licenses/runtime") / rel
            files.append((root / path, path, False))
    else:
        for name in ("install-linux-ort.py", "onnxruntime-linux-x86_64.txt"):
            files.append((root / ".github/requirements" / name, Path("support") / name, False))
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
        "windows": "Double-click `weibo2gphotos.exe` for Studio, or run `.\\weibo2gphotos.exe --help` in a terminal. Windows 11 24H2 / Server 2025 (build 26100) or later. Uses Windows system DirectML. Run `weibo2gphotos.exe --licenses` for the embedded notices.",
        "windows-legacy": "Double-click `weibo2gphotos-studio.exe` for Studio, or run `.\\weibo2gphotos.exe --help` for the CLI. Keep both EXEs and DirectML.dll together.",
        "linux-studio": "Run `./weibo2gphotos app` for Studio and `./weibo2gphotos --help` for the CLI. A graphical X11 or Wayland session and working Vulkan driver are required.",
        "linux-cli": "Run `./weibo2gphotos --help`. This headless package does not include Studio.",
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


def smoke(extracted, kind, version):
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
            return subprocess.run([binary, *args], cwd=home, env=env, capture_output=True, encoding="utf-8", timeout=30)
        result = run("--version")
        if result.returncode != 0 or result.stdout.strip().split()[-1:] != [version]:
            raise ValueError("extracted CLI version disagrees with package version")
        for args in (("--help",), ("watch", "--help"), ("app", "--help"), ("mcp", "--help"), ("skills", "guide")):
            if run(*args).returncode != 0:
                raise ValueError(f"extracted CLI failed: {args}")
        if kind == "windows":
            # Verify actual text in the smoke-tested EXE without relying on any
            # relative notice paths or a developer checkout at runtime.
            result = run("--licenses")
            license_files = [extracted / "LICENSE", *sorted((extracted / "licenses").rglob("*.txt")),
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


def pack(root, binaries, output, kind, commit, version, *, verify=True):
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
            smoke(target / name, kind, version)
            if windows:
                mode = ["--legacy-imports"] if kind == "windows-legacy" else []
                subprocess.run([sys.executable, "-I", "-B", str(root / ".github/scripts/check-windows-distribution.py"),
                                *mode, str(target / name / "weibo2gphotos.exe")], check=True)
    archive.with_suffix(archive.suffix + ".sha256").write_text(f"{file_digest(archive)}  {archive.name}\n", encoding="ascii", newline="\n")
    return archive


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("kind", choices=PACKAGES)
    parser.add_argument("binary_directory", type=Path)
    parser.add_argument("output_directory", type=Path)
    args = parser.parse_args()
    commit = subprocess.check_output(["git", "-C", str(ROOT), "rev-parse", "HEAD"], text=True).strip()
    with (ROOT / "Cargo.toml").open("rb") as manifest:
        version = tomllib.load(manifest)["workspace"]["package"]["version"]
    print(pack(ROOT, args.binary_directory.resolve(), args.output_directory.resolve(), args.kind, commit, version))


if __name__ == "__main__":
    main()
