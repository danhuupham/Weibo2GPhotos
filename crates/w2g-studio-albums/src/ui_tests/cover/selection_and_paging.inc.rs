#[gpui::test]
fn cover_tile_rejects_stale_release_single_picks_on_enter_and_retries_failed_thumbs(
    cx: &mut TestAppContext,
) {
    const ALBUM_A: &str = "Album Alpha";
    const ALBUM_B: &str = "Album Beta";
    let (_temp, db_path, albums, cx) =
        open_cover_fixture(cx, &[(ALBUM_A, "300001"), (ALBUM_B, "300002")])
            .expect("open two-album cover fixture");

    seed_album_photos(&db_path, ALBUM_A, "300001", "a", 4).expect("seed A photos");
    seed_album_photos(&db_path, ALBUM_B, "300002", "b", 4).expect("seed B photos");
    albums.update_in(cx, |pane, window, cx| {
        pane.covers.thumbnail_stub = Some(Arc::new(|_| Some(border_fixture(24, 24))));
        pane.refresh(window, cx);
    });
    cx.run_until_parked();

    // 1. Stale mouse release after replacing slot 0's photo must not save any pick.
    let pos = cx
        .debug_bounds("cover-candidate-1")
        .expect("cell 1 bounds")
        .center();
    let mods = Modifiers::none();
    cx.simulate_mouse_move(pos, None, mods);
    cx.simulate_mouse_down(pos, MouseButton::Left, mods);
    swap_first_cover_cells(&albums, cx);
    assert_eq!(
        cx.debug_bounds("cover-candidate-2").map(|b| b.center()),
        Some(pos)
    );
    cx.simulate_mouse_up(pos, MouseButton::Left, mods);
    cx.run_until_parked();
    assert_eq!(read_album_cover(&db_path, ALBUM_A).expect("read A"), None);
    swap_first_cover_cells(&albums, cx);

    // 2. Held Enter repeats do not pick early; key-up picks Album A once and leaves Album B untouched.
    focus_control_without_click(cx, "cover-candidate-1").expect("focus Album A cell 1");
    let enter = Keystroke::parse("enter").expect("enter keystroke");
    cx.simulate_event(KeyDownEvent {
        keystroke: enter.clone(),
        is_held: false,
        prefer_character_input: false,
    });
    for _ in 0..2 {
        cx.simulate_event(KeyDownEvent {
            keystroke: enter.clone(),
            is_held: true,
            prefer_character_input: false,
        });
    }
    cx.run_until_parked();
    assert_eq!(read_album_cover(&db_path, ALBUM_A).expect("read A"), None);
    assert_eq!(read_album_cover(&db_path, ALBUM_B).expect("read B"), None);
    cx.simulate_event(KeyUpEvent {
        keystroke: enter.clone(),
    });
    cx.run_until_parked();
    assert_eq!(
        read_album_cover(&db_path, ALBUM_A)
            .expect("read A")
            .as_deref(),
        Some("a-media-01")
    );
    assert_eq!(read_album_cover(&db_path, ALBUM_B).expect("read B"), None);
    albums.read_with(cx, |pane, _| {
        assert_eq!(pane.selected.as_deref(), Some(ALBUM_B));
    });

    // 3. Changing focus or switching albums between key-down and key-up must not pick.
    focus_control_without_click(cx, "cover-candidate-1").expect("focus Album B cell 1");
    cx.simulate_event(KeyDownEvent {
        keystroke: enter.clone(),
        is_held: false,
        prefer_character_input: false,
    });
    cx.simulate_keystrokes("tab");
    cx.simulate_event(KeyUpEvent {
        keystroke: enter.clone(),
    });
    cx.run_until_parked();
    assert_eq!(read_album_cover(&db_path, ALBUM_B).expect("read B"), None);

    focus_control_without_click(cx, "cover-candidate-2").expect("focus Album B cell 2");
    cx.simulate_event(KeyDownEvent {
        keystroke: enter.clone(),
        is_held: false,
        prefer_character_input: false,
    });
    albums.update_in(cx, |pane, window, cx| {
        pane.select(Some(ALBUM_A.to_owned()), window, cx);
        pane.load_covers(cx);
    });
    cx.run_until_parked();
    cx.simulate_event(KeyUpEvent { keystroke: enter });
    cx.run_until_parked();
    assert_eq!(read_album_cover(&db_path, ALBUM_B).expect("read B"), None);
    assert_eq!(
        read_album_cover(&db_path, ALBUM_A)
            .expect("read A")
            .as_deref(),
        Some("a-media-01")
    );
    albums.update_in(cx, |pane, window, cx| {
        pane.select(Some(ALBUM_B.to_owned()), window, cx);
        pane.load_covers(cx);
    });
    cx.run_until_parked();

    // 4. queue_thumbnails clears failed `None` entries while keeping valid cached thumbnails.
    albums.update(cx, |pane, cx| {
        pane.stage = Stage::Profile;
        pane.covers
            .thumbnails
            .insert("b-pid-01".to_owned(), Some(border_fixture(24, 24)));
        pane.covers.thumbnails.insert("b-pid-02".to_owned(), None);
        pane.queue_thumbnails(cx);
        assert!(pane.covers.thumbnails.contains_key("b-pid-01"));
        assert!(!pane.covers.thumbnails.contains_key("b-pid-02"));
        assert!(
            pane.covers
                .thumbnail_queue
                .iter()
                .any(|c| c.pid == "b-pid-02")
        );
        assert!(
            pane.covers
                .thumbnail_queue
                .iter()
                .all(|c| c.pid != "b-pid-01")
        );
    });
}

