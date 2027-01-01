fn page_boundary(size: usize) -> (&'static str, &'static str) {
    match size {
        12 => ("cover-candidate-12", "cover-candidate-13"),
        14 => ("cover-candidate-14", "cover-candidate-15"),
        15 => ("cover-candidate-15", "cover-candidate-16"),
        16 => ("cover-candidate-16", "cover-candidate-17"),
        18 => ("cover-candidate-18", "cover-candidate-19"),
        other => panic!("unexpected grid capacity {other}"),
    }
}

#[gpui::test]
fn cover_current_strip_and_notice_fit_all_standard_desktop_sizes(cx: &mut TestAppContext) {
    const ALBUM: &str = "Strip fit";
    let (_temp, db_path, albums, cx) =
        open_cover_fixture(cx, &[(ALBUM, "700001")]).expect("open strip fit fixture");
    seed_album_photos(&db_path, ALBUM, "700001", "fit", 96).expect("seed 96 photos");
    let db = w2g_db::SyncDatabase::open(&db_path).expect("open db");
    db.albums
        .set_cover_pick("700001", "fit-pid-96")
        .expect("pick on the last page");
    drop(db);
    albums.update_in(cx, |pane, window, cx| {
        pane.covers.thumbnail_stub = Some(Arc::new(|pid| {
            (pid != "fit-pid-96").then(|| border_fixture(24, 24))
        }));
        pane.notice = Some(Err(crate::AlbumProblem::Label(
            "Album name must not be empty.",
        )));
        pane.refresh(window, cx);
    });
    cx.run_until_parked();

    for (width, height, must_fit) in [
        (1280., 720., true),
        (1440., 900., true),
        (1600., 900., true),
        (1920., 1080., true),
        (960., 560., false),
    ] {
        cx.simulate_resize(size(px(width), px(height)));
        cx.run_until_parked();
        // Compare resting geometry, not the staggered entrance of a new page.
        motion::tick(cx, 500);
        assert!(
            cx.debug_bounds("cover-current-saved").is_some(),
            "{width}x{height}: missing inline Current cover pill"
        );
        let stage = cx
            .debug_bounds("album-stage-content")
            .expect("stage bounds");
        let outside_first = cx
            .debug_bounds("cover-candidate-1")
            .expect("first tile with an off-page cover");
        let (end, start) = albums.read_with(cx, |pane, _| page_boundary(pane.covers.page_size));
        let last = cx.debug_bounds(end).expect("last tile on page 1");
        assert!(cx.debug_bounds(start).is_none());
        assert_eq!(outside_first.size.width, outside_first.size.height);
        assert_eq!(outside_first.size, last.size);
        let image = cx
            .debug_bounds(COVER_PREVIEW_IMAGE_SELECTOR)
            .expect("painted image");
        assert_eq!(
            image.size.width, image.size.height,
            "{width}x{height}: image well"
        );
        if must_fit {
            assert!(last.bottom() <= stage.bottom());
            assert!(
                stage.bottom() - last.bottom() < px(12.)
                    || outside_first.left() - stage.left() < px(12.),
                "{width}x{height}: the grid must fill at least one axis"
            );
            assert!(
                last.right() <= stage.right(),
                "{width}x{height}: last {last:?} overflows stage right {stage:?}"
            );
            // Switching to page 2 keeps the exact same grid origin and tile size.
            let next = cover_page_button(cx, "next").bounds();
            assert_eq!(next.intersect(&stage), next, "{width}x{height}: {stage:?}");
            click_cover_page(cx, "next");
            motion::tick(cx, 500);
            assert_eq!(
                albums.read_with(cx, |pane, _| pane.covers.page),
                1,
                "{width}x{height}: clicking {next:?} in {stage:?} must advance the page"
            );
            let page2_first = cx.debug_bounds(start).expect("first tile on page 2");
            assert_eq!(
                page2_first, outside_first,
                "{width}x{height}: Current cover pill must not shift or shrink the grid"
            );
            click_cover_page(cx, "prev");
        }
    }

    // A magnified preview is useful for the saved image on another page,
    // but dwelling on an ordinary candidate must not cover adjacent photos.
    cx.simulate_resize(size(px(1600.), px(900.)));
    cx.simulate_accessibility_activation();
    cx.run_until_parked();
    let next = cover_page_button(cx, "next").bounds();
    let first = cx.debug_bounds("cover-candidate-1").expect("first tile");
    for (target, shows_hint) in [(next, true), (first, false)] {
        cx.simulate_mouse_move(target.center(), None, Modifiers::none());
        cx.executor()
            .advance_clock(std::time::Duration::from_secs(1));
        cx.run_until_parked();
        let raw = cx.update(|window, app| {
            window.draw(app).clear(app);
            window
                .debug_a11y_tree_json()
                .expect("active accessibility tree")
        });
        let tree: serde_json::Value = serde_json::from_str(&raw).expect("valid accessibility tree");
        let nodes = tree["nodes"].as_object().expect("painted nodes");
        assert_eq!(
            nodes.values().any(|node| node["aria"]["role"] == "Tooltip"),
            shows_hint,
            "{target:?}: retain the navigation hint, not a hover label on photos"
        );
        assert!(
            nodes
                .values()
                .any(|node| node["aria"]["label"] == "Cover candidate 1: select as cover")
        );
    }
    // Switching from a page-1 cover (pill hidden) to page 2 (pill visible) causes zero layout shift.
    cx.simulate_resize(size(px(1600.), px(900.)));
    cx.run_until_parked();
    click_cover_control(cx, "cover-candidate-5");
    motion::tick(cx, 500);
    assert!(cx.debug_bounds("cover-current-saved").is_none());
    let p1_first = cx.debug_bounds("cover-candidate-1").expect("page 1 first");
    click_cover_page(cx, "next");
    motion::tick(cx, 500);
    assert!(cx.debug_bounds("cover-current-saved").is_some());
    let (_, start) = albums.read_with(cx, |pane, _| page_boundary(pane.covers.page_size));
    let p2_first = cx.debug_bounds(start).expect("page 2 first");
    assert_eq!(
        p2_first, p1_first,
        "showing inline Current cover pill on page 2 must not shift or shrink tiles"
    );
}

