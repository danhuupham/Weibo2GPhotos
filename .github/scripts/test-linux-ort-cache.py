#!/usr/bin/env python3
"""Exercise recovery with disposable stand-ins for Cargo's build cache."""
import os
from pathlib import Path
import subprocess
import tempfile
import unittest

SCRIPT = Path(__file__).resolve().with_name("ensure-linux-ort-cache.sh")


class OrtCacheRecovery(unittest.TestCase):
    def setUp(self):
        fixture = tempfile.TemporaryDirectory()
        self.addCleanup(fixture.cleanup)
        self.root = Path(fixture.name)
        self.target = self.root / "target"
        self.cache = self.root / "ort-cache"
        self.calls = self.root / "cargo-calls"
        bin_dir = self.root / "bin"
        bin_dir.mkdir()
        cargo = bin_dir / "cargo"
        cargo.write_text('#!/bin/bash\nprintf "%s\\n" "$@" >> "$CALLS"\n')
        cargo.chmod(0o700)
        self.env = {
            **os.environ,
            "PATH": str(bin_dir) + os.pathsep + os.environ["PATH"],
            "ORT_CACHE_DIR": str(self.cache),
            "CARGO_TARGET_DIR": str(self.target),
            "CALLS": str(self.calls),
        }

    def output(self, relative, library_dir, *, webgpu=False):
        path = self.target / relative
        path.parent.mkdir(parents=True)
        path.write_text(
            "cargo:rustc-link-search=native=/usr/lib\n"
            f"cargo:rustc-link-search=native={library_dir}\n"
            "cargo:rustc-link-lib=static=onnxruntime\n"
            + ("cargo:rustc-link-lib=webgpu_dawn\n" if webgpu else "")
        )

    def run_recovery(self, expect_clean):
        subprocess.run(["bash", str(SCRIPT)], env=self.env, check=True)
        expected = ["clean", "--locked", "-p", "ort-sys", "--target-dir", str(self.target)]
        if expect_clean:
            self.assertEqual(self.calls.read_text().splitlines(), expected)
        else:
            self.assertFalse(self.calls.exists())

    def library_path(self, artifact):
        digest = {
            "cpu": "02aac0d3b4927026292088986d7a377c657c88761b1c068be217a67b35447678",
            "webgpu": "28903773a7a8fcde725f3f599d406692e947a0c1356e3d39d6dae41d6452f959",
        }[artifact]
        return self.cache / "dfbin" / "x86_64-unknown-linux-gnu" / digest

    def assert_invalid_cache_shape(self):
        for args in (["--check"], []):
            with self.subTest(args=args):
                result = subprocess.run(
                    ["bash", str(SCRIPT), *args], env=self.env,
                    capture_output=True, text=True,
                )
                self.assertEqual(result.returncode, 1, result.stdout + result.stderr)
                self.assertIn("Unexpected", result.stderr)
                self.assertFalse(self.calls.exists())

    def assert_check_healthy(self):
        result = subprocess.run(
            ["bash", str(SCRIPT), "--check"], env=self.env,
            capture_output=True, text=True,
        )
        self.assertEqual(result.returncode, 0, result.stdout + result.stderr)
        self.assertFalse(self.calls.exists())

    def test_cache_root_file_is_not_a_cold_cache(self):
        self.cache.write_bytes(b"untouched cache marker")
        self.assert_invalid_cache_shape()
        self.assertEqual(self.cache.read_bytes(), b"untouched cache marker")

    def test_cache_dfbin_file_is_not_a_cold_cache(self):
        self.cache.mkdir()
        dfbin = self.cache / "dfbin"
        dfbin.write_bytes(b"untouched dfbin marker")
        self.assert_invalid_cache_shape()
        self.assertEqual(dfbin.read_bytes(), b"untouched dfbin marker")

    def test_archive_directory_is_rejected_in_orphan_and_recorded_artifacts(self):
        directory = self.library_path("cpu")
        archive = directory / "libonnxruntime.a"
        archive.mkdir(parents=True)
        marker = archive / "untouched"
        marker.write_bytes(b"not an archive")
        self.assert_invalid_cache_shape()  # Orphan scan.
        self.assertEqual(marker.read_bytes(), b"not an archive")
        self.output("debug/build/ort-sys/abc/run/stdout", directory)
        self.assert_invalid_cache_shape()  # Recorded link path.
        self.assertEqual(marker.read_bytes(), b"not an archive")

    def test_dawn_directory_is_rejected_in_orphan_and_recorded_artifacts(self):
        directory = self.library_path("webgpu")
        dawn = directory / "libwebgpu_dawn.so"
        dawn.mkdir(parents=True)
        (directory / "libonnxruntime.a").write_bytes(b"archive fixture")
        marker = dawn / "untouched"
        marker.write_bytes(b"not a library")
        self.assert_invalid_cache_shape()
        self.assertEqual(marker.read_bytes(), b"not a library")
        self.output("debug/build/ort-sys/abc/run/stdout", directory, webgpu=True)
        self.assert_invalid_cache_shape()
        self.assertEqual(marker.read_bytes(), b"not a library")

    def test_cold_cache_and_valid_archive_keep_cargo_artifacts(self):
        self.assert_check_healthy()
        self.assertFalse(self.cache.exists())
        self.run_recovery(False)
        directory = self.library_path("cpu")
        directory.mkdir(parents=True)
        (directory / "libonnxruntime.a").write_bytes(b"archive fixture")
        self.output("debug/build/ort-sys/abc/run/stdout", directory)
        self.assert_check_healthy()
        self.run_recovery(False)

    def test_stale_legacy_and_new_layout_clean_once(self):
        cpu, gpu = self.library_path("cpu"), self.library_path("webgpu")
        cpu.mkdir(parents=True)
        gpu.mkdir(parents=True)
        (cpu / "libonnxruntime.a").touch()
        self.output("debug/build/ort-sys-abc/output", cpu)
        self.output("release/build/ort-sys/def/run/stdout", gpu)
        self.run_recovery(True)
        self.assertFalse(cpu.exists())
        self.assertFalse(gpu.exists())

    def test_present_cpu_does_not_mask_missing_webgpu(self):
        cpu = self.library_path("cpu")
        cpu.mkdir(parents=True)
        (cpu / "libonnxruntime.a").write_bytes(b"archive fixture")
        self.output("debug/build/ort-sys/abc/run/stdout", cpu)
        gpu = self.library_path("webgpu")
        gpu.mkdir(parents=True)
        (gpu / "libonnxruntime.a").write_bytes(b"archive fixture")
        self.output("release/build/ort-sys/def/run/stdout", gpu, webgpu=True)
        self.run_recovery(True)
        self.assertTrue(cpu.exists())
        self.assertFalse(gpu.exists())

    def test_old_absolute_archive_location_is_invalid(self):
        previous = self.root / "old" / "dfbin" / "cpu"
        previous.mkdir(parents=True)
        (previous / "libonnxruntime.a").write_bytes(b"archive fixture")
        self.output("debug/build/ort-sys/abc/run/stdout", previous)
        self.run_recovery(True)
        self.assertTrue((previous / "libonnxruntime.a").exists())

    def test_valid_webgpu_pair_is_preserved(self):
        directory = self.library_path("webgpu")
        directory.mkdir(parents=True)
        for filename in ("libonnxruntime.a", "libwebgpu_dawn.so"):
            (directory / filename).write_bytes(b"archive fixture")
        self.output("release/build/ort-sys/ab/run/stdout", directory, webgpu=True)
        self.assert_check_healthy()
        self.run_recovery(False)

    def test_orphan_incomplete_archive_is_removed(self):
        directory = self.library_path("cpu")
        directory.mkdir(parents=True)
        self.run_recovery(True)
        self.assertFalse(directory.exists())

    def test_orphan_webgpu_requires_dawn(self):
        directory = self.library_path("webgpu")
        directory.mkdir(parents=True)
        (directory / "libonnxruntime.a").write_bytes(b"archive fixture")
        self.run_recovery(True)
        self.assertFalse(directory.exists())

    def test_check_mode_detects_stale_records_without_repairs(self):
        cpu, gpu = self.library_path("cpu"), self.library_path("webgpu")
        cpu.mkdir(parents=True)
        gpu.mkdir(parents=True)
        (cpu / "libonnxruntime.a").write_bytes(b"fixture")
        (gpu / "libonnxruntime.a").write_bytes(b"incomplete")
        self.output("debug/build/ort-sys-old/output", cpu)
        self.output("release/build/ort-sys/new/run/stdout", gpu, webgpu=True)
        before = {str(p.relative_to(self.root)): p.read_bytes() for p in self.root.rglob("*") if p.is_file()}
        result = subprocess.run(["bash", str(SCRIPT), "--check"], env=self.env, capture_output=True, text=True)
        self.assertEqual(result.returncode, 1, result.stdout + result.stderr)
        self.assertIn("no files changed", result.stdout)
        after = {str(p.relative_to(self.root)): p.read_bytes() for p in self.root.rglob("*") if p.is_file()}
        self.assertEqual(before, after)
        self.assertFalse(self.calls.exists())
        (gpu / "libwebgpu_dawn.so").write_bytes(b"fixture")
        result = subprocess.run(["bash", str(SCRIPT), "--check"], env=self.env, capture_output=True, text=True)
        self.assertEqual(result.returncode, 0, result.stdout + result.stderr)
        self.assertFalse(self.calls.exists())

    def test_check_mode_rejects_linked_or_oversized_build_log(self):
        outside = self.root / "outside"
        outside.write_bytes(b"untouched")
        record = self.target / "debug/build/ort-sys/abc/run/stdout"
        record.parent.mkdir(parents=True)
        record.symlink_to(outside)
        result = subprocess.run(["bash", str(SCRIPT), "--check"], env=self.env, capture_output=True, text=True)
        self.assertEqual(result.returncode, 1)
        self.assertIn("not inspected", result.stderr)
        self.assertEqual(outside.read_bytes(), b"untouched")
        record.unlink()
        record.write_bytes(b"x" * (1024 * 1024 + 1))
        result = subprocess.run(["bash", str(SCRIPT), "--check"], env=self.env, capture_output=True, text=True)
        self.assertEqual(result.returncode, 1)
        self.assertEqual(record.stat().st_size, 1024 * 1024 + 1)
        self.assertFalse(self.calls.exists())

    def test_symlink_escape_is_rejected(self):
        outside = self.root / "outside"
        outside.mkdir()
        marker = outside / "untouched"
        marker.write_text("safe fixture")
        directory = self.library_path("cpu")
        directory.parent.mkdir(parents=True)
        directory.symlink_to(outside, target_is_directory=True)
        self.output("debug/build/ort-sys/ab/run/stdout", directory)
        # The expected refusal emits a workflow error command. Capture it instead
        # of reporting a false CI error, and verify it was the intended refusal.
        result = subprocess.run(
            ["bash", str(SCRIPT)], env=self.env, capture_output=True, text=True
        )
        self.assertNotEqual(result.returncode, 0, result.stdout + result.stderr)
        self.assertIn(
            "Unexpected ONNX Runtime cache artifact path; refusing to remove it.",
            result.stdout + result.stderr,
        )
        self.assertTrue(marker.exists())
        self.assertFalse(self.calls.exists())


if __name__ == "__main__":
    unittest.main()
