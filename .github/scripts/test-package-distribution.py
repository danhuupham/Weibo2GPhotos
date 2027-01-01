#!/usr/bin/env python3
"""Verify archive contents, permissions, provenance and offline CLI workflow and exit contracts."""

import hashlib
import importlib.util
import json
import os
import re
from pathlib import Path
import subprocess
import tarfile
import tempfile
import unittest
from unittest.mock import Mock, patch
from zipfile import ZipFile

spec = importlib.util.spec_from_file_location("distribution", Path(__file__).with_name("package-distribution.py"))
dist = importlib.util.module_from_spec(spec)
spec.loader.exec_module(dist)
win_spec = importlib.util.spec_from_file_location("windows_distribution", Path(__file__).with_name("check-windows-distribution.py"))
win = importlib.util.module_from_spec(win_spec)
win_spec.loader.exec_module(win)
packaged_spec = importlib.util.spec_from_file_location("packaged_studio", Path(__file__).with_name("smoke-packaged-windows-studio.py"))
packaged = importlib.util.module_from_spec(packaged_spec)
packaged_spec.loader.exec_module(packaged)
SHA = "8e" * 20
PIN = "9c9e6d822561c6c41b90e6994b3e8857cf1d66dbfb1e0c4c799c7c89b4e92da1"


# Synthetic executable for wiring tests only. The release job invokes the
# actual extracted and relocated host, including its offline workspace commands.
WORKFLOW_FIXTURE = """
import json
import os
from pathlib import Path
import sys
mode = os.environ.get("W2G_TEST_WORKFLOW_MODE", "good")
args = sys.argv[1:]
if args == ["--version"]:
    print("weibo2gphotos 1.2.10")
    raise SystemExit(0)
if args[0] == "--not-a-weibo2gphotos-option" or args[0] == "mcp":
    print("parse error", file=sys.stderr)
    raise SystemExit(2)
if args[0] != "--home":
    raise SystemExit(0)
home = Path(args[1])
args = args[2:]
if args == ["auth", "status", "--json"]:
    assert Path(os.environ["W2G_CREDENTIALS_DIR"]).is_dir() and str(home) == os.environ["HOME"]
    raise SystemExit(0)
if args == ["skills", "guide"]:
    if mode == "leak":
        print((home / "agent/AGENTS.md").read_text(encoding="utf-8"))
    else:
        print("Public library-ops guide")
    raise SystemExit(0)
assert args[0] == "workflow" and args[-1] == "--json"
command = args[1]
workspace = Path(args[2]) if len(args) == 4 else home / "agent"
assert workspace.is_absolute() and home.is_absolute()
note = workspace / "AGENTS.md"
starter = "# Fixture\\nworkflow show\\nskills show library-ops\\n"
if command == "show":
    if not note.exists():
        if mode == "read-writes":
            workspace.mkdir(parents=True)
        raise SystemExit(1)
    text = note.read_text(encoding="utf-8")
    if mode == "stale":
        text = starter
    print(json.dumps({"ok": True, "markdown": text}))
else:
    assert command == "setup"
    if mode == "help-only":
        raise SystemExit(0)
    created = not note.exists()
    if created or mode == "clobber":
        workspace.mkdir(parents=True, exist_ok=True)
        note.write_text(starter, encoding="utf-8", newline="\\n")
    if mode == "writes":
        home.mkdir(parents=True, exist_ok=True)
        (home / "state.sqlite3").write_bytes(b"synthetic state leak")
    receipt = {"ok": True, "created": created, "directory": str(workspace), "instructions": str(note)}
    if mode == "setup-leak":
        receipt["markdown"] = note.read_text(encoding="utf-8")
    print(json.dumps(receipt))
"""


