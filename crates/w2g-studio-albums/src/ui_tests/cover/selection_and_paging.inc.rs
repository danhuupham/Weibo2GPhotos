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
        let first = ThumbnailSource::new("b-pid-01", ".jpg");
        let second = ThumbnailSource::new("b-pid-02", ".jpg");
        pane.covers
            .thumbnails
            .insert(first.clone(), Some(border_fixture(24, 24)));
        pane.covers.thumbnails.insert(second.clone(), None);
        pane.queue_thumbnails(cx);
        assert!(pane.covers.thumbnails.contains_key(&first));
        assert!(!pane.covers.thumbnails.contains_key(&second));
        assert!(pane.covers.thumbnail_queue.contains(&second));
        assert!(!pane.covers.thumbnail_queue.contains(&first));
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

fn assert_off_page_cover_visible(
    albums: &gpui::Entity<AlbumsPane>,
    cx: &mut VisualTestContext,
    pid: &str,
    expect_last: &'static str,
) -> Option<()> {
    assert!(cx.debug_bounds("cover-current-saved").is_some());
    assert!(cx.debug_bounds("cover-picked-badge").is_some());
    assert!(cx.debug_bounds("cover-jump-saved").is_some());
    albums.read_with(cx, |pane, _| {
        assert!(
            pane.covers
                .thumbnails
                .get(&ThumbnailSource::new(pid, ".jpg"))
                .is_some_and(Option::is_some),
            "saved off-page cover thumbnail must load"
        );
    });
    let stage = cx.debug_bounds("album-stage-content")?;
    let last = cx.debug_bounds(expect_last)?;
    assert!(last.bottom() <= stage.bottom());
    Some(())
}

#[gpui::test]
fn profile_selection_and_refresh_defer_large_album_ranking_until_cover(cx: &mut TestAppContext) {
    const LARGE: &str = "Large album";
    let (_home, db_path, albums, cx) =
        open_cover_fixture(cx, &[("Empty album", "500001"), (LARGE, "500002")])
            .expect("open album fixture");
    seed_album_photos(&db_path, LARGE, "500002", "large", 1_501).expect("seed large album");
    let album_num = ReadOnlyDb::open(&db_path)
        .expect("read fixture")
        .album_num_for_name(LARGE)
        .expect("read album number")
        .expect("large album");
    albums.update(cx, |pane, _| {
        pane.covers.thumbnail_stub = Some(Arc::new(|_| Some(border_fixture(24, 24))));
    });

    let assert_profile = |pane: &AlbumsPane, _: &gpui::App| {
        assert_eq!(pane.stage, Stage::Profile);
        assert_eq!(pane.selected.as_deref(), Some(LARGE));
        assert!(!pane.covers.loading && pane.covers.focus_error.is_none());
        assert_eq!(pane.unbound_binding_target(), Some(album_num));
        assert!(pane.covers.focused.picker.albums.is_empty());
        assert!(pane.covers.thumbnail_queue.is_empty());
        assert!(pane.covers.thumbnails.is_empty());
    };
    click_cover_control(cx, "album-stage-1");
    click_cover_control(cx, "album-roster-row-1");
    albums.read_with(cx, assert_profile);
    albums.update_in(cx, AlbumsPane::refresh);
    cx.run_until_parked();
    albums.read_with(cx, assert_profile);

    click_cover_control(cx, "album-stage-0");
    let last_page = albums.read_with(cx, |pane, _| 1_501usize.div_ceil(pane.covers.page_size));
    click_cover_page(cx, last_page);
    assert!(cx.debug_bounds("cover-candidate-1501").is_some());

    // Returning to the same album restores its page, even after a Profile refresh.
    click_cover_control(cx, "album-stage-1");
    albums.read_with(cx, assert_profile);
    albums.update_in(cx, AlbumsPane::refresh);
    cx.run_until_parked();
    click_cover_control(cx, "album-stage-0");
    assert!(cx.debug_bounds("cover-candidate-1501").is_some());
}

