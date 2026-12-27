//! Standalone GPUI UI tests for `PhotosPane`.

use super::*;
use crate::loupe::CoverPickResult;
use crate::thumbnails::{MAX_THUMB_CACHE, THUMB_WORKERS};
use gpui::{AppContext as _, Context, TestAppContext, Window};
use std::time::Duration;
use w2g_db::queries::{PhotoDetail, PhotoItem};
use w2g_studio_core::locale::tr;
use w2g_sync::maint::photo_actions::PhotoActionKind;

fn mount_photos(
    cx: &mut TestAppContext,
    build: impl FnOnce(&mut Window, &mut Context<'_, PhotosPane>) -> PhotosPane,
) -> Result<(Entity<PhotosPane>, &mut gpui::VisualTestContext), String> {
    let (root, cx) = cx.add_window_view(|window, cx| {
        let pane = cx.new(|cx| {
            let mut pane = build(window, cx);
            if pane.query_id == 0 {
                pane.refresh(window, cx);
            }
            pane
        });
        gpui_component::Root::new(pane, window, cx)
    });
    let pane = root
        .read_with(cx, |root, _| root.view().clone().downcast::<PhotosPane>())
        .map_err(|error| format!("Kit Root did not contain Photos: {error:?}"))?;
    Ok((pane, cx))
}

#[gpui::test]
fn thumbnail_workers_pause_after_leaving_photos_and_resume_on_return(cx: &mut TestAppContext) {
    use std::sync::atomic::{AtomicUsize, Ordering};

    struct SyntheticThumbs {
        requests: AtomicUsize,
        png: Vec<u8>,
    }
    impl w2g_desktop::dashboard_cache::CdnFetcher for SyntheticThumbs {
        fn fetch_bytes(&self, _: &str) -> Result<Vec<u8>, w2g_core::net::sina_cdn::CdnError> {
            self.requests.fetch_add(1, Ordering::SeqCst);
            Ok(self.png.clone())
        }
    }

    let home = tempfile::tempdir().expect("synthetic cache home");
    let db_path = home.path().join("state.sqlite3");
    drop(w2g_db::SyncDatabase::open(&db_path).unwrap());
    let mut runtime = DesktopRuntime::with_credential_store(
        home.path().to_path_buf(),
        home.path().join("config.toml"),
        db_path,
        Arc::new(w2g_core::credentials::MemoryCredentialStore::default()),
        Arc::new(|| {}),
        Arc::new(|| {}),
    );
    let mut png = std::io::Cursor::new(Vec::new());
    image::RgbaImage::from_pixel(360, 360, image::Rgba([72, 81, 90, 255]))
        .write_to(&mut png, image::ImageFormat::Png)
        .unwrap();
    let cdn = Arc::new(SyntheticThumbs {
        requests: AtomicUsize::new(0),
        png: png.into_inner(),
    });
    runtime.fixture_cdn = Some(Arc::<SyntheticThumbs>::clone(&cdn));
    cx.update(gpui_component::init);
    let (pane, cx) =
        mount_photos(cx, |window, cx| PhotosPane::new(runtime, window, cx)).expect("mount Photos");
    cx.run_until_parked();
    cx.update(|window, app| {
        pane.update(app, |pane, cx| {
            pane.queue = (0..18)
                .map(|i| {
                    (
                        ("fixture".to_owned(), format!("sample-{i}")),
                        ".png".to_owned(),
                    )
                })
                .collect();
            pane.load_next_thumbnails(cx);
            assert_eq!(pane.fetching.len(), THUMB_WORKERS);
            pane.leave_workspace(window, cx);
        });
    });
    cx.run_until_parked();
    let retained: usize = pane.read_with(cx, |pane, _| {
        pane.thumbnails
            .values()
            .filter_map(|image| image.as_ref().ok()?.as_bytes(0))
            .map(<[u8]>::len)
            .sum()
    });
    assert_eq!(
        (cdn.requests.load(Ordering::SeqCst), retained),
        (THUMB_WORKERS, THUMB_WORKERS * 360 * 360 * 4),
        "only already-dispatched work may finish while Photos is hidden"
    );
    pane.update(cx, PhotosPane::enter_workspace);
    cx.run_until_parked();
    assert_eq!(cdn.requests.load(Ordering::SeqCst), 18);
}

#[gpui::test]
fn first_resize_carries_unresolved_album_and_uid_choices_into_the_replacement_page(
    cx: &mut TestAppContext,
) {
    use w2g_core::config_profiles::AlbumEntry;

    let temp = tempfile::tempdir().unwrap();
    let db_path = temp.path().join("state.sqlite3");
    let db = w2g_db::SyncDatabase::open(&db_path).unwrap();
    db.albums
        .upsert_album_entry(
            None,
            AlbumEntry::new("Fixture album", vec!["31000".to_owned()]),
        )
        .unwrap();
    drop(db); // Close the writer before the Photos pane opens the fixture.

    let runtime = offline_runtime(DesktopRuntime::with_credential_store(
        temp.path().to_path_buf(),
        temp.path().join("config.toml"),
        db_path,
        Arc::new(w2g_core::credentials::MemoryCredentialStore::default()),
        Arc::new(|| {}),
        Arc::new(|| {}),
    ));
    cx.update(gpui_component::init);
    let (pane, cx) = mount_photos(cx, |window, cx| {
        let mut pane = PhotosPane::new(runtime, window, cx);
        pane.refresh(window, cx);
        assert_eq!(pane.picker_choices, PickerChoices::Loading);
        let first = pane.query_id;
        // Queue the replacement before yielding to either background load.
        assert!(pane.filters.resize_page(4));
        pane.load(false, window, cx);
        assert_ne!(pane.query_id, first);
        pane
    })
    .expect("mount Photos in Kit Root");
    cx.run_until_parked();
    pane.read_with(cx, |pane, _| {
        assert_eq!(pane.picker_choices, PickerChoices::Ready);
        assert_eq!(pane.page.as_ref().map(|page| page.total), Some(0));
        assert_eq!(
            pane.albums.first().map(|album| album.album_name.as_str()),
            Some("Fixture album")
        );
        assert_eq!(
            pane.users.first().map(|user| user.uid.as_str()),
            Some("31000")
        );
    });
}

#[cfg(debug_assertions)]
fn note_search_status(
    cx: &mut gpui::VisualTestContext,
) -> Result<([String; 2], bool), Box<dyn std::error::Error>> {
    let tree = cx
        .update(|window, cx| {
            window.refresh();
            window.draw(cx).clear(cx);
            window.debug_a11y_tree_json()
        })
        .ok_or("capture the rendered Photos accessibility tree")?;
    let tree: serde_json::Value = serde_json::from_str(&tree)?;
    let nodes = tree["nodes"].as_object().ok_or("find AccessKit nodes")?;
    let read_label = |id: &'static str| {
        // GPUI stores the Debug form of the leaf ID in the tree snapshot.
        let element_id = format!("{:?}", gpui::ElementId::from(id));
        nodes
            .values()
            .find(|node| {
                node["element_id"].as_str() == Some(element_id.as_str())
                    && node["aria"]["role"].as_str() == Some("Status")
            })
            .and_then(|node| node["aria"]["label"].as_str())
            .map(str::to_owned)
            .ok_or_else(|| format!("Photos Status node {id} has no accessible label"))
    };
    let labels = [
        read_label("photos-state")?,
        read_label("photos-page-summary")?,
    ];
    let pending = labels[0] == "Loading photos";
    let square = cx.debug_bounds("photos-loading-square");
    if pending != square.is_some() || pending != cx.debug_bounds("photos-pending-summary").is_some()
    {
        return Err("gallery/footer skeleton visibility disagrees with loading status".into());
    }
    if square.is_some_and(|bounds| {
        bounds.size.width <= gpui::px(0.) || bounds.size.width != bounds.size.height
    }) {
        return Err("the empty-gallery skeleton is not a nonzero square".into());
    }
    Ok((labels, cx.debug_bounds("clear-note").is_some()))
}

