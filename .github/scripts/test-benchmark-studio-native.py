#!/usr/bin/env python3
"""The benchmark must not report an intermediate or incorrectly scoped result."""
import importlib.util
from pathlib import Path
import unittest


spec = importlib.util.spec_from_file_location("bench", Path(__file__).with_name("benchmark-studio-native.py"))
bench = importlib.util.module_from_spec(spec)
spec.loader.exec_module(bench)


class Role:
    LANDMARK = 1
    PUSH_BUTTON = 2


class ScopedPhotosTest(unittest.TestCase):
    def test_requires_visible_gallery_and_exclusively_the_requested_photos(self):
        region = Role.LANDMARK, "Photo results"
        one = Role.PUSH_BUTTON, "Inspect first.jpg Bờ biển · 002"
        other = Role.PUSH_BUTTON, "Inspect second.jpg Alpine light · 001"
        for transient in ([region], [one], [region, one, other], [region, other]):
            self.assertFalse(bench.scoped_photos(transient, Role, "Bờ biển · 002"))
        self.assertTrue(bench.scoped_photos([region, one], Role, "Bờ biển · 002"))


class ThumbnailCountsTest(unittest.TestCase):
    def test_both_expected_terminal_states_are_counted_separately(self):
        expected = {"jpg", "gif"}
        self.assertEqual(bench.settled_thumbnail_counts({"jpg": "", "gif": "Thumbnail unavailable"}, expected),
                         (1, 1))
        for transient in ({}, {"jpg": ""}, {"jpg": "", "gif": "Loading thumbnail…"},
                          {"jpg": "", "gif": "unexpected"}, {"jpg": "", "other": ""}):
            self.assertIsNone(bench.settled_thumbnail_counts(transient, expected))


class PaginationTest(unittest.TestCase):
    def test_requires_a_settled_unambiguous_summary(self):
        for name in ("Loading photos…", "20,000 photos · Page 400 of 800 · Loading photos…",
                     "20,000 photos · Page 400 of ???"):
            self.assertIsNone(bench.page_summary([name]))
        self.assertEqual(bench.page_summary(["20,000 photos · Page 400 of 800"]), (20000, 400, 800))
        self.assertEqual(bench.page_summary(["1 photo · Page 1 of 1"]), (1, 1, 1))


if __name__ == "__main__":
    unittest.main()
