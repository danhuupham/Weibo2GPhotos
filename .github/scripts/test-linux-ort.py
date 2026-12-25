#!/usr/bin/env python3
"""Check the library resolver against isolated, synthetic installed wheel layouts."""

from importlib.metadata import Distribution
from pathlib import Path, PureWindowsPath
import runpy
from tempfile import TemporaryDirectory
import unittest

installer = runpy.run_path(str(Path(__file__).resolve().parents[1]
                               / "requirements/install-linux-ort.py"))


class InstalledWheel(unittest.TestCase):
    def setUp(self):
        fixture = TemporaryDirectory()
        self.addCleanup(fixture.cleanup)
        self.root = Path(fixture.name).resolve(strict=True)
        self.metadata = self.root / "onnxruntime-1.32.0.dist-info"
        self.metadata.mkdir()
        (self.metadata / "METADATA").write_text("Name: onnxruntime\nVersion: 1.32.0\n")
        self.library = self.root / "onnxruntime/capi/libonnxruntime.so.1.32.0"
        self.library.parent.mkdir(parents=True)
        self.library.touch()
        (self.metadata / "RECORD").write_text(f"{self.library.relative_to(self.root).as_posix()},,\n")

    def resolve(self):
        return installer["library_path"](self.root)

    def test_path_tracks_wheel_version(self):
        self.assertEqual(self.resolve(), self.library)

    def test_windows_paths_resolve_against_posix_wheel_records(self):
        wheel = Distribution.at(self.metadata)
        native = PureWindowsPath("onnxruntime", "capi", self.library.name)
        self.assertTrue(installer["wheel_owns"](wheel, native))
        self.assertFalse(installer["wheel_owns"](wheel, native.with_name("missing.so")))

    def test_stale_library_is_ambiguous(self):
        self.library.with_suffix(".1").touch()
        with self.assertRaisesRegex(ValueError, "one versioned"):
            self.resolve()

    def test_library_absent(self):
        self.library.unlink()
        with self.assertRaisesRegex(ValueError, "one versioned"):
            self.resolve()

    def test_unowned_library(self):
        (self.metadata / "RECORD").unlink()
        with self.assertRaisesRegex(ValueError, "wheel metadata"):
            self.resolve()

    def test_mismatched_version(self):
        (self.metadata / "METADATA").write_text("Name: onnxruntime\nVersion: 1.32.1\n")
        with self.assertRaisesRegex(ValueError, "wheel metadata"):
            self.resolve()

    def test_ambiguous_distribution(self):
        other = self.root / "onnxruntime-1.32.1.dist-info"
        other.mkdir()
        (other / "METADATA").write_text("Name: onnxruntime\nVersion: 1.32.1\n")
        with self.assertRaisesRegex(ValueError, "one installed"):
            self.resolve()

    def test_nonempty_target_not_overwritten(self):
        with self.assertRaisesRegex(ValueError, "empty install directory"):
            installer["install"](self.root, self.root / "does-not-exist")
        self.assertEqual(self.resolve(), self.library)


if __name__ == "__main__":
    unittest.main()
