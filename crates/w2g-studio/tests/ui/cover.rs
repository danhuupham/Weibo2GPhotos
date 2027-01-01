//! Cross-workspace `StudioRoot` GPUI tests for the Albums Cover Sheet.

use std::path::Path;
use std::sync::Arc;

use gpui::{
    ElementId, KeyDownEvent, KeyUpEvent, Keystroke, Modifiers, MouseButton, RenderImage,
    TestAppContext, VisualTestContext, point, px, size,
};
use image::{Frame, Rgba, RgbaImage};
use w2g_core::config::save_config_doc;
use w2g_core::config_profiles::{AlbumEntry, ConfigDocument};
use w2g_core::credentials::MemoryCredentialStore;
use w2g_db::ReadOnlyDb;
use w2g_desktop::runtime::DesktopRuntime;
use w2g_studio_albums::{AlbumsPane, cover_test_support::*};
use w2g_studio_core::{locale::message, route::Workspace, theme::paint_scope};
use w2g_sync::maint::set_covers::ExactCoverScope;

use w2g_studio::StudioRoot;

include!("cover/motion.inc.rs");

fn click_cover_control(cx: &mut VisualTestContext, selector: &'static str) {
    let clicked = cx
        .debug_bounds(selector)
        .map(|bounds| cx.simulate_click(bounds.center(), Modifiers::none()));
    assert!(clicked.is_some(), "expected visible {selector}");
    cx.run_until_parked();
}

fn press_enter(cx: &mut VisualTestContext, keystroke: &Keystroke) {
    cx.simulate_event(KeyDownEvent {
        keystroke: keystroke.clone(),
        is_held: false,
        prefer_character_input: false,
    });
    cx.simulate_event(KeyUpEvent {
        keystroke: keystroke.clone(),
    });
    cx.run_until_parked();
}

fn border_fixture(width: u32, height: u32) -> Arc<RenderImage> {
    let image = RgbaImage::from_fn(width, height, |x, y| {
        if x < 2 || x + 2 >= width {
            Rgba([0, 0, 255, 255])
        } else if y < 2 || y + 2 >= height {
            Rgba([255, 0, 0, 255])
        } else {
            Rgba([0, 255, 0, 255])
        }
    });
    Arc::new(RenderImage::new([Frame::new(image)]))
}

fn seed_cover_sheet_candidates(
    db_path: &Path,
    album: &str,
    albums: &gpui::Entity<AlbumsPane>,
    cx: &mut VisualTestContext,
) -> Result<(), w2g_db::DbError> {
    use w2g_core::models::PhotoStatus;
    use w2g_db::records::{PhotoRecord, PostRecord};

    let db = w2g_db::SyncDatabase::open(db_path)?;
    let photos: Vec<_> = (1..=1501)
        .map(|n| {
            let mut photo = PhotoRecord::new(
                format!("cover-pid-{n:02}"),
                "cover-post",
                PhotoStatus::Uploaded,
            );
            photo.media_key = Some(format!("media-{n:02}"));
            photo.dedup_key = Some(format!("dedup-{n:02}"));
            photo.photo_score = 1600.0 - f64::from(n);
            photo
        })
        .collect();
    db.photos.record_batch_sync(
        "222222",
        1,
        &["cover-post"],
        &photos,
        Some(album),
        &[PostRecord::new("cover-post")],
    )?;
    drop(db);
    albums.update_in(cx, |pane, window, cx| {
        pane.covers.thumbnail_stub = Some(Arc::new(|pid| {
            let even = pid
                .rsplit('-')
                .next()
                .and_then(|n| n.parse::<usize>().ok())
                .is_some_and(|n| n % 2 == 0);
            let (w, h) = if even { (24, 48) } else { (48, 24) };
            Some(border_fixture(w, h))
        }));
        pane.refresh(window, cx);
    });
    cx.run_until_parked();
    Ok(())
}