#[gpui::test]
fn clicking_force_moves_keyboard_focus_off_previous_cover_action(cx: &mut TestAppContext) {
    let (_temp, _db_path, albums, cx) =
        open_cover_fixture(cx, &[("Focus fixture", "400001")]).expect("open cover fixture");
    albums.update(cx, |pane, _| {
        pane.covers.job_trace = Some(Vec::new());
    });

    let enter = Keystroke::parse("enter").expect("enter keystroke");
    let space = Keystroke::parse("space").expect("space keystroke");
    let previous = "apply-covers";
    {
        focus_control_without_click(cx, previous).expect("focus previous cover action");
        click_cover_control(cx, "cover-force");
        let after_click = albums.read_with(cx, |pane, _| {
            assert!(pane.confirmation.is_none());
            assert!(pane.covers.job_trace.as_ref().is_some_and(Vec::is_empty));
            pane.covers.force
        });
        // Clicking Force moves focus off Preview/Apply so Enter/Space never fires them.
        press_enter(cx, &enter);
        press_enter(cx, &space);
        albums.read_with(cx, |pane, _| {
            assert_eq!(pane.covers.force, after_click);
            assert!(pane.confirmation.is_none());
            assert!(
                pane.covers.job_trace.as_ref().is_some_and(Vec::is_empty),
                "Enter/Space after clicking Force must not start {previous}"
            );
        });
        // Focusing Force via keyboard toggles it with Enter and Space without starting Preview/Apply.
        focus_control_without_click(cx, "cover-force").expect("focus Force via keyboard");
        press_enter(cx, &enter);
        albums.read_with(cx, |pane, _| {
            assert_eq!(pane.covers.force, !after_click, "Enter on focused Force");
            assert!(pane.confirmation.is_none());
            assert!(pane.covers.job_trace.as_ref().is_some_and(Vec::is_empty));
        });
        press_enter(cx, &space);
        albums.read_with(cx, |pane, _| {
            assert_eq!(pane.covers.force, after_click, "Space on focused Force");
            assert!(pane.confirmation.is_none());
            assert!(pane.covers.job_trace.as_ref().is_some_and(Vec::is_empty));
        });
    }
}