class Packages(unittest.TestCase):
    def setUp(self):
        tmp = tempfile.TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        self.temp = Path(tmp.name)
        self.bins = self.temp / "target"
        self.bins.mkdir()
        for f in ("weibo2gphotos.exe", "weibo2gphotos-studio.exe", "DirectML.dll", "libwebgpu_dawn.so", "weibo2gphotos.pdb", "state.sqlite3", "config.toml", "not-an-app.dll"):
            (self.bins / f).write_bytes(b"fixture")
        (self.bins / "weibo2gphotos").write_text(
            f"#!{os.sys.executable}\n" + WORKFLOW_FIXTURE, encoding="utf-8")
        (self.bins / "weibo2gphotos").chmod(0o755)

    def make(self, kind, verify=False):
        digest = dist.file_digest
        def finalize(_root, original, output):
            self.assertEqual(original, self.bins / "weibo2gphotos.exe")
            self.assertNotEqual(original, output)
            output.write_bytes(original.read_bytes() + b"-finalized")
        with (patch.object(dist, "finalize_windows_host", side_effect=finalize),
              patch.object(dist, "file_digest", side_effect=lambda p: {"DirectML.dll": PIN, "libwebgpu_dawn.so": dist.DAWN_LINUX_SHA256}.get(p.name) or digest(p))):
            archive = dist.pack(dist.ROOT, self.bins, self.temp / "out", kind, SHA, "1.2.10", verify=verify)
        expected = hashlib.sha256(archive.read_bytes()).hexdigest()
        self.assertEqual(archive.with_suffix(archive.suffix + ".sha256").read_bytes(), f"{expected}  {archive.name}\n".encode())
        return archive

    def test_windows_packages_keep_one_or_two_executables_and_consistent_notices(self):
        for kind in ("windows", "windows-legacy"):
            with self.subTest(kind=kind), ZipFile(self.make(kind)) as archive:
                root = dist.PACKAGES[kind]
                members = {p.removeprefix(root + "/") for p in archive.namelist()}
                exes = {"weibo2gphotos.exe"} | ({"weibo2gphotos-studio.exe"} if kind == "windows-legacy" else set())
                self.assertEqual({p for p in members if p.endswith(".exe")}, exes)
                self.assertEqual(archive.read(root + "/weibo2gphotos.exe"), b"fixture-finalized")
                self.assertEqual((self.bins / "weibo2gphotos.exe").read_bytes(), b"fixture")
                if kind == "windows-legacy":
                    self.assertEqual(archive.read(root + "/weibo2gphotos-studio.exe"), b"fixture")
                self.assertEqual({p for p in members if p.endswith(".dll")}, {"DirectML.dll"} if kind == "windows-legacy" else set())
                self.assertEqual(archive.read(root + "/CHANGELOG.md"), (dist.ROOT / "CHANGELOG.md").read_bytes())
                if kind != "windows-legacy":
                    self.assertEqual(archive.read(root + "/" + dist.DAWN_LICENSE.as_posix()),
                                     (dist.ROOT / dist.DAWN_LICENSE).read_bytes())
                self.assertIn("licenses/runtime/directml/LICENSE.txt", members)
                self.assertFalse(any(p.startswith("licenses/runtime/rmcp/") for p in members))
                self.assertIn("licenses/themes/solarized-MIT.txt", members)
                self.assertTrue(any(p.endswith("OFL.txt") for p in members))
                self.assertTrue(members.isdisjoint({"config.toml", "state.sqlite3", "weibo2gphotos.pdb"}))
                self.assertEqual(archive.read(root + "/BUILD-INFO.txt").decode(), f"version=1.2.10\ncommit={SHA}\npackage={root}\n")

    def test_modern_release_smokes_the_extracted_finalized_bytes_before_checksum(self):
        seen = []

        def native_check(argv, **_opts):
            script = Path(argv[3]).name
            binary = Path(argv[4])
            if script == "smoke-packaged-windows-studio.py":
                self.assertEqual(binary.name, "weibo2gphotos.exe")
                self.assertEqual(binary.read_bytes(), b"fixture-finalized")
                self.assertEqual(binary.parent.parent.name, "smoke")
                self.assertEqual(binary.parent.name, dist.PACKAGES["windows"])
                self.assertEqual(argv[5:], [SHA, "1.2.10"])
                self.assertFalse((self.temp / "out" / (dist.PACKAGES["windows"] + ".zip.sha256")).exists())
            seen.append(script)

        with (patch.object(dist, "smoke", return_value=False),
              patch.object(dist.subprocess, "run", side_effect=native_check)):
            self.make("windows", verify=True)
            self.assertEqual(seen, ["check-windows-distribution.py", "smoke-packaged-windows-studio.py"])
            seen.clear()
            self.make("windows", verify=False)
            self.assertEqual(seen, [])
            self.make("windows-legacy", verify=True)
            self.assertEqual(seen, ["check-windows-distribution.py"])

    def test_failed_packaged_gui_smoke_cannot_publish_checksum(self):
        def fail_gui(argv, **_opts):
            if Path(argv[3]).name == "smoke-packaged-windows-studio.py":
                raise subprocess.CalledProcessError(1, argv)

        with (patch.object(dist, "smoke", return_value=False),
              patch.object(dist.subprocess, "run", side_effect=fail_gui),
              self.assertRaises(subprocess.CalledProcessError)):
            self.make("windows", verify=True)
        self.assertFalse((self.temp / "out" / (dist.PACKAGES["windows"] + ".zip.sha256")).exists())

    def test_linux_variants_support_files_and_executable_mode_only_on_binary(self):
        for kind in ("linux-studio", "linux-cli"):
            with self.subTest(kind=kind), tarfile.open(self.make(kind, verify=os.name == "posix")) as archive:
                root = dist.PACKAGES[kind]
                files = archive.getmembers()
                self.assertEqual({f.name for f in files if f.mode & 0o111}, {root + "/weibo2gphotos"})
                self.assertTrue(all(f.isfile() and f.name.startswith(root + "/") for f in files))
                self.assertEqual(archive.extractfile(root + "/CHANGELOG.md").read(), (dist.ROOT / "CHANGELOG.md").read_bytes())
                self.assertIn(root + "/lib/libwebgpu_dawn.so", archive.getnames())
                self.assertEqual(archive.extractfile(root + "/" + dist.DAWN_LICENSE.as_posix()).read(),
                                 (dist.ROOT / dist.DAWN_LICENSE).read_bytes())
                self.assertIn(root + "/licenses/runtime/onnxruntime/LICENSE.txt", archive.getnames())
                self.assertFalse(any(p.startswith(root + "/licenses/runtime/rmcp/") for p in archive.getnames()))
                self.assertEqual(any(f.name.endswith("OFL.txt") for f in files), kind == "linux-studio")
                self.assertFalse(any(f.name.endswith((".exe", ".dll", "state.sqlite3", "config.toml")) for f in files))

    def test_shipped_guides_only_link_to_packaged_files_or_source_docs(self):
        for kind in dist.PACKAGES:
            with self.subTest(kind=kind):
                archive = self.make(kind)
                root = dist.PACKAGES[kind] + "/"
                if kind.startswith("windows"):
                    with ZipFile(archive) as z:
                        names = z.namelist()
                        guides = [z.read(root + file).decode() for file in ("README.md", "THIRD_PARTY_NOTICES.md", "CHANGELOG.md")]
                else:
                    with tarfile.open(archive) as t:
                        names = t.getnames()
                        guides = [t.extractfile(root + file).read().decode() for file in ("README.md", "THIRD_PARTY_NOTICES.md", "CHANGELOG.md")]
                self.assertIn("[Changelog](CHANGELOG.md)", guides[0])
                self.assertIn(f"/blob/{SHA}/docs/distributions.md", guides[0])
                self.assertIn(f"/blob/{SHA}/docs/linux.md", guides[0])
                for guide in guides:
                    for dest in re.findall(r"\]\(([^)]+)\)", guide):
                        if not dest.startswith("https://"):
                            self.assertIn(root + dest, names)

    def test_wrong_runtime_and_malformed_build_identity_stop_before_packaging(self):
        with self.assertRaisesRegex(ValueError, "DirectML.dll"):
            dist.pack(dist.ROOT, self.bins, self.temp / "out", "windows-legacy", SHA, "1.2.10", verify=False)
        for commit, version in ((SHA, "01.2.10"), ("../bad", "1.2.10"), (SHA, "dev")):
            with self.assertRaisesRegex(ValueError, "commit/version"):
                dist.pack(dist.ROOT, self.bins, self.temp / "out", "linux-cli", commit, version, verify=False)

    @unittest.skipUnless(os.name == "posix", "shell stand-in")
    def test_bad_cli_version_prevents_checksum_and_publish(self):
        (self.bins / "weibo2gphotos").write_text("#!/bin/sh\necho 1.2.9\n", encoding="ascii")
        with self.assertRaisesRegex(ValueError, "CLI version"):
            self.make("linux-cli", verify=True)
        self.assertFalse(list((self.temp / "out").glob("*.sha256")))

    def test_packaging_help(self):
        result = subprocess.run([os.sys.executable, "-I", "-B", dist.__file__, "--help"], capture_output=True, text=True)
        self.assertEqual(result.returncode, 0)
        self.assertIn("windows-legacy", result.stdout)