#[cfg(debug_assertions)]
fn edit_note_during_refresh(
    pane: &Entity<PhotosPane>,
    cx: &mut gpui::VisualTestContext,
    previous: u64,
    edit: gpui::Keystroke,
) -> u64 {
    let refresh_query = pane.update_in(cx, |pane, window, cx| {
        pane.refresh(window, cx);
        assert!(pane.loading);
        assert_eq!(pane.query_id, previous.wrapping_add(1));
        pane.query_id
    });
    cx.update(|window, app| window.dispatch_keystroke(edit, app));
    pane.read_with(cx, |pane, app| {
        assert!(pane.loading);
        assert_eq!(pane.note.read(app).value(), "missinga");
    });
    refresh_query
}

#[cfg(debug_assertions)]
#[gpui::test]
fn compact_note_search_keeps_no_results_pending_until_the_latest_edit_settles(
    cx: &mut TestAppContext,
) {
    use w2g_studio_core::{
        preferences::{Language, Style},
        theme,
    };

    let dir = tempfile::tempdir().unwrap();
    let db_path = dir.path().join("state.sqlite3");
    let item = make_cleanup_fixture(&db_path).expect("seed one uploaded photo");
    let key = photo_key(&item);
    let version = w2g_db::db_version_token(&db_path);
    let runtime = offline_runtime(DesktopRuntime::with_credential_store(
        dir.path().to_path_buf(),
        dir.path().join("config.toml"),
        db_path.clone(),
        Arc::new(w2g_core::credentials::MemoryCredentialStore::default()),
        Arc::new(|| {}),
        Arc::new(|| {}),
    ));
    let clock = cx.background_executor.clone();
    cx.update(|cx| {
        gpui_component::init(cx);
        let mut style = Style::current(cx);
        style.language = Language::En;
        style.reduce_motion = true;
        theme::update(cx, style, gpui::WindowAppearance::Dark);
    });
    let (pane, cx) = mount_photos(cx, |window, cx| {
        let mut pane = PhotosPane::new(runtime, window, cx);
        let image = image::RgbaImage::from_pixel(32, 32, image::Rgba([60, 90, 130, 255]));
        let cached = Arc::new(RenderImage::new([image::Frame::new(image)]));
        pane.thumbnails.insert(key.clone(), Ok(cached));
        pane.filters.album = "Album A".to_owned();
        pane.filters.uid = key.0.clone();
        pane.filters.status = "uploaded".to_owned();
        pane.filters.order = w2g_db::queries::PhotoSortOrder::Oldest;
        pane.selection
            .selected
            .insert(key.clone(), "uploaded".to_owned());
        pane.change_filter(window, cx);
        pane
    })
    .expect("mount Photos in Kit Root");
    cx.simulate_resize(gpui::size(gpui::px(960.), gpui::px(560.)));
    cx.simulate_accessibility_activation();
    cx.run_until_parked();

    let status = |cx: &mut gpui::VisualTestContext| {
        note_search_status(cx).expect("read Photos Status labels")
    };
    let settled = (
        ["No photos match these filters", "0 photos · Page 1 of 1"].map(str::to_owned),
        true,
    );
    let pending = (
        ["Loading photos", "Loading photos…"].map(str::to_owned),
        false,
    );
    cx.update(|window, app| {
        pane.update(app, |pane, cx| pane.focus_search(window, cx));
    });
    cx.simulate_input("missing");
    cx.update(|window, app| window.draw(app).clear(app));
    assert!(cx.debug_bounds("photos-media-0").is_some());
    assert!(cx.debug_bounds("photos-loading-square").is_none());
    assert!(cx.debug_bounds("photos-pending-summary").is_some());
    clock.advance_clock(Duration::from_millis(250));
    cx.run_until_parked();
    let first_query = pane.read_with(cx, |pane, _| {
        assert_eq!(pane.filters.note, "missing");
        assert!(!pane.loading && pane.error.is_none());
        assert_eq!(pane.page.as_ref().map(|page| page.total), Some(0));
        pane.query_id
    });
    assert_eq!(status(cx), settled);

    // A real note edit during a same-query refresh must supersede its retained empty result.
    let first_query =
        edit_note_during_refresh(&pane, cx, first_query, gpui::Keystroke::parse("a").unwrap());
    assert_eq!(status(cx), pending);
    assert!(cx.debug_bounds("photos-refresh-loading").is_none());

    clock.advance_clock(Duration::from_millis(150));
    cx.simulate_input("b");
    clock.advance_clock(Duration::from_millis(100));
    cx.run_until_parked();
    pane.read_with(cx, |pane, _| {
        assert_eq!(pane.query_id, first_query);
        assert_eq!(pane.filters.note, "missing");
    });
    assert_eq!(status(cx), pending);

    clock.advance_clock(Duration::from_millis(150));
    cx.run_until_parked();
    pane.read_with(cx, |pane, _| {
        assert_eq!(pane.query_id, first_query.wrapping_add(1));
        assert_eq!(pane.filters.note, "missingab");
        assert!(!pane.loading && pane.error.is_none());
        assert_eq!(pane.page.as_ref().map(|page| page.total), Some(0));
    });
    assert_eq!(status(cx), settled);

    cx.simulate_keystrokes("space");
    pane.read_with(cx, |pane, app| {
        assert_eq!(pane.note.read(app).value(), "missingab ");
    });
    assert_eq!(status(cx), settled);
    clock.advance_clock(Duration::from_millis(250));
    cx.run_until_parked();
    pane.read_with(cx, |pane, _| {
        assert_eq!(pane.query_id, first_query.wrapping_add(1));
        assert_eq!(pane.filters.note, "missingab");
    });

    let clear = cx.debug_bounds("clear-note").unwrap();
    cx.simulate_click(clear.center(), gpui::Modifiers::none());
    cx.run_until_parked();
    pane.read_with(cx, |pane, app| {
        assert_eq!(pane.filters.album, "Album A");
        assert_eq!(pane.filters.uid, key.0);
        assert_eq!(pane.filters.status, "uploaded");
        assert_eq!(pane.filters.order, w2g_db::queries::PhotoSortOrder::Oldest);
        assert_eq!(pane.note.read(app).value(), "");
        assert!(pane.filters.note.is_empty() && pane.selection.selected.contains_key(&key));
        assert_eq!(pane.page_items().first().map(photo_key), Some(key));
    });
    assert_eq!(w2g_db::db_version_token(&db_path), version);
}

