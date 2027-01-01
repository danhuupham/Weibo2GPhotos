#!/usr/bin/env python3
"""Observe a privately seeded Studio demo using its native X11 accessibility tree."""
import argparse
from contextlib import closing, suppress
import importlib.util
import json
import os
from pathlib import Path
import re
import sqlite3
import subprocess
import time
import unicodedata


def scoped_photos(labels, roles, album):
    inspect = [name for role, name in labels if role == roles.PUSH_BUTTON and name.startswith("Inspect ")]
    return (roles.LANDMARK, "Photo results") in labels and bool(inspect) and all(
        name.endswith(" " + album) for name in inspect
    )


def option_highlighted(list_rows, matches_list, name):
    return any(matches_list({label for label, _ in rows})
               and [label for label, selected in rows if selected] == [name]
               for rows in list_rows.values())


def date_sort_options(visible):
    dates = {"Newest taken", "Oldest taken", "Latest uploaded"}
    # The paired benchmark also runs a pre-removal build, whose menu still
    # includes the old fourth option. Both builds are measured using dates.
    return visible in (dates, dates | {"Highest score"})


def settled_thumbnail_counts(descriptions, expected):
    # Large fixtures deliberately include unsupported image types. Errors are
    # terminal and reported, never silently counted as decoded image pixels.
    if not expected or descriptions.keys() != expected:
        return None
    # Earlier builds exposed only thumbnail state. The masonry wall gives the
    # tile a richer description: status, optional badges/score, then any error.
    metadata = r"(?:Uploaded|Pending|Failed)(?: · ★)?(?: · Live)?(?: · Photo score: -?[0-9]+(?:\.[0-9]+)?)?"
    ready = sum(value == "" or re.fullmatch(metadata, value) is not None for value in descriptions.values())
    failed = sum(value == "Thumbnail unavailable"
                 or re.fullmatch(metadata + " · Thumbnail unavailable", value) is not None
                 for value in descriptions.values())
    if ready + failed != len(expected):
        return None
    return ready, failed


STATUS_LABELS = {
    "en": ("Uploaded", "Pending", "Failed", "Open album library"),
    "vi": ("Đã tải lên", "Đang chờ", "Lỗi", "Mở thư viện album"),
}


def workspace_shortcuts(tree_items):
    # The observer is shared by both archived builds. Resolve each build's
    # actual rail order before measuring, not the current branch's key mapping.
    expected = {"Dashboard", "Photos", "Albums", "Issues", "History", "Settings"}
    rows = [name for _, name in sorted(tree_items.items()) if name in expected]
    if len(rows) != len(expected) or set(rows) != expected:
        return None
    return {name: f"alt+{index}" for index, name in enumerate(rows, 1)}


def album_probe(titles):
    # The same observer runs against both revisions, each of which seeds its
    # own library. Use its saved names, never the current branch's vocabulary.
    first, second = titles[:2]
    stem, sep, suffix = second.rpartition(" · ")
    matches = {f"{stem} · {i:03}" for i in range(2, 101, 20)}
    query = "".join(c for c in unicodedata.normalize("NFD", stem.lower())
                    if not unicodedata.combining(c))
    if (not sep or suffix != "002" or not query or not query.isascii()
            or not matches.issubset(titles) or not first.endswith(" · 001")):
        raise ValueError("unexpected large roster fixture")
    return first, query, matches


def dashboard_buttons(counts, total, locale):
    if sum(counts.values()) != total:
        raise ValueError("synthetic fixture cardinality changed")
    *statuses, empty = STATUS_LABELS[locale]
    if total == 0:
        return {empty}
    expected = set()
    for status, label in zip(("uploaded", "pending", "failed"), statuses, strict=True):
        count = counts.get(status, 0)
        percent = 100.0 * count / total
        share = "<0.1%" if count and percent < 0.1 else f"{percent:.1f}%"
        expected.add(f"{label}: {count:,} ({share})")
    return expected


def dashboard_ready(labels, button, expected):
    # The ring total is plain rendered text, not an AT-SPI name. Its sibling
    # status routes expose the actual query counts and percentages as buttons.
    return all((button, name) in labels for name in expected)