class WorkflowPackageSmoke(unittest.TestCase):
    def test_modern_windows_gate_requires_the_relocated_exe_to_setup_a_workspace(self):
        with tempfile.TemporaryDirectory() as folder:
            extracted = Path(folder)
            (extracted / "weibo2gphotos.exe").write_bytes(b"finalized fixture")
            # This host responds to help and the removed-command check, but
            # fails the real setup protocol. It must not pass package smoke.
            setup_calls = []

            def ordinary(args, **kwargs):
                if args[-1] == "--version":
                    return subprocess.CompletedProcess(args, 0, "weibo2gphotos 1.2.10", "")
                if args[1:2] == ["mcp"] or "show" in args:
                    return subprocess.CompletedProcess(args, 2, "", "parse error")
                if "setup" in args:
                    host = Path(args[0])
                    home = Path(kwargs["cwd"])
                    self.assertEqual(host.parent, home / "program")
                    self.assertEqual(list(host.parent.iterdir()), [host])
                    self.assertEqual(host.read_bytes(), b"finalized fixture")
                    self.assertEqual(kwargs["env"]["W2G_HOME"], str(home))
                    self.assertEqual(args[1:3], ["--home", str(home / "workflow fixture")])
                    self.assertEqual(args[-2:], [str(home / "agent instructions"), "--json"])
                    setup_calls.append(args)
                return subprocess.CompletedProcess(args, 0, "", "")

            with (patch.dict(os.environ, {"SystemRoot": folder}),
                  patch.object(dist.subprocess, "run", side_effect=ordinary),
                  self.assertRaises(ValueError)):
                dist.smoke(extracted, "windows", "1.2.10")
            self.assertEqual(len(setup_calls), 1)

    def test_workflow_smoke_rejects_missing_stale_writing_clobbering_and_leaking_hosts(self):
        for mode in ("good", "help-only", "stale", "read-writes", "writes", "clobber", "setup-leak", "leak"):
            with self.subTest(mode=mode), tempfile.TemporaryDirectory() as folder:
                def run(*args):
                    command = [os.sys.executable, "-I", "-B", "-c", WORKFLOW_FIXTURE, *args]
                    env = {"W2G_TEST_WORKFLOW_MODE": mode}
                    if os.name == "nt":
                        env["SystemRoot"] = os.environ["SystemRoot"]
                    return subprocess.run(command, cwd=folder, env=env,
                                          capture_output=True, encoding="utf-8", timeout=15)
                if mode == "good":
                    dist.smoke_workflow(run, folder)
                else:
                    with self.assertRaises(ValueError):
                        dist.smoke_workflow(run, folder)


