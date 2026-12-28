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