#[gpui::test]
fn cover_pagination_reaches_every_candidate_resets_on_album_switch_and_keeps_saved_cover(
    cx: &mut TestAppContext,
) {
    const FULL: &str = "Album Full";
    const SMALL: &str = "Album Small";
    let (_temp, db_path, albums, cx) =
        open_cover_fixture(cx, &[(FULL, "500001"), (SMALL, "500002")])
            .expect("open two-album pagination fixture");
    cx.simulate_resize(size(px(1740.), px(900.))); // Six columns in the standalone pane.
    seed_album_photos(&db_path, FULL, "500001", "full", 96).expect("seed 96 photos");
    seed_album_photos(&db_path, SMALL, "500002", "small", 12).expect("seed 12 photos");
    albums.update_in(cx, |pane, window, cx| {
        pane.covers.thumbnail_stub = Some(Arc::new(|_| Some(border_fixture(24, 24))));
        pane.refresh(window, cx);
    });
    cx.run_until_parked();

    // Visit every ranked photo exactly once, including the partial sixth page.
    let stage = cx
        .debug_bounds("album-stage-content")
        .expect("stage bounds");
    for (page, last_id) in [
        "cover-candidate-18",
        "cover-candidate-36",
        "cover-candidate-54",
        "cover-candidate-72",
        "cover-candidate-90",
        "cover-candidate-96",
    ]
    .into_iter()
    .enumerate()
    {
        if page > 0 {
            click_cover_page(cx, "next");
        }
        albums.read_with(cx, |pane, _| {
            let album = pane.covers.current().expect("loaded album");
            assert_eq!(album.cells.len(), 96);
            let (current, total, visible) = pane.covers.page_slice(album);
            assert_eq!((current, total), (page, 6));
            let start = page * 18;
            assert_eq!(visible, &album.cells[start..(start + 18).min(96)]);
            let cached = &album.cells[start..(start + 18 + 4).min(96)];
            assert_eq!(pane.covers.thumbnails.len(), cached.len());
            for (index, cell) in cached.iter().enumerate() {
                assert_eq!(cell.pid, format!("full-pid-{:02}", start + index + 1));
                assert!(pane.covers.thumbnail(cell).is_some_and(Option::is_some));
            }
        });
        let last = cx.debug_bounds(last_id).expect("last tile on page");
        assert_eq!(last.intersect(&stage), last);
    }
    click_cover_page(cx, "next");
    assert!(cx.debug_bounds("cover-candidate-90").is_none());
    assert!(cx.debug_bounds("cover-candidate-91").is_some());
    assert!(cx.debug_bounds("cover-candidate-96").is_some());
    assert!(cx.debug_bounds("cover-candidate-97").is_none());

    // Switching to a one-page album resets the page and hides Next.
    click_cover_control(cx, "album-roster-row-1");
    albums.read_with(cx, |pane, _| {
        assert_eq!(pane.selected.as_deref(), Some(SMALL));
        assert_eq!(pane.covers.page, 0);
    });
    assert!(cx.debug_bounds("cover-pagination").is_none());
    assert!(cx.debug_bounds("cover-candidate-12").is_some());

    click_cover_control(cx, "album-roster-row-0");
    albums.read_with(cx, |pane, _| {
        assert_eq!(pane.selected.as_deref(), Some(FULL));
        assert_eq!(pane.covers.page, 0);
    });
    assert!(cx.debug_bounds("cover-candidate-1").is_some());
    assert!(cx.debug_bounds("cover-candidate-19").is_none());

    // The saved cover on the final page is also available from both earlier pages.
    let db = w2g_db::SyncDatabase::open(&db_path).expect("open db");
    db.albums
        .set_cover_pick("500001", "full-pid-96")
        .expect("pick the last photo");
    drop(db);
    albums.update_in(cx, AlbumsPane::refresh);
    cx.run_until_parked();
    assert_off_page_cover_visible(&albums, cx, "full-pid-96", "cover-candidate-18")
        .expect("page 1 off-page saved cover");
    click_cover_page(cx, "next");
    assert_off_page_cover_visible(&albums, cx, "full-pid-96", "cover-candidate-36")
        .expect("page 2 off-page saved cover");

    albums.read_with(cx, |pane, _| {
        assert_eq!(pane.covers.thumbnails.len(), 18 + 4 + 1);
    });
    click_cover_control(cx, "cover-jump-saved");
    albums.read_with(cx, |pane, _| assert_eq!(pane.covers.page, 5));
    assert!(cx.debug_bounds("cover-current-saved").is_none());
    click_cover_page(cx, 1usize);
    click_cover_page(cx, "next");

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
    click_cover_page(cx, "prev");
    albums.read_with(cx, |pane, _| assert_eq!(pane.covers.page, 0));
    assert!(cx.debug_bounds("cover-current-saved").is_some());
}

