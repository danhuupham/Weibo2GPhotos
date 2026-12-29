#[cfg(debug_assertions)]
#[gpui::test]
fn cleanup_requires_a_selected_uploaded_photo_on_this_page(cx: &mut TestAppContext) {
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

    let current = pane.read_with(cx, |pane, _| {
        let snapshot = pane.page.as_ref().expect("read the second fixture page");
        assert_eq!((snapshot.page, snapshot.items.len()), (2, 1));
        assert_eq!(pane.selection.selected.len(), 1);
        assert!(pane.selection.selected.contains_key(&previous));
        photo_key(&snapshot.items[0])
    });
    assert_ne!(current, previous);

    let actions = ["Archive", "Trash"];
    let (hold, gate) = async_channel::bounded(1);
    pane.update(cx, |pane, _| pane.action_gate = Some(gate));
    for label in actions {
        click_cleanup_control(cx, label).expect("try a disabled page action");
        pane.read_with(cx, |pane, _| {
            assert!(pane.action_gate.is_some() && !pane.busy)
        });
    }
    assert_eq!(w2g_db::db_version_token(&db_path), version);

    click_cleanup_control(cx, "photos-select-0").expect("select the photo on the second page");
    let selected = pane.read_with(cx, |pane, _| pane.selection.selected.clone());
    assert_eq!(selected.len(), 2);
    assert!(selected.contains_key(&previous) && selected.contains_key(&current));
    assert!(cx.debug_bounds("photos-all-pages").is_some());
    for status in ["pending", "trashed", "uploaded"] {
        pane.update(cx, |pane, cx| {
            let items = &mut pane.page.as_mut().unwrap().items;
            items[0].status = status.to_owned();
            pane.selection.update_statuses(items);
            cx.notify();
        });
        cx.run_until_parked();
        click_cleanup_control(cx, "Archive").expect("activate the actual Archive button");
        pane.read_with(cx, |pane, _| {
            assert_eq!(pane.busy, status == "uploaded");
            assert_eq!(pane.action_gate.is_none(), pane.busy);
            assert!(!pane.dialog_is_open());
        });
    }
    drop(hold);
    cx.run_until_parked();
    assert_eq!(
        pane.read_with(cx, |pane, _| pane.selection.selected.clone()),
        selected
    );
    assert_eq!(w2g_db::db_version_token(&db_path), version);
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
