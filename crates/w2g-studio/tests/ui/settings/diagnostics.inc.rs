#[gpui::test]
fn storage_diagnostics_waits_for_status_and_uses_the_activity_report(cx: &mut TestAppContext) {
    assert_eq!(check_storage_diagnostics(cx), Some(()));
}

const DIAGNOSTICS_SENTINEL: &str = "clipboard before diagnostics";
const DIAGNOSTICS_DB: &str = "fixture-private-db/state.sqlite3";
const DIAGNOSTICS_CONFIG: &str = "fixture-private-config/config.toml";

fn check_storage_diagnostics(cx: &mut TestAppContext) -> Option<()> {
    let (studio, cx, _temp) = compact_settings(cx, Language::En)?;
    let pane = studio.read_with(cx, |studio, _| studio.settings.clone())?;
    check_storage_menu(cx)?;
    check_pending_storage_diagnostics(&pane, cx)?;
    let mut app = diagnostics_snapshot();
    app.db_path = DIAGNOSTICS_DB.into();
    app.config_path = DIAGNOSTICS_CONFIG.into();
    pane.update(cx, |pane, cx| {
        pane.app = Some(app.clone());
        // Preserve a usable loaded snapshot during an ongoing refresh.
        cx.notify();
    });
    redraw(cx);
    let storage = tree(cx)?;
    assert!(storage.contains(DIAGNOSTICS_DB) && storage.contains(DIAGNOSTICS_CONFIG));
    assert!(storage.contains("Quit Studio before editing it."));
    assert!(storage.contains("Excludes names, paths, IDs and raw errors."));
    assert!(cx.debug_bounds("settings-db-path-pending").is_none());
    assert!(cx.debug_bounds("settings-config-path-pending").is_none());
    assert!(cx.debug_bounds("settings-save-schedule").is_none());
    assert!(cx.debug_bounds("settings-save-general").is_none());
    // Copying a path is a separate action from copying the redacted report.
    for (button, expected) in [
        ("copy-settings-db-path-pending", DIAGNOSTICS_DB),
        ("copy-settings-config-path-pending", DIAGNOSTICS_CONFIG),
    ] {
        click(cx, button)?;
        assert_eq!(
            cx.update(|_, app| app.read_from_clipboard()?.text())
                .as_deref(),
            Some(expected),
        );
        assert_notice(cx, "studio-notice-diagnostics", "Path copied.", true)?;
        click(cx, "dismiss-studio-notice-diagnostics")?;
    }
    click(cx, "settings-copy-diagnostics")?;
    let report = cx.update(|_, app| app.read_from_clipboard()?.text())?;
    assert!(
        report
            .contains("Sync · uploading · preview=false · stopping=false · rejected=2 · failed=1")
    );
    assert!(!report.contains("fixture-private") && !report.contains("987654321"));
    assert_notice(cx, "studio-notice-diagnostics", "Diagnostics copied.", true)?;
    assert!(!studio.read_with(cx, |studio, _| studio.copied_activity));
    check_activity_copy_parity(&studio, cx, app, report)
}

fn check_storage_menu(cx: &mut VisualTestContext) -> Option<()> {
    let rendered: serde_json::Value = serde_json::from_str(&tree(cx)?).ok()?;
    for section in Section::ALL {
        assert!(
            rendered["nodes"].as_object()?.values().any(|node| {
                node["aria"]["role"] == "TreeItem"
                    && node["aria"]["label"] == section.navigation_label()
            }),
            "missing {section:?} in native Settings navigation"
        );
    }
    Some(())
}

fn check_pending_storage_diagnostics(
    pane: &Entity<SettingsPane>,
    cx: &mut VisualTestContext,
) -> Option<()> {
    pane.update(cx, |pane, cx| {
        pane.app = None;
        pane.refreshing = true;
        cx.notify();
    });
    redraw(cx);
    select_page(cx, Section::Storage);
    assert!(cx.debug_bounds("settings-db-path-pending").is_some());
    assert!(cx.debug_bounds("settings-config-path-pending").is_some());
    let pending = tree(cx)?;
    assert!(pending.contains("Checking Studio status…"));
    assert!(!pending.contains(DIAGNOSTICS_DB) && !pending.contains(DIAGNOSTICS_CONFIG));
    cx.update(|_, app| {
        app.write_to_clipboard(gpui::ClipboardItem::new_string(DIAGNOSTICS_SENTINEL.into()));
    });
    click(cx, "settings-copy-diagnostics")?;
    assert_eq!(
        cx.update(|_, app| app.read_from_clipboard()?.text())
            .as_deref(),
        Some(DIAGNOSTICS_SENTINEL)
    );
    assert!(cx.debug_bounds("studio-notice-diagnostics").is_none());

    Some(())
}

fn check_activity_copy_parity(
    studio: &Entity<StudioRoot>,
    cx: &mut VisualTestContext,
    app: AppStateDto,
    report: String,
) -> Option<()> {
    let dashboard = studio.read_with(cx, |studio, _| studio.dashboard.clone());
    cx.simulate_keystrokes("ctrl-j");
    redraw(cx);
    dashboard.update(cx, |pane, cx| {
        pane.app = Some(app);
        cx.notify();
    });
    redraw(cx);
    let active_viewport = cx.debug_bounds("scrollbar-overlay")?;
    scroll_at(cx, active_viewport.center(), -1_500.);
    cx.update(|_, app| {
        app.write_to_clipboard(gpui::ClipboardItem::new_string(DIAGNOSTICS_SENTINEL.into()));
    });
    click(cx, "copy-diagnostics")?;
    assert_eq!(
        cx.update(|_, app| app.read_from_clipboard()?.text()),
        Some(report)
    );
    assert!(studio.read_with(cx, |studio, _| studio.copied_activity));
    assert!(cx.debug_bounds("studio-notice-diagnostics").is_none());
    assert!(cx.debug_bounds("activity-copy-notice").is_some());
    assert!(tree(cx)?.contains("Diagnostics copied."));
    cx.simulate_keystrokes("ctrl-j");
    redraw(cx);
    assert!(!studio.read_with(cx, |studio, _| studio.copied_activity));
    assert!(cx.debug_bounds("activity-copy-notice").is_none());
    assert_notice(cx, "studio-notice-diagnostics", "Diagnostics copied.", true)?;
    Some(())
}

fn diagnostics_snapshot() -> AppStateDto {
    use w2g_desktop::types::{ActiveJobDto, JobKind, JobPhase, JobProgressDto};
    let mut app = fixture();
    app.auth.gp_auth_detail = "fixture-private-token".into();
    app.auth.weibo_detail = "fixture-private-cookie".into();
    app.active_jobs.push(ActiveJobDto {
        id: 987_654_321,
        run_id: None,
        kind: JobKind::Sync,
        started_at: "fixture-private-time".into(),
        stop_requested: false,
        dry_run: false,
        scope: Some("fixture-private-scope".into()),
        progress: JobProgressDto {
            phase: JobPhase::Uploading,
            message: "fixture-private-error".into(),
            album: Some("Album Mẫu fixture-private".into()),
            uid: Some("fixture-private-uid".into()),
            photos_rejected: 2,
            photos_failed: 1,
            ..JobProgressDto::default()
        },
    });
    app.active_job = app.active_jobs.first().cloned();
    app
}
