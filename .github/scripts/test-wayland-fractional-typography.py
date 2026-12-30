#!/usr/bin/env python3
"""Stand-ins only: reject fractional typography or dialog evidence without native scale and ownership."""

from contextlib import redirect_stdout
from fnmatch import fnmatchcase
import importlib.util
import io
import json
import os
from pathlib import Path
import tempfile
import unittest
from unittest.mock import Mock, patch

spec = importlib.util.spec_from_file_location("wayland", Path(__file__).with_name("smoke-linux-studio-wayland.py"))
driver = importlib.util.module_from_spec(spec)
spec.loader.exec_module(driver)

GLOBALS = {"wp_fractional_scale_manager_v1": 1, "wp_viewporter": 1}
REPORT = b"W2G_NATIVE_TYPOGRAPHY_OK 1.25 960.00 560.00 17.400 0.000\n"


def rect(width, height):
    return dict(x=0, y=0, width=width, height=height)


def output(percent):
    scale, width, height = {"125": (1.25, 1280, 800), "150": (1.5, 1536, 960)}[percent]
    return dict(active=True, name="HEADLESS-1", scale=scale,
                current_mode=dict(width=width, height=height), rect=rect(1024, 640))


def tree(**overrides):
    child = dict(id=42, pid=7, type="con", name=driver.TITLE, app_id=driver.APP_ID,
                 visible=True, shell="xdg_shell", window=None, nodes=[], floating_nodes=[],
                 rect=rect(960, 560), window_rect=rect(960, 560))
    child.update(overrides)
    return dict(id=1, type="root", nodes=[child], floating_nodes=[])


