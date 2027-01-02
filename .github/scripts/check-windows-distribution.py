#!/usr/bin/env python3
"""On a hosted Windows runner, verify the extracted Windows executables, never a library or account."""

import ctypes
from ctypes import wintypes
import errno
import os
import re
from pathlib import Path
import shutil
import struct
import subprocess
import sys
import tempfile
import time
from xml.etree import ElementTree


def require(condition, error):
    if not condition:
        raise RuntimeError(error)


def verify_host_imports(report, *, launcher=False):
    # DUMPBIN /IMPORTS reports both ordinary and delay-loaded dependencies.
    # The shared host's only GPU DLL import must be the guarded Dawn delay
    # import. The GUI-subsystem forwarding launcher needs no GPU DLL at all.
    names = {line.strip().lower() for line in report.splitlines()}
    require("kernel32.dll" in names, "dumpbin returned no recognized kernel32 import")
    require("directml.dll" not in names, "unexpected DirectML import")
    require("dxcompiler.dll" not in names, "must not import DXC by name")
    delayed = found = False
    for raw in report.splitlines():
        line = raw.strip().lower()
        if "section contains the following" in line:
            delayed = "delay load imports" in line
        if line == "webgpu_dawn.dll":
            require(not launcher and delayed, "unexpected eager or launcher Dawn import")
            found = True
    require(found or launcher, "missing guarded Dawn delay import")


def msvc_dumpbin():
    # vswhere -find recursively traversed MSVC on the hosted runner and timed
    # out. Query the installation and use its documented default x64 toolset.
    locator = Path(os.environ["ProgramFiles(x86)"]) / "Microsoft Visual Studio/Installer/vswhere.exe"
    installation = Path(subprocess.check_output(
        [locator, "-latest", "-products", "*", "-requires", "Microsoft.VisualStudio.Component.VC.Tools.x86.x64",
         "-utf8", "-property", "installationPath"], encoding="utf-8-sig", timeout=60).strip())
    require(installation.is_absolute(), "cannot locate Visual Studio installation")
    vc = installation / "VC"
    version = (vc / "Auxiliary/Build/Microsoft.VCToolsVersion.default.txt").read_text(encoding="utf-8-sig").strip()
    require(re.fullmatch(r"[0-9]+(?:\.[0-9]+)+", version), "invalid default MSVC toolset version")
    tool = vc / "Tools/MSVC" / version / "bin/Hostx64/x64/dumpbin.exe"
    require(tool.is_file(), "cannot find default MSVC dumpbin to verify the final EXE")
    return tool


def check_imports(exe, *, launcher=False):
    report = subprocess.check_output([msvc_dumpbin(), "/NOLOGO", "/IMPORTS", exe], timeout=30)
    verify_host_imports(report.decode("ascii", errors="replace"), launcher=launcher)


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


POLICY = "{http://schemas.microsoft.com/SMI/2024/WindowsSettings}consoleAllocationPolicy"
SETTINGS = "{urn:schemas-microsoft-com:asm.v3}application/{urn:schemas-microsoft-com:asm.v3}windowsSettings"


def resource_bytes(exe):
    # Load only the resource data of this build output, never execute it. Check
    # every icon/version language and the single manifest ID/language before
    # and after SDK finalization; mt.exe must not introduce a second manifest.
    api = ctypes.WinDLL("kernel32", use_last_error=True)
    pointer = ctypes.c_void_p
    name_callback = ctypes.WINFUNCTYPE(wintypes.BOOL, pointer, pointer, pointer, ctypes.c_ssize_t)
    lang_callback = ctypes.WINFUNCTYPE(wintypes.BOOL, pointer, pointer, pointer, wintypes.WORD, ctypes.c_ssize_t)
    signatures = {
        "LoadLibraryExW": ([wintypes.LPCWSTR, pointer, wintypes.DWORD], pointer),
        "FreeLibrary": ([pointer], wintypes.BOOL),
        "EnumResourceNamesW": ([pointer, pointer, name_callback, ctypes.c_ssize_t], wintypes.BOOL),
        "EnumResourceLanguagesW": ([pointer, pointer, pointer, lang_callback, ctypes.c_ssize_t], wintypes.BOOL),
        "FindResourceExW": ([pointer, pointer, pointer, wintypes.WORD], pointer),
        "LoadResource": ([pointer, pointer], pointer),
        "SizeofResource": ([pointer, pointer], wintypes.DWORD),
        "LockResource": ([pointer], pointer),
    }
    for name, (args, result) in signatures.items():
        method = getattr(api, name)
        method.argtypes, method.restype = args, result
    image = api.LoadLibraryExW(str(exe), None, 0x02 | 0x20)  # AS_DATAFILE | AS_IMAGE_RESOURCE
    require(image, "could not inspect PE resources")
    out = {}
    try:
        for kind in (3, 14, 16, 24):  # icon, group icon, version, manifest
            names = []
            @name_callback
            def on_name(_image, _kind, name, _param):
                names.append(name if name <= 0xffff else ctypes.wstring_at(name))
                return True
            require(api.EnumResourceNamesW(image, kind, on_name, 0), f"missing PE resource type {kind}")
            for name in names:
                require(isinstance(name, int), "expected numeric resource identifier")
                languages = []
                @lang_callback
                def on_language(_image, _kind, _name, lang, _param):
                    languages.append(lang)
                    return True
                require(api.EnumResourceLanguagesW(image, kind, name, on_language, 0), "missing PE resource language")
                for lang in languages:
                    info = api.FindResourceExW(image, kind, name, lang)
                    require(info, "could not locate PE resource")
                    data = api.LockResource(api.LoadResource(image, info))
                    size = api.SizeofResource(image, info)
                    require(data and size, "could not read PE resource")
                    out[kind, name, lang] = ctypes.string_at(data, size)
        require(len([key for key in out if key[0] == 24]) == 1
                and any(key[:2] == (24, 1) for key in out), "expected exactly one RT_MANIFEST #1")
        return out
    finally:
        api.FreeLibrary(image)