fn focus_control_without_click(cx: &mut VisualTestContext, selector: &'static str) -> Option<()> {
    let candidate = selector
        .strip_prefix("cover-candidate-")
        .and_then(|number| number.parse::<usize>().ok());
    cx.simulate_accessibility_activation();
    let expected_id = if let Some(rest) = selector.strip_prefix("cover-target-") {
        let idx = rest.parse::<usize>().ok()?;
        format!("{:?}", ElementId::from(("cover-target", idx)))
    } else {
        format!("{:?}", ElementId::from(selector))
    };
    let named_prefix = format!("{selector:?}");
    for _ in 0..96 {
        let matched = cx.update(|window, app| {
            window.refresh();
            window.draw(app).clear(app);
            let raw = window.debug_a11y_tree_json()?;
            let tree: serde_json::Value = serde_json::from_str(&raw).ok()?;
            let id = tree["gpui_focus"].as_str()?;
            let node = &tree["nodes"][id];
            if let Some(number) = candidate {
                let _palette = paint_scope(app);
                let label = node["aria"]["label"].as_str()?;
                return Some(
                    label == message("Cover candidate {}: select as cover", &[&number])
                        || label == message("Cover candidate {}: selected", &[&number]),
                );
            }
            let element_id = node["element_id"].as_str()?;
            Some(element_id == expected_id.as_str() || element_id.contains(&named_prefix))
        });
        if matched == Some(true) {
            return Some(());
        }
        cx.simulate_keystrokes("tab");
        cx.run_until_parked();
    }
    None
}

