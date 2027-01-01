#[cfg(debug_assertions)]
#[gpui::test]
fn compact_cleanup_waits_for_the_latest_account_query(cx: &mut TestAppContext) {
    let result = check_latest_account_cleanup(cx);
    assert!(result.is_ok(), "{result:?}");
}

#[cfg(debug_assertions)]
fn check_latest_account_cleanup(cx: &mut TestAppContext) -> Result<(), Box<dyn std::error::Error>> {
    use w2g_studio_core::{
        preferences::{Language, Style},
        theme,
    };

    let temp = tempfile::tempdir()?;
    let db_path = temp.path().join("state.sqlite3");
    let keys = seed_account_cleanup(&db_path)?;
    let version = w2g_db::db_version_token(&db_path);
    let runtime = offline_runtime(DesktopRuntime::with_credential_store(
        temp.path().to_path_buf(),
        temp.path().join("config.toml"),
        db_path.clone(),
        Arc::new(w2g_core::credentials::MemoryCredentialStore::default()),
        Arc::new(|| {}),
        Arc::new(|| {}),
    ));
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
        pane.action_gate = Some(gate);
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
    let menu = cx.debug_bounds("photos-account").expect("account picker");
    cx.simulate_click(menu.center(), gpui::Modifiers::none());
    cx.run_until_parked();
    cx.update(|window, app| window.draw(app).clear(app));
    cx.simulate_input(&keys[1].0);
    cx.run_until_parked();
    let (release, wait) = async_channel::bounded(1);
    pane.update(cx, |pane, _| pane.page_gate = Some(wait));
    cx.simulate_keystrokes("enter");
    cx.run_until_parked();
    reject_cleanup_while_filter_is_pending(&pane, cx)?;
    require_equal(
        &pane.read_with(cx, |pane, _| pane.selection.selected.clone()),
        &selection,
    )?;
    require_equal(&w2g_db::db_version_token(&db_path), &version)?;

    release.try_send(())?;
    cx.run_until_parked();
    dispatch_latest_account_match(&pane, cx, &keys[1], &settle)?;
    require_equal(
        &pane.read_with(cx, |pane, _| pane.selection.selected.clone()),
        &selection,
    )?;
    require_equal(&w2g_db::db_version_token(&db_path), &version)?;
    Ok(())
}

#[cfg(debug_assertions)]
fn seed_account_cleanup(path: &std::path::Path) -> Result<[PhotoKey; 2], w2g_db::DbError> {
    use w2g_core::config_profiles::AlbumEntry;
    use w2g_core::models::PhotoStatus;
    use w2g_db::records::{PhotoRecord, PostRecord};

    let db = w2g_db::SyncDatabase::open(path)?;
    let keys = [("100", "old-match"), ("101", "new-match")];
    db.albums.upsert_album_entry(
        None,
        AlbumEntry::new(
            "Album A",
            keys.iter().map(|(uid, _)| (*uid).to_owned()).collect(),
        ),
    )?;
    db.albums.set_album_id("Album A", "saved-fixture")?;
    for (uid, pid) in keys {
        let mut photo = PhotoRecord::new(pid, "post", PhotoStatus::Uploaded);
        photo.dedup_key = Some(format!("dedup-{pid}"));
        photo.media_key = Some(format!("media-{pid}"));
        db.photos.record_batch_sync(
            uid,
            1,
            &["post"],
            &[photo],
            Some("Album A"),
            &[PostRecord::new("post")],
        )?;
    }
    Ok(keys.map(|(uid, pid)| (uid.to_owned(), pid.to_owned())))
}

#[cfg(debug_assertions)]
fn reject_cleanup_while_filter_is_pending(
    pane: &Entity<PhotosPane>,
    cx: &mut gpui::VisualTestContext,
) -> Result<(), String> {
    pane.read_with(cx, |pane, _| {
        require(
            pane.loading && pane.filters.uid == "101",
            "new account read is pending",
        )?;
        require_equal(&pane.page_items().len(), &2)?;
        Ok::<_, String>(())
    })?;
    require(
        cx.debug_bounds("photos-pending-summary").is_some(),
        "pending filter is visible",
    )?;
    for (kind, label) in [
        (PhotoActionKind::Archive, tr("Archive")),
        (PhotoActionKind::Trash, tr("Trash")),
    ] {
        click_cleanup_control(cx, label)?;
        // A stale rendered callback must also be rejected by the pane itself.
        cx.update(|window, app| {
            pane.update(app, |pane, cx| pane.request_action(kind, window, cx));
        });
    }
    pane.read_with(cx, |pane, _| {
        require(!pane.busy, "pending filter cannot dispatch cleanup")?;
        require(pane.action_gate.is_some(), "no photo action was started")
    })
}