fn assert_outside_ranked_cover_visible(
    albums: &gpui::Entity<AlbumsPane>,
    cx: &mut VisualTestContext,
    pid: &str,
    expect_last: &'static str,
) -> Option<()> {
    assert!(cx.debug_bounds("cover-current-saved").is_some());
    assert!(cx.debug_bounds("cover-picked-badge").is_some());
    assert!(cx.debug_bounds("cover-jump-saved").is_none());
    albums.read_with(cx, |pane, _| {
        assert!(
            pane.covers.thumbnails.get(pid).is_some_and(Option::is_some),
            "saved outside-36 cover thumbnail must load"
        );
    });
    let stage = cx.debug_bounds("album-stage-content")?;
    let last = cx.debug_bounds(expect_last)?;
    assert!(last.bottom() <= stage.bottom());
    Some(())
}

#[gpui::test]
fn cover_pagination_shows_ranks_19_to_36_resets_on_album_switch_and_keeps_saved_cover(
    cx: &mut TestAppContext,
) {
    const FULL: &str = "Album Full";
    const SMALL: &str = "Album Small";
    let (_temp, db_path, albums, cx) =
        open_cover_fixture(cx, &[(FULL, "500001"), (SMALL, "500002")])
            .expect("open two-album pagination fixture");
    seed_album_photos(&db_path, FULL, "500001", "full", 40).expect("seed 40 photos");
    seed_album_photos(&db_path, SMALL, "500002", "small", 12).expect("seed 12 photos");
    albums.update_in(cx, |pane, window, cx| {
        pane.covers.thumbnail_stub = Some(Arc::new(|_| Some(border_fixture(24, 24))));
        pane.refresh(window, cx);
    });
    cx.run_until_parked();

    // Page 1 shows ranks 1..=18 and Next; clicking Next shows ranks 19..=36 without repeats.
    let page1_pids = albums.read_with(cx, |pane, _| {
        let album = pane.covers.current().expect("focused full album");
        assert_eq!(album.cells.len(), 36);
        let (page, total, slice) = pane.covers.page_slice(album);
        assert_eq!((page, total, slice.len()), (0, 2, 18));
        slice.iter().map(|c| c.pid.clone()).collect::<Vec<_>>()
    });
    assert!(cx.debug_bounds("cover-candidate-1").is_some());
    assert!(cx.debug_bounds("cover-candidate-18").is_some());
    assert!(cx.debug_bounds("cover-candidate-19").is_none());
    click_cover_control(cx, "cover-page-next");
    let page2_pids = albums.read_with(cx, |pane, _| {
        let album = pane.covers.current().expect("focused full album");
        let (page, total, slice) = pane.covers.page_slice(album);
        assert_eq!((page, total, slice.len()), (1, 2, 18));
        slice.iter().map(|c| c.pid.clone()).collect::<Vec<_>>()
    });
    assert_eq!(page1_pids.first().map(String::as_str), Some("full-pid-01"));
    assert_eq!(page1_pids.last().map(String::as_str), Some("full-pid-18"));
    assert_eq!(page2_pids.first().map(String::as_str), Some("full-pid-19"));
    assert_eq!(page2_pids.last().map(String::as_str), Some("full-pid-36"));
    assert!(page2_pids.iter().all(|pid| !page1_pids.contains(pid)));
    assert!(cx.debug_bounds("cover-candidate-18").is_none());
    let stage = cx
        .debug_bounds("album-stage-content")
        .expect("stage bounds");
    let last_p2 = cx.debug_bounds("cover-candidate-36").expect("rank 36 tile");
    assert!(last_p2.bottom() <= stage.bottom());

    // Switching to a <=18 album resets to page 1 and hides Next; switching back stays on page 1.
    click_cover_control(cx, "album-roster-row-1");
    albums.read_with(cx, |pane, _| {
        assert_eq!(pane.selected.as_deref(), Some(SMALL));
        assert_eq!(pane.covers.page, 0);
    });
    assert!(cx.debug_bounds("cover-page-next").is_none());
    assert!(cx.debug_bounds("cover-candidate-12").is_some());

    click_cover_control(cx, "album-roster-row-0");
    albums.read_with(cx, |pane, _| {
        assert_eq!(pane.selected.as_deref(), Some(FULL));
        assert_eq!(pane.covers.page, 0);
    });
    assert!(cx.debug_bounds("cover-candidate-1").is_some());
    assert!(cx.debug_bounds("cover-candidate-19").is_none());

    // A saved cover outside the ranked 36 stays visible as Current cover on page 1 and page 2.
    let db = w2g_db::SyncDatabase::open(&db_path).expect("open db");
    db.albums
        .set_cover_pick("500001", "full-pid-40")
        .expect("pick rank-40 cover outside top 36");
    drop(db);
    albums.update_in(cx, AlbumsPane::refresh);
    cx.run_until_parked();
    assert_outside_ranked_cover_visible(&albums, cx, "full-pid-40", "cover-candidate-18")
        .expect("page 1 outside-36 saved cover");
    click_cover_control(cx, "cover-page-next");
    assert_outside_ranked_cover_visible(&albums, cx, "full-pid-40", "cover-candidate-36")
        .expect("page 2 outside-36 saved cover");

    // Picking rank 25 on page 2 saves it, auto-advances to Album Small on page 1,
    // and returning to Album Full starts on page 1 with a Show page 2 shortcut to rank 25.
    click_cover_control(cx, "cover-candidate-25");
    assert_eq!(
        read_album_cover(&db_path, FULL)
            .expect("read saved rank 25 cover")
            .as_deref(),
        Some("full-media-25")
    );
    albums.read_with(cx, |pane, _| {
        assert_eq!(pane.selected.as_deref(), Some(SMALL));
        assert_eq!(pane.covers.page, 0);
    });
    click_cover_control(cx, "album-roster-row-0");
    albums.read_with(cx, |pane, _| assert_eq!(pane.covers.page, 0));
    assert!(cx.debug_bounds("cover-current-saved").is_some());
    click_cover_control(cx, "cover-jump-saved");
    albums.read_with(cx, |pane, _| assert_eq!(pane.covers.page, 1));
    assert!(cx.debug_bounds("cover-current-saved").is_none());
    assert!(cx.debug_bounds("cover-picked-badge").is_some());
    click_cover_control(cx, "cover-page-prev");
    albums.read_with(cx, |pane, _| assert_eq!(pane.covers.page, 0));
    assert!(cx.debug_bounds("cover-current-saved").is_some());
}