#[gpui::test]
fn saved_cover_matches_exact_source_photo_when_media_key_is_shared(cx: &mut TestAppContext) {
    use w2g_core::models::PhotoStatus;
    use w2g_db::records::{PhotoRecord, PostRecord};

    const ALBUM: &str = "Shared key";
    let (_temp, db_path, albums, cx) =
        open_cover_fixture(cx, &[(ALBUM, "800001")]).expect("open shared-key fixture");
    let db = w2g_db::SyncDatabase::open(&db_path).expect("open db");
    let photos: Vec<_> = (1..=96)
        .map(|n| {
            let mut photo =
                PhotoRecord::new(format!("dup-pid-{n:02}"), "dup-post", PhotoStatus::Uploaded);
            let shared = matches!(n, 1 | 25 | 96);
            photo.media_key = Some(if shared {
                "shared-mk".to_owned()
            } else {
                format!("unique-mk-{n:02}")
            });
            photo.dedup_key = Some(format!("dup-dedup-{n:02}"));
            photo.photo_score = 100.0 - f64::from(n);
            photo
        })
        .collect();
    db.photos
        .record_batch_sync(
            "800001",
            1,
            &["dup-post"],
            &photos,
            Some(ALBUM),
            &[PostRecord::new("dup-post")],
        )
        .expect("seed 96 photos with shared media_key");
    // Case A: the last photo shares its media key with ranks 1 and 25.
    db.albums
        .set_cover_pick("800001", "dup-pid-96")
        .expect("pick rank-96 cover");
    drop(db);
    cx.simulate_accessibility_activation();
    albums.update_in(cx, |pane, window, cx| {
        pane.covers.thumbnail_stub = Some(Arc::new(|_| Some(border_fixture(24, 24))));
        pane.refresh(window, cx);
    });
    cx.run_until_parked();

    let pill = cx
        .debug_bounds("cover-current-saved")
        .expect("saved rank-96 photo must remain visible even though rank 1 shares its key");
    let badge = cx.debug_bounds("cover-picked-badge").expect("picked badge");
    let rank1 = cx.debug_bounds("cover-candidate-1").expect("rank 1 tile");
    assert!(pill.contains(&badge.center()));
    assert!(!rank1.contains(&badge.center()));
    assert!(cx.debug_bounds("cover-jump-saved").is_some());
    albums.read_with(cx, |pane, _| {
        assert!(
            pane.covers
                .thumbnails
                .get(&ThumbnailSource::new("dup-pid-96", ".jpg"))
                .is_some_and(Option::is_some)
        );
    });
    let a11y = cx.update(|window, _| window.debug_a11y_tree_json().expect("a11y tree"));
    assert!(a11y.contains("Cover candidate 1: select as cover"));
    assert!(!a11y.contains("Cover candidate 1: selected"));

    // Page 2 must also keep rank-96 in Current cover and not badge rank 25.
    click_cover_page(cx, "next");
    let pill_p2 = cx.debug_bounds("cover-current-saved").expect("page 2 pill");
    let badge_p2 = cx.debug_bounds("cover-picked-badge").expect("page 2 badge");
    let rank25 = cx.debug_bounds("cover-candidate-25").expect("rank 25 tile");
    assert!(pill_p2.contains(&badge_p2.center()));
    assert!(!rank25.contains(&badge_p2.center()));
    assert!(cx.debug_bounds("cover-jump-saved").is_some());

    click_cover_control(cx, "cover-jump-saved");
    let rank96 = cx.debug_bounds("cover-candidate-96").expect("saved photo");
    assert!(rank96.contains(&cx.debug_bounds("cover-picked-badge").unwrap().center()));

    // Case B: save rank-25 on page 2 while rank-1 on page 1 shares its media_key.
    let db = w2g_db::SyncDatabase::open(&db_path).expect("open db");
    db.albums
        .set_cover_pick("800001", "dup-pid-25")
        .expect("pick rank-25 cover");
    drop(db);
    click_cover_page(cx, 1usize);
    albums.update_in(cx, AlbumsPane::refresh);
    cx.run_until_parked();
    let pill_b = cx
        .debug_bounds("cover-current-saved")
        .expect("rank-25 pill on page 1");
    let badge_b = cx.debug_bounds("cover-picked-badge").expect("badge");
    let rank1_b = cx.debug_bounds("cover-candidate-1").expect("rank 1");
    assert!(pill_b.contains(&badge_b.center()));
    assert!(!rank1_b.contains(&badge_b.center()));
    click_cover_control(cx, "cover-jump-saved");
    albums.read_with(cx, |pane, _| assert_eq!(pane.covers.page, 1));
    assert!(cx.debug_bounds("cover-current-saved").is_none());
    let rank25_tile = cx.debug_bounds("cover-candidate-25").expect("rank 25");
    let tile_badge = cx
        .debug_bounds("cover-picked-badge")
        .expect("rank 25 badge");
    assert!(rank25_tile.contains(&tile_badge.center()));

    // Case C: legacy payloads without `cover_cell` still fall back to matching `media_key`.
    let legacy_cell = PickerCell {
        cell: 1,
        uid: "800001".to_owned(),
        pid: "legacy-pid".to_owned(),
        ext: ".jpg".to_owned(),
        media_key: Some("legacy-mk".to_owned()),
    };
    let legacy_album = PickerAlbum {
        album_num: 1,
        start_year: i32::MIN,
        end_year: i32::MAX,
        album_name: "Legacy".to_owned(),
        cells: vec![legacy_cell.clone()],
        cover: Some("legacy-mk".to_owned()),
        cover_cell: None,
        picked: true,
    };
    assert!(cell_matches_saved_cover(&legacy_album, &legacy_cell));
}