class InferenceSmoke(unittest.TestCase):
    def fixture(self, root, devices, *, silently_cpu=False, wrong_gpu=False, anonymous_auto=False):
        def run(*args):
            if args[:2] == ("inference", "list"):
                payload = devices
            else:
                device = args[args.index("--device") + 1]
                backend = "webgpu" if device.startswith("gpu:") and not silently_cpu else "cpu"
                actual = ("gpu:5678-dcba" if wrong_gpu else device) if backend == "webgpu" else "cpu"
                if device == "auto" and anonymous_auto:
                    backend, actual = "webgpu", None
                payload = {"effective_backend": backend, "effective_device": actual, "requested_device": device, "face_count": 1}
            return subprocess.CompletedProcess(args, 0, json.dumps(payload), "")
        return dist.smoke_inference(run, root, root / "synthetic-only.onnx", "linux-cli")

    def test_physical_gate_uses_actual_backend_even_without_persistable_identity(self):
        with tempfile.TemporaryDirectory() as folder:
            self.assertFalse(self.fixture(Path(folder), []))
            self.assertTrue(self.fixture(Path(folder), [], anonymous_auto=True))

    def test_advertised_gpu_cannot_fall_back_and_count_as_passing(self):
        with tempfile.TemporaryDirectory() as folder:
            cards = [{"name": "Test only", "device": "gpu:1234-abcd"}]
            self.assertTrue(self.fixture(Path(folder), cards))
            with self.assertRaisesRegex(ValueError, "advertised adapter"):
                self.fixture(Path(folder), cards, silently_cpu=True)
            with self.assertRaisesRegex(ValueError, "advertised adapter"):
                self.fixture(Path(folder), cards, wrong_gpu=True)