#[gpui::test]
fn cover_apply_requires_a_fresh_review_of_the_current_scope(cx: &mut TestAppContext) {
    const ALBUM: &str = "Cover fixture";
    const OTHER_ALBUM: &str = "Other cover fixture";
    let _locale = w2g_studio_core::locale::lock_component_locale_for_test();
    cx.update(|app| {
        let mut style = w2g_studio_core::preferences::Style::current(app);
        style.language = w2g_studio_core::preferences::Language::En;
        app.set_global(style);
    });
    let temp = tempfile::tempdir().expect("isolated Studio home");
    let config = temp.path().join("config.toml");
    let db_path = temp.path().join("state.sqlite3");
    save_config_doc(&config, &ConfigDocument::default()).expect("seed empty config");
    let config_before = std::fs::read(&config).expect("read the synthetic config");
    let db = w2g_db::SyncDatabase::open(&db_path).expect("open fixture catalog");
    let profile = AlbumEntry::new(ALBUM, vec!["123456".to_owned()]);
    db.albums
        .create_album_entry(&profile)
        .expect("seed the local profile");
    let other_profile = AlbumEntry::new(OTHER_ALBUM, vec!["654321".to_owned()]);
    db.albums
        .create_album_entry(&other_profile)
        .expect("seed an independent album");
    let album_num = db
        .albums
        .album_num_for_name(ALBUM)
        .expect("get the exact album identity")
        .expect("profile is saved");
    let runtime = DesktopRuntime::with_credential_store(
        temp.path().to_path_buf(),
        config.clone(),
        db_path,
        Arc::new(MemoryCredentialStore::default()),
        Arc::new(|| {}),
        Arc::new(|| {}),
    );
    let (root, cx) = cx.add_window_view(|window, cx| StudioRoot::in_kit(runtime, true, window, cx));
    cx.simulate_resize(size(px(1440.), px(900.)));
    cx.run_until_parked();
    let studio = root
        .read_with(cx, |root, _| StudioRoot::entity(root))
        .expect("stock Kit Root contains Studio");
    cx.simulate_keystrokes("3");
    cx.run_until_parked();
    let albums = studio.read_with(cx, |studio, _| studio.albums.clone().expect("Library pane"));
    albums.update(cx, |pane, _| {
        assert_eq!(pane.covers.focused.album_num, Some(album_num));
        pane.covers.job_trace = Some(Vec::new());
    });

    // On a fresh Cover page the all-albums scope is visible, not an implicit
    // write: the first real Apply must open a review with Force off.
    cx.simulate_accessibility_activation();
    assert_cover_scope(cx, true, "Current album", "All albums");
    click_cover_control(cx, "apply-covers");
    albums.read_with(cx, |pane, _| {
        assert!(matches!(
            pane.confirmation,
            Some(Confirmation::ApplyCovers {
                scope: None,
                force: false,
                ..
            })
        ));
        assert!(pane.covers.job_trace.as_ref().is_some_and(Vec::is_empty));
    });
    assert_cover_review_detail(
        cx,
        "Apply saved cover choices across all albums with saved Google Photos destinations?",
    );
    let cancel = albums.read_with(cx, |pane, _| pane.cancel_focus.clone());
    assert!(cx.update(|window, _| cancel.is_focused(window)));
    press_enter(cx, &Keystroke::parse("enter").expect("Enter"));
    assert_review_closed(cx);
    assert!(albums.read_with(cx, |pane, _| {
        pane.covers.job_trace.as_ref().is_some_and(Vec::is_empty)
    }));

    exercise_cover_review_scope(cx, &albums).expect("scope and focus guards");
    click_cover_control(cx, "apply-covers");
    cx.simulate_keystrokes("2");
    cx.run_until_parked();
    assert!(studio.read_with(cx, |studio, _| studio.page == Workspace::Photos));
    assert_review_closed(cx);
    cx.simulate_keystrokes("3");
    cx.run_until_parked();
    assert!(
        cx.debug_bounds("album-confirm").is_none(),
        "returned to Library"
    );
    // The chosen current-album scope survives navigation within the session.
    assert_cover_scope(cx, false, "Current album", "All albums");

    click_cover_control(cx, "cover-all-albums");
    click_cover_control(cx, "apply-covers");
    stale_cover_press_does_not_apply(cx, &albums)
        .expect("both Apply reviews are visible and identifiable");
    albums.read_with(cx, |pane, _| {
        assert!(pane.covers.job_trace.as_ref().is_some_and(Vec::is_empty));
        assert!(matches!(
            pane.confirmation,
            Some(Confirmation::ApplyCovers { .. })
        ));
    });

    cx.simulate_keystrokes("escape");
    cx.run_until_parked();
    assert_review_closed(cx);
    click_cover_control(cx, "cover-this-album");
    assert_cover_scope(cx, false, "Current album", "All albums");
    click_cover_control(cx, "apply-covers");
    let exact = Some(ExactCoverScope::LogicalAlbum {
        name: ALBUM.to_owned(),
        album_num,
    });
    albums.read_with(cx, |pane, _| {
        assert!(matches!(
            &pane.confirmation,
            Some(Confirmation::ApplyCovers { scope, force: false, .. }) if scope == &exact
        ));
        assert!(pane.covers.job_trace.as_ref().is_some_and(Vec::is_empty));
    });
    assert_cover_review_detail(
        cx,
        &format!(
            "Apply saved cover choices to saved Google Photos destinations for “{ALBUM}”, including its year collections?"
        ),
    );
    click_cover_control(cx, "album-confirm");
    assert_review_closed(cx);
    albums.read_with(cx, |pane, _| {
        assert_eq!(
            pane.covers.job_trace.as_deref(),
            Some([(exact.clone(), false)].as_slice())
        );
        assert!(pane.confirmation.is_none());
    });
    // Switching back to All only dispatches the existing unscoped plan after
    // the user explicitly confirms it. The fixture never contacts a provider.
    click_cover_control(cx, "cover-all-albums");
    assert_cover_scope(cx, true, "Current album", "All albums");
    click_cover_control(cx, "apply-covers");
    albums.read_with(cx, |pane, _| {
        assert!(matches!(
            pane.confirmation,
            Some(Confirmation::ApplyCovers {
                scope: None,
                force: false,
                ..
            })
        ));
        assert_eq!(pane.covers.job_trace.as_ref().unwrap().len(), 1);
    });
    click_cover_control(cx, "album-confirm");
    assert_review_closed(cx);
    albums.read_with(cx, |pane, _| {
        assert_eq!(
            pane.covers.job_trace.as_deref(),
            Some([(exact, false), (None, false)].as_slice())
        );
        assert!(pane.confirmation.is_none());
    });
    assert_eq!(
        std::fs::read(&config).expect("read the unchanged config"),
        config_before
    );
    assert_eq!(
        db.albums
            .list_configured_albums()
            .expect("read local profiles"),
        vec![profile, other_profile]
    );
    for name in [ALBUM, OTHER_ALBUM] {
        assert_eq!(
            db.albums.get_album_id(name).expect("read local binding"),
            None
        );
    }
}