#[cfg(debug_assertions)]
#[track_caller]
pub(crate) fn require(condition: bool, expectation: &str) -> Result<(), String> {
    if condition {
        Ok(())
    } else {
        Err(format!("{}: {expectation}", std::panic::Location::caller()))
    }
}

#[cfg(debug_assertions)]
#[track_caller]
pub(crate) fn require_equal<L, R>(actual: &L, expected: &R) -> Result<(), String>
where
    L: std::fmt::Debug + PartialEq<R> + ?Sized,
    R: std::fmt::Debug + ?Sized,
{
    if actual == expected {
        Ok(())
    } else {
        Err(format!(
            "{}: expected {expected:?}, got {actual:?}",
            std::panic::Location::caller()
        ))
    }
}

#[cfg(debug_assertions)]
#[gpui::test]
fn compact_cleanup_waits_for_the_latest_note_query(cx: &mut TestAppContext) {
    let result = check_latest_note_cleanup(cx);
    assert!(result.is_ok(), "{result:?}");
}

#[cfg(debug_assertions)]
fn check_latest_note_cleanup(cx: &mut TestAppContext) -> Result<(), Box<dyn std::error::Error>> {
    use w2g_studio_core::{
        preferences::{Language, Style},
        theme,
    };

    let temp = tempfile::tempdir()?;
    let db_path = temp.path().join("state.sqlite3");
    let keys = seed_note_cleanup(&db_path)?;
    let version = w2g_db::db_version_token(&db_path);
    let runtime = offline_runtime(DesktopRuntime::with_credential_store(
        temp.path().to_path_buf(),
        temp.path().join("config.toml"),
        db_path.clone(),
        Arc::new(w2g_core::credentials::MemoryCredentialStore::default()),
        Arc::new(|| {}),
        Arc::new(|| {}),
    ));
    let clock = cx.background_executor.clone();
    cx.update(|cx| {
        gpui_component::init(cx);
        let mut style = Style::current(cx);
        style.language = Language::Vi;
        style.size = 18;
        style.reduce_motion = true;
        theme::update(cx, style, gpui::WindowAppearance::Dark);
    });
    let (settle, gate) = async_channel::bounded(1);
    let (pane, cx) = mount_photos(cx, |window, cx| {
        let mut pane = PhotosPane::new(runtime, window, cx);
        for key in &keys {
            pane.thumbnails
                .insert(key.clone(), Err("offline fixture thumbnail".to_owned()));
            pane.selection
                .selected
                .insert(key.clone(), "uploaded".to_owned());
        }
        pane.cleanup_preview_gate = Some(gate);
        pane
    })?;
    cx.simulate_resize(gpui::size(gpui::px(960.), gpui::px(560.)));
    cx.run_until_parked();
    cx.update(|window, _| require_equal(&window.rem_size(), &gpui::px(18.)))?;
    let selection = pane.read_with(cx, |pane, _| {
        require(
            !pane.loading && pane.error.is_none(),
            "the initial page loaded successfully",
        )?;
        require_equal(&pane.page_items().len(), &2)?;
        Ok::<_, String>(pane.selection.selected.clone())
    })?;
    cx.update(|window, app| pane.update(app, |pane, cx| pane.focus_search(window, cx)));
    cx.simulate_input("ghi chu moi");
    clock.advance_clock(Duration::from_millis(249));
    cx.run_until_parked();
    reject_cleanup_while_note_is_pending(&pane, cx)?;
    require_equal(
        &pane.read_with(cx, |pane, _| pane.selection.selected.clone()),
        &selection,
    )?;
    require_equal(&w2g_db::db_version_token(&db_path), &version)?;

    clock.advance_clock(Duration::from_millis(1));
    cx.run_until_parked();
    review_latest_note_match(&pane, cx, &keys[1], &settle)?;
    require_equal(
        &pane.read_with(cx, |pane, _| pane.selection.selected.clone()),
        &selection,
    )?;
    require_equal(&w2g_db::db_version_token(&db_path), &version)?;
    Ok(())
}

#[cfg(debug_assertions)]
fn seed_note_cleanup(path: &std::path::Path) -> Result<[PhotoKey; 2], w2g_db::DbError> {
    use w2g_core::config_profiles::AlbumEntry;
    use w2g_core::models::PhotoStatus;
    use w2g_db::records::{PhotoRecord, PostRecord};

    let db = w2g_db::SyncDatabase::open(path)?;
    db.albums
        .upsert_album_entry(None, AlbumEntry::new("Album A", vec!["100".to_owned()]))?;
    db.albums.set_album_id("Album A", "saved-fixture")?;
    let pids = ["old-match", "new-match"];
    let mut records = pids.map(|pid| {
        let mut photo = PhotoRecord::new(pid, "post", PhotoStatus::Uploaded);
        photo.dedup_key = Some(format!("dedup-{pid}"));
        photo.media_key = Some(format!("media-{pid}"));
        photo
    });
    records[1].last_error = Some("Ghi chú mới".to_owned());
    db.photos.record_batch_sync(
        "100",
        1,
        &["post"],
        &records,
        Some("Album A"),
        &[PostRecord::new("post")],
    )?;
    Ok(pids.map(|pid| ("100".to_owned(), pid.to_owned())))
}

#[cfg(debug_assertions)]
fn reject_cleanup_while_note_is_pending(
    pane: &Entity<PhotosPane>,
    cx: &mut gpui::VisualTestContext,
) -> Result<(), String> {
    let id = pane.read_with(cx, |pane, app| {
        require(
            !pane.loading && pane.filters.note.is_empty(),
            "the old page remains cached until debounce settles",
        )?;
        require_equal(&pane.note.read(app).value().as_ref(), &"ghi chu moi")?;
        require_equal(&pane.page_items().len(), &2)?;
        Ok::<_, String>(pane.cleanup_id)
    })?;
    require(
        cx.debug_bounds("photos-pending-summary").is_some(),
        "pending search is visible",
    )?;
    for (kind, label) in [
        (PhotoActionKind::Archive, tr("Review Archive")),
        (PhotoActionKind::Trash, tr("Review Trash")),
    ] {
        click_cleanup_control(cx, label)?;
        require(
            cx.debug_bounds("cleanup-cancel").is_none(),
            "pending search cannot open cleanup",
        )?;
        // A stale rendered callback must also be rejected by the pane itself.
        cx.update(|window, app| {
            pane.update(app, |pane, cx| pane.request_action(kind, window, cx));
        });
    }
    pane.read_with(cx, |pane, _| {
        require_equal(&pane.cleanup_id, &id)?;
        require(
            pane.cleanup_review.is_none() && !pane.busy,
            "pending search cannot dispatch cleanup",
        )?;
        require(
            pane.cleanup_preview_gate.is_some(),
            "no local review request was started",
        )
    })
}

