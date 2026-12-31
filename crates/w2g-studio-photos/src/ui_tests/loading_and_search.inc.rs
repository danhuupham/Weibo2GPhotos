use std::sync::atomic::{AtomicUsize, Ordering};

struct SyntheticThumbs {
    requests: AtomicUsize,
    previews: std::sync::Mutex<Vec<String>>,
    png: Vec<u8>,
}

impl w2g_desktop::dashboard_cache::CdnFetcher for SyntheticThumbs {
    fn fetch_bytes(&self, url: &str) -> Result<Vec<u8>, w2g_core::net::sina_cdn::CdnError> {
        self.requests.fetch_add(1, Ordering::SeqCst);
        if let Some((_, filename)) = url.split_once("/mw1024/") {
            self.previews.lock().unwrap().push(filename.to_owned());
        }
        Ok(self.png.clone())
    }
}

fn synthetic_thumbnails(home: &tempfile::TempDir) -> (DesktopRuntime, Arc<SyntheticThumbs>) {
    let db_path = home.path().join("state.sqlite3");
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
        previews: Default::default(),
        png: png.into_inner(),
    });
    runtime.fixture_cdn = Some(Arc::<SyntheticThumbs>::clone(&cdn));
    (runtime, cdn)
}

#[gpui::test]
fn loupe_preloads_nearby_images_across_pages_and_evicts_old_previews(cx: &mut TestAppContext) {
    let home = tempfile::tempdir().unwrap();
    seed_cleanup_pages(&home.path().join("state.sqlite3"), 47).unwrap();
    let (runtime, cdn) = synthetic_thumbnails(&home);
    cx.update(|app| {
        gpui_component::init(app);
        app.set_reduce_motion(true);
    });
    let (pane, cx) = mount_photos(cx, |window, cx| PhotosPane::new(runtime, window, cx)).unwrap();
    cx.simulate_resize(gpui::size(gpui::px(1600.), gpui::px(900.)));
    cx.run_until_parked();
    assert_eq!(pane.read_with(cx, |pane, _| pane.previews.cached_len()), 0);
    // Both gallery and Loupe now fetch mw1024. Count Loupe reads after the wall settles.
    cdn.previews.lock().unwrap().clear();
    let expected = pane.update_in(cx, |pane, window, cx| {
        let items = pane.page_items();
        let last = items.len() - 1;
        let (uid, pid) = photo_key(&items[last]);
        let [((_, next), _), ((_, second), _), ..] = pane.previews.next_row.as_slice() else {
            panic!("gallery did not prepare the next page");
        };
        let expected = [&pid, next, &items[last - 1].pid, second].map(|id| format!("{id}.jpg"));
        pane.open_photo(uid, pid, window, cx);
        expected
    });
    cx.run_until_parked();
    assert_eq!(*cdn.previews.lock().unwrap(), expected);
    let first = pane.read_with(cx, |pane, _| {
        Arc::downgrade(pane.loupe.preview.as_ref().unwrap().as_ref().unwrap())
    });
    cx.simulate_keystrokes("right");
    pane.read_with(cx, |pane, _| {
        assert_eq!(pane.filters.page, 2);
        assert!(matches!(pane.loupe.preview, Some(Ok(_))));
    });
    assert_eq!(
        pane.read_with(cx, |pane, _| pane.previews.cached_len()),
        5,
        "only one new neighbor"
    );
    for _ in 0..crate::previews::MAX_PREVIEWS {
        cx.simulate_keystrokes("right");
    }
    assert!(
        first.upgrade().is_none(),
        "the oldest decoded preview was evicted"
    );
    cx.simulate_keystrokes("escape");
    assert!(!pane.read_with(cx, |pane, _| pane.loupe_is_open()));
}

