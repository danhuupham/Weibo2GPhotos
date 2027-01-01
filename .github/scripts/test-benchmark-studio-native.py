#!/usr/bin/env python3
"""The benchmark must not report an intermediate or incorrectly scoped result."""
from contextlib import redirect_stdout
import importlib.util
import io
import json
from pathlib import Path
from tempfile import TemporaryDirectory
import unittest


spec = importlib.util.spec_from_file_location("bench", Path(__file__).with_name("benchmark-studio-native.py"))
bench = importlib.util.module_from_spec(spec)
spec.loader.exec_module(bench)


class Role:
    LANDMARK = 1
    PUSH_BUTTON = 2
    TOGGLE_BUTTON = 3


class MetricOutputTest(unittest.TestCase):
    def test_only_observer_records_enter_the_json_lines_artifact(self):
        rows = [{"metric": "mapped-window", "revision": "before"}, {"metric": "dashboard-content", "locale": "vi"}]
        with TemporaryDirectory() as tmp, redirect_stdout(io.StringIO()) as console:
            artifact = Path(tmp) / "observations.jsonl"
            for row in rows:
                print("synthetic desktop diagnostic")
                bench.emit_metric(artifact, row)
            self.assertEqual([json.loads(line) for line in artifact.read_text().splitlines()], rows)
            self.assertIn("synthetic desktop diagnostic", console.getvalue())


class WorkspaceShortcutTest(unittest.TestCase):
    def test_resolves_both_native_orders_and_rejects_incomplete_or_ambiguous_rail(self):
        for order, photo, album in (
            (("Dashboard", "Issues", "History", "Photos", "Albums", "Settings"), "alt+4", "alt+5"),
            (("Dashboard", "Photos", "Albums", "Issues", "History", "Settings"), "alt+2", "alt+3"),
        ):
            # Native stack traversal visits children in reverse; path sorting
            # must recover their actual order before assigning keyboard keys.
            rows = {(1, i): name for i, name in reversed(list(enumerate(order)))}
            routes = bench.workspace_shortcuts(rows)
            self.assertEqual(routes["Photos"], photo)
            self.assertEqual(routes["Albums"], album)
            self.assertIsNone(bench.workspace_shortcuts({path: name for path, name in rows.items() if name != "Photos"}))
            self.assertIsNone(bench.workspace_shortcuts({**rows, (2, 0): "Photos"}))


class DashboardTest(unittest.TestCase):
    def test_queries_must_match_exact_translated_count_controls(self):
        counts = {"uploaded": 1_199_999, "pending": 800_000, "failed": 1}
        for locale, names in (
            ("en", ["Uploaded: 1,199,999 (60.0%)", "Pending: 800,000 (40.0%)", "Failed: 1 (<0.1%)"]),
            ("vi", ["Đã tải lên: 1,199,999 (60.0%)", "Đang chờ: 800,000 (40.0%)", "Lỗi: 1 (<0.1%)"]),
        ):
            expected = bench.dashboard_buttons(counts, 2_000_000, locale)
            self.assertEqual(expected, set(names))
            buttons = {(Role.PUSH_BUTTON, n) for n in names}
            with self.subTest(locale=locale):
                self.assertTrue(bench.dashboard_ready(buttons, Role.PUSH_BUTTON, expected))
                for stale in (set(), {(Role.LANDMARK, "2,000,000")},
                              {(Role.LANDMARK, n) for n in names}, buttons - {(Role.PUSH_BUTTON, names[0])}):
                    self.assertFalse(bench.dashboard_ready(stale, Role.PUSH_BUTTON, expected))
                other = bench.dashboard_buttons(counts, 2_000_000, "en" if locale == "vi" else "vi")
                self.assertFalse(bench.dashboard_ready(buttons, Role.PUSH_BUTTON, other))
        with self.assertRaises(ValueError):
            bench.dashboard_buttons(counts, 0, "en")

    def test_empty_waits_for_localized_setup_action_not_initial_placeholder(self):
        expected = bench.dashboard_buttons({}, 0, "vi")
        self.assertEqual(expected, {"Mở thư viện album"})
        self.assertFalse(bench.dashboard_ready({(Role.PUSH_BUTTON, "Open album library")}, Role.PUSH_BUTTON, expected))
        self.assertTrue(bench.dashboard_ready({(Role.PUSH_BUTTON, "Mở thư viện album")}, Role.PUSH_BUTTON, expected))