#[cfg(debug_assertions)]
fn review_latest_note_match(
    pane: &Entity<PhotosPane>,
    cx: &mut gpui::VisualTestContext,
    fresh: &PhotoKey,
    settle: &async_channel::Sender<Option<String>>,
) -> Result<(), Box<dyn std::error::Error>> {
    pane.read_with(cx, |pane, _| {
        require_equal(&pane.filters.note, &"ghi chu moi")?;
        require(
            !pane.loading && pane.error.is_none(),
            "the latest page loaded successfully",
        )?;
        require_equal(&pane.page_items().len(), &1)?;
        require_equal(&photo_key(&pane.page_items()[0]), fresh)
    })?;
    require(
        cx.debug_bounds("photos-pending-summary").is_none(),
        "settled query has no pending notice",
    )?;
    click_cleanup_control(cx, tr("Review Trash"))?;
    settle.try_send(None)?;
    cx.run_until_parked();
    pane.read_with(cx, |pane, _| {
        let review = pane
            .cleanup_review
            .as_ref()
            .ok_or("latest note review missing")?;
        let preview = review
            .result
            .as_ref()
            .and_then(|result| result.as_ref().ok())
            .ok_or("latest note preview did not succeed")?;
        require_equal(&review.hidden, &1)
            .map_err(|error| format!("the stale selection stays off this page: {error}"))?;
        require_equal(&preview.actionable_count(), &1)?;
        require_equal(&preview.items().len(), &1)?;
        require_equal(&preview.items()[0].uid.as_deref(), &Some(fresh.0.as_str()))?;
        require_equal(&preview.items()[0].pid.as_deref(), &Some(fresh.1.as_str()))?;
        Ok::<_, String>(())
    })?;
    cx.update(|window, app| {
        pane.update(app, |pane, cx| {
            let id = pane
                .cleanup_review
                .as_ref()
                .ok_or("ready review missing")?
                .id;
            // A stale Apply callback must stop even with an otherwise valid preview.
            pane.note
                .update(cx, |input, cx| input.set_value("changed note", window, cx));
            require(
                pane.results_loading(cx),
                "the changed input invalidates the review",
            )?;
            pane.confirm_cleanup(id, window, cx);
            require(!pane.busy, "stale Apply must not start an action")?;
            require_equal(
                &pane.cleanup_review.as_ref().map(|review| review.id),
                &Some(id),
            )?;
            pane.note
                .update(cx, |input, cx| input.set_value("ghi chu moi", window, cx));
            Ok::<_, String>(())
        })
    })?;
    click_cleanup_control(cx, "cleanup-cancel")?;
    pane.read_with(cx, |pane, _| {
        require(
            pane.cleanup_review.is_none() && !pane.busy,
            "Cancel closes the review without dispatch",
        )
    })?;
    Ok(())
}

#[cfg(debug_assertions)]
#[gpui::test]
fn clicking_reset_replaces_an_in_flight_photo_filter_query(cx: &mut TestAppContext) {
    use gpui::{Modifiers, MouseButton, MouseDownEvent, MouseUpEvent, PlatformInput, px, size};

    let temp = tempfile::tempdir().expect("create an isolated Studio home");
    let db_path = temp.path().join("state.sqlite3");
    let key = photo_key(&make_cleanup_fixture(&db_path).expect("seed the current photo"));
    let version = w2g_db::db_version_token(&db_path);
    let runtime = offline_runtime(DesktopRuntime::with_credential_store(
        temp.path().to_path_buf(),
        temp.path().join("config.toml"),
        db_path.clone(),
        Arc::new(w2g_core::credentials::MemoryCredentialStore::default()),
        Arc::new(|| {}),
        Arc::new(|| {}),
    ));
    cx.update(gpui_component::init);
    let (pane, cx) = mount_photos(cx, |window, cx| {
        let mut pane = PhotosPane::new(runtime, window, cx);
        // Settle the local catalog normally but never ask the CDN for this fixture.
        pane.thumbnails
            .insert(key.clone(), Err("offline fixture".to_owned()));
        pane
    })
    .expect("mount Photos in Kit Root");
    cx.simulate_resize(size(px(1440.), px(900.)));
    cx.run_until_parked();
    pane.update_in(cx, |pane, window, cx| {
        pane.filters.note = "missing note".into();
        pane.note
            .update(cx, |input, cx| input.set_value("missing note", window, cx));
        pane.filters.status = "uploaded".into();
        pane.selection
            .selected
            .insert(key.clone(), "uploaded".to_owned());
        pane.change_filter(window, cx);
    });
    cx.run_until_parked();
    let clear = cx.debug_bounds("clear-note").expect("clear only the note");
    cx.simulate_click(clear.center(), Modifiers::none());
    cx.run_until_parked();
    pane.read_with(cx, |pane, app| {
        assert_eq!(pane.filters.status, "uploaded");
        assert_eq!(pane.note.read(app).value(), "");
        assert!(pane.selection.selected.contains_key(&key));
        assert_eq!(pane.page_items().first().map(photo_key), Some(key.clone()));
    });
    let position = cx
        .debug_bounds("photos-reset-filters")
        .expect("show Reset filters in the wide layout")
        .center();
    cx.update(|window, app| {
        let filtered_query = pane.update(app, |pane, cx| {
            assert!(!pane.loading);
            assert_eq!(pane.page_items().first().map(photo_key), Some(key.clone()));
            pane.selection
                .selected
                .insert(key.clone(), "uploaded".to_owned());
            pane.filters.note = "no matching note".to_owned();
            pane.note.update(cx, |input, cx| {
                input.set_value("no matching note", window, cx);
            });
            pane.change_filter(window, cx);
            assert!(pane.loading);
            pane.query_id
        });
        // VisualTestContext::simulate_click parks after each event, which would settle
        // the first query before release. Deliver both halves in this app update.
        window.dispatch_event(
            PlatformInput::MouseDown(MouseDownEvent {
                button: MouseButton::Left,
                position,
                modifiers: Modifiers::default(),
                click_count: 1,
                first_mouse: false,
            }),
            app,
        );
        window.dispatch_event(
            PlatformInput::MouseUp(MouseUpEvent {
                button: MouseButton::Left,
                position,
                modifiers: Modifiers::default(),
                click_count: 1,
            }),
            app,
        );
        pane.read_with(app, |pane, app| {
            assert_eq!(pane.query_id, filtered_query.wrapping_add(1));
            assert!(pane.loading);
            assert!(pane.filters.note.is_empty() && pane.note.read(app).value().is_empty());
            assert!(pane.selection.selected.is_empty());
        });
    });
    cx.run_until_parked();
    pane.read_with(cx, |pane, _| {
        assert!(!pane.loading && pane.error.is_none());
        assert_eq!(
            pane.page.as_ref().map(|page| (page.page, page.total)),
            Some((1, 1))
        );
        assert_eq!(pane.page_items().first().map(photo_key), Some(key));
    });
    assert_eq!(w2g_db::db_version_token(&db_path), version);
}