#[gpui::test]
fn cover_paging_reuses_running_and_cached_next_page_thumbnails(cx: &mut TestAppContext) {
    use std::sync::atomic::{AtomicUsize, Ordering};

    let (_home, db_path, albums, cx) =
        open_cover_fixture(cx, &[("Prefetch", "222222")]).expect("open Cover");
    seed_cover_sheet_candidates(&db_path, "Prefetch", &albums, cx).expect("seed covers");
    let requests = Arc::new(AtomicUsize::new(0));
    let page_size = albums.update(cx, |pane, cx| {
        let count = Arc::clone(&requests);
        pane.covers.thumbnail_stub = Some(Arc::new(move |_| {
            count.fetch_add(1, Ordering::Relaxed);
            Some(border_fixture(24, 24))
        }));
        // Page three's first four requests are still running when page two needs them.
        pane.set_cover_page(2, cx);
        pane.set_cover_page(1, cx);
        pane.covers.page_size
    });
    cx.run_until_parked();
    assert_eq!(requests.load(Ordering::Relaxed), page_size + 4);
    click_cover_page(cx, "next");
    assert_eq!(requests.load(Ordering::Relaxed), 2 * page_size + 4);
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

// Dispatch real clicks without running the queued pick or the next gallery read.
fn click_before_cover_tasks(cx: &mut VisualTestContext, selector: &'static str) {
    use gpui::{MouseDownEvent, MouseUpEvent, PlatformInput};

    let position = cx.debug_bounds(selector).expect(selector).center();
    cx.update(|window, app| {
        window.dispatch_event(
            PlatformInput::MouseDown(MouseDownEvent {
                position,
                button: MouseButton::Left,
                click_count: 1,
                ..Default::default()
            }),
            app,
        );
        window.dispatch_event(
            PlatformInput::MouseUp(MouseUpEvent {
                position,
                button: MouseButton::Left,
                click_count: 1,
                ..Default::default()
            }),
            app,
        );
    });
    draw_album_frame(cx);
}

#[gpui::test]
fn pending_cover_pick_saves_without_advancing_after_tab_changes(cx: &mut TestAppContext) {
    const ALBUM: &str = "Album A";
    let (_home, db_path, albums, cx) =
        open_cover_fixture(cx, &[(ALBUM, "600001"), ("Album B", "600002")])
            .expect("open two-album fixture");
    let db = w2g_db::SyncDatabase::open(&db_path).expect("open fixture");
    db.albums
        .upsert_album_shard(ALBUM, 2020, 2021, "shard-id-2020", false)
        .expect("add unpicked sibling");
    drop(db);
    seed_year_photos(&db_path, ALBUM, "600001", "main", 2025, 100., 2).expect("seed main");
    seed_year_photos(&db_path, ALBUM, "600001", "shard", 2020, 100., 1).expect("seed shard");
    albums.update_in(cx, |pane, window, cx| {
        pane.covers.thumbnail_stub = Some(Arc::new(|_| Some(border_fixture(24, 24))));
        pane.refresh(window, cx);
    });
    cx.run_until_parked();

    for (tile, stage, saved) in [
        ("cover-candidate-1", Stage::Profile, "main-media-01"),
        ("cover-candidate-2", Stage::Covers, "main-media-02"),
    ] {
        click_before_cover_tasks(cx, tile);
        click_before_cover_tasks(cx, "album-stage-1");
        assert_eq!(albums.read_with(cx, |pane, _| pane.stage), Stage::Profile);
        if stage == Stage::Covers {
            click_before_cover_tasks(cx, "album-stage-0");
        }
        albums.read_with(cx, |pane, _| {
            assert!(pane.covers.picking);
            assert_eq!(pane.covers.loading, stage == Stage::Covers);
            assert!(pane.covers.current().is_none());
        });
        assert_ne!(
            read_album_cover(&db_path, ALBUM)
                .expect("read main pick")
                .as_deref(),
            Some(saved)
        );
        cx.run_until_parked();
        assert_eq!(
            read_album_cover(&db_path, ALBUM)
                .expect("read main pick")
                .as_deref(),
            Some(saved)
        );
        albums.read_with(cx, |pane, _| {
            assert_eq!(pane.stage, stage);
            assert_eq!(pane.selected.as_deref(), Some(ALBUM));
            assert_eq!(pane.covers.target, Some(i32::MIN));
            assert!(!pane.covers.picking && !pane.covers.loading);
            assert_eq!(pane.covers.roster.picked, 1);
        });
        assert!(
            cx.debug_bounds("studio-notice-cover").is_none(),
            "the pick persisted, but an old tab must not announce it"
        );
        if stage == Stage::Profile {
            click_cover_control(cx, "album-stage-0");
        }
        assert!(cx.debug_bounds("cover-picked-badge").is_some());
    }

    // A fresh pick on the unchanged sheet still advances to the sibling first.
    click_cover_control(cx, "cover-candidate-1");
    albums.read_with(cx, |pane, _| {
        assert_eq!(pane.selected.as_deref(), Some(ALBUM));
        assert_eq!(pane.covers.target, Some(2020));
    });
}

#[gpui::test]
fn cover_pagination_boundary_keyboard_and_shard_reset(cx: &mut TestAppContext) {
    const ALBUM: &str = "Boundary & shards";
    let (_temp, db_path, albums, cx) =
        open_cover_fixture(cx, &[(ALBUM, "600001")]).expect("open boundary fixture");
    cx.simulate_resize(size(px(1740.), px(900.))); // Exercise the 18-candidate boundary.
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
    assert!(cx.debug_bounds("cover-pagination").is_none());
    seed_year_photos(&db_path, ALBUM, "600001", "extra", 2025, 50.0, 1).expect("seed 19th main");
    albums.update_in(cx, AlbumsPane::refresh);
    cx.run_until_parked();
    assert!(cx.debug_bounds("cover-pagination").is_some());
    assert!(cx.debug_bounds("cover-candidate-19").is_none());
    albums.read_with(cx, |pane, _| {
        assert!(pane.covers.thumbnails[&ThumbnailSource::new("extra-pid-01", ".jpg")].is_some());
    });

    // Keyboard Enter on Next, disabled button no-ops, Space on Previous, Enter on Show page 2.
    let enter = Keystroke::parse("enter").expect("enter");
    let space = Keystroke::parse("space").expect("space");
    click_cover_page(cx, "prev");
    albums.read_with(cx, |pane, _| assert_eq!(pane.covers.page, 0));
    focus_control_without_click(cx, "next").expect("focus Next");
    press_enter(cx, &enter);
    albums.read_with(cx, |pane, _| assert_eq!(pane.covers.page, 1));
    assert!(cx.debug_bounds("cover-candidate-19").is_some());
    assert!(cx.debug_bounds("cover-candidate-18").is_none());
    assert!(cx.debug_bounds("cover-candidate-20").is_none());
    click_cover_page(cx, "next");
    albums.read_with(cx, |pane, _| assert_eq!(pane.covers.page, 1));
    focus_control_without_click(cx, "prev").expect("focus Previous");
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
    click_cover_page(cx, "next");
    albums.read_with(cx, |pane, _| assert_eq!(pane.covers.page, 1));
    click_cover_control(cx, "cover-candidate-19");
    albums.read_with(cx, |pane, _| {
        assert_eq!(pane.covers.target, Some(i32::MIN));
        assert_eq!(pane.covers.page, 0);
    });
}