fn assert_cover_scope(cx: &mut VisualTestContext, all: bool, current_label: &str, all_label: &str) {
    cx.update(|window, app| window.draw(app).clear(app));
    for (id, selected, label) in [
        ("cover-all-albums", all, all_label),
        ("cover-this-album", !all, current_label),
    ] {
        let button = cover_scope_button(cx, id);
        assert!(button.visible());
        assert_eq!(button.checked(), Some(selected));
        assert_eq!(button.label(), Some(label));
    }
}

fn assert_cover_review_detail(cx: &mut VisualTestContext, expected: &str) {
    let tree = cx.update(|window, app| {
        window.draw(app).clear(app);
        window.debug_a11y_tree_json().expect("cover review tree")
    });
    let tree: serde_json::Value = serde_json::from_str(&tree).expect("parse review tree");
    assert!(
        tree["nodes"]
            .as_object()
            .expect("review nodes")
            .values()
            .any(|node| {
                node["element_id"]
                    .as_str()
                    .is_some_and(|id| id.contains("album-review-detail"))
                    && node["aria"]["value"].as_str() == Some(expected)
            }),
        "expected review detail: {expected}"
    );
}

#[gpui::test]
fn compact_cover_sheet_fits_whole_rows_and_zoomed_roster_filters(cx: &mut TestAppContext) {
    use w2g_studio_core::preferences::{Language, Style};
    let _locale = w2g_studio_core::locale::lock_component_locale_for_test();
    let (_home, _db, albums, cx) = open_full_cover_sheet(cx);
    // A real localized review is safe to exercise against a synthetic job trace.
    albums.update(cx, |pane, _| pane.covers.job_trace = Some(Vec::new()));
    cx.simulate_accessibility_activation();
    for (language, text_size, expected_width) in
        [(Language::En, 16, 216.), (Language::Vi, 18, 261.)]
    {
        cx.update(|window, app| {
            let mut style = Style::current(app);
            style.language = language;
            style.size = text_size;
            style.reduce_motion = true;
            w2g_studio_core::theme::update(app, style, window.appearance());
            app.refresh_windows();
        });
        cx.simulate_resize(size(px(960.), px(560.)));
        cx.run_until_parked();
        let (current, all) = if language == Language::Vi {
            ("Album hiện tại", "Mọi album")
        } else {
            ("Current album", "All albums")
        };
        assert_cover_scope(cx, true, current, all);
        if language == Language::Vi {
            click_cover_control(cx, "apply-covers");
            albums.read_with(cx, |pane, _| {
                assert!(matches!(
                    pane.confirmation,
                    Some(Confirmation::ApplyCovers {
                        scope: None,
                        force: false,
                        ..
                    })
                ));
                assert!(pane.covers.job_trace.as_ref().is_some_and(Vec::is_empty));
            });
            assert_cover_review_detail(
                cx,
                "Áp dụng ảnh bìa đã chọn và lưu cho mọi album có đích Google Photos đã lưu?",
            );
            let cancel = albums.read_with(cx, |pane, _| pane.cancel_focus.clone());
            assert!(cx.update(|window, _| cancel.is_focused(window)));
            press_enter(cx, &Keystroke::parse("enter").expect("Enter"));
            assert_review_closed(cx);
            assert!(albums.read_with(cx, |pane, _| {
                pane.covers.job_trace.as_ref().is_some_and(Vec::is_empty)
            }));
        }
        let roster = cx
            .debug_bounds("album-roster-surface")
            .expect("library roster");
        assert_eq!(roster.size.width, px(expected_width));
        let filters = ["album-filter-0", "album-filter-1"]
            .map(|id| cx.debug_bounds(id).expect("roster filter"));
        assert!(cx.debug_bounds("album-filter-2").is_none());
        assert!((filters[0].size.width - filters[1].size.width).abs() <= px(1.));
        for filter in filters {
            assert_eq!(filter.top(), filters[0].top());
            assert_eq!(filter.intersect(&roster), filter);
        }
        let list = cx
            .debug_bounds("album-roster-list")
            .expect("roster viewport");
        let row = cx.debug_bounds("album-roster-row-0").expect("roster row");
        let footer = cx
            .debug_bounds("album-roster-footer")
            .expect("roster totals");
        assert_eq!(row.intersect(&list), row);
        assert_eq!(list.size.height % row.size.height, px(0.));
        assert!(list.bottom() <= footer.top());
        assert!(cx.debug_bounds("cover-feedback-body").is_none());
        let stage = cx
            .debug_bounds("album-stage-content")
            .expect("cover viewport");
        for selector in ["cover-candidate-1", "cover-candidate-18"] {
            let tile = cx.debug_bounds(selector).expect("first page");
            assert_eq!(
                tile.intersect(&stage),
                tile,
                "{language:?}: {tile:?} in {stage:?}"
            );
            assert!(tile.size.width.min(tile.size.height) >= px(72.));
        }
        click_cover_page(cx, "next");
        let last = cx.debug_bounds("cover-candidate-36").expect("second page");
        assert_eq!(last.intersect(&stage), last);
        click_cover_page(cx, "prev");
    }
    let last = cx.debug_bounds("cover-candidate-18").expect("last tile");
    click_cover_control(cx, "cover-candidate-18");
    assert_eq!(cx.debug_bounds("cover-candidate-18"), Some(last));
    let receipt = cx
        .debug_bounds("studio-notice-cover")
        .expect("floating local pick result");
    let viewport = cx
        .debug_bounds("studio-notice-viewport")
        .expect("floating receipt viewport");
    assert_eq!(receipt.intersect(&viewport), receipt);
    assert!(cover_page_button(cx, "next").bounds().bottom() <= viewport.top());
    crate::albums::check_album_receipt(
        cx,
        Language::Vi,
        "Đã lưu lựa chọn ảnh bìa cho Full cover sheet.",
    );
    let actions = cx
        .debug_bounds("album-cover-actions")
        .expect("pinned actions");
    assert!(!receipt.intersects(&actions));
    assert!(cx.debug_bounds("cover-feedback-body").is_none());
    assert!(albums.read_with(cx, |pane, _| pane.stage == Stage::Covers));
    assert!(cx.debug_bounds("cover-picked-badge").is_some());
    click_cover_page(cx, "next");
    assert!(cx.debug_bounds("cover-candidate-19").is_some());
    assert!(cx.debug_bounds("cover-candidate-18").is_none());
    let stage = cx
        .debug_bounds("album-stage-content")
        .expect("cover viewport");
    let tile = cx.debug_bounds("cover-candidate-36").expect("last tile");
    assert_eq!(tile.intersect(&stage), tile);
    assert_eq!(
        albums.read_with(cx, |pane, _| pane.stage_scroll.max_offset().y),
        px(0.)
    );
    click_cover_control(cx, "cover-jump-saved");
    assert_eq!(cx.debug_bounds("cover-candidate-18"), Some(last));
    // Only success auto-hides. The saved pick itself survives the receipt.
    cx.simulate_mouse_move(point(px(0.), px(0.)), None, Modifiers::none());
    crate::advance_motion(cx, 450);
    crate::advance_motion(cx, 5_100);
    crate::advance_motion(cx, 250);
    assert!(cx.debug_bounds("studio-notice-cover").is_none());
    assert!(cx.debug_bounds("cover-picked-badge").is_some());
}