#[gpui::test]
fn cleanup_review_excludes_other_pages_and_escape_leaves_selection_unmodified(
    cx: &mut TestAppContext,
) {
    let temp = tempfile::tempdir().unwrap();
    let db_path = temp.path().join("state.sqlite3");
    let runtime = offline_runtime(DesktopRuntime::with_credential_store(
        temp.path().to_path_buf(),
        temp.path().join("config.toml"),
        db_path.clone(),
        Arc::new(w2g_core::credentials::MemoryCredentialStore::default()),
        Arc::new(|| {}),
        Arc::new(|| {}),
    ));
    cx.update(gpui_component::init);
    let (pane, cx) = mount_photos(cx, |window, cx| PhotosPane::new(runtime, window, cx))
        .expect("mount Photos in Kit Root");
    cx.run_until_parked();
    let item = make_cleanup_fixture(&db_path).expect("seed the current photo");
    let version = w2g_db::db_version_token(&db_path);

    for kind in [PhotoActionKind::Archive, PhotoActionKind::Trash] {
        pane.update(cx, |pane, cx| {
            assert!(!pane.loading);
            pane.page = Some(PhotosPage {
                items: vec![item.clone()],
                total: pane.filters.per_page + 1,
                page: 2,
                per_page: pane.filters.per_page,
                pages: 2,
            });
            pane.selection
                .selected
                .insert(photo_key(&item), "uploaded".to_owned());
            pane.selection.selected.insert(
                ("200".to_owned(), "off-page".to_owned()),
                "uploaded".to_owned(),
            );
            cx.notify();
        });
        cx.run_until_parked();
        #[cfg(debug_assertions)]
        {
            assert!(cx.debug_bounds("photos-all-pages").is_some());
            let label = if kind == PhotoActionKind::Archive {
                "Review Archive"
            } else {
                "Review Trash"
            };
            for status in ["pending", "trashed", "uploaded"] {
                pane.update(cx, |pane, cx| {
                    let items = &mut pane.page.as_mut().unwrap().items;
                    items[0].status = status.to_owned();
                    pane.selection.update_statuses(items);
                    cx.notify();
                });
                cx.run_until_parked();
                let button = cx.debug_bounds(label).unwrap();
                cx.simulate_click(button.center(), gpui::Modifiers::default());
                cx.run_until_parked();
                pane.read_with(cx, |pane, _| {
                    assert_eq!(
                        pane.cleanup_review.as_ref().map(|r| r.kind),
                        (status == "uploaded").then_some(kind),
                        "{label} with {status}"
                    );
                });
            }
        }
        #[cfg(not(debug_assertions))]
        cx.update(|window, app| {
            pane.update(app, |pane, cx| pane.request_action(kind, window, cx));
        });
        cx.run_until_parked();
        pane.read_with(cx, |pane, _| {
            let review = pane.cleanup_review.as_ref().unwrap();
            assert_eq!(review.hidden, 1);
            let preview = review.result.as_ref().unwrap().as_ref().unwrap();
            assert_eq!(preview.actionable_count(), 1);
            assert_eq!(preview.items()[0].pid.as_deref(), Some("current-page"));
        });
        cx.simulate_keystrokes("escape");
        pane.read_with(cx, |pane, _| {
            assert!(pane.cleanup_review.is_none());
            assert!(!pane.busy);
            assert_eq!(pane.selection.selected.len(), 2);
        });
        assert_eq!(w2g_db::db_version_token(&db_path), version);
    }
}

#[cfg(debug_assertions)]
pub(crate) fn seed_cleanup_pages(
    path: &std::path::Path,
    per_page: i64,
) -> Result<Vec<PhotoKey>, Box<dyn std::error::Error>> {
    use w2g_core::config_profiles::AlbumEntry;
    use w2g_core::models::PhotoStatus;
    use w2g_db::records::{PhotoRecord, PostRecord};

    let db = w2g_db::SyncDatabase::open(path)?;
    db.albums
        .upsert_album_entry(None, AlbumEntry::new("Album A", vec!["100".to_owned()]))?;
    db.albums.set_album_id("Album A", "saved-fixture")?;
    let photos: Vec<_> = (0..=per_page)
        .map(|n| {
            let mut photo = PhotoRecord::new(format!("fixture-{n}"), "post", PhotoStatus::Uploaded);
            photo.dedup_key = Some(format!("dedup-{n}"));
            photo.media_key = Some(format!("media-{n}"));
            photo
        })
        .collect();
    db.photos.record_batch_sync(
        "100",
        1,
        &["post"],
        &photos,
        Some("Album A"),
        &[PostRecord::new("post")],
    )?;
    Ok(photos
        .into_iter()
        .map(|photo| ("100".to_owned(), photo.pid))
        .collect())
}

#[cfg(debug_assertions)]
fn click_cleanup_control(
    cx: &mut gpui::VisualTestContext,
    selector: &'static str,
) -> Result<(), String> {
    let bounds = cx
        .debug_bounds(selector)
        .ok_or_else(|| format!("missing {selector}"))?;
    cx.simulate_click(bounds.center(), gpui::Modifiers::default());
    cx.run_until_parked();
    Ok(())
}

#[cfg(debug_assertions)]
#[gpui::test]
fn cleanup_review_requires_a_selected_uploaded_photo_on_this_page(cx: &mut TestAppContext) {
    use gpui::{px, size};
    use w2g_studio_core::{
        preferences::{Language, Style},
        theme,
    };

    let temp = tempfile::tempdir().expect("create an isolated Studio home");
    let db_path = temp.path().join("state.sqlite3");
    drop(w2g_db::SyncDatabase::open(&db_path).expect("create empty fixture database"));
    let runtime = offline_runtime(DesktopRuntime::with_credential_store(
        temp.path().to_path_buf(),
        temp.path().join("config.toml"),
        db_path.clone(),
        Arc::new(w2g_core::credentials::MemoryCredentialStore::default()),
        Arc::new(|| {}),
        Arc::new(|| {}),
    ));
    cx.update(gpui_component::init);
    let (pane, cx) = mount_photos(cx, |window, cx| PhotosPane::new(runtime, window, cx))
        .expect("mount Photos in Kit Root");
    cx.simulate_resize(size(px(1440.), px(900.)));
    cx.update(|window, cx| {
        let mut style = Style::current(cx);
        style.language = Language::En;
        theme::update(cx, style, window.appearance());
    });
    cx.run_until_parked();
    let per_page = pane.read_with(cx, |pane, _| pane.filters.per_page);
    let keys = seed_cleanup_pages(&db_path, per_page).expect("seed both fixture pages");
    let version = w2g_db::db_version_token(&db_path);
    pane.update_in(cx, |pane, window, cx| {
        // Suppress CDN fetches on both pages, including the prefetched page.
        for key in keys {
            pane.thumbnails
                .insert(key, Err("offline fixture".to_owned()));
        }
        pane.refresh(window, cx);
    });
    cx.run_until_parked();

    let previous = pane.read_with(cx, |pane, _| {
        let snapshot = pane.page.as_ref().expect("read the first fixture page");
        assert_eq!((snapshot.page, snapshot.pages), (1, 2));
        photo_key(&snapshot.items[0])
    });
    click_cleanup_control(cx, "photos-select-0").expect("select a photo on the first page");
    cx.update(|window, app| pane.update(app, |pane, cx| pane.focus.focus(window, cx)));
    cx.run_until_parked();
    cx.simulate_keystrokes("ctrl-right");
    cx.run_until_parked();

    let (current, review_id) = pane.read_with(cx, |pane, _| {
        let snapshot = pane.page.as_ref().expect("read the second fixture page");
        assert_eq!((snapshot.page, snapshot.items.len()), (2, 1));
        assert_eq!(pane.selection.selected.len(), 1);
        assert!(pane.selection.selected.contains_key(&previous));
        (photo_key(&snapshot.items[0]), pane.cleanup_id)
    });
    assert_ne!(current, previous);

    let actions = [
        (PhotoActionKind::Archive, "Review Archive"),
        (PhotoActionKind::Trash, "Review Trash"),
    ];
    for (_, label) in actions {
        click_cleanup_control(cx, label).expect("click the disabled review control");
        pane.read_with(cx, |pane, _| {
            assert_eq!(
                pane.cleanup_id, review_id,
                "{label} must not start a review"
            );
            assert!(pane.cleanup_review.is_none() && !pane.busy);
        });
    }
    assert_eq!(w2g_db::db_version_token(&db_path), version);

    click_cleanup_control(cx, "photos-select-0").expect("select the photo on the second page");
    let selected = pane.read_with(cx, |pane, _| pane.selection.selected.clone());
    assert_eq!(selected.len(), 2);
    assert!(selected.contains_key(&previous) && selected.contains_key(&current));

    for (kind, label) in actions {
        click_cleanup_control(cx, label).expect("open the selected-photo review");
        pane.read_with(cx, |pane, _| {
            let review = pane.cleanup_review.as_ref().expect("open the review");
            assert_eq!(review.kind, kind);
            assert_eq!(review.hidden, 1);
            let preview = review.result.as_ref().unwrap().as_ref().unwrap();
            assert_eq!(preview.actionable_count(), 1);
            assert_eq!(preview.items().len(), 1);
            let item = &preview.items()[0];
            assert_eq!(item.uid.as_deref(), Some(current.0.as_str()));
            assert_eq!(item.pid.as_deref(), Some(current.1.as_str()));
        });
        click_cleanup_control(cx, "cleanup-cancel").expect("cancel the review");
        pane.read_with(cx, |pane, _| {
            assert!(pane.cleanup_review.is_none() && !pane.busy);
            assert_eq!(pane.selection.selected, selected);
        });
        assert_eq!(w2g_db::db_version_token(&db_path), version);
    }
}