class ManifestFinalization(unittest.TestCase):
    def test_only_console_policy_may_change(self):
        # Fixture models GPUI's embedded manifest. Test the semantic and
        # byte-preservation checks independently of SDK/Win32 availability.
        original = b'''<assembly xmlns="urn:schemas-microsoft-com:asm.v1" manifestVersion="1.0">
          <application xmlns="urn:schemas-microsoft-com:asm.v3"><windowsSettings>
            <dpiAwareness xmlns="http://schemas.microsoft.com/SMI/2016/WindowsSettings">PerMonitorV2</dpiAwareness>
          </windowsSettings></application></assembly>'''
        policy = b'<consoleAllocationPolicy xmlns="http://schemas.microsoft.com/SMI/2024/WindowsSettings">detached</consoleAllocationPolicy>'
        final = original.replace(b'</windowsSettings>', policy + b'</windowsSettings>')
        key = (24, 1, 1033)
        old = {key: original, (3, 1, 1033): b'icon', (14, 1, 1033): b'group', (16, 1, 1033): b'version'}
        new = {**old, key: final}
        win.verify_finalized_resources(old, new)
        for modified, reason in (
            ({**new, key: original}, "console allocation"),
            ({**new, key: final.replace(b'PerMonitorV2', b'Unaware')}, "manifest settings"),
            ({**new, key: final.replace(policy, policy * 2)}, "single new"),
            ({**new, (3, 1, 1033): b'changed'}, "icon or version"),
            ({**new, (24, 1, 0): final}, "resource IDs or languages"),
        ):
            with self.subTest(reason=reason), self.assertRaisesRegex(RuntimeError, reason):
                win.verify_finalized_resources(old, modified)