def roster_titles(list_rows):
    # Each virtualized Kit List exposes only mounted rows. A complete folded
    # match fits on this viewport; never mistake unrelated list rows for albums.
    mounted = []
    for rows in list_rows.values():
        titles = [re.fullmatch(r"(.+ · [0-9]{3}) · .+", name) for name, _ in rows]
        if titles and all(titles):
            mounted.append({m[1] for m in titles})
    return mounted[0] if len(mounted) == 1 else set()


def cover_page(labels, roles, first):
    # Kit calls .toggled(picked) for both states; AccessKit exports these as
    # AT-SPI toggle buttons even when unpressed, unlike gallery Inspect.
    ranks = {int(match[1]) for role, name in labels if role == roles.TOGGLE_BUTTON
             and (match := re.fullmatch(r"Cover candidate ([0-9]+): (?:selected|select as cover)", name))}
    # The rendered 18-cell page might be clipped, but a stale or mixed page
    # cannot satisfy the exact first rank plus the exclusive range.
    return first in ranks and ranks <= set(range(first, first + 18))


def pr_base(event_path):
    with event_path.open() as event:
        body = json.load(event)["pull_request"].get("body") or ""
    bases = re.findall(r"^<!-- studio-native-performance-benchmark:([0-9a-f]{40}) -->\s*$", body, re.M)
    if len(bases) != 1:
        raise ValueError("expected one exact benchmark marker with a full ancestor SHA")
    return bases[0]

THIS = Path(__file__).resolve().parent
SCENARIOS = {"normal": 500, "large": 2_000_000, "edge": 900, "empty": 0, "errors": 400}


def prepare(worktree):
    """Instrument ONLY an archived build copy; keep production UI/data paths unchanged."""
    for candidate in (
        worktree / "crates/w2g-studio/src/demo.rs",
        worktree / "crates/weibo2gphotos/src/desktop/demo.rs",
        worktree / "crates/weibo2gphotos/src/desktop/demo/mod.rs",
    ):
        if candidate.is_file():
            path = candidate
            break
    else:
        raise RuntimeError("could not locate Studio demo source in worktree")
    source = path.read_text()
    old = '''    let home = tempfile::Builder::new().prefix("w2g-demo-").tempdir()?;
    let path = home.path().join("demo.sqlite3");
    demo::create(&path, scenario, Timestamp::now())?;
    if scenario != Scenario::Empty {
        std::fs::write(home.path().join("config.toml"), SCHEDULES)?;
    }
    let runtime = DesktopRuntime::demo(home.path(), scenario);'''
    new = '''    // Identical measurement seam in BOTH archived builds. The shell creates
    // the private root; this demo creates its own library and never opens live state.
    let parent = std::env::temp_dir();
    if !parent.join("offline-benchmark-marker").is_file() {
        return Err("private benchmark directory required".into());
    }
    let home = parent.join(format!("fixture-{scenario:?}"));
    let path = home.join("demo.sqlite3");
    if std::env::var("BENCH_PHASE").as_deref() == Ok("seed") {
        std::fs::create_dir(&home)?;
        let anchor = Timestamp::from_second(std::env::var("BENCH_ANCHOR")?.parse()?)?;
        demo::create(&path, scenario, anchor)?;
        if scenario != Scenario::Empty {
            std::fs::write(home.join("config.toml"), SCHEDULES)?;
        }
        return Ok(());
    }
    if !path.is_file() { return Err("benchmark requires pre-seeded fixture".into()); }
    let runtime = DesktopRuntime::demo(&home, scenario);'''
    # The foreground task sleeps between samples; it neither redraws nor polls
    # the window. Delay includes the OS scheduler, not just GPUI callback work.
    seams = {
        old: new, "    home.close()?;": "",
        "    let ready = Rc::clone(&opened);": """    let ready = Rc::clone(&opened);
    let ticks = Rc::new(Cell::new((0_u64, 0_u64, 0_u128)));
    let observed = Rc::clone(&ticks);""",
        "        .run(move |cx| {": """        .run(move |cx| {
            let timer = cx.background_executor().clone();
            cx.spawn(async move |_| {
                let period = std::time::Duration::from_millis(50);
                loop {
                    let started = std::time::Instant::now();
                    timer.timer(period).await;
                    let late = started.elapsed().saturating_sub(period).as_micros();
                    let (n, delayed, max) = observed.get();
                    observed.set((n + 1, delayed + u64::from(late >= 50_000), max.max(late)));
                }
            }).detach();""",
        "    if !opened.get() {": """    let (n, delayed, max) = ticks.get();
    std::fs::write(std::env::temp_dir().join("foreground-ticks"), format!("{n} {delayed} {max}"))?;
    if !opened.get() {""",
    }
    for source_part, replacement in seams.items():
        if source.count(source_part) != 1:
            raise RuntimeError("demo measurement seam changed; inspect before measuring")
        source = source.replace(source_part, replacement)
    path.write_text(source)