#[cfg(debug_assertions)]
#[gpui::test]
fn cleanup_review_counts_shared_remote_items_and_blocks_hidden_aliases(cx: &mut TestAppContext) {
    use gpui::{px, size};
    use w2g_studio_core::{
        locale,
        preferences::{Language, Style},
        theme,
    };

    let _locale = locale::lock_component_locale_for_test();
    let temp = tempfile::tempdir().expect("create an isolated Studio home");
    let db_path = temp.path().join("state.sqlite3");
    let keys = seed_cleanup_aliases(&db_path).expect("seed two owners of one remote photo");
    let version = w2g_db::db_version_token(&db_path);
    let runtime = offline_runtime(DesktopRuntime::with_credential_store(
        temp.path().to_path_buf(),
        temp.path().join("config.toml"),
        db_path.clone(),
        Arc::new(w2g_core::credentials::MemoryCredentialStore::default()),
        Arc::new(|| {}),
        Arc::new(|| {}),
    ));
    cx.update(gpui_component::init);
    let (pane, cx) = mount_photos(cx, |window, cx| {
        let mut pane = PhotosPane::new(runtime, window, cx);
        for key in &keys {
            pane.thumbnails
                .insert(key.clone(), Err("offline fixture thumbnail".to_owned()));
        }
        pane
    })
    .expect("mount Photos in Kit Root");
    cx.simulate_resize(size(px(1440.), px(900.)));
    cx.simulate_accessibility_activation();
    cx.update(|window, cx| {
        let mut style = Style::current(cx);
        style.language = Language::En;
        theme::update(cx, style, window.appearance());
    });
    cx.run_until_parked();

    click_cleanup_control(cx, "photos-select-0").expect("select the first tracked entry");
    click_cleanup_control(cx, "photos-select-1").expect("select the second tracked entry");
    let selection = pane.read_with(cx, |pane, _| pane.selection.selected.clone());
    assert_eq!(selection.len(), 2);
    assert!(keys.iter().all(|key| selection.contains_key(key)));

    // The hidden entry stays selected globally, but cannot authorize a shared item.
    for (choice, all_visible) in [
        ("photos-picker-choice-Album A", false),
        ("photos-picker-all", true),
    ] {
        click_cleanup_control(cx, "photos-album").expect("open the live album filter");
        click_cleanup_control(cx, choice).expect("change the visible album filter");
        pane.read_with(cx, |pane, _| {
            assert_eq!(pane.selection.selected, selection);
            assert_eq!(pane.page_items().len(), 1 + usize::from(all_visible));
            if !all_visible {
                assert_eq!(photo_key(&pane.page_items()[0]), keys[0]);
            }
        });
        for (kind, label) in [
            (PhotoActionKind::Archive, "Review Archive"),
            (PhotoActionKind::Trash, "Review Trash"),
        ] {
            click_cleanup_control(cx, label).expect("open the selected-photo review");
            pane.read_with(cx, |pane, _| {
                let review = pane.cleanup_review.as_ref().expect("review open");
                assert_eq!(review.kind, kind);
                assert_eq!(review.hidden, usize::from(!all_visible));
                let preview = review.result.as_ref().unwrap().as_ref().unwrap();
                assert_eq!(preview.actionable_count(), usize::from(all_visible));
                assert_eq!(preview.items().len(), 1 + usize::from(all_visible));
            });
            let tree = cx
                .update(|window, app| {
                    window.refresh();
                    window.draw(app).clear(app);
                    window.debug_a11y_tree_json()
                })
                .expect("capture the actual cleanup review text");
            assert_reviewed_alias_text(&tree, all_visible);
            let action = if kind == PhotoActionKind::Archive {
                "Archive photos"
            } else {
                "Move to Trash"
            };
            assert_eq!(review_action_available(&tree, action), Some(all_visible));
            if !all_visible {
                click_cleanup_control(cx, "cleanup-apply").expect("try the disabled Apply");
                pane.read_with(cx, |pane, _| {
                    assert!(pane.cleanup_review.is_some() && !pane.busy);
                });
            }
            click_cleanup_control(cx, "cleanup-cancel").expect("cancel without applying");
            pane.read_with(cx, |pane, _| {
                assert!(pane.cleanup_review.is_none() && !pane.busy);
                assert_eq!(pane.selection.selected, selection);
            });
            assert_eq!(w2g_db::db_version_token(&db_path), version);
        }
    }
}

#[cfg(debug_assertions)]
fn assert_reviewed_alias_text(tree: &str, all_visible: bool) {
    if all_visible {
        assert!(tree.contains("1 distinct Google Photos item can be changed."));
        assert!(tree.contains("Album A · 100:alias-a · Ready"));
        assert!(tree.contains("Album B · 200:alias-b · Ready"));
        assert!(!tree.contains("Excluded by filters or on other pages"));
    } else {
        assert!(tree.contains("0 distinct Google Photos items can be changed."));
        assert!(tree.contains("Excluded by filters or on other pages · 1"));
        assert!(tree.contains(
            "Album A · 100:alias-a · Shared with unselected tracked photos in: Album B."
        ));
        assert!(!tree.contains("Album B · 200:alias-b ·"));
    }
}