#[gpui::test]
fn switching_between_cover_and_profile_keeps_tabs_header_and_roster_stationary(
    cx: &mut TestAppContext,
) {
    const ALBUM: &str = "Stable Layout Album";
    let (_home, db_path, albums, cx) =
        open_cover_fixture(cx, &[(ALBUM, "500001")]).expect("mount Cover fixture");
    seed_cover_sheet_candidates(&db_path, ALBUM, &albums, cx).expect("seed candidates");

    let stable_geometry = |cx: &mut VisualTestContext| {
        let stage_content = cx
            .debug_bounds("album-stage-content")
            .expect("album-stage-content");
        (
            cx.debug_bounds("album-stage-0").expect("Cover tab"),
            cx.debug_bounds("album-stage-1").expect("Profile tab"),
            cx.debug_bounds("album-roster-row-0").expect("roster row"),
            cx.debug_bounds("album-roster-footer")
                .expect("roster footer"),
            stage_content.top(),
        )
    };

    for (width, height) in [(960., 560.), (1440., 900.)] {
        cx.simulate_resize(size(px(width), px(height)));
        draw_album_frame(cx);
        let on_cover = stable_geometry(cx);

        click_cover_control(cx, "album-stage-1");
        albums.update(cx, |pane, cx| {
            pane.notice = Some(Err(crate::AlbumProblem::Label(
                "Album name must not be empty.",
            )));
            cx.notify();
        });
        draw_album_frame(cx);
        assert_eq!(
            stable_geometry(cx),
            on_cover,
            "{width}x{height}: switching Cover -> Profile must not shift tabs, roster, or stage top"
        );
        // Scrolling Profile all the way down must keep the pinned Profile notice visible.
        let scroll = albums.read_with(cx, |pane, _| pane.stage_scroll.clone());
        scroll.set_offset(point(px(0.), -scroll.max_offset().y));
        draw_album_frame(cx);
        let notice = cx
            .debug_bounds("album-profile-notice")
            .expect("pinned profile notice");
        assert!(
            notice.top() >= px(0.) && notice.bottom() <= px(height),
            "{width}x{height}: pinned profile notice {notice:?} must stay visible while scrolled"
        );
        assert_eq!(
            stable_geometry(cx),
            on_cover,
            "{width}x{height}: scrolling Profile must keep shared header and roster stationary"
        );

        click_cover_control(cx, "album-stage-0");
        draw_album_frame(cx);
        assert_eq!(
            stable_geometry(cx),
            on_cover,
            "{width}x{height}: switching Profile -> Cover must not shift tabs, roster, or stage top"
        );
    }
}

