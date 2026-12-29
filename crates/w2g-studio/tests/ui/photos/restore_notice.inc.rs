#[cfg(debug_assertions)]
#[gpui::test]
fn selected_restore_notice_distinguishes_request_acceptance_from_photo_confirmation(
    cx: &mut TestAppContext,
) {
    use gpui::{px, size};
    use w2g_studio_core::{
        locale,
        preferences::{Language, Style},
        theme,
    };

    let _locale = locale::lock_component_locale_for_test();
    let temp = tempfile::tempdir().expect("create an isolated Studio home");
    let db_path = temp.path().join("state.sqlite3");
    w2g_db::SyncDatabase::open(&db_path)
        .expect("create an empty photo catalog")
        .close();
    let version = w2g_db::db_version_token(&db_path);
    let runtime = offline_runtime(DesktopRuntime::with_credential_store(
        temp.path().to_path_buf(),
        temp.path().join("config.toml"),
        db_path.clone(),
        Arc::new(w2g_core::credentials::MemoryCredentialStore::default()),
        Arc::new(|| {}),
        Arc::new(|| {}),
    ));
    cx.update(|app| {
        let mut style = Style::current(app);
        style.language = Language::En;
        app.set_global(style);
    });
    let (root, cx) = cx.add_window_view(|window, cx| StudioRoot::in_kit(runtime, true, window, cx));
    cx.simulate_resize(size(px(960.), px(560.)));
    cx.simulate_accessibility_activation();
    let studio = root
        .read_with(cx, |root, _| StudioRoot::entity(root))
        .expect("mount Studio inside Kit");
    cx.run_until_parked();
    cx.simulate_keystrokes("ctrl-j");
    cx.run_until_parked();
    click_cleanup_control(cx, "activity-route-Open trash").expect("open Trash from Activity");
    let pane = studio.read_with(cx, |studio, _| {
        assert_eq!(studio.page, Workspace::Photos);
        assert!(!studio.activity_open);
        studio.photos.clone().expect("open the Photos trash view")
    });
    pane.read_with(cx, |pane, _| assert_eq!(pane.filters.status, "trashed"));

    for (action, accepted_entries, english, vietnamese) in [
        (
            PhotoActionKind::Restore,
            2,
            "Google Photos accepted restore batches without confirming individual photos. Selected entries: 2 in accepted batches; 1 skipped; 1 failed.",
            "Google Photos đã tiếp nhận yêu cầu khôi phục theo lô nhưng chưa xác nhận từng ảnh. Trong các mục đã chọn: 2 thuộc lô đã tiếp nhận, 1 bị bỏ qua, 1 gặp lỗi.",
        ),
        (
            PhotoActionKind::Restore,
            0,
            "No restore request was confirmed. 1 skipped, 1 failed.",
            "Chưa có yêu cầu khôi phục nào được xác nhận. Bỏ qua 1, lỗi 1.",
        ),
        (
            PhotoActionKind::Archive,
            1,
            "Archive: 1 applied, 1 skipped, 1 failed",
            "Lưu trữ: đã áp dụng 1, bỏ qua 1, lỗi 1",
        ),
        (
            PhotoActionKind::Trash,
            1,
            "Google Photos acknowledged the batch, but the local checkpoint failed. Individual remote changes are unconfirmed. Selected entries in this batch: 1; recorded earlier: 1; other failures: 0; skipped: 1. Check Google Photos and the local library before retrying.",
            "Google Photos đã tiếp nhận lô chứa 1 mục đã chọn, nhưng không lưu được trạng thái vào thư viện trên máy. Chưa xác nhận thay đổi của từng ảnh trên Google Photos. Đã ghi nhận trước đó: 1; lỗi khác: 0; bỏ qua: 1. Hãy kiểm tra Google Photos và thư viện trên máy trước khi thử lại.",
        ),
    ] {
        let mut summary = synthetic_restore_summary(action, accepted_entries);
        if action == PhotoActionKind::Trash {
            summary.items.last_mut().unwrap().outcome = PhotoActionOutcome::AcknowledgedUnrecorded;
        }
        pane.update_in(cx, |pane, window, cx| {
            pane.run_action_for_test(action, window, cx, move |_, _| Ok(summary));
        });
        cx.run_until_parked();
        for (language, expected) in [(Language::En, english), (Language::Vi, vietnamese)] {
            let tree = cx
                .update(|window, app| {
                    let mut style = Style::current(app);
                    style.language = language;
                    theme::update(app, style, window.appearance());
                    window.refresh();
                    window.draw(app).clear(app);
                    window.debug_a11y_tree_json()
                })
                .expect("capture the same retained Photos receipt after changing language");
            assert!(cx.debug_bounds("studio-notice-message-photos").is_some());
            assert!(
                tree.contains(&format!("{expected} • Synthetic batch failure")),
                "{tree}"
            );
        }
    }

    assert_eq!(w2g_db::db_version_token(&db_path), version);
}

#[cfg(debug_assertions)]
fn synthetic_restore_summary(
    action: PhotoActionKind,
    accepted_entries: usize,
) -> PhotoActionSummary {
    use w2g_sync::maint::photo_actions::PhotoActionItemResult;

    let items = [
        ("local-1", PhotoActionOutcome::Applied, None),
        ("local-2", PhotoActionOutcome::Applied, None),
        (
            "skipped",
            PhotoActionOutcome::Skipped,
            Some("Synthetic skip"),
        ),
        (
            "failed",
            PhotoActionOutcome::Failed,
            Some("Synthetic batch failure"),
        ),
    ]
    .into_iter()
    .enumerate()
    .filter(|(offset, (_, outcome, _))| {
        *offset < accepted_entries || *outcome != PhotoActionOutcome::Applied
    })
    .map(|(_, (pid, outcome, reason))| PhotoActionItemResult {
        uid: Some("fixture-account".to_owned()),
        pid: Some(pid.to_owned()),
        post_id: None,
        album: None,
        previous_status: None,
        status: None,
        dedup_key: (outcome == PhotoActionOutcome::Applied)
            .then(|| "fixture-shared-remote-key".to_owned()),
        outcome,
        reason: reason.map(str::to_owned),
    })
    .collect::<Vec<_>>();
    PhotoActionSummary {
        action,
        dry_run: false,
        note: None,
        requested: items.len(),
        eligible: items.len() - 1,
        applied: accepted_entries,
        skipped: 1,
        failed: 1,
        items,
    }
}

// --- Photos picker / view StudioRoot tests ---