fn seed_year_photos(
    db_path: &Path,
    album: &str,
    uid: &str,
    prefix: &str,
    year: i32,
    base_score: f64,
    count: usize,
) -> Result<(), w2g_db::DbError> {
    use w2g_core::models::PhotoStatus;
    use w2g_db::records::{PhotoRecord, PostRecord};

    let db = w2g_db::SyncDatabase::open(db_path)?;
    let ts = w2g_core::datetime::display_year_start_unix_secs(year).unwrap_or_default() as f64;
    let photos: Vec<_> = (1..=count)
        .map(|n| {
            let mut photo = PhotoRecord::new(
                format!("{prefix}-pid-{n:02}"),
                format!("{prefix}-post"),
                PhotoStatus::Uploaded,
            );
            photo.media_key = Some(format!("{prefix}-media-{n:02}"));
            photo.dedup_key = Some(format!("{prefix}-dedup-{n:02}"));
            photo.photo_score = base_score - n as f64;
            photo.taken_ts = Some(ts + n as f64);
            photo
        })
        .collect();
    db.photos.record_batch_sync(
        uid,
        1,
        &[&format!("{prefix}-post")],
        &photos,
        Some(album),
        &[PostRecord::new(format!("{prefix}-post"))],
    )?;
    Ok(())
}