#[gpui::test]
fn cover_binding_status_renders_untruncated_at_18px_serif_in_english_and_vietnamese(
    cx: &mut TestAppContext,
) {
    use w2g_studio_core::{
        preferences::{Language, Style, Typeface},
        theme,
    };

    const ALBUM: &str = "Typography Cover Album";

    let _locale = w2g_studio_core::locale::lock_component_locale_for_test();
    let (_home, db_path, albums, cx) =
        open_cover_fixture(cx, &[(ALBUM, "500002")]).expect("mount Cover fixture");
    cx.update(|_, app| {
        let _ = app.text_system().add_fonts(vec![std::borrow::Cow::Borrowed(
            w2g_studio_core::assets::DISPLAY_FONT_TTF,
        )]);
    });
    seed_cover_sheet_candidates(&db_path, ALBUM, &albums, cx).expect("seed candidates");

    for language in [Language::En, Language::Vi] {
        cx.update(|window, app| {
            let mut style = Style::default();
            style.language = language;
            style.font = Typeface::Serif;
            style.size = 18;
            theme::update(app, style, window.appearance());
        });
        for (width, height) in [(960., 560.), (1440., 900.)] {
            cx.simulate_resize(size(px(width), px(height)));
            draw_album_frame(cx);
            let stage = cx
                .debug_bounds("album-stage-content")
                .expect("album-stage-content");
            let binding = cx.debug_bounds("cover-binding").expect("cover-binding");
            let label = albums.read_with(cx, |pane, _| pane.cover_binding_label());
            let shaped_width = cx.update(|window, _| {
                let mut run_font = gpui::font(Typeface::Serif.family());
                run_font.weight = gpui::FontWeight::SEMIBOLD;
                let font_size = window.rem_size() * 0.75;
                let run = gpui::TextRun {
                    len: label.len(),
                    font: run_font,
                    color: gpui::black(),
                    background_color: None,
                    underline: None,
                    strikethrough: None,
                };
                window
                    .text_system()
                    .shape_line(label.into(), font_size, &[run], None)
                    .width
            });
            assert!(
                binding.right() <= stage.right() + px(1.),
                "{language:?} {width}x{height}: cover-binding {binding:?} overflows stage {stage:?}"
            );
            assert!(
                binding.size.width >= shaped_width,
                "{language:?} {width}x{height}: cover-binding width {:?} must fit full 18px Crimson Pro label ({label:?}, {shaped_width:?}) without truncation",
                binding.size.width
            );
        }
    }
}

#[gpui::test]
fn saved_primary_destination_is_actually_probed_when_the_albums_pane_opens(
    cx: &mut TestAppContext,
) {
    let _locale = w2g_studio_core::locale::lock_component_locale_for_test();
    let (_home, path, pane, cx) = open_cover_fixture(cx, &[("Synthetic", "810003")]).unwrap();
    let db = w2g_db::SyncDatabase::open(&path).unwrap();
    db.albums
        .set_album_id("Synthetic", "fixture-read-only")
        .unwrap();
    // This real DesktopRuntime has an empty in-memory credential store. It must check the
    // selected saved ID, report that access is unknown, and never contact Google or rebind.
    let version = w2g_db::db_version_token(&path);
    pane.update_in(cx, |pane, window, cx| pane.refresh(window, cx));
    cx.run_until_parked();
    assert_eq!(
        pane.read_with(cx, |pane, _| pane.cover_binding_label()),
        w2g_studio_core::locale::tr("Check Google Photos sign-in")
    );
    assert_eq!(
        db.albums.get_album_id("Synthetic").unwrap().as_deref(),
        Some("fixture-read-only")
    );
    assert_eq!(version, w2g_db::db_version_token(&path));
}