fn open_full_cover_sheet(
    cx: &mut TestAppContext,
) -> (
    tempfile::TempDir,
    std::path::PathBuf,
    gpui::Entity<AlbumsPane>,
    &mut VisualTestContext,
) {
    const ALBUM: &str = "Full cover sheet";
    let temp = tempfile::tempdir().expect("isolated Studio home");
    let config = temp.path().join("config.toml");
    let db_path = temp.path().join("state.sqlite3");
    save_config_doc(&config, &ConfigDocument::default()).expect("seed empty config");
    let db = w2g_db::SyncDatabase::open(&db_path).expect("open fixture catalog");
    db.albums
        .create_album_entry(&AlbumEntry::new(ALBUM, vec!["222222".to_owned()]))
        .expect("seed local profile");
    drop(db);

    let runtime = DesktopRuntime::with_credential_store(
        temp.path().to_path_buf(),
        config,
        db_path.clone(),
        Arc::new(MemoryCredentialStore::default()),
        Arc::new(|| {}),
        Arc::new(|| {}),
    );
    let (root, cx) = cx.add_window_view(|window, cx| StudioRoot::in_kit(runtime, true, window, cx));
    cx.simulate_resize(size(px(1600.), px(900.)));
    cx.run_until_parked();
    let studio = root
        .read_with(cx, |root, _| StudioRoot::entity(root))
        .expect("stock Kit Root contains Studio");
    cx.simulate_keystrokes("3");
    cx.run_until_parked();
    let albums = studio.read_with(cx, |studio, _| studio.albums.clone().expect("Library pane"));
    seed_cover_sheet_candidates(&db_path, ALBUM, &albums, cx).expect("seed cover sheet");

    (temp, db_path, albums, cx)
}

