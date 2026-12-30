#!/usr/bin/env python3
"""On a hosted Windows runner, exercise the extracted single EXE, never a library or account."""

import ctypes
from ctypes import wintypes
import errno
import os
from pathlib import Path
import struct
import subprocess
import sys
import tempfile
import time
from xml.etree import ElementTree


def require(condition, error):
    if not condition:
        raise RuntimeError(error)


def console_subsystem(exe):
    # PE32 and PE32+ both put Subsystem at offset 68 of the optional header.
    with exe.open("rb") as fp:
        require(fp.read(2) == b"MZ", "not a DOS/PE executable")
        fp.seek(60)
        start, = struct.unpack("<I", fp.read(4))
        fp.seek(start)
        require(fp.read(4) == b"PE\0\0", "not a PE image")
        fp.seek(start + 24 + 68)
        return struct.unpack("<H", fp.read(2))[0]


def verify_embedded_manifest(exe, temp):
    # Inspect the linked image (resource 1), not the repository's XML input.
    kits = Path(os.environ["ProgramFiles(x86)"]) / "Windows Kits" / "10" / "bin"
    mt = max(kits.glob("*.*.*.*/x64/mt.exe"), key=lambda path: tuple(map(int, path.parents[1].name.split("."))))
    extracted = Path(temp) / "host.manifest"
    subprocess.run([mt, "-nologo", f"-inputresource:{exe};#1", f"-out:{extracted}"], check=True, timeout=10)
    document = ElementTree.parse(extracted)
    setting = document.find("./{urn:schemas-microsoft-com:asm.v3}application/{urn:schemas-microsoft-com:asm.v3}windowsSettings/"
                            "{http://schemas.microsoft.com/SMI/2024/WindowsSettings}consoleAllocationPolicy")
    require(setting is not None and (setting.text or "").strip() == "detached", "console allocation manifest missing")


def fill_pipe(fd):
    # Hold --version at its first output so we can inspect the live child's
    # console association. No sleep command, GUI startup or production config.
    os.set_blocking(fd, False)
    n = 0
    for chunk in (b"." * 4096, b"."):
        while n < 1024 * 1024:
            try:
                count = os.write(fd, chunk)
            except OSError as exc:
                if exc.errno not in {errno.ENOSPC, errno.EAGAIN, errno.EWOULDBLOCK}:
                    raise
                break
            if not count:
                break
            n += count
    require(0 < n < 1024 * 1024, "unexpected anonymous pipe capacity")
    os.set_blocking(fd, True)
    return n


def probe(argv, observe, expected_console, expected_output):
    r, w = os.pipe()
    with os.fdopen(r, "rb", buffering=0) as reader, os.fdopen(w, "wb", buffering=0) as writer:
        pad = fill_pipe(writer.fileno())
        # No CREATE_NO_WINDOW or DETACHED_PROCESS on the target. Either would
        # mask a broken manifest. Launch the positive control identically.
        proc = subprocess.Popen(argv, stdout=writer, stdin=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
        try:
            writer.close()
            deadline = time.monotonic() + (8 if expected_console else 2)
            attached = False
            while not attached and time.monotonic() < deadline:
                require(proc.poll() is None, "fixture exited before the console check")
                attached = observe(proc.pid)
                if not attached:
                    time.sleep(0.025)
            require(attached == expected_console, "unexpected native console allocation/inheritance")
            while pad:
                block = reader.read(min(65536, pad))
                require(block and not block.strip(b"."), "unexpected blocked pipe contents")
                pad -= len(block)
            require(proc.wait(timeout=15) == 0, "fixture failed after releasing its output")
            require(reader.read(1024).strip().startswith(expected_output), "redirected stdout missing")
        finally:
            if proc.poll() is None:
                proc.kill()
                proc.wait(timeout=5)


def detached_probe(exe):
    api = ctypes.WinDLL("kernel32", use_last_error=True)
    require(not api.GetConsoleCP(), "test parent unexpectedly owns a console")

    def has_console(pid):
        # Only attach to this probe's own child. A detached target returns
        # ERROR_INVALID_HANDLE, not ERROR_ACCESS_DENIED (observer already attached).
        if api.AttachConsole(wintypes.DWORD(pid)):
            require(api.FreeConsole(), "could not detach from control")
            return True
        require(ctypes.get_last_error() == 6, "could not query owned child's console")
        return False

    cmd = Path(os.environ["SystemRoot"]) / "System32" / "cmd.exe"
    probe([cmd, "/d", "/c", "echo control"], has_console, True, b"control")
    probe([exe, "--version"], has_console, False, b"weibo2gphotos ")
    require(api.AllocConsole(), "cannot create the isolated shell console")
    try:
        def shares_console(pid):
            pids = (wintypes.DWORD * 32)()
            count = api.GetConsoleProcessList(pids, len(pids))
            require(0 < count <= len(pids), "cannot enumerate isolated console")
            return pid in pids[:count]

        probe([exe, "--version"], shares_console, True, b"weibo2gphotos ")
    finally:
        api.FreeConsole()


def main(args):
    require(sys.platform == "win32" and os.getenv("GITHUB_ACTIONS") == "true"
            and os.getenv("RUNNER_ENVIRONMENT") == "github-hosted" and os.getenv("RUNNER_OS") == "Windows",
            "requires GitHub-hosted Windows; refuses to run locally")
    require(sys.getwindowsversion().build >= 26100, "run on Windows build 26100 or later")
    require(len(args) in (1, 2), "expected extracted host path")
    exe = Path(args[-1]).resolve(strict=True)
    require(exe.name == "weibo2gphotos.exe" and console_subsystem(exe) == 3, "expected console-subsystem host")
    if args[:-1] == ["--detached-probe"]:
        detached_probe(exe)
        return
    require(len(args) == 1, "unexpected probe arguments")
    require(not (exe.parent / "weibo2gphotos-studio.exe").exists(), "modern package includes legacy launcher")
    with tempfile.TemporaryDirectory() as temp:
        verify_embedded_manifest(exe, temp)
        env = {key: os.environ[key] for key in ("SystemRoot", "WINDIR", "GITHUB_ACTIONS", "RUNNER_ENVIRONMENT", "RUNNER_OS")}
        env.update(dict.fromkeys(("W2G_HOME", "TEMP", "TMP", "HOME", "USERPROFILE", "APPDATA", "LOCALAPPDATA"), temp))
        env["PATH"] = str(Path(env["SystemRoot"]) / "System32")
        opts = dict(cwd=temp, env=env, stdin=subprocess.DEVNULL)
        bad = subprocess.run([exe, "--invalid-smoke-flag"], capture_output=True, timeout=15, **opts)
        require(bad.returncode == 2 and not bad.stdout and b"--invalid-smoke-flag" in bad.stderr,
                "invalid argument lost its exit code or redirected stderr")
        subprocess.run([sys.executable, "-I", "-B", Path(__file__).resolve(), "--detached-probe", exe],
                       creationflags=subprocess.DETACHED_PROCESS, check=True, timeout=65, **opts)
    print("Verified packaged console subsystem, native allocation/inheritance, redirected output and CLI error status.")


if __name__ == "__main__":
    main(sys.argv[1:])