class WindowsImports(unittest.TestCase):
    def test_lookup_uses_installed_default_toolset_without_recursive_search(self):
        with tempfile.TemporaryDirectory() as tmp, patch.dict(os.environ, {"ProgramFiles(x86)": tmp}):
            root = Path(tmp) / "Visual Studio"
            marker = root / "VC/Auxiliary/Build/Microsoft.VCToolsVersion.default.txt"
            marker.parent.mkdir(parents=True)
            marker.write_bytes(b"14.51.12345\r\n")
            tool = root / "VC/Tools/MSVC/14.51.12345/bin/Hostx64/x64/dumpbin.exe"
            tool.parent.mkdir(parents=True)
            tool.touch()
            with patch.object(subprocess, "check_output", return_value=f"{root}\r\n") as query:
                self.assertEqual(win.msvc_dumpbin(), tool)
                self.assertEqual(query.call_args.args[0][-2:], ["-property", "installationPath"])
                self.assertNotIn("-find", query.call_args.args[0])
                tool.unlink()
                with self.assertRaisesRegex(RuntimeError, "cannot find"):
                    win.msvc_dumpbin()
                marker.write_text("../other", encoding="utf-8")
                with self.assertRaisesRegex(RuntimeError, "invalid"):
                    win.msvc_dumpbin()

    def test_webgpu_uses_only_modern_delay_import(self):
        system = "Section contains the following imports:\n   KERNEL32.dll\n"
        delayed = "Section contains the following delay load imports:\n   WEBGPU_DAWN.DLL\n"
        win.verify_webgpu_imports(system + delayed, legacy=False)
        win.verify_webgpu_imports(system, legacy=True)
        for report, legacy in [(system, False), (system + delayed, True), (system + "  WEBGPU_DAWN.DLL", False),
                               (system + delayed + "  DXCOMPILER.DLL", False)]:
            with self.subTest(report=report, legacy=legacy), self.assertRaises(RuntimeError):
                win.verify_webgpu_imports(report, legacy=legacy)

    def test_portable_has_no_startup_or_delay_import_of_directml(self):
        system = "Image has the following dependencies:\n    KERNEL32.dll\n"
        for group in ["imports", "delay load imports"]:
            report = f"{system}Section contains the following {group}:\n    DirectML.DLL\n"
            with self.subTest(group=group), self.assertRaisesRegex(RuntimeError, "DirectML"):
                win.verify_directml_imports(report, legacy=False)
            win.verify_directml_imports(report, legacy=True)
        win.verify_directml_imports(system, legacy=False)
        with self.assertRaisesRegex(RuntimeError, "DirectML"):
            win.verify_directml_imports(system, legacy=True)
        with self.assertRaisesRegex(RuntimeError, "kernel32"):
            win.verify_directml_imports("unrecognized output", legacy=False)