def verify_manifest(resources):
    document = ElementTree.fromstring(next(data for key, data in resources.items() if key[0] == 24))
    setting = document.find(f"./{SETTINGS}/{POLICY}")
    require(setting is not None and (setting.text or "").strip() == "detached", "console allocation manifest missing")
    return document


def normalized_xml(node):
    # mt may rewrite prefixes, whitespace and order of independent manifest
    # declarations; all element, attribute values and text must survive.
    return (node.tag, tuple(sorted(node.attrib.items())), (node.text or "").strip(),
            tuple(sorted(normalized_xml(child) for child in node)))


def verify_finalized_resources(original, finalized):
    require(original.keys() == finalized.keys(), "PE resource IDs or languages changed")
    for key in original:
        if key[0] != 24:
            require(original[key] == finalized[key], "icon or version resource changed")
    before = ElementTree.fromstring(next(data for key, data in original.items() if key[0] == 24))
    after = verify_manifest(finalized)
    settings = after.find(f"./{SETTINGS}")
    require(before.find(f"./{SETTINGS}/{POLICY}") is None and len(settings.findall(POLICY)) == 1,
            "expected a single new console policy")
    settings.remove(settings.find(POLICY))
    require(normalized_xml(before) == normalized_xml(after), "existing manifest settings changed")


def finalize_host(source, output):
    require(source != output and not output.exists() and not output.is_symlink(), "expected a fresh staged copy")
    require(source.name == output.name == "weibo2gphotos.exe" and console_subsystem(source) == 3,
            "expected console-subsystem host")
    original = resource_bytes(source)
    kits = Path(os.environ["ProgramFiles(x86)"]) / "Windows Kits" / "10" / "bin"
    mt = max(kits.glob("*.*.*.*/x64/mt.exe"), key=lambda path: tuple(map(int, path.parents[1].name.split("."))))
    fragment = Path(__file__).resolve().parents[2] / "crates/weibo2gphotos/assets/windows-host.manifest"
    shutil.copyfile(source, output)
    # GPUI's existing manifest is the input. Merge into only the staging copy
    # after native linking, before archiving, checksum generation or signing.
    subprocess.run([mt, "-nologo", f"-inputresource:{source};#1", "-manifest", fragment,
                    f"-outputresource:{output};#1"], check=True, timeout=30)
    require(console_subsystem(output) == 3, "finalization changed PE subsystem")
    verify_finalized_resources(original, resource_bytes(output))
    print("Preserved icon, version and all linked manifest settings; added detached console policy to staged host.")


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
    if len(args) == 3 and args[0] == "--finalize":
        finalize_host(Path(args[1]).resolve(strict=True), Path(args[2]).absolute())
        return
    require(len(args) in (1, 2), "expected extracted host path")
    exe = Path(args[-1]).resolve(strict=True)
    require(exe.name == "weibo2gphotos.exe" and console_subsystem(exe) == 3, "expected console-subsystem host")
    if args[:-1] == ["--detached-probe"]:
        detached_probe(exe)
        return
    require(not any(p.suffix.lower() == ".dll" for p in exe.parent.iterdir()),
            "Windows package must not ship adjacent DLLs")
    launcher = exe.with_name("weibo2gphotos-studio.exe")
    if args[:-1] == ["--legacy"]:
        # Packaging separately proves host byte identity with the verified
        # modern ZIP. Inspect the only additional executable, not that host again.
        require(launcher.is_file() and not launcher.is_symlink() and console_subsystem(launcher) == 2,
                "expected GUI-subsystem compatibility launcher")
        check_imports(launcher, launcher=True)
        return
    require(len(args) == 1, "unexpected probe arguments")
    check_imports(exe)
    require(not launcher.exists(), "modern package includes compatibility launcher")
    with tempfile.TemporaryDirectory() as temp:
        verify_manifest(resource_bytes(exe))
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