class FractionalTests(unittest.TestCase):
    def test_physical_mode_logical_rect_and_scale_must_match(self):
        for percent in driver.FRACTIONAL_MODES:
            expected = output(percent)
            driver.fractional_capabilities([expected], GLOBALS, percent)
            for changes in (dict(scale=1), dict(scale=2), dict(scale=True),
                            dict(current_mode=dict(width=1024, height=640)),
                            dict(rect=rect(1280, 800)), dict(active=False), dict(name="X11-1")):
                with self.subTest(percent=percent, changes=changes), self.assertRaises(driver.FixtureError):
                    driver.fractional_capabilities([dict(expected, **changes)], GLOBALS, percent)
            with self.assertRaises(driver.FixtureError):
                driver.fractional_capabilities([expected, dict(expected, active=False)], GLOBALS, percent)

    def test_workflow_path_filter_includes_typography_and_dialog_dependencies(self):
        workflow = Path(__file__).resolve().parents[1] / "workflows/native-wayland-experimental.yml"
        lines = workflow.read_text(encoding="utf-8").splitlines()
        start = lines.index("    paths:") + 1
        end = lines.index("  workflow_dispatch:")
        patterns = []
        for line in lines[start:end]:
            self.assertRegex(line, r"^      - '[A-Za-z0-9._/-]+(?:/\*\*)?'$")
            patterns.append(line.split("'")[1])
        for path in (
                ".github/scripts/test-wayland-fractional-typography.py",
                ".github/scripts/smoke-linux-studio-wayland.py",
                "crates/weibo2gphotos/examples/studio-demo.rs",
                "crates/w2g-studio/src/demo.rs",
                "crates/w2g-studio/src/native_typography.rs",
                "crates/w2g-studio/src/root.rs",
                "crates/w2g-studio/src/root/chrome.rs",
                "crates/w2g-studio/src/shell/window.rs",
                "crates/w2g-studio/src/shell/window/presets.rs",
                "crates/w2g-studio/src/shell/window/presets/tests.rs",
                "crates/w2g-studio/Cargo.toml",
                "crates/w2g-studio-core/Cargo.toml",
                "crates/w2g-studio-core/src/theme.rs",
                "crates/w2g-studio-core/src/preferences.rs",
                "crates/w2g-studio-core/src/input.rs",
                "crates/w2g-studio-core/src/locale.rs",
                "crates/w2g-studio-core/src/assets.rs",
                "crates/w2g-studio-core/locales/vi.yml",
                "crates/w2g-studio-core/locales/ui.yml",
                "crates/w2g-studio-core/assets/fonts/SpaceMono-Regular.ttf",
                "crates/w2g-studio-settings/Cargo.toml",
                "crates/w2g-studio-settings/src/lib.rs",
                "crates/w2g-studio-settings/src/view/general.rs",
                "crates/w2g-desktop/Cargo.toml",
                "crates/w2g-desktop/src/config_service.rs",
                "crates/w2g-desktop/src/runtime.rs",
                "crates/w2g-desktop/src/runtime/schedule.rs",
                "crates/w2g-desktop/src/types.rs",
                "crates/w2g-desktop/src/types/settings.rs",
                "crates/w2g-platform/Cargo.toml",
                "crates/w2g-platform/src/desktop_config.rs",
                "crates/weibo2gphotos/Cargo.toml",
                "Cargo.toml",
                "Cargo.lock"):
            with self.subTest(path=path):
                self.assertTrue(any(fnmatchcase(path, pattern) for pattern in patterns))
        self.assertFalse(any(fnmatchcase("crates/w2g-db/src/schema.rs", pattern) for pattern in patterns))

    def test_missing_fractional_protocol_cannot_pass(self):
        for missing in GLOBALS:
            with self.subTest(missing=missing), self.assertRaisesRegex(driver.FixtureError, "protocols"):
                driver.fractional_capabilities([output("125")],
                                               {name: version for name, version in GLOBALS.items() if name != missing},
                                               "125")

    def test_exact_bounded_record_and_partial_reads(self):
        self.assertEqual(driver.read_typography_report(io.BytesIO(REPORT), bytearray()),
                         (1.25, 960., 560., 17.4, 0.))
        pipe = Mock()
        pipe.read.side_effect = [None, REPORT[:20], REPORT[20:]]
        buffer = bytearray()
        self.assertIsNone(driver.read_typography_report(pipe, buffer))
        self.assertIsNone(driver.read_typography_report(pipe, buffer))
        self.assertEqual(driver.read_typography_report(pipe, buffer), (1.25, 960., 560., 17.4, 0.))
        for invalid in (b"", b"wrong report\n", REPORT + REPORT,
                        REPORT.replace(b"1.25", b"nan"), b"x" * (driver.TYPOGRAPHY_REPORT_LIMIT + 1)):
            with self.subTest(payload=invalid[:30]), self.assertRaises(driver.FixtureError):
                driver.read_typography_report(io.BytesIO(invalid), bytearray())
        pipe = io.BytesIO(REPORT[:-1])
        buffer = bytearray()
        self.assertIsNone(driver.read_typography_report(pipe, buffer))
        with self.assertRaises(driver.FixtureError):
            driver.read_typography_report(pipe, buffer)

    @unittest.skipUnless(os.name == "posix", "native POSIX pipe only")
    def test_real_nonblocking_pipe_requires_complete_single_record(self):
        read_fd, write_fd = os.pipe()
        with os.fdopen(read_fd, "rb", buffering=0) as pipe, os.fdopen(write_fd, "wb", buffering=0) as writer:
            os.set_blocking(pipe.fileno(), False)
            buffer = bytearray()
            self.assertIsNone(driver.read_typography_report(pipe, buffer))
            writer.write(REPORT[:20])
            self.assertIsNone(driver.read_typography_report(pipe, buffer))
            writer.write(REPORT[20:])
            self.assertEqual(driver.read_typography_report(pipe, buffer), (1.25, 960., 560., 17.4, 0.))
            self.assertIsNone(pipe.read(1))  # The owned child is still alive.
            writer.close()
            self.assertEqual(pipe.read(1), b"")  # Required after clean child exit.

    def test_actual_child_scale_viewport_digits_and_owned_geometry(self):
        for percent, scale in (("125", 1.25), ("150", 1.5)):
            valid = (scale, 960., 560., 17.4, 0.)
            driver.verify_typography_report(valid, percent, tree(), 7, 42)
            for bad in ((1., *valid[1:]), (2., *valid[1:]),
                        (scale, 959., *valid[2:]), (scale, 960., 641., *valid[3:]),
                        (scale, 960., 560., 0.1, 0.), (scale, 960., 560., 17.4, 0.101)):
                with self.subTest(percent=percent, report=bad), self.assertRaises(driver.FixtureError):
                    driver.verify_typography_report(bad, percent, tree(), 7, 42)
            for changes in (dict(pid=8), dict(id=43), dict(shell="xwayland"), dict(app_id="other"),
                            dict(visible=False), dict(name="other"), dict(rect=rect(1025, 560)),
                            dict(window_rect=rect(980, 560))):
                with self.subTest(percent=percent, changes=changes), self.assertRaises(driver.FixtureError):
                    driver.verify_typography_report(valid, percent, tree(**changes), 7, 42)

    def test_fractional_dialog_geometry_requires_real_owned_focus_and_scale(self):
        for percent, scale in (("125", 1.25), ("150", 1.5)):
            with self.subTest(percent=percent):
                host = (0, 0, int(960 * scale), int(560 * scale))
                width = int(506 * scale)
                x = round((host[2] - width) / 2)
                y = round(host[3] / 2 + 0.875 * 18 * scale - 150)
                content = (x, y, width, 300)
                keep = (x + 55, y + 200, 100, 40)
                discard = (x + 195, y + 200, 230, 40)
                view = tree(focused=True)
                valid = (host, content, keep, discard)
                self.assertEqual(driver.verify_fractional_dialog(percent, view, 7, 42, valid),
                                 (960, 560, width))
                # AccessKit truncates floating-point bounds to integer device pixels.
                self.assertEqual(driver.verify_fractional_dialog(
                    percent, view, 7, 42, (host, (x, y, int(506 * scale + 1), 300), keep, discard)),
                    (960, 560, int(506 * scale + 1)))
                for bad in (
                        valid[1:], (*valid, keep), (host, content[:3], keep, discard),
                        (host, (x, y, 506, 300), keep, discard),  # integer-scale fallback
                        (host, (x, y, 1080, 300), keep, discard),
                        (host, (x, y, width + 3, 300), keep, discard),
                        (content, host, keep, discard), (content, content, keep, discard),
                        (host, (-1, y, width, 300), keep, discard),
                        (host, (1000, y, width, 300), keep, discard),
                        (host, content, (x, y, 0, 40), discard),
                        (host, content, (x, y, True, 40), discard),
                        (host, content, keep, keep),
                        (host, content, keep, (x + width, y, 230, 40))):
                    with self.subTest(bounds=bad), self.assertRaises(driver.FixtureError):
                        driver.verify_fractional_dialog(percent, view, 7, 42, bad)
                for dx, dy in ((-3, 0), (3, 0), (0, -3), (0, 3), (48, 0), (0, 48)):
                    bad = (host, *((a + dx, b + dy, w, h) for a, b, w, h in valid[1:]))
                    with self.subTest(offset=(dx, dy)), self.assertRaises(driver.FixtureError):
                        driver.verify_fractional_dialog(percent, view, 7, 42, bad)
                for changes in (dict(pid=8), dict(id=43), dict(visible=False),
                                dict(shell="xwayland"), dict(focused=False),
                                dict(rect=rect(1025, 560)), dict(window_rect=rect(959, 560))):
                    with self.subTest(changes=changes), self.assertRaises(driver.FixtureError):
                        driver.verify_fractional_dialog(percent, tree(**({"focused": True} | changes)), 7, 42, valid)

    def test_fractional_dialog_bounds_require_unique_scoped_components(self):
        scope = ("host", "content", "keep", "discard")
        atspi = Mock()
        nodes = [Mock() for _ in scope]
        visible, showing = atspi.StateType.VISIBLE, atspi.StateType.SHOWING
        for node in nodes:
            node.get_state_set.return_value.contains.side_effect = lambda flag: flag in (visible, showing)
            node.get_component_iface.return_value.get_extents.return_value = Mock(x=1, y=2, width=3, height=4)
        matching = [(label, True, node) for label, node in zip(scope, nodes, strict=True)]
        self.assertEqual(driver.fractional_dialog_bounds(scope, matching, atspi),
                         ((1, 2, 3, 4),) * 4)
        for node in nodes:
            node.get_component_iface.return_value.get_extents.assert_called_once_with(atspi.CoordType.WINDOW)
        for invalid in (matching[:-1], [*matching, matching[0]],
                        [*matching, ("content", False, nodes[1])],
                        [*matching[:-1], ("discard", False, nodes[3])]):
            with self.subTest(matches=len(invalid)), self.assertRaises(driver.FixtureError):
                driver.fractional_dialog_bounds(scope, invalid, atspi)
        nodes[2].get_component_iface.return_value.get_extents.return_value = None
        with self.assertRaises(driver.FixtureError):
            driver.fractional_dialog_bounds(scope, matching, atspi)
        nodes[2].get_component_iface.return_value = None
        with self.assertRaises(driver.FixtureError):
            driver.fractional_dialog_bounds(scope, matching, atspi)

    def test_fractional_dialog_bounds_require_visible_and_showing(self):
        scope = ("host", "content", "keep", "discard")
        atspi = Mock()
        nodes = [Mock() for _ in scope]
        visible, showing = atspi.StateType.VISIBLE, atspi.StateType.SHOWING
        for node in nodes:
            node.get_state_set.return_value.contains.side_effect = lambda flag: flag in (visible, showing)
            node.get_component_iface.return_value.get_extents.return_value = Mock(x=1, y=2, width=3, height=4)
        matching = [(label, True, node) for label, node in zip(scope, nodes, strict=True)]
        for node in nodes:
            states = node.get_state_set.return_value
            for missing in (visible, showing):
                states.contains.side_effect = lambda flag, absent=missing: flag is not absent
                self.assertIsNone(driver.fractional_dialog_bounds(scope, matching, atspi))
            states.contains.side_effect = lambda flag: flag in (visible, showing)

    def test_crash_diagnostics_report_only_exit_status_and_allowlisted_category(self):
        for content, expected in [
                (b"thread 'sensitive-path' panicked at private-data", "rust-panic"),
                (b"Wayland protocol error on private object", "protocol-error"),
                (b"private report without a known error", "unclassified")]:
            with self.subTest(expected=expected), redirect_stdout(io.StringIO()) as output:
                process = Mock()
                process.poll.return_value = 101
                stderr = io.BytesIO(b"x" * 70000 + content)
                driver.report_unexpected_exit("Studio", process, stderr)
                self.assertEqual(output.getvalue(), f"Wayland fixture exit: Studio, status=101, category={expected}\n")
        process = Mock()
        process.poll.return_value = None
        with redirect_stdout(io.StringIO()) as output:
            driver.report_unexpected_exit("Studio", process)
            self.assertEqual(output.getvalue(), "")

    @unittest.skipUnless(os.name == "posix" and os.getuid() != 0, "private non-root Wayland fixture")
    def test_dirty_close_writes_current_style_at_each_language(self):
        binary = Mock()
        binary.name = "weibo2gphotos"
        binary.is_file.return_value = True
        private_dirs = {"XDG_RUNTIME_DIR": "runtime", "XDG_CONFIG_HOME": "config",
                        "XDG_CACHE_HOME": "cache", "XDG_DATA_HOME": "data",
                        "TMPDIR": "tmp", "W2G_CREDENTIALS_DIR": "no-credentials"}
        for language in driver.LABELS:
            with self.subTest(language=language), tempfile.TemporaryDirectory() as directory:
                home = Path(directory).resolve()
                for relative in private_dirs.values():
                    (home / relative).mkdir(mode=0o700)
                env = {name: str(home / relative) for name, relative in private_dirs.items()}
                env.update(HOME=str(home), DBUS_SESSION_BUS_ADDRESS="unused-fixture")
                with (patch.dict(os.environ, env, clear=True),
                      patch.object(driver, "run_fixture") as run_fixture,
                      redirect_stdout(io.StringIO())):
                    driver.exercise(binary, keyboard=True, dirty_language=language, fractional_percent="125")
                    run_fixture.assert_called_once()
                style = json.loads((home / "app/studio-preferences.json").read_text(encoding="utf-8"))
                self.assertEqual(style, {
                    "version": 7, "color_scheme": "dark", "light_theme": "default",
                    "dark_theme": "default", "language": language, "font": "sans",
                    "size": 18, "reduce_motion": True, "window_size": "standard",
                })

    def test_fractional_modes_reject_wrong_binary_and_mode_before_launch(self):
        def binary(name, exists=True):
            result = Mock()
            result.name = name
            result.is_file.return_value = exists
            return result

        demo = binary("studio-demo")
        studio = binary("weibo2gphotos")
        with (patch.dict(os.environ, {}, clear=True),
              patch.object(driver.subprocess, "Popen") as launch,
              redirect_stdout(io.StringIO())):
            for executable, options in (
                    (studio, dict(fractional_percent="125")),
                    (demo, dict(keyboard=True, dirty_language="vi", fractional_percent="150")),
                    (demo, dict(keyboard=True, fractional_percent="125")),
                    (studio, dict(keyboard=True, dirty_language="en", fractional_percent="100")),
                    (studio, dict(dirty_language="en", fractional_percent="125")),
                    (binary("weibo2gphotos", False),
                     dict(keyboard=True, dirty_language="en", fractional_percent="125"))):
                with self.subTest(binary=executable.name, options=options), self.assertRaises(driver.FixtureError):
                    driver.exercise(executable, **options)
            launch.assert_not_called()

    def test_exited_child_cannot_supply_stale_success_record(self):
        probe = Mock(return_value=(1.25, 960., 560., 17.4, 0.))
        with self.assertRaisesRegex(driver.FixtureError, "process exited"):
            driver.wait_for("native typography report", probe, (Mock(poll=Mock(return_value=0)),), 1)
        probe.assert_not_called()


if __name__ == "__main__":
    unittest.main()