class PackagedStudio(unittest.TestCase):
    def setUp(self):
        temp = tempfile.TemporaryDirectory()
        self.addCleanup(temp.cleanup)
        self.root = Path(temp.name).resolve()
        package = self.root / packaged.PACKAGE
        package.mkdir()
        self.binary = package / "weibo2gphotos.exe"
        self.binary.write_bytes(b"fixture-finalized")
        self.marker = package / "BUILD-INFO.txt"
        self.marker.write_text(f"version=1.2.10\ncommit={SHA}\npackage={packaged.PACKAGE}\n", encoding="utf-8")

    @staticmethod
    def empty_auth():
        def service(status):
            return {"source": "unset", "keyring_configured": False, "status": status}
        return {"ok": True, "writable": True, "weibo": service("visitor"), "google_photos": service("missing")}

    @staticmethod
    def state(home):
        return {"desktop_app": {"db_exists": True, "config_error": None, "album_count": 1,
                                "active_job": None, "maintenance_job": None, "last_outcome": None,
                                "db_path": str(home / "state.sqlite3"), "config_path": str(home / "config.toml"),
                                "schedule": {"auto_sync_enabled": False, "auto_trash_enabled": False,
                                             "live_watch_enabled": False, "run_at_login": False},
                                "live_watch": {"enabled": False}}}

    def test_refuses_local_fork_and_pr_before_launch(self):
        env = {"GITHUB_ACTIONS": "true", "RUNNER_ENVIRONMENT": "github-hosted", "RUNNER_OS": "Windows",
               "GITHUB_REPOSITORY": "danhuupham/Weibo2GPhotos", "GITHUB_REF": "refs/heads/main",
               "GITHUB_EVENT_NAME": "push"}
        self.assertTrue(packaged.hosted_snapshot("win32", env))
        self.assertTrue(packaged.hosted_snapshot("win32", dict(env, GITHUB_REF="refs/tags/v1.2.10")))
        self.assertTrue(packaged.hosted_snapshot("win32", dict(env, GITHUB_EVENT_NAME="workflow_dispatch")))
        for wrong in ({"RUNNER_ENVIRONMENT": "self-hosted"}, {"GITHUB_REPOSITORY": "fork/Weibo2GPhotos"},
                      {"GITHUB_REF": "refs/pull/1/merge"}, {"GITHUB_EVENT_NAME": "pull_request"},
                      {"GITHUB_REF": "refs/tags/latest"}, {"GITHUB_ACTIONS": "false"}):
            self.assertFalse(packaged.hosted_snapshot("win32", dict(env, **wrong)))
        self.assertFalse(packaged.hosted_snapshot("linux", env))
        with patch.object(packaged, "hosted_snapshot", return_value=False), patch.object(packaged, "launch") as launch:
            with self.assertRaisesRegex(RuntimeError, "refuses local execution"):
                packaged.main([str(self.binary), SHA, "1.2.10"])
            launch.assert_not_called()

    def test_rejects_wrong_artifact_or_compatibility_siblings(self):
        packaged.validate_package(self.binary, SHA, "1.2.10")
        for commit, version in (("f" * 40, "1.2.10"), (SHA, "1.2.11"), (SHA, "../bad")):
            with self.assertRaises(RuntimeError):
                packaged.validate_package(self.binary, commit, version)
        raw = self.root / "weibo2gphotos.exe"
        raw.write_bytes(b"unfinalized")
        with self.assertRaisesRegex(RuntimeError, "extracted modern release"):
            packaged.validate_package(raw, SHA, "1.2.10")
        sibling = self.binary.with_name("weibo2gphotos-studio.exe")
        sibling.write_bytes(b"legacy")
        with self.assertRaisesRegex(RuntimeError, "compatibility siblings"):
            packaged.validate_package(self.binary, SHA, "1.2.10")

    def test_closed_auth_and_authenticated_fixture_predicates(self):
        packaged.empty_credentials(self.empty_auth())
        for key, value in (("source", "keyring"), ("status", "read_error"), ("keyring_configured", True)):
            auth = self.empty_auth()
            auth["weibo"][key] = value
            with self.assertRaisesRegex(RuntimeError, "Credential Manager"):
                packaged.empty_credentials(auth)
        self.assertFalse(packaged.ready_state({"desktop_app": None}, self.root))
        self.assertTrue(packaged.ready_state(self.state(self.root), self.root))
        for key, value in (("album_count", 2), ("album_count", True), ("db_exists", False),
                           ("active_jobs", [{"job": "sync"}]), ("last_outcome", {}), ("config_error", "error"),
                           ("db_path", str(self.root.parent / "not-fixture.sqlite3"))):
            state = self.state(self.root)
            state["desktop_app"][key] = value
            with self.assertRaises(RuntimeError):
                packaged.ready_state(state, self.root)
        state = self.state(self.root)
        state["desktop_app"]["schedule"]["live_watch_enabled"] = True
        with self.assertRaisesRegex(RuntimeError, "automatic actions"):
            packaged.ready_state(state, self.root)

    def test_native_readiness_only_probes_visible_owned_responsive_window(self):
        api = Mock()
        api.IsWindowVisible.return_value = True
        api.IsIconic.return_value = False

        def box(_hwnd, rect):
            self.assertIsInstance(rect._obj, packaged.native.w.RECT)
            rect._obj.right, rect._obj.bottom = 960, 560
            return True

        api.GetClientRect.side_effect = box
        api.SendMessageTimeoutW.return_value = 1
        with patch.object(packaged.native, "owned_window", return_value=None):
            self.assertIsNone(packaged.responsive_window(api, Mock(), 44))
            api.SendMessageTimeoutW.assert_not_called()
        with patch.object(packaged.native, "owned_window", return_value=123):
            api.IsWindowVisible.return_value = False
            self.assertIsNone(packaged.responsive_window(api, Mock(), 44))
            api.SendMessageTimeoutW.assert_not_called()
            api.IsWindowVisible.return_value = True
            api.SendMessageTimeoutW.return_value = 0
            self.assertIsNone(packaged.responsive_window(api, Mock(), 44))
            api.SendMessageTimeoutW.return_value = 1
            self.assertEqual(packaged.responsive_window(api, Mock(), 44), 123)
            self.assertEqual(api.SendMessageTimeoutW.call_args.args[:6], (123, 0, 0, 0, 3, 1000))
        with patch.object(packaged.native, "owned_window", side_effect=[123, None]):
            self.assertIsNone(packaged.responsive_window(api, Mock(), 44))

    def test_launch_isolated_or_fails_closed_and_reaps_only_own_child(self):
        for failure, expected in (
            (None, None), ("credentials", "Credential Manager"), ("timeout", "never became ready"),
            ("wrong_path", "points outside fixture"), ("quit", "authenticated Quit failed"),
            ("database", "changed synthetic"), ("binary", "executable changed"),
        ):
            with self.subTest(failure=failure):
                child = Mock(pid=77)
                child.poll.return_value = None
                calls = []

                def cli(argv, **opts):
                    home = opts["cwd"]
                    self.assertEqual(Path(argv[0]).read_bytes(), self.binary.read_bytes())
                    self.assertEqual(Path(argv[0]).parent.name, "program")
                    self.assertEqual(argv[1:3], ["--home", str(home)])
                    self.assertEqual(opts["env"]["W2G_HOME"], str(home))
                    command = argv[3:]
                    calls.append(command[:2])
                    if command == ["auth", "status", "--json"]:
                        payload = self.empty_auth()
                        if failure == "credentials":
                            payload["google_photos"]["source"] = "keyring"
                    elif command[:2] == ["album", "set"]:
                        self.assertEqual(command, ["album", "set", "--create-only", "--name",
                                                   packaged.native.ALBUM, "--uids", "99000001", "--json"])
                        self.assertEqual((home / "config.toml").read_bytes(),
                                         Path(packaged.__file__).with_name("packaged-studio-config.toml").read_bytes())
                        payload = {"ok": True}
                    elif command == ["status", "--json"]:
                        payload = self.state(home)
                        if failure == "wrong_path":
                            payload["desktop_app"]["db_path"] = str(self.root / "wrong.sqlite3")
                    elif command == ["quit", "--json"]:
                        (home / ".weibo2gphotos.app.lock").write_bytes(b"")
                        payload = {"ok": failure != "quit", "exited": failure != "quit"}
                    else:
                        self.fail("unexpected CLI activity")
                    return subprocess.CompletedProcess(argv, 0, stdout=json.dumps(payload).encode())

                def wait(**_opts):
                    child.poll.return_value = 0
                    if failure == "binary":
                        Path(popen.call_args.args[0][0]).write_bytes(b"changed")
                    return 0

                child.wait.side_effect = wait
                after = "changed" if failure == "database" else "fixture"
                times = [0., 0., 46.] if failure == "timeout" else [0.] * 6
                with (patch.object(packaged.native, "fixture_environment", return_value={"SystemRoot": "C:/Windows"}),
                      patch.object(packaged.desktop, "native_api"), patch.object(packaged.desktop, "active_session"),
                      patch.object(packaged.native, "native_api", return_value=(Mock(), Mock())),
                      patch.object(packaged.native, "snapshot", side_effect=["fixture", after]),
                      patch.object(packaged, "responsive_window", return_value=None if failure == "timeout" else 123),
                      patch.object(packaged.time, "monotonic", side_effect=times),
                      patch.object(packaged.time, "sleep"),
                      patch.object(packaged.subprocess, "CREATE_NO_WINDOW", 0, create=True),
                      patch.object(packaged.subprocess, "run", side_effect=cli),
                      patch.object(packaged.subprocess, "Popen", return_value=child) as popen):
                    if expected is None:
                        packaged.launch(self.binary, SHA, "1.2.10")
                    else:
                        with self.assertRaisesRegex(RuntimeError, expected):
                            packaged.launch(self.binary, SHA, "1.2.10")
                    if failure == "credentials":
                        popen.assert_not_called()
                        self.assertEqual(calls, [["auth", "status"]])
                        child.wait.assert_not_called()
                        child.kill.assert_not_called()
                    else:
                        self.assertEqual(popen.call_args.args[0][-2:], ["app", "--gui-host"])
                        self.assertEqual(popen.call_count, 1)
                        if failure in ("timeout", "wrong_path", "quit"):
                            child.kill.assert_called_once_with()
                            child.wait.assert_called_once_with(timeout=10)
                        else:
                            self.assertEqual(calls[:4], [["auth", "status"], ["album", "set"],
                                                        ["status", "--json"], ["quit", "--json"]])
                            child.wait.assert_called_once_with(timeout=15)
                            child.kill.assert_not_called()
                    self.assertEqual(self.binary.read_bytes(), b"fixture-finalized")



if __name__ == "__main__":
    unittest.main()
