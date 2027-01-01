use std::sync::atomic::{AtomicUsize, Ordering};

struct SyntheticThumbs {
    requests: AtomicUsize,
    previews: std::sync::Mutex<Vec<String>>,
    png: Vec<u8>,
    deny_gallery: std::sync::atomic::AtomicBool,
    fail_previews: std::sync::Mutex<HashSet<String>>,
    oversized: std::sync::Mutex<Option<String>>,
}

impl w2g_desktop::dashboard_cache::CdnFetcher for SyntheticThumbs {
    fn fetch_selected_preview(
        &self,
        url: &str,
    ) -> Result<Vec<u8>, w2g_core::net::sina_cdn::CdnError> {
        self.fetch(url, true)
    }

    fn fetch_bytes(&self, url: &str) -> Result<Vec<u8>, w2g_core::net::sina_cdn::CdnError> {
        self.fetch(url, false)
    }
}

impl SyntheticThumbs {
    fn fetch(
        &self,
        url: &str,
        selected: bool,
    ) -> Result<Vec<u8>, w2g_core::net::sina_cdn::CdnError> {
        self.requests.fetch_add(1, Ordering::SeqCst);
        if url.contains("/mw690/") && self.deny_gallery.load(Ordering::SeqCst) {
            return Err(w2g_core::net::sina_cdn::CdnError::Http(429));
        }
        if let Some((_, filename)) = url
            .split_once("/mw2000/")
            .or_else(|| url.split_once("/mw1024/"))
        {
            self.previews.lock().unwrap().push(filename.to_owned());
            if !selected && self.oversized.lock().unwrap().as_deref() == Some(filename) {
                return Err(w2g_core::net::sina_cdn::CdnError::Oversized(
                    "fixture".into(),
                ));
            }
            if self.fail_previews.lock().unwrap().contains(filename) {
                return Err(w2g_core::net::sina_cdn::CdnError::Http(429));
            }
        }
        Ok(self.png.clone())
    }
}

fn synthetic_thumbnails(home: &tempfile::TempDir) -> (DesktopRuntime, Arc<SyntheticThumbs>) {
    synthetic_thumbnails_at(home, 360, 360)
}

fn synthetic_thumbnails_at(
    home: &tempfile::TempDir,
    width: u32,
    height: u32,
) -> (DesktopRuntime, Arc<SyntheticThumbs>) {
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
    image::RgbaImage::from_pixel(width, height, image::Rgba([72, 81, 90, 255]))
        .write_to(&mut png, image::ImageFormat::Png)
        .unwrap();
    let cdn = Arc::new(SyntheticThumbs {
        requests: AtomicUsize::new(0),
        previews: Default::default(),
        png: png.into_inner(),
        deny_gallery: Default::default(),
        fail_previews: Default::default(),
        oversized: Default::default(),
    });
    runtime.fixture_cdn = Some(Arc::<SyntheticThumbs>::clone(&cdn));
    (runtime, cdn)
}

