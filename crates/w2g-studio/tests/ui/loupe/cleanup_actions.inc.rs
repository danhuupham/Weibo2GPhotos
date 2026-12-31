#[gpui::test]
fn offscreen_trash_needs_confirmation_in_compact_vietnamese_studio(cx: &mut TestAppContext) {
    check_compact_cleanup_action(cx, Language::Vi, "Trash");
}

#[gpui::test]
fn offscreen_archive_needs_confirmation_in_compact_english_studio(cx: &mut TestAppContext) {
    check_compact_cleanup_action(cx, Language::En, "Archive");
}

fn check_compact_cleanup_action(cx: &mut TestAppContext, language: Language, action: &'static str) {
    use w2g_studio_core::preferences::Style;
    let _locale = locale::lock_component_locale_for_test();
    cx.update(|app| {
        let mut style = Style::current(app);
        style.language = language;
        style.size = 18;
        style.reduce_motion = true;
        app.set_global(style);
    });
    let (temp, _studio, pane, cx) = fixture(cx, COMPACT_VIEWPORT).unwrap();
    let db_path = temp.path().join("empty.sqlite3");
    let targets = seed_cleanup_pages(&db_path, 15).unwrap();
    install_cleanup_selection(cx, &pane, &targets).unwrap();
    cx.simulate_accessibility_activation();
    cx.run_until_parked();
    let selection = pane.read_with(cx, |pane, _| pane.selection.selected.clone());
    let version = w2g_db::db_version_token(&db_path);
    let pending = start_cleanup_with_scope(cx, &pane, action, true);
    let button = cx.debug_bounds(locale::tr(action)).unwrap();
    assert!(button.bottom() <= px(COMPACT_VIEWPORT[1]));
    let (_retry, gate) = async_channel::bounded(1);
    pane.update(cx, |pane, _| pane.action_gate = Some(gate));
    cx.simulate_click(button.center(), Modifiers::none());
    cx.run_until_parked();
    assert!(
        pane.read_with(cx, |pane, _| pane.busy && pane.action_gate.is_some()),
        "a second click must not start another worker"
    );
    assert!(cx.debug_bounds("studio-notice-photos").is_none());

    // Fail the held worker before it can reach a remote service.
    drop(pending);
    cx.run_until_parked();
    pane.read_with(cx, |pane, _| {
        assert!(!pane.busy && !pane.loading);
        assert_eq!(pane.selection.selected, selection);
    });
    assert_eq!(
        focused(cx),
        Some(pane.read_with(cx, |pane, _| pane.focus.clone()))
    );
    assert!(cx.debug_bounds("studio-notice-message-photos").is_some());
    let tree = cx
        .update(|window, _| window.debug_a11y_tree_json())
        .unwrap();
    assert!(tree.contains("Fixture action gate closed"));
    assert_eq!(w2g_db::db_version_token(&db_path), version);
}

fn start_cleanup_action(
    cx: &mut VisualTestContext,
    pane: &Entity<PhotosPane>,
    action: &'static str,
) -> async_channel::Sender<()> {
    start_cleanup_with_scope(cx, pane, action, false)
}

fn start_cleanup_with_scope(
    cx: &mut VisualTestContext,
    pane: &Entity<PhotosPane>,
    action: &'static str,
    offscreen: bool,
) -> async_channel::Sender<()> {
    let (release, gate) = async_channel::bounded(1);
    pane.update(cx, |pane, _| pane.action_gate = Some(gate));
    let button = cx.debug_bounds(locale::tr(action)).expect(action);
    cx.simulate_click(button.center(), Modifiers::none());
    cx.run_until_parked();
    assert_eq!(
        cx.update(gpui_component::WindowExt::has_active_dialog),
        offscreen
    );
    if offscreen {
        assert!(pane.read_with(cx, |pane, _| !pane.busy && pane.action_gate.is_some()));
        let confirm = cx
            .debug_bounds("photos-cleanup-confirm")
            .expect("explicit offscreen consent");
        assert!(confirm.bottom() <= px(COMPACT_VIEWPORT[1]));
        cx.simulate_click(confirm.center(), Modifiers::none());
        cx.run_until_parked();
    }
    assert!(pane.read_with(cx, |pane, _| pane.busy));
    assert!(!cx.update(gpui_component::WindowExt::has_active_dialog));
    assert_eq!(
        focused(cx),
        Some(pane.read_with(cx, |pane, _| pane.focus.clone()))
    );
    release
}

fn install_cleanup_selection(
    cx: &mut VisualTestContext,
    pane: &Entity<PhotosPane>,
    targets: &[PhotoKey],
) -> Result<(), Box<dyn std::error::Error>> {
    let total = i64::try_from(targets.len())?;
    pane.update(cx, |pane, cx| {
        let fixture = pane
            .page_items()
            .first()
            .ok_or("offline grid tile missing")?
            .clone();
        let items = targets
            .iter()
            .map(|(uid, pid)| {
                let mut photo = fixture.clone();
                photo.uid.clone_from(uid);
                photo.pid.clone_from(pid);
                let key = photo_key(&photo);
                pane.thumbnails
                    .insert(key.clone(), Err("synthetic offline tile".to_owned()));
                pane.selection.selected.insert(key, photo.status.clone());
                photo
            })
            .collect::<Vec<_>>();
        pane.page = Some(PhotosPage {
            items,
            total,
            page: 1,
            per_page: pane.filters.per_page,
            pages: 1,
        });
        cx.notify();
        Ok::<_, &'static str>(())
    })?;
    cx.run_until_parked();
    Ok(())
}