#[gpui::test]
fn cover_sheet_fits_square_candidates_without_clipping(cx: &mut TestAppContext) {
    const ALBUM: &str = "Full cover sheet";
    let (_home, db_path, _albums, cx) = open_full_cover_sheet(cx);
    for (width, height, min_tile, last_id, next_id, row_two) in [
        (
            1600.,
            900.,
            210.,
            "cover-candidate-15",
            "cover-candidate-16",
            "cover-candidate-6",
        ),
        (
            1440.,
            900.,
            210.,
            "cover-candidate-12",
            "cover-candidate-13",
            "cover-candidate-5",
        ),
        (
            1280.,
            720.,
            150.,
            "cover-candidate-15",
            "cover-candidate-16",
            "cover-candidate-6",
        ),
        (
            1920.,
            1080.,
            270.,
            "cover-candidate-15",
            "cover-candidate-16",
            "cover-candidate-6",
        ),
    ] {
        cx.simulate_resize(size(px(width), px(height)));
        cx.run_until_parked();
        crate::advance_motion(cx, 500);
        let stage = cx
            .debug_bounds("album-stage-content")
            .expect("visible album stage content");
        let first = cx
            .debug_bounds("cover-candidate-1")
            .expect("first cover candidate tile");
        let last = cx
            .debug_bounds(last_id)
            .unwrap_or_else(|| panic!("{width}x{height}: missing {last_id}"));
        assert!(
            cx.debug_bounds(next_id).is_none(),
            "{width}x{height}: extra tile"
        );
        assert!(
            cx.debug_bounds("cover-pagination").is_some(),
            "{width}x{height}: a full page should show navigation"
        );
        assert_eq!(first.size, last.size);
        assert_eq!(first.size.width, first.size.height);
        assert!(
            first.size.width.min(first.size.height) >= px(min_tile),
            "{width}x{height}: tile {:?} smaller than {min_tile}",
            first.size
        );
        assert_eq!(last.intersect(&stage), last);
        let second = cx.debug_bounds("cover-candidate-2").expect("second column");
        let middle = cx.debug_bounds(row_two).expect("second row");
        let gap = second.left() - first.right();
        assert!(gap >= px(8.) && gap <= px(12.));
        assert_eq!(middle.top() - first.bottom(), gap);
        assert_eq!(last.top() - middle.bottom(), gap);
        assert_eq!(middle.left(), first.left());
        assert!((first.left() - stage.left() - (stage.right() - last.right())).abs() <= px(1.));
        assert!(
            stage.bottom() - last.bottom() <= gap,
            "{width}x{height}: bottom margin"
        );
    }

    cx.simulate_resize(size(px(1600.), px(900.)));
    cx.run_until_parked();
    crate::advance_motion(cx, 500);
    let before_size = cx
        .debug_bounds("cover-candidate-1")
        .expect("first cover tile")
        .size;
    click_cover_control(cx, "cover-candidate-5");
    assert!(cx.debug_bounds("cover-picked-badge").is_some());
    let stage = cx
        .debug_bounds("album-stage-content")
        .expect("visible stage with notice");
    let after_first = cx
        .debug_bounds("cover-candidate-1")
        .expect("first cover tile after pick");
    let after_last = cx
        .debug_bounds("cover-candidate-15")
        .expect("last cover tile after pick");
    assert_eq!(after_first.size, before_size);
    assert_eq!(
        cx.debug_bounds("cover-candidate-5")
            .expect("picked candidate")
            .size,
        before_size,
        "selection must preserve the square slot"
    );
    assert_eq!(after_last.bottom(), stage.bottom());

    // Keyboard Tab + Enter from the picked tile selects the next candidate.
    cx.simulate_keystrokes("tab");
    let enter = Keystroke::parse("enter").expect("valid activation key");
    press_enter(cx, &enter);
    let picked_cover = ReadOnlyDb::open(&db_path)
        .expect("read updated DB")
        .query_cover_targets(Some(ALBUM), 1)
        .expect("query saved cover")
        .into_iter()
        .next()
        .and_then(|target| target.media_key);
    assert_eq!(picked_cover.as_deref(), Some("media-06"));
}