#[cfg(debug_assertions)]
fn review_action_available(tree: &str, label: &str) -> Option<bool> {
    let tree: serde_json::Value = serde_json::from_str(tree).ok()?;
    let mut matching = tree["nodes"]
        .as_object()?
        .values()
        .map(|node| &node["aria"])
        .filter(|aria| {
            aria["role"].as_str() == Some("Button") && aria["label"].as_str() == Some(label)
        });
    let action = matching.next()?;
    if matching.next().is_some() {
        return None;
    }
    Some(action["on_action"].as_array().is_some_and(|actions| {
        actions
            .iter()
            .any(|action| action.as_str() == Some("Click"))
    }))
}

#[cfg(debug_assertions)]
#[test]
fn cleanup_review_action_requires_unique_accessible_button() {
    use serde_json::json;

    let label = "Archive photos";
    let mut tree = json!({"nodes": {
        "00-disabled": {"aria": {"role": "Button", "label": label, "on_action": []}},
        "01-other-role": {"aria": {"role": "Text", "label": label, "on_action": ["Click"]}},
        "02-other-label": {"aria": {"role": "Button", "label": "Move to Trash", "on_action": ["Click"]}}
    }});
    assert_eq!(
        review_action_available(&tree.to_string(), label),
        Some(false)
    );
    assert_eq!(review_action_available(&tree.to_string(), "Missing"), None);

    // An enabled duplicate must not be mistaken for an unavailable action.
    tree["nodes"]["99-enabled"] =
        json!({"aria": {"role": "Button", "label": label, "on_action": ["Click"]}});
    assert_eq!(review_action_available(&tree.to_string(), label), None);
    tree["nodes"]
        .as_object_mut()
        .expect("node map")
        .remove("00-disabled");
    assert_eq!(
        review_action_available(&tree.to_string(), label),
        Some(true)
    );
}

#[cfg(debug_assertions)]
fn seed_cleanup_aliases(path: &std::path::Path) -> Result<[PhotoKey; 2], w2g_db::DbError> {
    use w2g_core::config_profiles::AlbumEntry;
    use w2g_core::models::PhotoStatus;
    use w2g_db::records::{PhotoRecord, PostRecord};

    let db = w2g_db::SyncDatabase::open(path)?;
    let entries = [("100", "alias-a", "Album A"), ("200", "alias-b", "Album B")];
    for (uid, pid, album) in entries {
        db.albums
            .upsert_album_entry(None, AlbumEntry::new(album, vec![uid.to_owned()]))?;
        db.albums.set_album_id(album, &format!("saved-{uid}"))?;
        let mut photo = PhotoRecord::new(pid, pid, PhotoStatus::Uploaded);
        photo.taken_ts = Some(1_700_000_000.);
        photo.dedup_key = Some("shared-dedup-fixture".to_owned());
        photo.media_key = Some("shared-media-fixture".to_owned());
        db.photos.record_batch_sync(
            uid,
            1,
            &[pid],
            &[photo],
            Some(album),
            &[PostRecord::new(pid)],
        )?;
    }
    Ok(entries.map(|(uid, pid, _)| (uid.to_owned(), pid.to_owned())))
}

pub(crate) fn make_cleanup_fixture(
    path: &std::path::Path,
) -> Result<PhotoItem, Box<dyn std::error::Error>> {
    make_cleanup_detail_fixture(path).map(|detail| detail.item)
}

fn make_cleanup_detail_fixture(
    path: &std::path::Path,
) -> Result<PhotoDetail, Box<dyn std::error::Error>> {
    use w2g_core::config_profiles::AlbumEntry;
    use w2g_core::models::PhotoStatus;
    use w2g_db::records::{PhotoRecord, PostRecord};

    let db = w2g_db::SyncDatabase::open(path)?;
    db.albums
        .upsert_album_entry(None, AlbumEntry::new("Album A", vec!["100".to_owned()]))?;
    db.albums.set_album_id("Album A", "saved-fixture")?;
    let mut photo = PhotoRecord::new("current-page", "post", PhotoStatus::Uploaded);
    photo.dedup_key = Some("dedup-fixture".to_owned());
    photo.media_key = Some("media-fixture".to_owned());
    db.photos.record_batch_sync(
        "100",
        1,
        &["post"],
        &[photo],
        Some("Album A"),
        &[PostRecord::new("post")],
    )?;
    // This fixture is installed directly as a loaded page to avoid fetching thumbnails.
    let detail = w2g_db::ReadOnlyDb::open(path)?
        .query_photo_detail("100", "current-page")?
        .ok_or("missing current-page fixture photo")?;
    Ok(detail)
}

fn photo_text_values(
    cx: &mut gpui::VisualTestContext,
    language: w2g_studio_core::preferences::Language,
    preview_heading: Option<&str>,
) -> Result<Vec<String>, Box<dyn std::error::Error>> {
    use w2g_studio_core::{preferences::Style, theme};

    let text = cx
        .update(|window, app| {
            let mut style = Style::current(app);
            style.language = language;
            theme::update(app, style, window.appearance());
            window.refresh();
            window.draw(app).clear(app);
            window.debug_a11y_tree_json()
        })
        .ok_or("render Photos accessibility tree")?;
    let tree: serde_json::Value =
        serde_json::from_str(&text).map_err(|err| format!("parse accessibility tree: {err}"))?;
    let nodes = tree["nodes"].as_object().ok_or("accessibility node map")?;
    if let Some(heading) = preview_heading
        && !nodes
            .values()
            .any(|node| node["aria"]["role"] == "Heading" && node["aria"]["label"] == heading)
    {
        return Err(format!("missing accessible preview heading: {heading}").into());
    }
    Ok(nodes
        .values()
        .filter_map(|node| node["aria"]["value"].as_str().map(str::to_owned))
        .collect())
}

fn localized_photo_detail(
    path: &std::path::Path,
) -> Result<PhotoDetail, Box<dyn std::error::Error>> {
    let mut detail = make_cleanup_detail_fixture(path)?;
    "shared-pid".clone_into(&mut detail.item.pid);
    detail.item.filename = Some("synthetic-preview.jpg".to_owned());
    detail.item.album_name = Some("Album Alpha".to_owned());
    "no_face".clone_into(&mut detail.item.status);
    detail.screen_name = None;
    "applied".clone_into(&mut detail.item.caption_status);
    detail.caption_attempts = 1;
    Ok(detail)
}

fn assert_localized_tile_text(values: &[String], known: &str) {
    assert!(
        values.iter().any(|value| value == "Album Alpha"),
        "{values:?}"
    );
    assert!(
        values.iter().any(|value| value == "Album Beta"),
        "{values:?}"
    );
    assert!(
        values.iter().any(|value| value.starts_with(known)),
        "{values:?}"
    );
    assert!(
        values
            .iter()
            .any(|value| value.starts_with("future status · ")),
        "{values:?}"
    );
    assert!(
        !values.iter().any(|value| value.starts_with("no face · ")),
        "{values:?}"
    );
}

