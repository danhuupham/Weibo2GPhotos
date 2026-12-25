#!/usr/bin/env python3
"""Stand-ins only: reject a compositor or child that does not prove real fractional scale."""

from fnmatch import fnmatchcase
import importlib.util
import io
import os
from pathlib import Path
import unittest
from unittest.mock import Mock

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

    def test_workflow_path_filter_includes_typography_dependencies(self):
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
                "crates/weibo2gphotos/src/desktop/demo/mod.rs",
                "crates/weibo2gphotos/src/desktop/gpui_ui/native_typography.rs",
                "crates/weibo2gphotos/src/desktop/gpui_ui/theme.rs",
                "crates/weibo2gphotos/src/desktop/gpui_ui/preferences.rs",
                "crates/weibo2gphotos/src/desktop/shell/window.rs",
                "crates/weibo2gphotos/src/platform/assets.rs",
                "crates/weibo2gphotos/assets/fonts/IBMPlexMono-Regular.ttf",
                "crates/weibo2gphotos/Cargo.toml",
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

    def test_exited_child_cannot_supply_stale_success_record(self):
        probe = Mock(return_value=(1.25, 960., 560., 17.4, 0.))
        with self.assertRaisesRegex(driver.FixtureError, "process exited"):
            driver.wait_for("native typography report", probe, (Mock(poll=Mock(return_value=0)),), 1)
        probe.assert_not_called()


if __name__ == "__main__":
    unittest.main()