#[gpui::test]
fn cover_pager_reaches_and_saves_the_last_photo_in_a_large_album(cx: &mut TestAppContext) {
    let (_home, db_path, _albums, cx) = open_full_cover_sheet(cx);
    // Large preset: 100 full pages of 15 and one final photo.
    let stage = cx.debug_bounds("album-stage-content").expect("stage");
    let pager = cx.debug_bounds("cover-pagination").expect("pager");
    assert_eq!(pager.intersect(&stage), pager);
    assert_eq!(cover_page_button(cx, 1usize).selected(), Some(true));
    click_cover_page(cx, 101usize);
    assert_eq!(cover_page_button(cx, 101usize).selected(), Some(true));
    assert_eq!(cover_page_button(cx, "next").disabled(), Some(true));
    assert!(cx.debug_bounds("cover-candidate-1500").is_none());
    assert!(cx.debug_bounds("cover-candidate-1501").is_some());
    focus_control_without_click(cx, "cover-candidate-1501").expect("focus last candidate");
    press_enter(cx, &Keystroke::parse("enter").expect("Enter"));
    let cover = ReadOnlyDb::open(&db_path)
        .expect("read cover")
        .query_cover_targets(Some("Full cover sheet"), 1)
        .expect("cover targets")
        .remove(0);
    assert_eq!(cover.media_key.as_deref(), Some("media-1501"));
    click_cover_page(cx, 1usize);
    assert!(cx.debug_bounds("cover-candidate-1501").is_none());
    click_cover_control(cx, "cover-jump-saved");
    let last = cx
        .debug_bounds("cover-candidate-1501")
        .expect("jumped to last page");
    assert!(
        last.contains(
            &cx.debug_bounds("cover-picked-badge")
                .expect("selection")
                .center()
        )
    );
}

#[track_caller]
fn assert_review_closed(cx: &mut VisualTestContext) {
    use gpui_component::WindowExt as _;
    assert!(!cx.update(|window, app| window.has_active_dialog(app)));
    crate::settle_dialog_motion(cx);
    assert!(cx.debug_bounds("album-confirm").is_none());
}

fn exercise_cover_review_scope(
    cx: &mut VisualTestContext,
    albums: &gpui::Entity<AlbumsPane>,
) -> Option<()> {
    for selector in ["cover-all-albums", "cover-force", "apply-covers"] {
        click_cover_control(cx, selector);
    }
    // Opting into Force must be apparent in the all-albums confirmation.
    assert_cover_review_detail(
        cx,
        "Apply saved cover choices across all albums with saved Google Photos destinations? This includes covers already applied.",
    );
    for selector in ["cover-all-albums", "cover-this-album", "cover-force"] {
        click_cover_control(cx, selector);
        assert_review_closed(cx);
        click_cover_control(cx, "apply-covers");
        assert!(
            albums.read_with(cx, |pane, _| matches!(
                pane.confirmation,
                Some(Confirmation::ApplyCovers {
                    scope: None,
                    force: true,
                    ..
                })
            )),
            "backdrop click over {selector} must not change the review scope"
        );
    }
    albums.update(cx, |pane, cx| pane.change_cover_scope_for_test(false, cx));
    cx.run_until_parked();
    assert_review_closed(cx);
    click_cover_control(cx, "apply-covers");
    assert!(cx.debug_bounds("album-confirm").is_some());
    albums.update(cx, |pane, cx| pane.change_cover_force_for_test(false, cx));
    cx.run_until_parked();
    assert_review_closed(cx);
    click_cover_control(cx, "apply-covers");
    check_stage_scroll(cx, albums);
    let enter = Keystroke::parse("enter").ok()?;
    cancel_cover_review_by_keyboard(cx, albums, &enter)
}