class MountedAlbumControlsTest(unittest.TestCase):
    def test_folded_album_probe_follows_each_revisions_seeded_names(self):
        for first, second, folded in [("Aster Vale", "Bảo Lam", "bao lam"),
                                      ("Alpine light", "Bờ biển", "bo bien")]:
            matches = [f"{second} · {i:03}" for i in range(2, 101, 20)]
            titles = [first + " · 001", *matches]
            self.assertEqual(bench.album_probe(titles), (titles[0], folded, set(matches)))
            with self.assertRaises(ValueError):
                bench.album_probe(titles[:-1])

    def test_selects_only_one_real_roster_and_preserves_all_filtered_titles(self):
        titles = {f"Bảo Lam · {i:03}" for i in range(2, 101, 20)}
        roster = [(f"{name} · 1 Weibo source", False) for name in titles]
        self.assertEqual(bench.roster_titles({1: roster, 2: [("Unrelated", True)]}), titles)
        for empty in ({}, {1: roster, 2: roster}, {1: [("Bảo Lam", True)]}):
            self.assertFalse(bench.roster_titles(empty))
        self.assertNotEqual(bench.roster_titles({1: roster[:-1]}), titles)

    def test_cover_page_requires_exact_native_toggle_controls(self):
        def toggle(rank):
            return (Role.TOGGLE_BUTTON, f"Cover candidate {rank}: select as cover")
        for transient in (set(), {toggle(1)}, {toggle(1), toggle(19)},
                          {toggle(20), toggle(21)}, {(Role.LANDMARK, "Page 2 of 3")},
                          {(Role.PUSH_BUTTON, "Cover candidate 19: select as cover")}):
            self.assertFalse(bench.cover_page(transient, Role, 19))
        self.assertTrue(bench.cover_page({toggle(19), (Role.TOGGLE_BUTTON, "Cover candidate 20: selected")}, Role, 19))


class ScopedPhotosTest(unittest.TestCase):
    def test_requires_visible_gallery_and_exclusively_the_requested_photos(self):
        region = Role.LANDMARK, "Photo results"
        one = Role.PUSH_BUTTON, "Inspect first.jpg Bảo Lam · 002"
        other = Role.PUSH_BUTTON, "Inspect second.jpg Aster Vale · 001"
        for transient in ([region], [one], [region, one, other], [region, other]):
            self.assertFalse(bench.scoped_photos(transient, Role, "Bảo Lam · 002"))
        self.assertTrue(bench.scoped_photos([region, one], Role, "Bảo Lam · 002"))


class ThumbnailCountsTest(unittest.TestCase):
    def test_both_expected_terminal_states_are_counted_separately(self):
        expected = {"jpg", "gif"}
        self.assertEqual(bench.settled_thumbnail_counts({"jpg": "", "gif": "Thumbnail unavailable"}, expected),
                         (1, 1))
        self.assertEqual(bench.settled_thumbnail_counts(
            {"jpg": "Uploaded · ★ · Live · Photo score: 8.5", "gif": "Pending · Thumbnail unavailable"}, expected),
            (1, 1))
        for label in ["Pending · Loading thumbnail…", "unexpected", "Uploaded · unknown"]:
            self.assertIsNone(bench.settled_thumbnail_counts({"jpg": "Uploaded", "gif": label}, expected))
        for transient in ({}, {"jpg": ""}, {"jpg": "", "gif": "Loading thumbnail…"},
                          {"jpg": "", "gif": "unexpected"}, {"jpg": "", "other": ""}):
            self.assertIsNone(bench.settled_thumbnail_counts(transient, expected))


class OptionCursorTest(unittest.TestCase):
    def test_highlight_must_be_unique_and_in_the_matching_list(self):
        options = {"All statuses", "Uploaded"}
        def cursor(*lists):
            return bench.option_highlighted(dict(enumerate(lists)), options.issubset, "Uploaded")
        self.assertTrue(cursor([("All statuses", False), ("Uploaded", True), ("Failed", False)]))
        self.assertFalse(cursor([("All statuses", True), ("Uploaded", True)]))
        self.assertFalse(cursor([("Uploaded", True)], [("All statuses", False)]))
        self.assertFalse(cursor([("All statuses", True), ("Uploaded", False)]))


    def test_accepts_only_known_before_and_after_date_sort_menus(self):
        dates = {"Newest taken", "Oldest taken", "Latest uploaded"}
        self.assertTrue(bench.date_sort_options(dates))
        self.assertTrue(bench.date_sort_options(dates | {"Highest score"}))
        self.assertFalse(bench.date_sort_options(dates | {"Other"}))
        self.assertFalse(bench.date_sort_options(dates - {"Newest taken"}))


class PaginationTest(unittest.TestCase):
    def test_requires_a_settled_unambiguous_summary(self):
        for name in ("Loading photos…", "20,000 photos · Page 400 of 800 · Loading photos…",
                     "20,000 photos · Page 400 of ???"):
            self.assertIsNone(bench.page_summary([name]))
        self.assertEqual(bench.page_summary(["20,000 photos · Page 400 of 800"]), (20000, 400, 800))
        self.assertEqual(bench.page_summary(["1 photo · Page 1 of 1"]), (1, 1, 1))

    def test_masonry_total_is_not_a_page_number(self):
        self.assertEqual(bench.page_summary(["Total photos: 20,000"]), (20000, None, None))
        self.assertEqual(bench.page_summary(["Results: 20,000"]), (20000, None, None))
        self.assertIsNone(bench.page_summary(["Results: 20,000 · Loading photos…"]))
        self.assertIsNone(bench.page_summary(["Total photos: 12", "Results: 24"]))
        self.assertIsNone(bench.page_summary(["Total photos: 20,000 · Loading photos…"]))
        self.assertIsNone(bench.page_summary(["Total photos: 12", "Total photos: 24"]))


if __name__ == "__main__":
    unittest.main()