#[gpui::test]
fn photos_tiles_and_loupe_localize_status_without_changing_photo_keys(cx: &mut TestAppContext) {
    use gpui::{px, size};
    use image::{Frame, Rgba, RgbaImage};
    use w2g_studio_core::{locale, preferences::Language};

    // These are user/provider values, not templates: interpolation must not rescan them.
    const ALBUM_CANARY: &str = "Đặng %{detail} {}";
    const PROVIDER_CANARY: &str = "sample %{album}";

    let temp = tempfile::tempdir().expect("create an isolated Studio home");
    let db_path = temp.path().join("empty.sqlite3");
    drop(w2g_db::SyncDatabase::open(&db_path).expect("create empty db"));
    let detail = localized_photo_detail(&temp.path().join("fixture.sqlite3"))
        .expect("seed an offline photo");
    let runtime = offline_runtime(DesktopRuntime::with_credential_store(
        temp.path().to_path_buf(),
        temp.path().join("config.toml"),
        db_path,
        Arc::new(w2g_core::credentials::MemoryCredentialStore::default()),
        Arc::new(|| {}),
        Arc::new(|| {}),
    ));
    let _locale = locale::lock_component_locale_for_test();
    cx.update(gpui_component::init);
    let (pane, cx) = mount_photos(cx, |window, cx| PhotosPane::new(runtime, window, cx))
        .expect("mount Photos in Kit Root");
    cx.simulate_resize(size(px(1440.), px(900.)));
    cx.simulate_accessibility_activation();
    cx.run_until_parked();

    pane.update(cx, |pane, cx| {
        let first = detail.item.clone();
        let mut second = first.clone();
        second.uid = "200".to_owned();
        second.album_name = Some("Album Beta".to_owned());
        second.status = "future_status".to_owned();
        for item in [&first, &second] {
            let image = RgbaImage::from_pixel(32, 32, Rgba([60, 90, 130, 255]));
            pane.thumbnails.insert(
                photo_key(item),
                Ok(Arc::new(RenderImage::new([Frame::new(image)]))),
            );
        }
        pane.page = Some(PhotosPage {
            items: vec![first, second],
            total: 2,
            page: 1,
            per_page: pane.filters.per_page,
            pages: 1,
        });
        cx.notify();
    });
    cx.run_until_parked();

    let languages = [
        (Language::En, "No face · "),
        (Language::Vi, "Không thấy khuôn mặt · "),
    ];
    for (language, known) in languages {
        let values = photo_text_values(cx, language, None).expect("read rendered Photos tile text");
        assert_localized_tile_text(&values, known);
    }

    // Render the loaded Loupe without starting a network preview.
    cx.update(|window, app| {
        pane.update(app, |pane, cx| {
            pane.loupe.target = Some(photo_key(&detail.item));
            pane.loupe.detail = Some(detail);
            pane.open_loupe_dialog(window, cx);
            // One completed asynchronous result, painted in both locales.
            pane.loupe.cover_result = Some(CoverPickResult::ApplyFailed {
                album: ALBUM_CANARY.to_owned(),
                detail: PROVIDER_CANARY.to_owned(),
            });
            cx.notify();
        });
    });
    for (language, known) in languages {
        let values = photo_text_values(cx, language, Some("synthetic-preview.jpg"))
            .expect("read rendered Loupe text");
        let expected = format!("{known}Album Alpha · 100");
        assert!(values.contains(&expected), "{values:?}");
        let (cover, label, caption) = if language == Language::Vi {
            (
                format!(
                    "Đã chọn ảnh bìa cho {ALBUM_CANARY}; không thể bắt đầu áp dụng: {PROVIDER_CANARY}"
                ),
                "Chú thích",
                "Đã áp dụng (1 lần thử)",
            )
        } else {
            (
                format!(
                    "Cover picked for {ALBUM_CANARY}; apply could not start: {PROVIDER_CANARY}"
                ),
                "Caption",
                "Applied (1 attempt)",
            )
        };
        assert!(values.contains(&cover), "{values:?}");
        assert!(values.iter().any(|value| value == label), "{values:?}");
        assert!(values.iter().any(|value| value == caption), "{values:?}");
    }

    pane.read_with(cx, |pane, _| {
        let items = pane.page_items();
        assert_eq!(
            (items[0].status.as_str(), items[1].status.as_str()),
            ("no_face", "future_status")
        );
    });
}

#[gpui::test]
fn thumbnail_cache_evicts_off_page_entries_at_the_limit(cx: &mut TestAppContext) {
    let temp = tempfile::tempdir().expect("create an isolated Studio home");
    let runtime = offline_runtime(DesktopRuntime::with_credential_store(
        temp.path().to_path_buf(),
        temp.path().join("config.toml"),
        temp.path().join("state.sqlite3"),
        Arc::new(w2g_core::credentials::MemoryCredentialStore::default()),
        Arc::new(|| {}),
        Arc::new(|| {}),
    ));
    cx.update(gpui_component::init);
    let (pane, cx) = mount_photos(cx, |window, cx| PhotosPane::new(runtime, window, cx))
        .expect("mount Photos in Kit Root");
    cx.run_until_parked();
    pane.update(cx, |pane, cx| {
        assert!(pane.page_items().is_empty());
        for n in 0..MAX_THUMB_CACHE - 1 {
            pane.thumbnails.insert(
                ("fixture-uid".to_owned(), n.to_string()),
                Err("fixture".to_owned()),
            );
        }
        pane.prepare_thumbnails(cx);
        assert_eq!(pane.thumbnails.len(), MAX_THUMB_CACHE - 1);
        pane.thumbnails.insert(
            ("fixture-uid".to_owned(), "at-limit".to_owned()),
            Err("fixture".to_owned()),
        );
        pane.prepare_thumbnails(cx);
        assert!(pane.thumbnails.is_empty());
        assert!(pane.queue.is_empty());
        assert!(pane.fetching.is_empty());
    });
}

#[gpui::test]
fn pressing_enter_in_note_search_submits_immediately_without_debounce(cx: &mut TestAppContext) {
    use gpui::Focusable as _;

    let temp = tempfile::tempdir().expect("create an isolated Studio home");
    let runtime = offline_runtime(DesktopRuntime::with_credential_store(
        temp.path().to_path_buf(),
        temp.path().join("config.toml"),
        temp.path().join("state.sqlite3"),
        Arc::new(w2g_core::credentials::MemoryCredentialStore::default()),
        Arc::new(|| {}),
        Arc::new(|| {}),
    ));
    cx.update(gpui_component::init);
    let (pane, cx) = mount_photos(cx, |window, cx| PhotosPane::new(runtime, window, cx))
        .expect("mount Photos in Kit Root");
    cx.run_until_parked();
    let initial_query_id = pane.read_with(cx, |pane, _| pane.query_id);
    cx.update(|window, app| {
        pane.read(app)
            .note
            .read(app)
            .focus_handle(app)
            .focus(window, app);
    });
    cx.simulate_input("urgent");
    pane.read_with(cx, |pane, _| {
        assert!(
            pane.filters.note.is_empty(),
            "debounce must hold the note filter before Enter"
        );
        assert_eq!(pane.query_id, initial_query_id);
    });
    cx.simulate_keystrokes("enter");
    pane.read_with(cx, |pane, _| {
        assert_eq!(pane.filters.note, "urgent");
        assert!(pane.query_id > initial_query_id);
    });
    cx.run_until_parked();
}