#[gpui::test]
fn gallery_and_loupe_keep_the_stored_width_suffix_for_photo_identity(cx: &mut TestAppContext) {
    use w2g_db::records::{PhotoRecord, PostRecord};

    let home = tempfile::tempdir().unwrap();
    let db = w2g_db::SyncDatabase::open(home.path().join("state.sqlite3")).unwrap();
    let pid = "0123abcdg7Synthetic01&690";
    let photo = PhotoRecord::new(pid, "post", w2g_core::models::PhotoStatus::Uploaded);
    db.photos
        .record_batch_sync(
            "100",
            1,
            &["post"],
            &[photo],
            None,
            &[PostRecord::new("post")],
        )
        .unwrap();
    db.close();
    let (runtime, _) = synthetic_thumbnails(&home);
    cx.update(|app| {
        gpui_component::init(app);
        app.set_reduce_motion(true);
    });
    let (pane, cx) = mount_photos(cx, |window, cx| PhotosPane::new(runtime, window, cx)).unwrap();
    cx.run_until_parked();
    click_cleanup_control(cx, "photos-media-0").unwrap();
    pane.read_with(cx, |pane, _| {
        assert_eq!(pane.loupe.detail.as_ref().unwrap().item.pid, pid);
        assert!(pane.loupe_thumbnail().is_some());
        assert!(matches!(pane.loupe.preview, Some(Ok(_))));
    });
    assert!(cx.debug_bounds(LOUPE_IMAGE_SELECTOR).is_some());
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
    assert!(
        cdn.previews.lock().unwrap().is_empty(),
        "the wall does not load mw2000"
    );
    let expected = pane.update_in(cx, |pane, window, cx| {
        let items = pane.page_items();
        let last = items.len() - 1;
        let (uid, pid) = photo_key(&items[last]);
        let [((_, next), _, _), ((_, second), _, _), ..] = pane.previews.next_row.as_slice() else {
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
        assert!(!pane.loading && pane.page.is_some() && pane.loupe.pending_offset.is_none());
        assert!(pane.error.is_none());
        assert_eq!(pane.loupe.target.as_ref(), Some(&current));
        assert!(pane.has_loupe_detail(&current.0, &current.1));
        assert!(matches!(pane.loupe.preview, Some(Ok(_))));
    });
    assert!(cx.debug_bounds(LOUPE_PREVIEW_LOADING_SELECTOR).is_none());
    assert!(cx.debug_bounds(LOUPE_IMAGE_SELECTOR).is_some());
    assert_eq!(
        cdn.previews
            .lock()
            .unwrap()
            .iter()
            .filter(|pid| pid.as_str() == format!("{}.jpg", current.1))
            .count(),
        1
    );
    cx.simulate_keystrokes("right");
    cx.run_until_parked();
    pane.read_with(cx, |pane, _| {
        assert!(!pane.loading && pane.loupe.pending_offset.is_none());
        assert_ne!(pane.loupe.target.as_ref(), Some(&current));
    });
}

#[gpui::test]
fn oversized_prefetch_waits_for_selection_before_using_the_larger_budget(cx: &mut TestAppContext) {
    let home = tempfile::tempdir().unwrap();
    seed_cleanup_pages(&home.path().join("state.sqlite3"), 8).unwrap();
    let (runtime, cdn) = synthetic_thumbnails(&home);
    cx.update(gpui_component::init);
    let (pane, cx) = mount_photos(cx, |window, cx| PhotosPane::new(runtime, window, cx)).unwrap();
    cx.run_until_parked();
    let next = pane.update_in(cx, |pane, window, cx| {
        let first = photo_key(&pane.page_items()[0]);
        let next = photo_key(&pane.page_items()[1]);
        *cdn.oversized.lock().unwrap() = Some(format!("{}.jpg", next.1));
        pane.open_photo(first.0, first.1, window, cx);
        next
    });
    cx.run_until_parked();
    let filename = format!("{}.jpg", next.1);
    let requests = || {
        cdn.previews
            .lock()
            .unwrap()
            .iter()
            .filter(|p| **p == filename)
            .count()
    };
    assert_eq!(requests(), 1);
    // A → C → A rebuilds the nearby queue twice without selecting B.
    for index in [2, 0] {
        pane.update_in(cx, |pane, window, cx| {
            let (uid, pid) = photo_key(&pane.page_items()[index]);
            pane.open_photo(uid, pid, window, cx);
        });
        cx.run_until_parked();
    }
    assert_eq!(requests(), 1, "do not retry a deferred neighbor");
    cx.simulate_keystrokes("right");
    cx.run_until_parked();
    pane.read_with(cx, |pane, _| {
        assert_eq!(pane.loupe.target.as_ref(), Some(&next));
        assert!(matches!(pane.loupe.preview, Some(Ok(_))));
    });
    assert_eq!(requests(), 2);
}

#[gpui::test]
fn speculative_preview_failure_is_not_retried_when_photo_becomes_selected(cx: &mut TestAppContext) {
    let home = tempfile::tempdir().unwrap();
    seed_cleanup_pages(&home.path().join("state.sqlite3"), 24).unwrap();
    let (runtime, cdn) = synthetic_thumbnails(&home);
    cx.update(|app| {
        gpui_component::init(app);
        app.set_reduce_motion(true);
    });
    let (pane, cx) = mount_photos(cx, |window, cx| PhotosPane::new(runtime, window, cx)).unwrap();
    cx.run_until_parked();
    cdn.previews.lock().unwrap().clear();
    let (first_release, first_gate) = async_channel::bounded(1);
    let (next_release, next_gate) = async_channel::bounded(1);
    let next = pane.update_in(cx, |pane, window, cx| {
        let first = photo_key(&pane.page_items()[0]);
        let next = photo_key(&pane.page_items()[1]);
        pane.previews.fetch_gate = Some(first_gate);
        pane.open_photo(first.0, first.1, window, cx);
        next
    });
    cx.run_until_parked();
    let filename = format!("{}.jpg", next.1);
    cdn.fail_previews.lock().unwrap().insert(filename.clone());
    pane.update(cx, |pane, _| pane.previews.fetch_gate = Some(next_gate));
    first_release.try_send(()).unwrap();
    cx.run_until_parked();
    cx.simulate_keystrokes("right");
    cx.run_until_parked();
    assert!(pane.read_with(cx, |pane, _| pane.has_loupe_detail(&next.0, &next.1)));
    next_release.try_send(()).unwrap();
    cx.run_until_parked();
    pane.read_with(cx, |pane, _| {
        assert!(matches!(pane.loupe.preview, Some(Err(_))));
    });
    assert_eq!(
        cdn.previews
            .lock()
            .unwrap()
            .iter()
            .filter(|p| **p == filename)
            .count(),
        1
    );
}

#[gpui::test]
fn loupe_retains_navigation_after_failed_refresh_and_retries_from_displayed_batch(
    cx: &mut TestAppContext,
) {
    let home = tempfile::tempdir().unwrap();
    seed_cleanup_pages(&home.path().join("state.sqlite3"), 36).unwrap();
    let (runtime, _) = synthetic_thumbnails(&home);
    cx.update(|app| {
        gpui_component::init(app);
        app.set_reduce_motion(true);
    });
    let (pane, cx) = mount_photos(cx, |window, cx| PhotosPane::new(runtime, window, cx)).unwrap();
    cx.simulate_resize(gpui::size(gpui::px(860.), gpui::px(760.)));
    cx.run_until_parked();
    let (current, next) = pane.update_in(cx, |pane, window, cx| {
        assert_eq!(pane.page_items().len(), 12);
        let current = photo_key(pane.page_items().last().unwrap());
        let next = pane.previews.next_row[0].0.clone();
        pane.open_photo(current.0.clone(), current.1.clone(), window, cx);
        (current, next)
    });
    cx.run_until_parked();
    let (fail, gate) = async_channel::bounded(1);
    pane.update_in(cx, |pane, window, cx| {
        pane.page_gate = Some(gate);
        pane.refresh(window, cx);
    });
    cx.run_until_parked();
    drop(fail);
    cx.run_until_parked();
    pane.read_with(cx, |pane, _| {
        assert_eq!(pane.loupe.target.as_ref(), Some(&current));
        assert_eq!(pane.page_items().len(), 12);
        assert!(matches!(
            pane.extension_failure,
            Some(crate::feed::FeedFailure::Refresh)
        ));
    });
    let retry = cx.debug_bounds("photos-loupe-retry-refresh").unwrap();
    cx.simulate_click(retry.center(), gpui::Modifiers::none());
    cx.run_until_parked();
    assert!(pane.read_with(cx, |pane, _| pane.extension_failure.is_none()));
    assert!(cx.debug_bounds("photos-loupe-retry-refresh").is_none());

    // A resize changes the requested batch size but the second read fails.
    // The displayed 12-row batch remains the source for the next absolute offset.
    let (old_release, old_gate) = async_channel::bounded(1);
    let (resized_fail, resized_gate) = async_channel::bounded(1);
    let first_query = pane.update_in(cx, |pane, window, cx| {
        pane.page_gate = Some(old_gate);
        pane.refresh(window, cx);
        pane.query_id
    });
    cx.run_until_parked();
    pane.update(cx, |pane, _| pane.page_gate = Some(resized_gate));
    cx.simulate_resize(gpui::size(gpui::px(708.), gpui::px(560.)));
    cx.run_until_parked();
    pane.read_with(cx, |pane, _| {
        assert_ne!(pane.query_id, first_query);
        assert_eq!(pane.filters.per_page, 6);
        assert_eq!(pane.page.as_ref().unwrap().per_page, 12);
    });
    drop(resized_fail);
    cx.run_until_parked();
    old_release.try_send(()).unwrap();
    cx.run_until_parked();
    pane.read_with(cx, |pane, _| {
        assert!(matches!(
            pane.extension_failure,
            Some(crate::feed::FeedFailure::Refresh)
        ));
        assert_eq!(pane.page.as_ref().unwrap().per_page, 12);
        assert_eq!(pane.loupe.target.as_ref(), Some(&current));
    });
    cx.simulate_keystrokes("right");
    cx.run_until_parked();
    pane.read_with(cx, |pane, _| {
        assert_eq!(pane.filters.page, 3);
        assert_eq!(pane.loupe.target.as_ref(), Some(&next));
        assert!(pane.has_loupe_detail(&next.0, &next.1));
        assert!(pane.extension_failure.is_none());
    });
}

#[gpui::test]
fn loupe_in_batch_step_keeps_the_retained_refresh_and_current_detail(cx: &mut TestAppContext) {
    let home = tempfile::tempdir().unwrap();
    let path = home.path().join("state.sqlite3");
    seed_cleanup_pages(&path, 36).unwrap();
    let (runtime, _) = synthetic_thumbnails(&home);
    cx.update(|app| {
        gpui_component::init(app);
        app.set_reduce_motion(true);
    });
    let (pane, cx) = mount_photos(cx, |window, cx| PhotosPane::new(runtime, window, cx)).unwrap();
    cx.simulate_resize(gpui::size(gpui::px(860.), gpui::px(760.)));
    cx.run_until_parked();
    let photos = pane.update_in(cx, |pane, window, cx| {
        let keys: Vec<_> = pane.page_items().iter().map(photo_key).collect();
        assert_eq!(keys.len(), 12);
        pane.open_photo(keys[0].0.clone(), keys[0].1.clone(), window, cx);
        keys
    });
    cx.run_until_parked();
    let db = w2g_db::SyncDatabase::open(&path).unwrap();
    let (fail, gate) = async_channel::bounded(1);
    let refresh = pane.update_in(cx, |pane, window, cx| {
        pane.page_gate = Some(gate);
        pane.refresh(window, cx);
        pane.query_id
    });
    cx.run_until_parked();
    pane.read_with(cx, |pane, _| {
        assert!(pane.loading && pane.retaining_refresh);
        assert!(pane.has_loupe_detail(&photos[0].0, &photos[0].1));
    });
    cx.simulate_keystrokes("right");
    cx.run_until_parked();
    let (preview, version, revision, reads, refreshing) = pane.read_with(cx, |pane, _| {
        assert!(pane.loading && pane.retaining_refresh);
        assert_eq!(
            pane.query_id, refresh,
            "in-batch navigation must not replace the held read"
        );
        assert_eq!(pane.loupe.target.as_ref(), Some(&photos[1]));
        assert!(pane.has_loupe_detail(&photos[1].0, &photos[1].1));
        assert_eq!(
            pane.loupe.cover_slot.as_ref().unwrap().album_id,
            "saved-fixture"
        );
        (
            pane.loupe
                .preview
                .as_ref()
                .unwrap()
                .as_ref()
                .unwrap()
                .clone(),
            pane.loupe.version,
            pane.loupe.action_revision,
            pane.loupe_reads.started,
            pane.loupe.detail_refreshing,
        )
    });
    db.albums
        .set_album_id("Album A", "replacement-after-step")
        .unwrap();
    drop(fail);
    cx.run_until_parked();
    pane.read_with(cx, |pane, _| {
        assert_eq!(pane.loupe.target.as_ref(), Some(&photos[1]));
        assert_eq!(pane.page_items().iter().map(photo_key).collect::<Vec<_>>(), photos,
            "a failed retained refresh must never discard the displayed batch after an in-batch step");
        assert!(matches!(pane.extension_failure, Some(crate::feed::FeedFailure::Refresh)));
        assert!(!pane.loading && pane.error.is_none());
        assert!(refreshing, "the newly shown detail was still awaiting the held gallery refresh");
        assert!(!pane.loupe.detail_refreshing);
        assert!(pane.has_loupe_detail(&photos[1].0, &photos[1].1));
        assert_eq!(pane.loupe.cover_slot.as_ref().unwrap().album_id, "replacement-after-step");
        assert_eq!(pane.loupe_reads.started, reads + 1);
        assert_ne!(pane.loupe.action_revision, revision);
        assert_eq!(pane.loupe.version, version);
        assert!(Arc::ptr_eq(pane.loupe.preview.as_ref().unwrap().as_ref().unwrap(), &preview));
    });
    assert!(cx.debug_bounds("photos-loupe-retry-refresh").is_some());
    cx.simulate_keystrokes("left");
    cx.run_until_parked();
    assert!(pane.read_with(cx, |pane, _| {
        pane.has_loupe_detail(&photos[0].0, &photos[0].1)
    }));
    cx.simulate_keystrokes("right");
    cx.run_until_parked();
    assert!(pane.read_with(cx, |pane, _| {
        pane.has_loupe_detail(&photos[1].0, &photos[1].1)
    }));
    let retry = cx.debug_bounds("photos-loupe-retry-refresh").unwrap();
    cx.simulate_click(retry.center(), gpui::Modifiers::none());
    cx.run_until_parked();
    pane.read_with(cx, |pane, _| {
        assert!(pane.extension_failure.is_none() && !pane.loading);
        assert!(pane.has_loupe_detail(&photos[1].0, &photos[1].1));
        assert_ne!(pane.query_id, refresh);
    });
    assert!(cx.debug_bounds("photos-loupe-retry-refresh").is_none());

    // A successful held refresh also settles the now-selected photo, not the original target.
    let (release, gate) = async_channel::bounded(1);
    pane.update_in(cx, |pane, window, cx| {
        pane.page_gate = Some(gate);
        pane.refresh(window, cx);
    });
    cx.run_until_parked();
    cx.simulate_keystrokes("right");
    cx.run_until_parked();
    pane.read_with(cx, |pane, _| {
        assert!(pane.loading && pane.retaining_refresh);
        assert!(pane.has_loupe_detail(&photos[2].0, &photos[2].1));
        assert_eq!(
            pane.loupe.cover_slot.as_ref().unwrap().album_id,
            "replacement-after-step"
        );
    });
    db.albums
        .set_album_id("Album A", "successful-after-step")
        .unwrap();
    release.try_send(()).unwrap();
    cx.run_until_parked();
    pane.read_with(cx, |pane, _| {
        assert!(!pane.loading && pane.extension_failure.is_none());
        assert!(!pane.loupe.detail_refreshing);
        assert!(pane.has_loupe_detail(&photos[2].0, &photos[2].1));
        assert_eq!(
            pane.loupe.cover_slot.as_ref().unwrap().album_id,
            "successful-after-step"
        );
    });
}

#[gpui::test]
fn loupe_pending_gallery_refresh_does_not_retain_an_unrelated_filter(cx: &mut TestAppContext) {
    let home = tempfile::tempdir().unwrap();
    seed_cleanup_pages(&home.path().join("state.sqlite3"), 36).unwrap();
    let (runtime, _) = synthetic_thumbnails(&home);
    cx.update(|app| {
        gpui_component::init(app);
        app.set_reduce_motion(true);
    });
    let (pane, cx) = mount_photos(cx, |window, cx| PhotosPane::new(runtime, window, cx)).unwrap();
    cx.run_until_parked();
    pane.update_in(cx, |pane, window, cx| {
        let (uid, pid) = photo_key(&pane.page_items()[0]);
        pane.open_photo(uid, pid, window, cx);
    });
    cx.run_until_parked();
    let (old_release, old_gate) = async_channel::bounded(1);
    let old_query = pane.update_in(cx, |pane, window, cx| {
        pane.page_gate = Some(old_gate);
        pane.refresh(window, cx);
        pane.query_id
    });
    cx.run_until_parked();
    cx.simulate_keystrokes("escape");
    cx.run_until_parked();
    let (fail, gate) = async_channel::bounded(1);
    pane.update_in(cx, |pane, window, cx| {
        assert!(!pane.loupe_is_open());
        pane.page_gate = Some(gate);
        pane.filters.note = "unrelated fixture scope".to_owned();
        pane.change_filter(window, cx);
        assert_ne!(pane.query_id, old_query);
    });
    cx.run_until_parked();
    drop(fail);
    cx.run_until_parked();
    old_release.try_send(()).unwrap();
    cx.run_until_parked();
    pane.read_with(cx, |pane, _| {
        assert!(!pane.loading && pane.page.is_none());
        assert_eq!(pane.error.as_deref(), Some("Fixture page read failed"));
        assert!(pane.extension_failure.is_none());
        assert_eq!(pane.filters.note, "unrelated fixture scope");
    });
}

#[gpui::test]
fn loupe_preserves_both_exact_rendition_failures_while_detail_is_pending(cx: &mut TestAppContext) {
    let home = tempfile::tempdir().unwrap();
    seed_cleanup_pages(&home.path().join("state.sqlite3"), 12).unwrap();
    let (runtime, cdn) = synthetic_thumbnails(&home);
    cx.update(|app| {
        gpui_component::init(app);
        app.set_reduce_motion(true);
    });
    let (pane, cx) = mount_photos(cx, |window, cx| PhotosPane::new(runtime, window, cx)).unwrap();
    cx.run_until_parked();
    cdn.previews.lock().unwrap().clear();
    let (detail_release, detail_gate) = async_channel::bounded(1);
    let (jpg_release, jpg_gate) = async_channel::bounded(1);
    let (png_release, png_gate) = async_channel::bounded(1);
    let filename = pane.update_in(cx, |pane, window, cx| {
        let photo = &pane.page_items()[0];
        let (target, ext, size) = crate::previews::preview_key(photo);
        let filename = format!("{}.jpg", target.1);
        cdn.fail_previews
            .lock()
            .unwrap()
            .extend([filename.clone(), format!("{}.png", target.1)]);
        pane.loupe_reads.gate = Some(detail_gate);
        pane.open_photo(target.0.clone(), target.1.clone(), window, cx);
        pane.previews.fetch_gate = Some(jpg_gate);
        pane.fetch_preview((target.clone(), ext, size), cx);
        pane.previews.fetch_gate = Some(png_gate);
        pane.fetch_preview((target, ".png".to_owned(), size), cx);
        filename
    });
    cx.run_until_parked();
    jpg_release.try_send(()).unwrap();
    cx.run_until_parked();
    png_release.try_send(()).unwrap();
    cx.run_until_parked();
    assert!(pane.read_with(cx, |pane, _| pane.loupe.detail.is_none()));
    assert_eq!(
        pane.read_with(cx, |pane, _| pane.previews.pending_failures.len()),
        2
    );
    detail_release.try_send(()).unwrap();
    cx.run_until_parked();
    pane.read_with(cx, |pane, _| {
        assert!(matches!(pane.loupe.preview, Some(Err(_))));
        assert!(pane.previews.pending_failures.is_empty());
    });
    assert_eq!(
        cdn.previews
            .lock()
            .unwrap()
            .iter()
            .filter(|p| p.as_str() == filename)
            .count(),
        1
    );
}

#[gpui::test]
fn loupe_keeps_old_view_when_a_successful_turn_has_no_requested_row(cx: &mut TestAppContext) {
    let home = tempfile::tempdir().unwrap();
    let path = home.path().join("state.sqlite3");
    seed_cleanup_pages(&path, 12).unwrap();
    let (runtime, _) = synthetic_thumbnails(&home);
    cx.update(|app| {
        gpui_component::init(app);
        app.set_reduce_motion(true);
    });
    let (pane, cx) = mount_photos(cx, |window, cx| PhotosPane::new(runtime, window, cx)).unwrap();
    cx.simulate_resize(gpui::size(gpui::px(860.), gpui::px(760.)));
    cx.run_until_parked();
    pane.update_in(cx, |pane, window, cx| {
        pane.show_status("uploaded".to_owned(), window, cx)
    });
    cx.run_until_parked();
    let (release, gate) = async_channel::bounded(1);
    let (current, next) = pane.update_in(cx, |pane, window, cx| {
        assert_eq!(pane.page_items().len(), 12);
        let current = photo_key(pane.page_items().last().unwrap());
        let next = pane.previews.next_row[0].0.clone();
        pane.page_gate = Some(gate);
        pane.open_photo(current.0.clone(), current.1.clone(), window, cx);
        (current, next)
    });
    cx.run_until_parked();
    cx.simulate_keystrokes("right");
    cx.run_until_parked();
    let suffix = next.1.strip_prefix("fixture-").unwrap();
    let db = w2g_db::SyncDatabase::open(&path).unwrap();
    let dedup = format!("dedup-{suffix}");
    assert_eq!(
        db.photos
            .mark_trashed_by_dedup_keys(&HashMap::from([(
                dedup.clone(),
                "synthetic fixture".to_owned()
            )]))
            .unwrap(),
        1
    );
    release.try_send(()).unwrap();
    cx.run_until_parked();
    pane.read_with(cx, |pane, _| {
        assert!(pane.loupe.turn_failed);
        assert_eq!(pane.loupe.target.as_ref(), Some(&current));
        assert_eq!(pane.page_items().len(), 12);
        assert!(pane.loupe.pending_offset.is_none());
    });
    assert_eq!(
        db.photos
            .restore_trashed_by_dedup_keys(&[dedup], "synthetic fixture")
            .unwrap(),
        1
    );
    cx.simulate_keystrokes("right");
    cx.run_until_parked();
    pane.read_with(cx, |pane, _| {
        assert!(!pane.loupe.turn_failed);
        assert_eq!(pane.loupe.target.as_ref(), Some(&next));
    });
}

#[gpui::test]
fn loupe_rapid_steps_keep_only_the_latest_blocking_detail_request(cx: &mut TestAppContext) {
    let home = tempfile::tempdir().unwrap();
    seed_cleanup_pages(&home.path().join("state.sqlite3"), 12).unwrap();
    let (runtime, _) = synthetic_thumbnails(&home);
    cx.update(|app| {
        gpui_component::init(app);
        app.set_reduce_motion(true);
    });
    let (pane, cx) = mount_photos(cx, |window, cx| PhotosPane::new(runtime, window, cx)).unwrap();
    cx.run_until_parked();
    let (release, gate) = async_channel::bounded(1);
    let expected = pane.update_in(cx, |pane, window, cx| {
        let first = photo_key(&pane.page_items()[0]);
        let third = photo_key(&pane.page_items()[2]);
        pane.loupe_reads.gate = Some(gate);
        pane.open_photo(first.0, first.1, window, cx);
        third
    });
    cx.run_until_parked();
    for _ in 0..20 {
        cx.simulate_keystrokes("right left");
    }
    cx.simulate_keystrokes("right right");
    pane.read_with(cx, |pane, _| {
        assert_eq!(pane.loupe.target.as_ref(), Some(&expected));
        assert!(pane.loupe.detail.is_none());
        assert_eq!(pane.loupe_reads.started, 1);
    });
    release.try_send(()).unwrap();
    cx.run_until_parked();
    pane.read_with(cx, |pane, _| {
        assert!(pane.has_loupe_detail(&expected.0, &expected.1));
        assert_eq!(pane.loupe_reads.started, 2);
        assert!(!pane.loupe.technical_expanded);
    });
    // Use the real keyboard release: Kit activates the focused disclosure on KeyUp.
    let toggle = pane.read_with(cx, |pane, _| pane.loupe_details_scroll.actions[2].clone());
    cx.update(|window, app| toggle.focus(window, app));
    cx.simulate_keystrokes("enter");
    cx.simulate_event(gpui::KeyUpEvent {
        keystroke: gpui::Keystroke::parse("enter").unwrap(),
    });
    cx.run_until_parked();
    assert!(pane.read_with(cx, |pane, _| pane.loupe.technical_expanded));
    cx.simulate_keystrokes("left");
    cx.run_until_parked();
    assert!(pane.read_with(cx, |pane, _| pane.loupe.technical_expanded));
    cx.simulate_keystrokes("escape");
    pane.update_in(cx, |pane, window, cx| {
        pane.open_photo(expected.0, expected.1, window, cx)
    });
    cx.run_until_parked();
    assert!(!pane.read_with(cx, |pane, _| pane.loupe.technical_expanded));
}

#[gpui::test]
fn loupe_refresh_reads_changed_cover_binding_without_discarding_preview(cx: &mut TestAppContext) {
    let home = tempfile::tempdir().unwrap();
    let path = home.path().join("state.sqlite3");
    seed_cleanup_pages(&path, 12).unwrap();
    let (runtime, cdn) = synthetic_thumbnails(&home);
    cx.update(|app| {
        gpui_component::init(app);
        app.set_reduce_motion(true);
    });
    let (pane, cx) = mount_photos(cx, |window, cx| PhotosPane::new(runtime, window, cx)).unwrap();
    cx.run_until_parked();
    pane.update_in(cx, |pane, window, cx| {
        let (uid, pid) = photo_key(&pane.page_items()[0]);
        pane.open_photo(uid, pid, window, cx);
    });
    cx.run_until_parked();
    let (preview, version) = pane.read_with(cx, |pane, _| {
        assert_eq!(
            pane.loupe.cover_slot.as_ref().unwrap().album_id,
            "saved-fixture"
        );
        (
            pane.loupe
                .preview
                .as_ref()
                .unwrap()
                .as_ref()
                .unwrap()
                .clone(),
            pane.loupe.version,
        )
    });
    let calls = cdn.previews.lock().unwrap().len();
    w2g_db::SyncDatabase::open(&path)
        .unwrap()
        .albums
        .set_album_id("Album A", "replacement-fixture")
        .unwrap();
    pane.update_in(cx, |pane, window, cx| pane.refresh(window, cx));
    cx.run_until_parked();
    pane.read_with(cx, |pane, _| {
        assert_eq!(
            pane.loupe.cover_slot.as_ref().unwrap().album_id,
            "replacement-fixture"
        );
        assert_eq!(pane.loupe.version, version);
        assert!(Arc::ptr_eq(
            pane.loupe.preview.as_ref().unwrap().as_ref().unwrap(),
            &preview
        ));
    });
    assert_eq!(cdn.previews.lock().unwrap().len(), calls);
}

#[gpui::test]
fn loupe_refresh_survives_a_superseding_resize_and_rejects_a_stale_cover_press(
    cx: &mut TestAppContext,
) {
    let home = tempfile::tempdir().unwrap();
    let path = home.path().join("state.sqlite3");
    seed_cleanup_pages(&path, 36).unwrap();
    let (runtime, _) = synthetic_thumbnails(&home);
    cx.update(|app| {
        gpui_component::init(app);
        app.set_reduce_motion(true);
    });
    let (pane, cx) = mount_photos(cx, |window, cx| PhotosPane::new(runtime, window, cx)).unwrap();
    cx.simulate_resize(gpui::size(gpui::px(860.), gpui::px(760.)));
    cx.run_until_parked();
    let target = pane.update_in(cx, |pane, window, cx| {
        let key = photo_key(&pane.page_items()[0]);
        pane.open_photo(key.0.clone(), key.1.clone(), window, cx);
        key
    });
    cx.run_until_parked();
    let (preview, version, revision) = pane.read_with(cx, |pane, _| {
        assert_eq!(
            pane.loupe.cover_slot.as_ref().unwrap().album_id,
            "saved-fixture"
        );
        (
            pane.loupe
                .preview
                .as_ref()
                .unwrap()
                .as_ref()
                .unwrap()
                .clone(),
            pane.loupe.version,
            pane.loupe.action_revision,
        )
    });
    let (release, gate) = async_channel::bounded(1);
    let db = w2g_db::SyncDatabase::open(&path).unwrap();
    db.albums.set_album_id("Album A", "").unwrap();
    let refresh = pane.update_in(cx, |pane, window, cx| {
        pane.page_gate = Some(gate);
        pane.refresh(window, cx);
        pane.query_id
    });
    cx.run_until_parked();
    cx.simulate_resize(gpui::size(gpui::px(708.), gpui::px(560.)));
    cx.run_until_parked();
    pane.read_with(cx, |pane, _| {
        assert_ne!(pane.query_id, refresh);
        assert!(!pane.loupe.detail_refreshing);
        assert!(pane.loupe.cover_slot.as_ref().unwrap().album_id.is_empty());
        assert_ne!(pane.loupe.action_revision, revision);
        assert_eq!(pane.loupe.version, version);
        assert!(Arc::ptr_eq(
            pane.loupe.preview.as_ref().unwrap().as_ref().unwrap(),
            &preview
        ));
    });
    release.try_send(()).unwrap();
    cx.run_until_parked();

    // A separate real held click is invalidated when the displayed binding changes.
    db.albums
        .set_album_id("Album A", "another-fixture")
        .unwrap();
    pane.update_in(cx, |pane, window, cx| pane.refresh(window, cx));
    cx.run_until_parked();
    let position = cx
        .debug_bounds("photos-loupe-cover")
        .expect("visible cover action")
        .center();
    cx.simulate_mouse_move(position, None, gpui::Modifiers::none());
    cx.simulate_mouse_down(position, gpui::MouseButton::Left, gpui::Modifiers::none());
    db.albums.set_album_id("Album A", "").unwrap();
    pane.update_in(cx, |pane, window, cx| pane.refresh(window, cx));
    cx.run_until_parked();
    assert_eq!(
        cx.debug_bounds("photos-loupe-cover").unwrap().center(),
        position
    );
    cx.simulate_mouse_up(position, gpui::MouseButton::Left, gpui::Modifiers::none());
    cx.run_until_parked();
    assert!(
        db.albums.list_covers(None).unwrap().is_empty(),
        "stale release must not choose a cover"
    );
    cx.simulate_click(position, gpui::Modifiers::none());
    cx.run_until_parked();
    assert_eq!(db.albums.list_covers(None).unwrap()[0].pid, target.1);
}

#[gpui::test]
fn loupe_cover_pick_cannot_be_overtaken_while_the_first_selection_is_pending(
    cx: &mut TestAppContext,
) {
    let home = tempfile::tempdir().unwrap();
    let path = home.path().join("state.sqlite3");
    seed_cleanup_pages(&path, 12).unwrap();
    let db = w2g_db::SyncDatabase::open(&path).unwrap();
    db.albums.set_album_id("Album A", "").unwrap();
    let (runtime, _) = synthetic_thumbnails(&home);
    // This fixture intentionally has no saved remote destination; only local picks run.
    cx.update(|app| {
        gpui_component::init(app);
        app.set_reduce_motion(true);
    });
    let (pane, cx) = mount_photos(cx, |window, cx| PhotosPane::new(runtime, window, cx)).unwrap();
    cx.run_until_parked();
    let (release, gate) = async_channel::bounded(1);
    let (first, second) = pane.update_in(cx, |pane, window, cx| {
        let first = photo_key(&pane.page_items()[0]);
        let second = photo_key(&pane.page_items()[1]);
        pane.cover_gate = Some(gate);
        pane.open_photo(first.0.clone(), first.1.clone(), window, cx);
        (first, second)
    });
    cx.run_until_parked();
    pane.update(cx, |pane, cx| pane.pick_cover(cx));
    cx.run_until_parked();
    cx.simulate_keystrokes("right");
    cx.run_until_parked();
    pane.read_with(cx, |pane, _| {
        assert_eq!(pane.loupe.target.as_ref(), Some(&second));
        assert!(pane.loupe.cover_slot.as_ref().unwrap().album_id.is_empty());
    });
    pane.update(cx, |pane, cx| pane.pick_cover(cx));
    cx.run_until_parked();
    assert!(
        db.albums.list_covers(None).unwrap().is_empty(),
        "second click must wait for first local pick"
    );
    release.try_send(()).unwrap();
    cx.run_until_parked();
    assert_eq!(db.albums.list_covers(None).unwrap()[0].pid, first.1);
    assert!(
        cx.debug_bounds("photos-loupe-cover-receipt").is_none(),
        "the previous photo's result cannot appear here"
    );
    pane.update(cx, |pane, cx| pane.pick_cover(cx));
    cx.run_until_parked();
    assert_eq!(db.albums.list_covers(None).unwrap()[0].pid, second.1);
    assert!(cx.debug_bounds("photos-loupe-cover-receipt").is_some());
    db.albums
        .set_album_id("Album A", "new-local-binding")
        .unwrap();
    pane.update_in(cx, |pane, window, cx| pane.refresh(window, cx));
    cx.run_until_parked();
    assert!(
        cx.debug_bounds("photos-loupe-cover-receipt").is_none(),
        "rebinding the same photo retires the old destination's receipt"
    );
}

#[gpui::test]
fn thumbnail_growth_upgrades_cached_and_pending_tiles_without_a_new_page(cx: &mut TestAppContext) {
    let home = tempfile::tempdir().unwrap();
    seed_note_cleanup(&home.path().join("state.sqlite3")).unwrap();
    let (runtime, cdn) = synthetic_thumbnails_at(&home, 690, 690);
    cx.update(gpui_component::init);
    let (pane, cx) = mount_photos(cx, |window, cx| PhotosPane::new(runtime, window, cx)).unwrap();
    cx.simulate_scale_factor_change(1.);
    cx.simulate_resize(gpui::size(gpui::px(1600.), gpui::px(900.)));
    cx.run_until_parked();
    // Start with fresh 1x decodes, independent of the test display's initial scale.
    pane.update(cx, |pane, cx| {
        pane.thumbnails.clear();
        pane.prepare_thumbnails(cx);
    });
    cx.run_until_parked();
    let (release, gate) = async_channel::bounded(1);
    let (query, key) = pane.update(cx, |pane, cx| {
        let key = photo_key(&pane.page_items()[0]);
        assert_eq!(pane.filters.per_page, 15);
        assert_eq!(pane.thumbnails[&key].as_ref().unwrap().size(0).width.0, 312);
        pane.thumbnails.remove(&key);
        pane.thumbnail_gate = Some(gate);
        pane.prepare_thumbnails(cx);
        (pane.query_id, key)
    });
    let reads = cdn.requests.load(Ordering::SeqCst);
    cx.simulate_resize(gpui::size(gpui::px(1920.), gpui::px(1080.)));
    cx.run_until_parked();
    pane.read_with(cx, |pane, _| {
        assert_eq!(pane.query_id, query);
        assert!(pane.fetching.contains(&key));
        let other = photo_key(&pane.page_items()[1]);
        assert_eq!(
            pane.thumbnails[&other].as_ref().unwrap().size(0).width.0,
            376
        );
    });
    cx.simulate_scale_factor_change(1.5);
    cx.run_until_parked();
    release.try_send(()).unwrap();
    cx.run_until_parked();
    pane.read_with(cx, |pane, _| {
        assert_eq!(pane.query_id, query);
        assert_eq!(pane.thumbnails.len(), 2);
        for thumb in pane.thumbnails.values() {
            assert_eq!(thumb.as_ref().unwrap().size(0).width.0, 564);
        }
    });
    // One old completion, its replacement and two upgrades of the cached tile.
    let upgraded = cdn.requests.load(Ordering::SeqCst);
    assert_eq!(upgraded, reads + 4);
    cx.simulate_scale_factor_change(1.);
    cx.simulate_resize(gpui::size(gpui::px(1600.), gpui::px(900.)));
    cx.run_until_parked();
    assert_eq!(cdn.requests.load(Ordering::SeqCst), upgraded);

    cdn.deny_gallery.store(true, Ordering::SeqCst);
    cx.simulate_scale_factor_change(2.);
    cx.run_until_parked();
    pane.update(cx, |pane, cx| {
        assert_eq!(pane.thumbnails[&key].as_ref().unwrap().size(0).width.0, 564);
        pane.prepare_thumbnails(cx);
    });
    cx.run_until_parked();
    assert_eq!(
        cdn.requests.load(Ordering::SeqCst),
        upgraded + 2,
        "never retry throttled upgrades on redraw"
    );
}

#[gpui::test]
fn tall_thumbnail_cache_bounds_pixels_and_refills_after_scrolling(cx: &mut TestAppContext) {
    use gpui::{point, px, size};
    let home = tempfile::tempdir().unwrap();
    drop(w2g_db::SyncDatabase::open(home.path().join("state.sqlite3")).unwrap());
    let (runtime, cdn) = synthetic_thumbnails_at(&home, 690, 2300);
    let mut item = make_cleanup_detail_fixture(&home.path().join("fixture.sqlite3"))
        .unwrap()
        .item;
    item.width = Some(690);
    item.height = Some(2300);
    cx.update(|app| {
        gpui_component::init(app);
        app.set_reduce_motion(true);
    });
    let (pane, cx) = mount_photos(cx, |window, cx| PhotosPane::new(runtime, window, cx)).unwrap();
    cx.simulate_scale_factor_change(2.);
    cx.simulate_resize(size(px(1920.), px(1080.)));
    cx.run_until_parked();
    pane.update(cx, |pane, cx| {
        let mut items: Vec<_> = (0..65)
            .map(|i| {
                item.pid = format!("tall-{i}");
                item.clone()
            })
            .collect();
        pane.previews.next_row = items
            .drain(60..)
            .map(|photo| crate::previews::preview_key(&photo))
            .collect();
        pane.page = Some(PhotosPage {
            items,
            total: 60,
            page: 1,
            per_page: 15,
            pages: 4,
        });
        pane.prepare_thumbnails(cx);
        cx.notify();
    });
    cx.run_until_parked();
    let check = |pane: &PhotosPane, index| {
        let total: usize = pane
            .thumbnails
            .values()
            .map(|entry| entry.as_ref().unwrap().as_bytes(0).unwrap().len())
            .sum();
        assert!(total <= 128 * 1024 * 1024, "{total} retained bytes");
        let key = photo_key(&pane.page_items()[index]);
        assert_eq!(pane.thumbnails[&key].as_ref().unwrap().size(0).width.0, 690);
        assert!(pane.queue.is_empty() && pane.fetching.is_empty());
    };
    pane.update(cx, |pane, cx| {
        check(pane, 0);
        assert!(
            !pane
                .thumbnails
                .contains_key(&photo_key(&pane.page_items()[59]))
        );
        assert!(cdn.requests.load(Ordering::SeqCst) < 60);
        pane.gallery_scroll
            .set_offset(point(px(0.), -pane.gallery_scroll.max_offset().y));
        cx.notify();
    });
    cx.run_until_parked();
    pane.read_with(cx, |pane, _| check(pane, 59));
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
    cx.simulate_scale_factor_change(1.);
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
    // Five columns across 1600 px minus the two gallery gutters at 1×.
    let bytes_per_thumb = 312 * 312 * 4;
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
        ["No photos match these filters", "Results: 0"].map(str::to_owned),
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
