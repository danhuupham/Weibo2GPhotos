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
