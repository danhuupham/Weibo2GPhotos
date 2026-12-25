#!/usr/bin/env python3
"""Install the locked Linux CPU wheel and print only the absolute library path."""

import argparse
from importlib.metadata import Distribution, distributions
from pathlib import Path, PurePath, PurePosixPath
import subprocess
import sys


def wheel_owns(wheel: Distribution, relative: PurePath) -> bool:
    # Wheel RECORD paths use POSIX syntax even when inspected on Windows.
    return PurePosixPath(relative.as_posix()) in (wheel.files or ())


def library_path(target: Path) -> Path:
    installs = list(distributions(name="onnxruntime", path=[str(target)]))
    if len(installs) != 1:
        raise ValueError("expected one installed onnxruntime distribution")
    wheel = installs[0]
    capi = Path("onnxruntime/capi")
    libraries = list((target / capi).glob("libonnxruntime.so.*"))
    if len(libraries) != 1:
        raise ValueError("expected one versioned libonnxruntime CPU library")
    library = libraries[0]
    if (library.name != f"libonnxruntime.so.{wheel.version}"
            or not wheel_owns(wheel, library.relative_to(target))
            or not library.is_file() or library.is_symlink()):
        raise ValueError("library does not match the installed wheel metadata")
    return library.resolve(strict=True)


def install(target: Path, requirements: Path) -> Path:
    target.mkdir(parents=True, exist_ok=True)
    if any(target.iterdir()):
        raise ValueError(f"choose an empty install directory: {target}")
    subprocess.run([
        sys.executable, "-m", "pip", "install", "--require-hashes",
        "--only-binary=:all:", "--no-deps", "--target", str(target),
        "-r", str(requirements),
    ], stdout=sys.stderr, check=True)
    return library_path(target)


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("target", type=Path, help="new or empty install directory")
    args = parser.parse_args()
    try:
        print(install(args.target, Path(__file__).with_name("onnxruntime-linux-x86_64.txt")))
    except (ValueError, OSError, subprocess.CalledProcessError) as exc:
        sys.exit(str(exc))
