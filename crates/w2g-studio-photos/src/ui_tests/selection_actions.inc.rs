#[cfg(debug_assertions)]
#[gpui::test]
fn offscreen_selection_requires_exact_fresh_confirmation(cx: &mut TestAppContext) {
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
        style.reduce_motion = true;
        theme::update(cx, style, window.appearance());
    });
    cx.run_until_parked();
    let per_page = pane.read_with(cx, |pane, _| pane.filters.per_page);
    let keys =
        seed_cleanup_pages(&db_path, 5 * per_page).expect("seed more than four fixture batches");
    let version = w2g_db::db_version_token(&db_path);
    pane.update_in(cx, |pane, window, cx| {
        // Suppress thumbnail reads for all synthetic batches.
        for key in &keys {
            pane.thumbnails
                .insert(key.clone(), Err("offline fixture".to_owned()));
        }
        pane.refresh(window, cx);
    });
    cx.run_until_parked();

    click_cleanup_control(cx, "photos-select-0").expect("select the first visible photo");
    let hidden = pane.read_with(cx, |pane, _| {
        let page = pane.page.as_ref().unwrap();
        assert!(page.pages > 4);
        keys.iter()
            .find(|key| !page.items.iter().any(|item| photo_key(item) == **key))
            .expect("a real selected photo in a distant batch")
            .clone()
    });
    pane.update(cx, |pane, cx| {
        pane.selection
            .selected
            .insert(hidden.clone(), "uploaded".into());
        cx.notify();
    });
    cx.run_until_parked();
    let selected = pane.read_with(cx, |pane, _| pane.selection.selected.clone());
    let (hold, gate) = async_channel::bounded(1);
    pane.update(cx, |pane, _| pane.action_gate = Some(gate));

    // Change the selection between button press and release, before the next frame.
    // A still-mounted button labelled “Archive (2)” cannot dispatch a different set.
    let position = cx.debug_bounds("Archive").unwrap().center();
    cx.update(|window, app| {
        let modifiers = gpui::Modifiers::default();
        window.dispatch_event(
            gpui::PlatformInput::MouseDown(gpui::MouseDownEvent {
                button: gpui::MouseButton::Left,
                position,
                modifiers,
                click_count: 1,
                first_mouse: false,
            }),
            app,
        );
        pane.update(app, |pane, _| {
            let first = pane.page_items()[0].clone();
            pane.selection.toggle(&first);
        });
        window.dispatch_event(
            gpui::PlatformInput::MouseUp(gpui::MouseUpEvent {
                button: gpui::MouseButton::Left,
                position,
                modifiers,
                click_count: 1,
            }),
            app,
        );
        pane.update(app, |pane, cx| {
            assert!(!pane.busy && !pane.dialog_is_open() && pane.action_gate.is_some());
            let first = pane.page_items()[0].clone();
            pane.selection.toggle(&first);
            cx.notify();
        });
    });
    cx.run_until_parked();
    cx.simulate_accessibility_activation();
    cx.run_until_parked();
    for cancel in ["enter", "escape"] {
        click_cleanup_control(cx, "Trash").unwrap();
        assert!(cx.debug_bounds("photos-cleanup-confirm").is_some());
        let tree = cx.update(|window, app| {
            window.draw(app).clear(app);
            window.debug_a11y_tree_json().unwrap()
        });
        assert!(tree.contains(
            "This affects 2 of the selected photos, including 1 outside the current view."
        ));
        let keystroke = gpui::Keystroke::parse(cancel).unwrap();
        cx.simulate_event(gpui::KeyDownEvent {
            keystroke: keystroke.clone(),
            is_held: false,
            prefer_character_input: false,
        });
        cx.simulate_event(gpui::KeyUpEvent { keystroke });
        cx.run_until_parked();
        pane.read_with(cx, |pane, _| {
            assert!(!pane.dialog_is_open() && !pane.busy && pane.action_gate.is_some());
            assert_eq!(pane.selection.selected, selected);
        });
    }

    // Capture Kit's real alert host when opening, before the first render gives
    // focus to the default Cancel button. A click on noninteractive title/padding
    // may preserve Cancel focus; it must never approve or close the alert.
    let host = std::rc::Rc::new(std::cell::RefCell::new(None));
    let _opened = cx.update(|window, app| {
        let host = host.clone();
        window.subscribe(
            &pane,
            app,
            move |pane, _: &PhotoDialogChanged, window, app| {
                if pane.read(app).cleanup_dialog.is_some() {
                    *host.borrow_mut() = window.focused(app);
                }
            },
        )
    });
    click_cleanup_control(cx, "Trash").unwrap();
    let cancel_focus = cx
        .update(|window, app| window.focused(app))
        .expect("initial Cancel focus");
    let host = host.borrow_mut().take().expect("Kit alert host at opening");
    let dialog = cx.debug_bounds("dialog-0").expect("mounted cleanup alert");
    cx.simulate_click(
        gpui::point(dialog.center().x, dialog.top() + gpui::px(3.)),
        gpui::Modifiers::default(),
    );
    cx.run_until_parked();
    pane.read_with(cx, |pane, _| {
        assert!(pane.dialog_is_open() && !pane.busy && pane.action_gate.is_some());
        assert_eq!(pane.selection.selected, selected);
    });
    // The host is a separate focusable surface. Test its key routing directly
    // rather than pretending the decorative title has to take focus.
    cx.update(|window, app| {
        assert_ne!(host, cancel_focus);
        assert!(host.contains(&cancel_focus, window));
        host.focus(window, app);
        assert!(host.is_focused(window));
    });
    cx.simulate_keystrokes("enter");
    cx.run_until_parked();
    pane.read_with(cx, |pane, _| {
        assert!(pane.dialog_is_open() && !pane.busy && pane.action_gate.is_some());
        assert_eq!(pane.selection.selected, selected);
    });
    cx.simulate_keystrokes("escape");
    cx.run_until_parked();
    cx.update(|window, app| assert!(pane.read(app).focus.is_focused(window)));
    pane.read_with(cx, |pane, _| {
        assert!(!pane.dialog_is_open() && !pane.busy && pane.action_gate.is_some());
        assert_eq!(pane.selection.selected, selected);
    });
    assert_eq!(w2g_db::db_version_token(&db_path), version);

    // A held answer cannot authorize a changed selection or superseded query.
    for change_query in [false, true] {
        click_cleanup_control(cx, "Archive").unwrap();
        assert!(pane.read_with(cx, |pane, _| pane.dialog_is_open()));
        pane.update(cx, |pane, _| {
            if change_query {
                pane.query_id = pane.query_id.wrapping_add(1);
            } else {
                pane.selection
                    .selected
                    .insert(hidden.clone(), "pending".into());
            }
        });
        click_cleanup_control(cx, "photos-cleanup-confirm").unwrap();
        pane.update(cx, |pane, cx| {
            assert!(pane.action_gate.is_some() && !pane.busy && !pane.dialog_is_open());
            pane.selection.selected.clone_from(&selected);
            cx.notify();
        });
        cx.run_until_parked();
    }

    click_cleanup_control(cx, "Archive").unwrap();
    click_cleanup_control(cx, "photos-cleanup-confirm").unwrap();
    pane.read_with(cx, |pane, _| {
        assert!(pane.busy && pane.action_gate.is_none() && !pane.dialog_is_open());
    });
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