#[cfg(debug_assertions)]
fn dispatch_latest_account_match(
    pane: &Entity<PhotosPane>,
    cx: &mut gpui::VisualTestContext,
    fresh: &PhotoKey,
    settle: &async_channel::Sender<()>,
) -> Result<(), Box<dyn std::error::Error>> {
    pane.read_with(cx, |pane, _| {
        require_equal(&pane.filters.uid, &fresh.0)?;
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
    click_cleanup_control(cx, tr("Trash"))?;
    pane.read_with(cx, |pane, _| {
        assert!(!pane.busy && pane.dialog_is_open());
        assert_eq!(pane.selection.targets(PhotoActionKind::Trash).count(), 2);
    });
    click_cleanup_control(cx, "photos-cleanup-confirm")?;
    assert!(pane.read_with(cx, |pane, _| pane.busy && !pane.dialog_is_open()));
    settle.try_send(())?;
    cx.run_until_parked();
    assert!(!pane.read_with(cx, |pane, _| pane.busy));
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
        pane.filters.status = "uploaded".into();
        pane.selection
            .selected
            .insert(key.clone(), "uploaded".to_owned());
        pane.change_filter(window, cx);
    });
    cx.run_until_parked();
    pane.read_with(cx, |pane, _| {
        assert_eq!(pane.filters.status, "uploaded");
        assert!(pane.selection.selected.contains_key(&key));
        assert_eq!(pane.page_items().first().map(photo_key), Some(key.clone()));
    });
    let position = cx
        .debug_bounds("photos-reset-filters")
        .expect("show Clear filters in the wide layout")
        .center();
    cx.update(|window, app| {
        let filtered_query = pane.update(app, |pane, cx| {
            assert!(!pane.loading);
            assert_eq!(pane.page_items().first().map(photo_key), Some(key.clone()));
            pane.selection
                .selected
                .insert(key.clone(), "uploaded".to_owned());
            pane.filters.status = "failed".to_owned();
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
        pane.read_with(app, |pane, _| {
            assert_eq!(pane.query_id, filtered_query.wrapping_add(1));
            assert!(pane.loading);
            assert!(pane.filters.status.is_empty());
            assert!(pane.selection.selected.contains_key(&key));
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
fn filter_toolbar_keeps_reset_and_result_geometry_during_real_queries(cx: &mut TestAppContext) {
    use gpui::{Modifiers, px, size};
    use w2g_db::queries::PhotoSortOrder;
    use w2g_studio_core::{
        locale,
        preferences::{Language, Style},
        theme,
    };

    let _locale = locale::lock_component_locale_for_test();
    let home = tempfile::tempdir().unwrap();
    let keys = seed_cleanup_pages(&home.path().join("state.sqlite3"), 2).unwrap();
    let total = i64::try_from(keys.len()).unwrap();
    let (runtime, _) = synthetic_thumbnails(&home);
    cx.update(gpui_component::init);
    let (pane, cx) = mount_photos(cx, |window, cx| PhotosPane::new(runtime, window, cx)).unwrap();
    let geometry = |cx: &mut gpui::VisualTestContext| {
        [
            "photos-reset-filters",
            "photos-album",
            "photos-account",
            "photos-status",
            "photos-sort",
            "photos-query-tools",
            "photos-summary",
            "photos-fullscreen",
            "photos-filter-group",
            "photos-view-group",
        ]
        .map(|selector| {
            cx.debug_bounds(selector)
                .unwrap_or_else(|| panic!("missing {selector}"))
        })
    };
    for (width, height) in [(960., 560.), (1440., 900.)] {
        cx.simulate_resize(size(px(width), px(height)));
        for language in [Language::En, Language::Vi] {
            cx.update(|window, app| {
                let mut style = Style::current(app);
                style.language = language;
                style.size = 18;
                style.reduce_motion = true;
                theme::update(app, style, window.appearance());
                window.refresh();
            });
            cx.run_until_parked();
            let original = geometry(cx);
            let [
                clear,
                album,
                account,
                status,
                sort,
                count,
                summary,
                fullscreen,
                filters,
                views,
            ] = original;
            // Check painted controls, not just group bounds: an overflowing
            // child could still spill into the adjacent group or offscreen.
            for (group, controls) in [
                (filters, [album, account, status, clear]),
                (views, [sort, count, summary, fullscreen]),
            ] {
                assert!(group.left() >= px(0.) && group.right() <= px(width));
                assert!(group.top() >= px(0.) && group.bottom() <= px(height));
                for bounds in controls {
                    assert!(bounds.size.width > px(0.) && bounds.size.height > px(0.));
                    assert_eq!(bounds.intersect(&group), bounds, "{width} px: {group:?}");
                }
            }
            assert_eq!(summary.intersect(&count), summary);
            assert!(filters.right() <= views.left() || filters.bottom() <= views.top());
            assert!(sort.right() <= count.left() && count.right() <= fullscreen.left());
            for control in [count, fullscreen] {
                assert!(control.top() < sort.bottom() && sort.top() < control.bottom());
            }
            if width > 1000. {
                assert!(filters.right() <= views.left() && views.top() < filters.bottom());
                for (before, after) in [(album, account), (account, status), (status, clear)] {
                    assert!(before.right() <= after.left());
                    assert!(before.top() < after.bottom() && after.top() < before.bottom());
                }
            }
            let query = pane.update(cx, |pane, cx| {
                assert!(!pane.loading);
                assert_eq!(pane.page.as_ref().unwrap().total, total);
                pane.selection
                    .selected
                    .insert(keys[0].clone(), "uploaded".to_owned());
                cx.notify();
                pane.query_id
            });
            cx.run_until_parked();
            // An idle reset is visible but inert: it must not clear a selection or
            // start a read. The formerly conditional button is the red control.
            cx.simulate_click(original[0].center(), Modifiers::none());
            cx.run_until_parked();
            pane.read_with(cx, |pane, _| {
                assert_eq!(pane.query_id, query);
                assert!(pane.selection.selected.contains_key(&keys[0]));
            });
            assert_eq!(geometry(cx), original);

            // A changed sort starts a real read without activating Clear filters.
            // Its loading and settled frames use exactly the same toolbar.
            let sort = pane.read_with(cx, |pane, _| {
                if pane.filters.order == PhotoSortOrder::Oldest {
                    PhotoSortOrder::Uploads
                } else {
                    PhotoSortOrder::Oldest
                }
            });
            let (release, gate) = async_channel::bounded(1);
            pane.update_in(cx, |pane, window, cx| {
                pane.page_gate = Some(gate);
                pane.filters.order = sort;
                pane.change_filter(window, cx);
            });
            cx.run_until_parked();
            assert!(pane.read_with(cx, |pane, _| pane.loading && pane.query_id != query));
            assert_eq!(geometry(cx), original);
            release.try_send(()).unwrap();
            cx.run_until_parked();
            assert!(pane.read_with(cx, |pane, _| {
                !pane.loading && pane.filters.order == sort
            }));
            assert_eq!(geometry(cx), original);

            // Nondefault sorting is a presentation preference, not a filter.
            let sorted_query = pane.read_with(cx, |pane, _| pane.query_id);
            cx.simulate_click(original[0].center(), Modifiers::none());
            cx.run_until_parked();
            assert!(pane.read_with(cx, |pane, _| {
                !pane.loading
                    && pane.filters.order == sort
                    && pane.query_id == sorted_query
                    && pane.selection.selected.contains_key(&keys[0])
            }));
            assert_eq!(geometry(cx), original);
            pane.update_in(cx, |pane, window, cx| {
                pane.filters.album = "Album A".to_owned();
                pane.filters.uid = "100".to_owned();
                pane.filters.status = "failed".to_owned();
                pane.change_filter(window, cx);
            });
            cx.run_until_parked();
            assert!(pane.read_with(cx, |pane, _| {
                !pane.loading && pane.page.as_ref().is_some_and(|page| page.total == 0)
            }));
            assert_eq!(geometry(cx), original);
            cx.simulate_click(original[0].center(), Modifiers::none());
            cx.run_until_parked();
            assert!(pane.read_with(cx, |pane, _| {
                !pane.loading
                    && pane.filters.album.is_empty()
                    && pane.filters.uid.is_empty()
                    && pane.filters.status.is_empty()
                    && pane.filters.order == sort
                    && pane.selection.selected.contains_key(&keys[0])
                    && pane.page.as_ref().unwrap().total == total
            }));
            assert_eq!(geometry(cx), original);
        }
    }
}

#[cfg(debug_assertions)]
pub(crate) fn seed_cleanup_pages(
    path: &std::path::Path,
    per_page: i64,
) -> Result<Vec<PhotoKey>, Box<dyn std::error::Error>> {
    seed_cleanup_pages_with_faces(path, per_page, false)
}

fn seed_cleanup_pages_with_faces(
    path: &std::path::Path,
    per_page: i64,
    legacy_faces: bool,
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
            photo.face_count = legacy_faces.then_some(1);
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
    let bounds = photo_control_bounds(cx, selector).ok_or_else(|| format!("missing {selector}"))?;
    cx.simulate_click(bounds.center(), gpui::Modifiers::default());
    cx.run_until_parked();
    Ok(())
}