def page_summary(names):
    summaries = []
    for name in names:
        if match := re.fullmatch(r"([0-9,]+) photos? · Page ([0-9,]+) of ([0-9,]+)", name):
            summaries.append(tuple(int(n.replace(",", "")) for n in match.groups()))
        # Compare the current filter-bar count with builds using the earlier footer label.
        elif match := re.fullmatch(r"(?:Results|Total photos): ([0-9,]+)", name):
            summaries.append((int(match[1].replace(",", "")), None, None))
    return summaries[0] if len(summaries) == 1 else None


def rss_kib(pid):
    match = re.search(r"^VmRSS:\s+(\d+) kB$", Path(f"/proc/{pid}/status").read_text(), re.M)
    if not match:
        raise RuntimeError("could not sample demo RSS")
    return int(match[1])


def emit_metric(path, row):
    # D-Bus and AT-SPI also write to the hosted session's stdout. Only the
    # observer owns the results file; console diagnostics remain in job logs.
    line = json.dumps(row, ensure_ascii=True)
    with path.open("a", encoding="utf-8") as output:
        print(line, file=output)
    print(line, flush=True)


def run(args):
    spec = importlib.util.spec_from_file_location("journey", THIS / "smoke-linux-studio-keyboard-journey.py")
    helper = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(helper)
    root = Path(os.environ["TMPDIR"])
    if not (root / "offline-benchmark-marker").is_file():
        raise RuntimeError("a fresh isolated benchmark root is required")
    helper.enable_accessibility()
    wm = app = None

    def report(name, start=None, **values):
        row = {"revision": args.revision, "scenario": args.scenario, "locale": args.locale,
               "launch": args.launch, "metric": name, **values}
        if start is not None:
            row["elapsed_ms"] = round((time.monotonic() - start) * 1000, 2)
        if app is not None and app.poll() is None:
            row["rss_kib"] = rss_kib(app.pid)
        emit_metric(args.output, row)

    try:
        wm = subprocess.Popen(["openbox", "--sm-disable"], stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
        helper.wait("Openbox", lambda: "Name: Openbox" in helper.command("wmctrl", "-m"), (wm,))
        fresh = not (root / ("fixture-" + args.scenario.title())).exists()
        if fresh != (args.launch == "cold"):
            raise RuntimeError("fixture did not match requested fresh/reopen phase")
        db = root / ("fixture-" + args.scenario.title()) / "demo.sqlite3"
        reference = root / "status-counts.json"
        if fresh:
            subprocess.run([str(args.binary), args.scenario, "--check"], check=True, timeout=1200,
                           env={**os.environ, "BENCH_PHASE": "seed"},
                           stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
            # Obtain the oracle before asking the OS to evict fixture pages,
            # outside the measured process. The reopen does not reread the DB.
            with closing(sqlite3.connect(db.as_uri() + "?mode=ro", uri=True)) as conn:
                counts = dict(conn.execute("SELECT status, COUNT(*) FROM photos GROUP BY status"))
            reference.write_text(json.dumps(counts))
            with db.open("rb") as fixture:
                os.fsync(fixture.fileno())
                os.posix_fadvise(fixture.fileno(), 0, 0, os.POSIX_FADV_DONTNEED)

        expected = dashboard_buttons(json.loads(reference.read_text()), SCENARIOS[args.scenario], args.locale)
        tick_path = root / "foreground-ticks"
        tick_path.unlink(missing_ok=True)
        # Both samples start a fresh process with no fixture-builder allocator history.
        start = time.monotonic()
        app = subprocess.Popen([str(args.binary), args.scenario, "--size", "1440x900"],
                               stdin=subprocess.DEVNULL, stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
        title = "Weibo2GPhotos Studio · Offline demo · " + args.scenario.title()
        xid = helper.wait("mapped X11 window", lambda: helper.mapped_window(app.pid, title), (app, wm), seconds=90)
        report("mapped-window", start)
        helper.command("xdotool", "windowactivate", "--sync", str(xid))
        journey = helper.Journey(app, xid, wm)

        def chart(s):
            return next((name for name in s.names if name.startswith(("Upload activity;", "Hoạt động tải lên;"))), None)

        def dash(s):
            return dashboard_ready(s.labels, helper.BUTTON, expected)

        def observe(name, predicate, action):
            begin = time.monotonic()
            action()
            state = helper.wait(name, lambda: (s if (s := journey.state()) and predicate(s) else None),
                                (app, wm), seconds=360 if args.scenario == "large" else 60)
            report(name, begin)
            return state

        last = None

        def first_dashboard():
            nonlocal last
            if (snapshot := journey.state()) is not None:
                last = snapshot
                if dash(snapshot):
                    return snapshot
            return None

        try:
            state = helper.wait("Dashboard status controls", first_dashboard, (app, wm),
                                seconds=360 if args.scenario == "large" else 90)
        except RuntimeError:
            # Keep evidence useful without emitting free-form accessibility data.
            labels = last.labels if last is not None else set()
            report("dashboard-observer-incomplete", had_snapshot=last is not None, nodes=len(labels),
                   buttons=sum(r == helper.BUTTON for r, _ in labels),
                   matching_statuses=sum((helper.BUTTON, n) in labels for n in expected),
                   expected_statuses=len(expected), chart=bool(last and chart(last)))
            raise
        report("dashboard-content", start, fixture_photos=SCENARIOS[args.scenario],
               matched_status_controls=len(expected))

        if args.scenario == "large" and args.locale == "en" and args.launch == "warm":
            def rail():
                items = {}
                return journey.state(tree_items=items) and workspace_shortcuts(items)

            routes = helper.wait("all six ordered navigation rows", rail, (app, wm))
            prior = chart(state) or helper.wait("initial upload chart",
                        lambda: (s := journey.state()) and chart(s), (app, wm))
            journey.tab_to("72D range", lambda label: label[1] == "72D")
            observe("chart-72d", lambda s: chart(s) and chart(s) != prior, lambda: journey.keys("Return"))
            with closing(sqlite3.connect(db.as_uri() + "?mode=ro", uri=True)) as conn:
                titles = [name for (name,) in conn.execute("SELECT name FROM albums ORDER BY album_num")]
            first, query, matches = album_probe(titles)
            heading = (helper.Atspi.Role.HEADING, first)
            observe("albums", lambda s: heading in s.labels, lambda: journey.keys(routes["Albums"]))
            journey.tab_to("album search", lambda label: label[1] == "Search titles, Han or Weibo UID")
            initial = helper.wait("initial mounted roster", lambda: (s := journey.state())
                                  and (titles := roster_titles(s.list_rows)) and heading[1] in titles and titles,
                                  (app, wm))
            observe("folded album search", lambda s: roster_titles(s.list_rows) == matches,
                    lambda: helper.command("xdotool", "type", "--clearmodifiers", query))
            journey.keys("ctrl+a", "BackSpace")
            helper.wait("unfiltered roster", lambda: (s := journey.state()) and
                        roster_titles(s.list_rows) == initial, (app, wm))
            # Exercise keyboard album switching without relying on pointer coordinates.
            journey.tab_to("album roster", lambda label: label[0] == helper.Atspi.Role.LIST)
            journey.keys("Down")
            def highlighted():
                snapshot = journey.state()
                if snapshot and snapshot.focus and snapshot.focus.label[0] == helper.Atspi.Role.LIST:
                    for label, selected in snapshot.list_rows.get(snapshot.focus.path, []):
                        if selected and (m := re.match(r"^(.+ · (\d{3})) · ", label)) and m[1] != heading[1]:
                            return m[1]
                return None
            second = helper.wait("different highlighted profile", highlighted, (app, wm))
            observe("switch album", lambda s: (heading[0], second) in s.labels, lambda: journey.keys("Return"))
            journey.tab_to("next cover page", lambda l: l == (helper.BUTTON, "Next"))
            helper.wait("first page of cover candidates", lambda: (s := journey.state())
                        and cover_page(s.labels, helper.Atspi.Role, 1), (app, wm))
            observe("next cover page", lambda s: cover_page(s.labels, helper.Atspi.Role, 19),
                    lambda: journey.keys("Return"))
            journey.tab_to("View Photos", lambda l: l == (helper.BUTTON, "View Photos"))
            scoped = lambda s: scoped_photos(s.labels, helper.Atspi.Role, second)
            def thumbnails_settled(label, started, gallery):
                expected_tiles = {n for r, n in gallery.labels if r == helper.BUTTON and n.startswith("Inspect ")}
                if not expected_tiles:
                    raise RuntimeError("cannot measure an empty gallery")
                def complete():
                    descriptions = {}
                    snapshot = journey.state(inspect_descriptions=descriptions)
                    return snapshot and scoped(snapshot) and settled_thumbnail_counts(descriptions, expected_tiles)
                ready, failed = helper.wait(label, complete, (app, wm), seconds=60)
                report(label, started, visible_tiles=len(expected_tiles), ready_tiles=ready, unavailable_tiles=failed)

            started = time.monotonic()
            gallery = observe("photos-first-scoped", scoped, lambda: journey.keys("Return"))
            thumbnails_settled("first-scoped-thumbnails-settled", started, gallery)
            # Reference counts come only from this disposable, already warm fixture.
            db = root / "fixture-Large" / "demo.sqlite3"
            with closing(sqlite3.connect(db.as_uri() + "?mode=ro", uri=True)) as conn:
                album_scope = (" FROM photos p JOIN users u ON u.uid=p.uid "
                               "JOIN albums a ON a.album_num=u.album_num WHERE a.name=?")
                total, matches = conn.execute(
                    "SELECT COUNT(*), SUM(p.status = 'uploaded')" + album_scope,
                    (second,)).fetchone()
            if not 0 < matches < total:
                raise RuntimeError("unexpected synthetic status-filter cardinality")
            def settled_page(state):
                return page_summary({n for r, n in state.labels if r == helper.Atspi.Role.STATUS_BAR})
            def choose_option(control, matches_list, before, after, keys):
                journey.tab_to(control, lambda label: label[1] == control)
                journey.keys("Return")

                def cursor(expected):
                    snapshot = journey.state()
                    return snapshot and option_highlighted(snapshot.list_rows, matches_list, expected)

                helper.wait(f"{control} initially highlights {before}", lambda: cursor(before), (app, wm))
                journey.keys(*keys)
                helper.wait(f"{control} highlights {after}", lambda: cursor(after), (app, wm))

            status_choices_visible = {"All statuses", "Uploaded"}.issubset
            choose_option("Status", status_choices_visible, "All statuses", "Uploaded", ["Down"])
            observe("scoped status filter", lambda s: scoped(s) and (settled_page(s) or (None,))[0] == matches,
                    lambda: journey.keys("Return"))
            choose_option("Status", status_choices_visible, "Uploaded", "All statuses", ["Up"])
            observe("clear status filter", lambda s: scoped(s) and (settled_page(s) or (None,))[0] == total,
                    lambda: journey.keys("Return"))
            def inspect_labels(s):
                return {n for r, n in s.labels if r == helper.BUTTON and n.startswith("Inspect ")}
            # Masonry can mount a different number of tiles for the new aspect
            # ratios. Validate this snapshot's cardinality, never the old grid's.
            with closing(sqlite3.connect(db.as_uri() + "?mode=ro", uri=True)) as conn:
                ranked = [
                    f"Inspect {filename} {second}" for filename, in conn.execute(
                        "SELECT p.filename" + album_scope + " ORDER BY p.uploaded_ms DESC, "
                        "p.taken_ts DESC, p.uid, p.pid", (second,))
                ]
            if len(set(ranked)) != total:
                raise RuntimeError("ambiguous filenames in synthetic album")
            choose_option("Sort", date_sort_options,
                          "Newest taken", "Latest uploaded", ["Down", "Down"])
            def sorted_start(snapshot):
                labels = inspect_labels(snapshot)
                return labels and labels == set(ranked[:len(labels)]) and (settled_page(snapshot) or (None,))[0] == total
            sorted_view = observe("sort by latest uploaded", sorted_start, lambda: journey.keys("Return"))
            summary = settled_page(sorted_view)
            if summary[2] is not None:
                if summary[2] < 2:
                    raise RuntimeError("cannot jump in an incomplete gallery")
                deep = min(400, summary[2])
                journey.tab_to("page input", lambda l: l[1] == "Page")
                def deep_jump():
                    journey.keys("ctrl+a")
                    helper.command("xdotool", "type", "--clearmodifiers", str(deep))
                    journey.keys("Return")
                def at_destination(s):
                    return scoped(s) and (settled_page(s) or (0, 0))[:2] == (total, deep)
                metric, settled_metric = f"scoped deep page {deep}", "deep-page-thumbnails-settled"
                navigate = deep_jump
            else:
                # No page-number input on the continuous feed. This measures
                # one real batch advance, NOT a seek to arbitrary page 400.
                previous = inspect_labels(sorted_view)
                first = ranked[0]
                next_unloaded = ranked[len(previous)]
                journey.tab_to("photo tile", lambda l: l == (helper.BUTTON, first))
                def at_destination(s):
                    labels = inspect_labels(s)
                    return (scoped(s) and next_unloaded in labels and (settled_page(s) or (0,))[0] == total)
                metric, settled_metric = "scoped masonry advance", "masonry-advance-thumbnails-settled"
                def navigate():
                    journey.keys("ctrl+Right")
            started = time.monotonic()
            gallery = observe(metric, at_destination, navigate)
            thumbnails_settled(settled_metric, started, gallery)
            # Same retained workspace, different real screens. Sample every cycle;
            # do not interpret a plateau from just the process' peak high-water mark.
            for _ in range(10):
                observe("dashboard-revisit", dash, lambda: journey.keys(routes["Dashboard"]))
                started = time.monotonic()
                gallery = observe("photos-revisit",
                                  at_destination, lambda: journey.keys(routes["Photos"]))
            thumbnails_settled("revisited-" + settled_metric, started, gallery)
            report("navigation-settled")
        journey.keys("alt+F4")
        if app.wait(timeout=25) != 0:
            raise RuntimeError("benchmark demo did not close cleanly")
        samples, delayed, max_us = map(int, tick_path.read_text().split())
        if not 0 <= delayed <= samples or max_us < 0:
            raise RuntimeError("invalid foreground timer counters")
        report("foreground-timer-delay", samples=samples, at_least_50ms_late=delayed,
               max_late_us=max_us if samples else None)
    finally:
        for proc in (app, wm):
            if proc is not None:
                with suppress(ProcessLookupError):
                    helper.stop(proc)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    sub = parser.add_subparsers(required=True)
    base = sub.add_parser("pr-base")
    base.set_defaults(handler=lambda _args: print(pr_base(Path(os.environ["GITHUB_EVENT_PATH"]))))
    overlay = sub.add_parser("prepare")
    overlay.add_argument("worktree", type=Path)
    overlay.set_defaults(handler=lambda args: prepare(args.worktree))
    native = sub.add_parser("run")
    native.add_argument("binary", type=Path)
    native.add_argument("revision")
    native.add_argument("scenario", choices=SCENARIOS)
    native.add_argument("locale", choices=["en", "vi"])
    native.add_argument("launch", choices=["cold", "warm"])
    native.add_argument("output", type=Path, help="append observer JSON records to this private artifact")
    native.set_defaults(handler=run)
    args = parser.parse_args()
    args.handler(args)


if __name__ == "__main__":
    main()