#[gpui::test]
fn cover_pagination_boundary_keyboard_and_shard_reset(cx: &mut TestAppContext) {
    const ALBUM: &str = "Boundary & shards";
    let (_temp, db_path, albums, cx) =
        open_cover_fixture(cx, &[(ALBUM, "600001")]).expect("open boundary fixture");
    let db = w2g_db::SyncDatabase::open(&db_path).expect("open db");
    let album_num = db
        .albums
        .album_num_for_name(ALBUM)
        .expect("query album num")
        .expect("saved album num");
    db.albums
        .upsert_album_shard(ALBUM, 2020, 2021, "shard-id-2020", false)
        .expect("insert year shard");
    drop(db);
    seed_year_photos(&db_path, ALBUM, "600001", "main", 2025, 100.0, 18).expect("seed 18 main");
    seed_year_photos(&db_path, ALBUM, "600001", "y20", 2020, 100.0, 20).expect("seed 20 shard");
    albums.update_in(cx, |pane, window, cx| {
        pane.covers.thumbnail_stub = Some(Arc::new(|_| Some(border_fixture(24, 24))));
        pane.refresh(window, cx);
    });
    cx.run_until_parked();

    // Exact 18-candidate boundary hides Next; adding a 19th shows Next with rank 19 on page 2.
    assert!(cx.debug_bounds("cover-page-next").is_none());
    seed_year_photos(&db_path, ALBUM, "600001", "extra", 2025, 50.0, 1).expect("seed 19th main");
    albums.update_in(cx, AlbumsPane::refresh);
    cx.run_until_parked();
    assert!(cx.debug_bounds("cover-page-next").is_some());

    // Keyboard Enter on Next, disabled button no-ops, Space on Previous, Enter on Show page 2.
    let enter = Keystroke::parse("enter").expect("enter");
    let space = Keystroke::parse("space").expect("space");
    click_cover_control(cx, "cover-page-prev");
    albums.read_with(cx, |pane, _| assert_eq!(pane.covers.page, 0));
    focus_control_without_click(cx, "cover-page-next").expect("focus Next");
    press_enter(cx, &enter);
    albums.read_with(cx, |pane, _| assert_eq!(pane.covers.page, 1));
    assert!(cx.debug_bounds("cover-candidate-19").is_some());
    assert!(cx.debug_bounds("cover-candidate-18").is_none());
    assert!(cx.debug_bounds("cover-candidate-20").is_none());
    click_cover_control(cx, "cover-page-next");
    albums.read_with(cx, |pane, _| assert_eq!(pane.covers.page, 1));
    focus_control_without_click(cx, "cover-page-prev").expect("focus Previous");
    press_enter(cx, &space);
    albums.read_with(cx, |pane, _| assert_eq!(pane.covers.page, 0));

    // Save rank 19 and jump to page 2 via keyboard Enter on Show page 2.
    let db = w2g_db::SyncDatabase::open(&db_path).expect("open db");
    db.albums
        .set_cover_pick("600001", "extra-pid-01")
        .expect("pick rank 19");
    drop(db);
    albums.update_in(cx, AlbumsPane::refresh);
    cx.run_until_parked();
    focus_control_without_click(cx, "cover-jump-saved").expect("focus Show page 2");
    press_enter(cx, &enter);
    albums.read_with(cx, |pane, _| assert_eq!(pane.covers.page, 1));

    // Switching to the year-shard chip resets page 2 -> page 1.
    click_cover_control(cx, "cover-target-1");
    albums.read_with(cx, |pane, _| {
        assert_eq!(pane.covers.target, Some(2020));
        assert_eq!(pane.covers.page, 0);
    });
    // Auto-advancing from page 2 of a shard to an unpicked primary slot also resets to page 1.
    let db = w2g_db::SyncDatabase::open(&db_path).expect("open db");
    db.albums
        .remove_cover(album_num, i32::MIN)
        .expect("clear primary cover");
    drop(db);
    albums.update_in(cx, AlbumsPane::refresh);
    cx.run_until_parked();
    click_cover_control(cx, "cover-page-next");
    albums.read_with(cx, |pane, _| assert_eq!(pane.covers.page, 1));
    click_cover_control(cx, "cover-candidate-19");
    albums.read_with(cx, |pane, _| {
        assert_eq!(pane.covers.target, Some(i32::MIN));
        assert_eq!(pane.covers.page, 0);
    });
}
