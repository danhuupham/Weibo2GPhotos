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


def scoped_photos(labels, roles, album):
    inspect = [name for role, name in labels if role == roles.PUSH_BUTTON and name.startswith("Inspect ")]
    return (roles.LANDMARK, "Photo results") in labels and bool(inspect) and all(
        name.endswith(" " + album) for name in inspect
    )


def settled_thumbnail_counts(descriptions, expected):
    # Large fixtures deliberately include unsupported image types. Errors are
    # terminal and reported, never silently counted as decoded image pixels.
    if not expected or descriptions.keys() != expected:
        return None
    ready = sum(value == "" for value in descriptions.values())
    failed = sum(value == "Thumbnail unavailable" for value in descriptions.values())
    if ready + failed != len(expected):
        return None
    return ready, failed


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
    path = worktree / "crates/weibo2gphotos/src/desktop/demo/mod.rs"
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
    for name in names:
        match = re.fullmatch(r"([0-9,]+) photos? · Page ([0-9,]+) of ([0-9,]+)", name)
        if match:
            return tuple(int(n.replace(",", "")) for n in match.groups())
    return None


def rss_kib(pid):
    match = re.search(r"^VmRSS:\s+(\d+) kB$", Path(f"/proc/{pid}/status").read_text(), re.M)
    if not match:
        raise RuntimeError("could not sample demo RSS")
    return int(match[1])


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
        print(json.dumps(row, ensure_ascii=True), flush=True)

    try:
        wm = subprocess.Popen(["openbox", "--sm-disable"], stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
        helper.wait("Openbox", lambda: "Name: Openbox" in helper.command("wmctrl", "-m"), (wm,))
        fresh = not (root / ("fixture-" + args.scenario.title())).exists()
        if fresh != (args.launch == "cold"):
            raise RuntimeError("fixture did not match requested fresh/reopen phase")
        if fresh:
            subprocess.run([str(args.binary), args.scenario, "--check"], check=True, timeout=1200,
                           env={**os.environ, "BENCH_PHASE": "seed"},
                           stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
            db = root / ("fixture-" + args.scenario.title()) / "demo.sqlite3"
            with db.open("rb") as fixture:
                os.fsync(fixture.fileno())
                os.posix_fadvise(fixture.fileno(), 0, 0, os.POSIX_FADV_DONTNEED)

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
        expected = str(SCENARIOS[args.scenario])

        def chart(s):
            return next((name for name in s.names if name.startswith(("Upload activity;", "Hoạt động tải lên;"))), None)

        def dash(s):
            if expected == "0":
                return bool({"Open album library", "Mở thư viện album"} & s.names)
            return any(re.sub(r"[\s,.]", "", name) == expected for name in s.names)

        def observe(name, predicate, action):
            begin = time.monotonic()
            action()
            state = helper.wait(name, lambda: (s if (s := journey.state()) and predicate(s) else None),
                                (app, wm), seconds=360 if args.scenario == "large" else 60)
            report(name, begin)
            return state

        state = helper.wait("Dashboard count in native tree",
                            lambda: (s if (s := journey.state()) and dash(s) else None), (app, wm), seconds=360 if args.scenario == "large" else 90)
        report("dashboard-content", start, photos=SCENARIOS[args.scenario])
        if args.locale == "vi" and "Tổng số ảnh" not in state.names:
            raise RuntimeError("requested Vietnamese Dashboard content not visible")

        if args.scenario == "large" and args.locale == "en" and args.launch == "warm":
            prior = chart(state)
            if not prior:
                raise RuntimeError("initial upload chart not visible")
            journey.tab_to("72D range", lambda label: label[1] == "72D")
            observe("chart-72d", lambda s: chart(s) and chart(s) != prior, lambda: journey.keys("Return"))
            heading = (helper.Atspi.Role.HEADING, "Alpine light · 001")
            observe("albums", lambda s: heading in s.labels, lambda: journey.keys("alt+5"))
            journey.tab_to("album search", lambda label: label[1] == "Search titles, Han or Weibo UID")
            observe("folded album search", lambda s: "5 of 100 albums" in s.names,
                    lambda: helper.command("xdotool", "type", "--clearmodifiers", "bo bien"))
            journey.keys("ctrl+a", "BackSpace")
            helper.wait("unfiltered roster", lambda: (s := journey.state()) and "100 of 100 albums" in s.names,
                        (app, wm))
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
            observe("next cover page", lambda s: any(n.startswith("Page 2 of ") for n in s.names),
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
            journey.tab_to("note search", lambda l: l[1] == "Find by note…")
            # Reference counts come only from this disposable, already warm fixture.
            db = root / "fixture-Large" / "demo.sqlite3"
            with closing(sqlite3.connect(db.as_uri() + "?mode=ro", uri=True)) as conn:
                album_scope = (" FROM photos p JOIN users u ON u.uid=p.uid "
                               "JOIN albums a ON a.album_num=u.album_num WHERE a.name=?")
                total, matches = conn.execute(
                    "SELECT COUNT(*), SUM(p.note_fold LIKE ?)" + album_scope,
                    ("%similar frame%", second)).fetchone()
            if not 0 < matches < total:
                raise RuntimeError("unexpected synthetic note-search cardinality")
            def settled_page(state):
                return page_summary({n for r, n in state.labels if r == helper.Atspi.Role.STATUS_BAR})
            def type_note():
                helper.command("xdotool", "type", "--clearmodifiers", "similar frame")
                journey.keys("Return")
            observe("scoped note search", lambda s: scoped(s) and (settled_page(s) or (None,))[0] == matches,
                    type_note)
            observe("clear note search", lambda s: scoped(s) and (settled_page(s) or (None,))[0] == total,
                    lambda: journey.keys("ctrl+a", "BackSpace", "Return"))
            def inspect_labels(s):
                return {n for r, n in s.labels if r == helper.BUTTON and n.startswith("Inspect ")}
            count = len(inspect_labels(journey.state()))
            if not count:
                raise RuntimeError("no visible photo tiles before sorting")
            with closing(sqlite3.connect(db.as_uri() + "?mode=ro", uri=True)) as conn:
                expected_top = {
                    f"Inspect {filename} {second}" for filename, in conn.execute(
                        "SELECT p.filename" + album_scope + " ORDER BY p.score_sort DESC, "
                        "p.taken_ts DESC, p.uid, p.pid LIMIT ?", (second, count))
                }
            journey.tab_to("sort", lambda l: l[1] == "Sort")
            journey.keys("Return")
            def sort_cursor(name):
                snapshot = journey.state()
                return snapshot and any({n for n, _ in rows} == {"Newest taken", "Oldest taken", "Latest uploaded", "Highest score"}
                           and [n for n, selected in rows if selected] == [name]
                           for rows in snapshot.list_rows.values())

            helper.wait("sort list initially highlights Newest taken", lambda: sort_cursor("Newest taken"), (app, wm))
            journey.keys("Down", "Down", "Down")
            helper.wait("Highest score highlighted", lambda: sort_cursor("Highest score"), (app, wm))
            observe("sort by highest score", lambda s: inspect_labels(s) == expected_top,
                    lambda: journey.keys("Return"))
            summary = settled_page(journey.state())
            if not summary or summary[0] != total or summary[2] < 2:
                raise RuntimeError("cannot jump in an incomplete gallery")
            deep = min(400, summary[2])
            journey.tab_to("page input", lambda l: l[1] == "Page")
            def deep_jump():
                journey.keys("ctrl+a")
                helper.command("xdotool", "type", "--clearmodifiers", str(deep))
                journey.keys("Return")
            started = time.monotonic()
            gallery = observe(f"scoped deep page {deep}", lambda s: scoped(s) and (settled_page(s) or (0, 0))[:2] == (total, deep),
                              deep_jump)
            thumbnails_settled("deep-page-thumbnails-settled", started, gallery)
            # Same retained workspace, different real screens. Sample every cycle;
            # do not interpret a plateau from just the process' peak high-water mark.
            for _ in range(10):
                observe("dashboard-revisit", dash, lambda: journey.keys("alt+1"))
                started = time.monotonic()
                gallery = observe("photos-revisit",
                                  lambda s: scoped(s) and (settled_page(s) or (0, 0))[:2] == (total, deep),
                                  lambda: journey.keys("alt+4"))
            thumbnails_settled("revisited-deep-page-thumbnails-settled", started, gallery)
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
    native.set_defaults(handler=run)
    args = parser.parse_args()
    args.handler(args)


if __name__ == "__main__":
    main()