fn check_stage_scroll(cx: &mut VisualTestContext, albums: &gpui::Entity<AlbumsPane>) {
    click_cover_control(cx, "album-stage-1");
    assert_review_closed(cx);
    assert!(albums.read_with(cx, |pane, _| pane.stage == Stage::Covers));
    click_cover_control(cx, "apply-covers");
    assert!(cx.debug_bounds("album-confirm").is_some());
    albums.update_in(cx, |pane, window, cx| {
        pane.change_stage_for_test(Stage::Profile, window, cx);
    });
    cx.run_until_parked();
    assert_review_closed(cx);
    cx.simulate_resize(size(px(960.), px(560.)));
    cx.run_until_parked();
    let scroll = albums.read_with(cx, |pane, _| pane.stage_scroll.clone());
    scroll.set_offset(point(px(0.), px(-120.)));
    assert!(scroll.offset().y < px(0.));
    cx.simulate_resize(size(px(1440.), px(900.)));
    cx.run_until_parked();
    click_cover_control(cx, "album-stage-0");
    assert_eq!(scroll.offset().y, px(0.), "Cover starts at the top");
}

fn cancel_cover_review_by_keyboard(
    cx: &mut VisualTestContext,
    albums: &gpui::Entity<AlbumsPane>,
    enter: &Keystroke,
) -> Option<()> {
    focus_control_without_click(cx, "apply-covers")?;
    let apply = cx.update(|window, app| window.focused(app))?;
    assert!(
        cx.debug_bounds("album-confirm").is_none(),
        "no mouse activation"
    );

    press_enter(cx, enter);
    let cancel = albums.read_with(cx, |pane, _| pane.cancel_focus.clone());
    cx.update(|window, _| assert!(cancel.is_focused(window), "Cancel is the safe default"));
    assert_ne!(cancel, apply);
    cx.simulate_keystrokes("tab");
    let next = cx.update(|window, app| window.focused(app))?;
    assert_ne!(next, cancel);
    cx.simulate_keystrokes("shift-tab");
    cx.update(|window, _| assert!(cancel.is_focused(window), "Shift+Tab returns to Cancel"));
    press_enter(cx, enter);
    assert_review_closed(cx);
    assert!(
        cx.update(|window, _| apply.is_focused(window)),
        "Cancel returns to Apply"
    );
    albums.read_with(cx, |pane, _| {
        assert!(pane.covers.job_trace.as_ref().is_some_and(Vec::is_empty));
    });
    Some(())
}

fn stale_cover_press_does_not_apply(
    cx: &mut VisualTestContext,
    albums: &gpui::Entity<AlbumsPane>,
) -> Option<()> {
    let first_review = albums.read_with(cx, |pane, _| {
        pane.confirmation.as_ref().map(Confirmation::review_id)
    })?;
    let pressed = cx.debug_bounds("album-confirm")?.center();
    cx.simulate_mouse_move(pressed, None, Modifiers::none());
    cx.simulate_mouse_down(pressed, MouseButton::Left, Modifiers::none());
    // Invalidate the review while the pointer is held, then reopen the
    // same scope before painting so only the review identity changes.
    albums.update_in(cx, |pane, window, cx| {
        pane.change_cover_scope_for_test(false, cx);
        assert!(pane.confirmation.is_none());
        pane.change_cover_scope_for_test(true, cx);
        pane.plan_cover_job_for_test(cx);
        pane.present_confirmation_for_test(window, cx);
        assert!(matches!(
            pane.confirmation,
            Some(Confirmation::ApplyCovers {
                id,
                scope: None,
                force: false,
            }) if id != first_review
        ));
    });
    cx.run_until_parked();
    let fresh = cx.debug_bounds("album-confirm")?;
    assert!(
        fresh.contains(&pressed),
        "replacement bounds {fresh:?} must overlap the original press {pressed:?}"
    );
    cx.simulate_mouse_up(pressed, MouseButton::Left, Modifiers::none());
    cx.run_until_parked();
    Some(())
}