#[gpui::test]
fn loupe_shows_the_completed_preview_when_a_page_turn_fails(cx: &mut TestAppContext) {
    let home = tempfile::tempdir().unwrap();
    seed_cleanup_pages(&home.path().join("state.sqlite3"), 24).unwrap();
    let (runtime, cdn) = synthetic_thumbnails(&home);
    cx.update(|app| {
        gpui_component::init(app);
        app.set_reduce_motion(true);
    });
    let (pane, cx) = mount_photos(cx, |window, cx| PhotosPane::new(runtime, window, cx)).unwrap();
    cx.simulate_resize(gpui::size(gpui::px(860.), gpui::px(760.)));
    cx.run_until_parked();
    cdn.previews.lock().unwrap().clear();
    let (release_preview, preview_gate) = async_channel::bounded(1);
    let (fail_page, page_gate) = async_channel::bounded(1);
    let current = pane.update_in(cx, |pane, window, cx| {
        let key = photo_key(pane.page_items().last().unwrap());
        pane.previews.fetch_gate = Some(preview_gate);
        pane.page_gate = Some(page_gate);
        pane.open_photo(key.0.clone(), key.1.clone(), window, cx);
        key
    });
    cx.run_until_parked();
    assert!(cx.debug_bounds(LOUPE_PREVIEW_LOADING_SELECTOR).is_some());
    cx.simulate_keystrokes("right");

    // Finish the old photo while the destination page is still pending.
    release_preview.try_send(()).unwrap();
    cx.run_until_parked();
    pane.read_with(cx, |pane, _| {
        assert!(pane.loading && pane.loupe.pending_offset.is_some());
        assert_eq!(pane.loupe.target.as_ref(), Some(&current));
    });
    assert_eq!(
        *cdn.previews.lock().unwrap(),
        [format!("{}.jpg", current.1)]
    );
    drop(fail_page);
    cx.run_until_parked();
    pane.read_with(cx, |pane, _| {
        assert_eq!(pane.error.as_deref(), Some("Fixture page read failed"));
        assert!(!pane.loading && pane.page.is_none() && pane.loupe.pending_offset.is_none());
        assert_eq!(pane.loupe.target.as_ref(), Some(&current));
        assert!(pane.has_loupe_detail(&current.0, &current.1));
        assert!(matches!(pane.loupe.preview, Some(Ok(_))));
    });
    assert!(cx.debug_bounds(LOUPE_PREVIEW_LOADING_SELECTOR).is_none());
    assert!(cx.debug_bounds(LOUPE_IMAGE_SELECTOR).is_some());
    assert_eq!(cdn.previews.lock().unwrap().len(), 1);
}

#[gpui::test]
fn thumbnail_workers_pause_after_leaving_photos_and_resume_on_return(cx: &mut TestAppContext) {
    let home = tempfile::tempdir().expect("synthetic cache home");
    drop(w2g_db::SyncDatabase::open(home.path().join("state.sqlite3")).unwrap());
    let (runtime, cdn) = synthetic_thumbnails(&home);
    let item = make_cleanup_detail_fixture(&home.path().join("fixture.sqlite3"))
        .unwrap()
        .item;
    cx.update(gpui_component::init);
    let (pane, cx) =
        mount_photos(cx, |window, cx| PhotosPane::new(runtime, window, cx)).expect("mount Photos");
    cx.simulate_resize(gpui::size(gpui::px(1600.), gpui::px(900.)));
    cx.run_until_parked();
    let evicted = pane.update_in(cx, |pane, window, cx| {
        let items = (0..12)
            .map(|i| {
                let mut item = item.clone();
                item.pid = format!("sample-{i}");
                item.ext = ".png".to_owned();
                item
            })
            .collect();
        assert!(pane.filters.per_page >= 12);
        pane.page = Some(PhotosPage {
            items,
            total: 12,
            page: 1,
            per_page: pane.filters.per_page,
            pages: 1,
        });
        pane.prepare_thumbnails(cx);
        assert_eq!(pane.fetching.len(), THUMB_WORKERS);
        // Simulate replacing a previously requested photo before its result arrives.
        // Only the remaining photos in the retained window should occupy the cache.
        let page = pane.page.as_mut().unwrap();
        let evicted = photo_key(&page.items.remove(0));
        page.total -= 1;
        assert!(pane.fetching.contains(&evicted));
        pane.leave_workspace(window, cx);
        evicted
    });
    cx.run_until_parked();
    let retained = |cx: &mut gpui::VisualTestContext| {
        pane.read_with(cx, |pane, _| {
            assert!(!pane.thumbnails.contains_key(&evicted));
            pane.thumbnails
                .values()
                .filter_map(|image| image.as_ref().ok()?.as_bytes(0))
                .map(<[u8]>::len)
                .sum::<usize>()
        })
    };
    let bytes_per_thumb = 360 * 360 * 4;
    assert_eq!(
        (cdn.requests.load(Ordering::SeqCst), retained(cx)),
        (THUMB_WORKERS, (THUMB_WORKERS - 1) * bytes_per_thumb),
        "only already-dispatched, still-retained photos may populate the cache while hidden"
    );
    pane.update(cx, PhotosPane::enter_workspace);
    cx.run_until_parked();
    assert_eq!(
        (cdn.requests.load(Ordering::SeqCst), retained(cx)),
        (12, 11 * bytes_per_thumb),
        "returning resumes queued work, without retaining the evicted image"
    );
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
    let labels = [read_label("photos-state")?, read_label("photos-summary")?];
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
        ["No photos match these filters", "Total photos: 0"].map(str::to_owned),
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
