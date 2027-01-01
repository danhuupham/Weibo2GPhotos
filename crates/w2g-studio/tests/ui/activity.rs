//! GPUI UI tests for the Studio Activity sheet.

use gpui::{Bounds, Entity, Modifiers, Pixels, TestAppContext, VisualTestContext, point, px, size};
use std::sync::Arc;
use w2g_core::credentials::MemoryCredentialStore;
use w2g_desktop::types::{
    ActiveJobDto, AppStateDto, JobKind, JobOutcomeCounts, JobOutcomeKind, JobText,
    LastJobOutcomeDto,
};
use w2g_desktop::{
    runtime::DesktopRuntime,
    types::{
        AuthStatusDto, JobOutcomeDetails, JobPhase, JobProgressDto, LiveWatchStatusDto, ScheduleDto,
    },
};
use w2g_studio::StudioRoot;
use w2g_studio_core::{
    diagnostics::diagnostics,
    locale::Language,
    notices::{NoticeEvent, NoticeLevel, NoticeSource},
    preferences::Style,
    route::Workspace,
    theme,
};
use w2g_studio_monitor::dashboard::DashboardPane;

const GLOBAL: &str = "Synthetic global Sync status";
const PRIVATE: &str = "Synthetic private diagnostic path";
const ACTIVE_SCOPE: &str = "Synthetic selected account";
const TERMINAL_SCOPE: &str = "Synthetic selected album";

#[gpui::test]
fn closing_activity_preserves_keyboard_and_pointer_callers(cx: &mut TestAppContext) {
    let temp = tempfile::tempdir().expect("temporary Studio");
    let runtime = DesktopRuntime::with_credential_store(
        temp.path().to_path_buf(),
        temp.path().join("config.toml"),
        temp.path().join("state.sqlite3"),
        Arc::new(MemoryCredentialStore::default()),
        Arc::new(|| {}),
        Arc::new(|| {}),
    );
    let (root, cx) = cx.add_window_view(|window, cx| StudioRoot::in_kit(runtime, true, window, cx));
    let studio = root.read_with(cx, |root, _| StudioRoot::entity(root).unwrap());
    cx.simulate_accessibility_activation();
    cx.run_until_parked();

    // Root shortcuts keep the root focused after dismissal.
    cx.simulate_keystrokes("alt-2 ctrl-j");
    assert!(studio.read_with(cx, |studio, _| studio.activity_open));
    cx.simulate_keystrokes("escape");
    cx.update(|window, app| assert!(studio.read(app).focus.is_focused(window)));

    // The title-bar close control belongs to Kit, not the Activity body.
    // Ctrl+J must still close the native Sheet from that focus path.
    cx.simulate_keystrokes("ctrl-j");
    for _ in 0..24 {
        let focused_close = activity_tree(cx)
            .and_then(|tree| serde_json::from_str::<serde_json::Value>(&tree).ok())
            .is_some_and(|tree| {
                tree["gpui_focus"]
                    .as_str()
                    .is_some_and(|id| tree["nodes"][id]["aria"]["label"].as_str() == Some("Close"))
            });
        if focused_close {
            break;
        }
        cx.simulate_keystrokes("tab");
    }
    let tree: serde_json::Value =
        serde_json::from_str(&activity_tree(cx).expect("native sheet tree")).unwrap();
    let focused = tree["gpui_focus"].as_str().expect("focused Sheet close");
    assert_eq!(
        tree["nodes"][focused]["aria"]["label"].as_str(),
        Some("Close")
    );
    cx.simulate_keystrokes("ctrl-j");
    assert!(!studio.read_with(cx, |studio, _| studio.activity_open));
    cx.update(|window, app| assert!(studio.read(app).focus.is_focused(window)));

    // A shortcut or pointer click from an input must still restore that input.
    cx.simulate_keystrokes("alt-6");
    super::settings::focus_search(cx);
    let input = cx.update(|window, app| window.focused(app).expect("focused search"));
    for pointer in [false, true] {
        if pointer {
            click_activity(cx, "open-activity").expect("click Activity");
        } else {
            cx.simulate_keystrokes("ctrl-j");
        }
        assert!(studio.read_with(cx, |studio, _| studio.activity_open));
        cx.simulate_keystrokes("escape");
        cx.update(|window, _| {
            assert!(input.is_focused(window));
            assert!(window.context_stack().iter().any(|c| c.contains("Input")));
        });
        cx.simulate_keystrokes("3");
        assert_eq!(
            studio.read_with(cx, |studio, _| studio.page),
            Workspace::Settings
        );
    }

    // Actual keyboard activation of the top-bar button, not Activity's shortcut.
    cx.simulate_keystrokes("alt-2 tab tab tab tab tab");
    let enter = gpui::Keystroke::parse("enter").expect("valid activation key");
    press_enter(cx, &enter);
    assert!(studio.read_with(cx, |studio, _| studio.activity_open));
    cx.simulate_keystrokes("alt-3");
    assert_eq!(
        studio.read_with(cx, |studio, _| studio.page),
        Workspace::Photos
    );
    cx.simulate_keystrokes("escape");
    assert!(!studio.read_with(cx, |studio, _| studio.activity_open));
    press_enter(cx, &enter);
    assert!(
        studio.read_with(cx, |studio, _| studio.activity_open),
        "Enter must reopen Activity from its restored button"
    );
    cx.simulate_keystrokes("ctrl-j alt-3");
    assert_eq!(
        studio.read_with(cx, |studio, _| studio.page),
        Workspace::Albums
    );
}

#[gpui::test]
fn copy_diagnostics_stays_in_the_footer_without_shifting_activity_or_leaking_to_other_routes(
    cx: &mut TestAppContext,
) {
    assert!(
        check_activity_copy_notice(cx).is_some(),
        "Activity and its real copy and dismiss controls must mount"
    );
}

fn check_activity_copy_notice(cx: &mut TestAppContext) -> Option<()> {
    let temp = tempfile::tempdir().ok()?;
    let runtime = DesktopRuntime::with_credential_store(
        temp.path().to_path_buf(),
        temp.path().join("config.toml"),
        temp.path().join("state.sqlite3"),
        Arc::new(MemoryCredentialStore::default()),
        Arc::new(|| {}),
        Arc::new(|| {}),
    );
    let (root, cx) = cx.add_window_view(|window, cx| StudioRoot::in_kit(runtime, true, window, cx));
    cx.simulate_resize(size(px(960.), px(560.)));
    cx.simulate_accessibility_activation();
    cx.update(|window, app| {
        let mut style = Style::current(app);
        style.language = Language::Vi;
        style.size = 18;
        style.reduce_motion = true;
        theme::update(app, style, window.appearance());
    });
    cx.run_until_parked();
    let studio = root.read_with(cx, |root, _| StudioRoot::entity(root))?;
    let dashboard = studio.read_with(cx, |studio, _| studio.dashboard.clone());
    dashboard.update(cx, |_, cx| {
        cx.emit(NoticeEvent::Show(
            NoticeSource::Sync,
            NoticeLevel::Success,
            GLOBAL.into(),
        ));
    });
    cx.run_until_parked();
    assert!(cx.debug_bounds("studio-notice-sync").is_some());

    cx.simulate_keystrokes("ctrl-j");
    cx.run_until_parked();
    dashboard.update(cx, |dashboard, cx| {
        dashboard.app = Some(diagnostics_fixture());
        cx.notify();
    });
    cx.run_until_parked();
    assert!(cx.debug_bounds("studio-notice-sync").is_none());
    assert!(cx.debug_bounds("activity-copy-notice").is_none());
    let before_scroll = diagnostics_bounds(cx)?;
    let geometry = scrolled_activity_geometry(cx)?;
    assert_eq!(diagnostics_bounds(cx)?, before_scroll);
    exercise_copy_and_dismiss(cx, &studio, geometry)?;

    assert!(cx.debug_bounds("activity-copy-notice").is_some());
    cx.simulate_keystrokes("escape");
    cx.run_until_parked();
    assert!(cx.debug_bounds("activity-copy-notice").is_none());
    assert!(cx.debug_bounds("studio-notice-sync").is_some());
    cx.simulate_keystrokes("ctrl-j");
    cx.run_until_parked();
    assert!(cx.debug_bounds("activity-copy-notice").is_none());
    Some(())
}

fn exercise_copy_and_dismiss(
    cx: &mut VisualTestContext,
    studio: &Entity<StudioRoot>,
    geometry: ActivityGeometry,
) -> Option<()> {
    let before = diagnostics_bounds(cx)?;
    assert!(before.iter().all(|bounds| {
        bounds.top() >= geometry.viewport.bottom() && bounds.bottom() <= geometry.lane.top()
    }));
    click_activity(cx, "copy-diagnostics")?;
    assert_activity_notice_layout(cx, geometry)?;
    assert_eq!(diagnostics_bounds(cx)?, before);
    let clipboard = cx.update(|_, app| app.read_from_clipboard().and_then(|item| item.text()))?;
    assert_eq!(clipboard, diagnostics(&diagnostics_fixture()));
    assert!(
        clipboard.contains("Studio "),
        "public version stays in the report"
    );
    assert!(
        !clipboard.contains(PRIVATE),
        "private fields never reach the clipboard"
    );
    let sheet_tree = activity_dialog_tree(cx)?;
    assert!(sheet_tree.contains("Đã sao chép chẩn đoán."));
    assert!(!sheet_tree.contains(PRIVATE));
    assert!(!sheet_tree.contains(GLOBAL));
    click_activity(cx, "dismiss-activity-copy")?;
    assert!(cx.debug_bounds("activity-copy-notice").is_none());
    assert_eq!(activity_geometry(cx)?, geometry);
    assert_eq!(diagnostics_bounds(cx)?, before);

    exercise_keyboard_copy_and_dismiss(cx, studio, before, geometry)
}

fn assert_activity_notice_layout(
    cx: &mut VisualTestContext,
    geometry: ActivityGeometry,
) -> Option<()> {
    let notice = cx.debug_bounds("activity-copy-notice")?;
    assert_eq!(activity_geometry(cx)?, geometry);
    let ActivityGeometry { viewport, lane, .. } = geometry;
    assert!(
        notice.left() >= lane.left()
            && notice.right() <= lane.right()
            && notice.top() >= lane.top()
            && notice.bottom() <= lane.bottom(),
        "18px Vietnamese notice {notice:?} must fit in the reserved footer {lane:?}"
    );
    assert!(
        notice.top() >= viewport.bottom(),
        "notice {notice:?} must not occlude the scroll viewport {viewport:?}"
    );
    let dismiss_button = cx.debug_bounds("dismiss-activity-copy")?;
    assert!(
        notice.contains(&dismiss_button.center()),
        "Dismiss button {dismiss_button:?} must be reachable inside notice {notice:?}"
    );
    Some(())
}

fn exercise_keyboard_copy_and_dismiss(
    cx: &mut VisualTestContext,
    studio: &Entity<StudioRoot>,
    before: [Bounds<Pixels>; 2],
    geometry: ActivityGeometry,
) -> Option<()> {
    let (copy, dismiss) = studio.read_with(cx, |studio, _| {
        (
            studio.activity_copy_focus.clone(),
            studio.activity_notice_focus.clone(),
        )
    });
    cx.update(|window, app| copy.focus(window, app));
    cx.run_until_parked();
    let enter = gpui::Keystroke::parse("enter").ok()?;
    press_enter(cx, &enter);
    assert_eq!(diagnostics_bounds(cx)?, before);
    assert_activity_notice_layout(cx, geometry)?;
    cx.simulate_keystrokes("tab tab");
    cx.run_until_parked();
    cx.update(|window, _| assert!(dismiss.is_focused(window)));
    press_enter(cx, &enter);
    cx.update(|window, _| assert!(copy.is_focused(window)));
    assert!(cx.debug_bounds("activity-copy-notice").is_none());
    assert_eq!(activity_geometry(cx)?, geometry);
    assert_eq!(diagnostics_bounds(cx)?, before);
    press_enter(cx, &enter);
    assert_activity_notice_layout(cx, geometry)
}

#[gpui::test]
fn activity_shows_all_lanes_and_partial_results_but_copies_only_typed_fields(
    cx: &mut TestAppContext,
) {
    let temp = tempfile::tempdir().expect("temporary studio");
    let runtime = DesktopRuntime::with_credential_store(
        temp.path().to_path_buf(),
        temp.path().join("config.toml"),
        temp.path().join("state.sqlite3"),
        Arc::new(MemoryCredentialStore::default()),
        Arc::new(|| {}),
        Arc::new(|| {}),
    );
    let (root, cx) =
        cx.add_window_view(|window, cx| StudioRoot::in_kit(runtime.clone(), true, window, cx));
    cx.simulate_resize(size(px(1200.), px(1100.)));
    cx.simulate_accessibility_activation();
    cx.update(|window, app| {
        let mut style = Style::current(app);
        style.language = Language::Vi;
        theme::update(app, style, window.appearance());
    });
    cx.run_until_parked();
    let studio = root
        .read_with(cx, |root, _| StudioRoot::entity(root))
        .expect("Studio");
    let dashboard = studio.read_with(cx, |studio, _| studio.dashboard.clone());
    cx.simulate_keystrokes("ctrl-j");
    cx.run_until_parked();

    dashboard.update(cx, |pane, cx| {
        pane.app = Some(concurrent_activity_fixture());
        cx.notify();
    });
    cx.run_until_parked();
    let tree = activity_tree(cx).expect("render Activity");
    assert!(cx.debug_bounds("activity-job-status").is_none());
    for label in [
        "Kiểm tra cơ sở dữ liệu · đang chờ",
        "Đồng bộ · đang tải lên",
        "Tìm và chuyển vào thùng rác · đang dừng",
        "Không áp dụng được toàn bộ thay đổi",
        "Đã xử lý: 7",
        "Còn lại: 2",
        "Đã bỏ qua: 0",
        "Album: Synthetic private diagnostic path",
        "Phạm vi: Synthetic selected account",
        "Phạm vi: Synthetic selected album",
    ] {
        assert!(tree.contains(label), "Activity lacks {label}");
    }
    assert!(!tree.contains("Đã khớp: 0"), "unknown is not zero");
    assert!(
        cx.debug_bounds("activity-last-error").is_none(),
        "do not repeat the producer's duplicate summary and error"
    );

    click_activity(cx, "copy-diagnostics").expect("copy by visible control");
    let clipboard = cx
        .update(|_, app| app.read_from_clipboard().and_then(|item| item.text()))
        .expect("clipboard text");
    assert_eq!(
        clipboard,
        format!(
            "Studio {} · {}\nWeibo Checking · Google Photos Checking\n\
             Sync · uploading · preview=false · stopping=false · rejected=2 · failed=1\n\
             Check DB · queued · preview=false · stopping=false\n\
             Search & Trash · search_and_trash · preview=false · stopping=true\n\
             Last Sort Order · outcome=apply_incomplete · job-level error=true · stage=set_sort_order · processed=7 · skipped=0 · remaining=2",
            w2g_desktop::updates::CURRENT_VERSION,
            std::env::consts::OS,
        ),
        "clipboard must contain all lanes exactly once, no unknown counts or private data"
    );

    check_producer_copy(&dashboard, cx).expect("localized job details");
    assert!(
        check_terminal_states(&dashboard, cx).is_some(),
        "Activity must render every terminal state and its Copy diagnostics control"
    );
    click_activity(cx, "activity-route-Tài khoản").expect("Accounts navigation");
    assert!(!studio.read_with(cx, |studio, _| studio.activity_open));
    assert!(studio.read_with(cx, |studio, _| studio.page == Workspace::Settings));
    assert_eq!(
        runtime.app_state_sync().activity_jobs().count(),
        0,
        "inspection cannot start a job"
    );
}

fn check_producer_copy(
    dashboard: &Entity<DashboardPane>,
    cx: &mut VisualTestContext,
) -> Option<()> {
    let mut app = concurrent_activity_fixture();
    app.active_jobs[0]
        .progress
        .set_text("Preparing and staging next batch...");
    let mut last = fake_outcome(
        JobOutcomeKind::CompletedWithPhotoFailures,
        JobOutcomeCounts::default(),
    );
    let text = JobText::new(
        "Synced: {} uploaded, {} matched, {} failed",
        ["2".into(), "4".into(), "1".into()],
    );
    last.summary = text.english();
    last.local_summary = Some(Box::new(text));
    // This looks like another Studio label, but is provider-supplied evidence.
    last.error = Some("Preparing and staging next batch...".to_owned());
    app.last_outcome = Some(last);
    let expected_clipboard = diagnostics(&app);
    dashboard.update(cx, |pane, cx| {
        pane.app = Some(app);
        cx.notify();
    });
    cx.run_until_parked();
    let tree = activity_tree(cx)?;
    assert!(tree.contains("Đang chuẩn bị lô tiếp theo…"));
    assert!(tree.contains("Đã đồng bộ: 2 ảnh đã tải lên, 4 ảnh khớp, 1 ảnh lỗi"));
    assert!(
        tree.contains("Preparing and staging next batch..."),
        "an untagged provider detail must remain verbatim"
    );
    assert!(!tree.contains("Synced: 2 uploaded"));
    click_activity(cx, "copy-diagnostics")?;
    let clipboard = cx.update(|_, app| app.read_from_clipboard().and_then(|item| item.text()));
    assert_eq!(clipboard.as_deref(), Some(expected_clipboard.as_str()));
    Some(())
}

fn check_terminal_states(
    dashboard: &Entity<DashboardPane>,
    cx: &mut VisualTestContext,
) -> Option<()> {
    for (kind, label) in [
        (JobOutcomeKind::Completed, "Đã hoàn tất"),
        (
            JobOutcomeKind::CompletedWithPhotoFailures,
            "Đã hoàn tất nhưng có ảnh bị lỗi",
        ),
        (
            JobOutcomeKind::Failed,
            "Tác vụ gần nhất · Tìm và chuyển vào thùng rác · Lỗi",
        ),
        (JobOutcomeKind::RateLimited, "Đã đạt giới hạn yêu cầu"),
        (JobOutcomeKind::ScanIncomplete, "Chưa quét hết"),
        (JobOutcomeKind::MissingSource, "Không tìm thấy nguồn"),
        (
            JobOutcomeKind::NoEligibleSource,
            "Không có nguồn đủ điều kiện",
        ),
        (JobOutcomeKind::NoMatches, "Không có kết quả phù hợp"),
        (JobOutcomeKind::Interrupted, "Bị gián đoạn"),
        (JobOutcomeKind::Cancelled, "Đã hủy"),
        (JobOutcomeKind::LoginRequired, "Cần đăng nhập"),
    ] {
        dashboard.update(cx, |pane, cx| {
            let mut app = diagnostics_fixture();
            app.last_outcome = Some(fake_outcome(kind, JobOutcomeCounts::default()));
            pane.app = Some(app);
            cx.notify();
        });
        cx.run_until_parked();
        let tree = activity_tree(cx)?;
        assert!(tree.contains(label) && tree.contains("Không có tác vụ đang chạy"));
        if kind == JobOutcomeKind::Interrupted {
            click_activity(cx, "copy-diagnostics")?;
            let clipboard =
                cx.update(|_, app| app.read_from_clipboard().and_then(|item| item.text()));
            assert_eq!(
                clipboard,
                Some(format!(
                    "Studio {} · {}\nWeibo Checking · Google Photos Checking\n\
                     Last Sync · outcome=interrupted · job-level error=false · stage=uploading",
                    w2g_desktop::updates::CURRENT_VERSION,
                    std::env::consts::OS,
                ))
            );
        }
    }
    for (error, visible) in [("  ", false), ("Distinct synthetic detail", true)] {
        dashboard.update(cx, |pane, cx| {
            let mut app = diagnostics_fixture();
            let mut result = fake_outcome(JobOutcomeKind::Failed, JobOutcomeCounts::default());
            result.error = Some(error.to_owned());
            app.last_outcome = Some(result);
            pane.app = Some(app);
            cx.notify();
        });
        cx.run_until_parked();
        let tree = activity_tree(cx)?;
        assert!(tree.contains(PRIVATE));
        assert_eq!(cx.debug_bounds("activity-last-error").is_some(), visible);
        assert_eq!(tree.contains("Distinct synthetic detail"), visible);
    }
    Some(())
}

fn concurrent_activity_fixture() -> AppStateDto {
    let mut app = diagnostics_fixture();
    for (id, kind, phase, stopping) in [
        (1, JobKind::Sync, JobPhase::Uploading, false),
        (2, JobKind::CheckDb, JobPhase::Queued, false),
        (3, JobKind::SearchAndTrash, JobPhase::SearchAndTrash, true),
    ] {
        app.active_jobs.push(ActiveJobDto {
            id,
            run_id: None,
            kind,
            scope: (kind == JobKind::Sync).then(|| ACTIVE_SCOPE.to_owned()),
            started_at: PRIVATE.into(),
            stop_requested: stopping,
            dry_run: false,
            progress: JobProgressDto {
                phase,
                album: Some(PRIVATE.into()),
                message: PRIVATE.into(),
                ..JobProgressDto::default()
            },
        });
    }
    app.active_jobs[0].progress.photos_rejected = 2;
    app.active_jobs[0].progress.photos_failed = 1;
    app.active_job = app.active_jobs.first().cloned();
    app.maintenance_job = app.active_jobs.last().cloned();
    let mut last = fake_outcome(
        JobOutcomeKind::ApplyIncomplete,
        JobOutcomeCounts {
            processed: Some(7),
            remaining: Some(2),
            skipped: Some(0),
            ..JobOutcomeCounts::default()
        },
    );
    last.scope = Some(TERMINAL_SCOPE.to_owned());
    app.last_outcome = Some(last);
    app
}

fn fake_outcome(kind: JobOutcomeKind, counts: JobOutcomeCounts) -> LastJobOutcomeDto {
    let (job, phase) = match kind {
        JobOutcomeKind::ApplyIncomplete => (JobKind::SetSortOrder, JobPhase::SetSortOrder),
        JobOutcomeKind::Interrupted | JobOutcomeKind::CompletedWithPhotoFailures => {
            (JobKind::Sync, JobPhase::Uploading)
        }
        JobOutcomeKind::NoMatches => (JobKind::RestoreTrash, JobPhase::RestoreTrash),
        _ => (JobKind::SearchAndTrash, JobPhase::SearchAndTrash),
    };
    LastJobOutcomeDto {
        id: 4,
        kind: job,
        scope: None,
        ok: matches!(
            kind,
            JobOutcomeKind::Completed
                | JobOutcomeKind::CompletedWithPhotoFailures
                | JobOutcomeKind::NoMatches
        ),
        interrupted: kind == JobOutcomeKind::Cancelled,
        details: Some(JobOutcomeDetails {
            kind,
            counts,
            phase: Some(phase),
        }),
        started_at: PRIVATE.into(),
        finished_at: PRIVATE.into(),
        summary: PRIVATE.into(),
        local_summary: None,
        error: matches!(
            kind,
            JobOutcomeKind::Failed | JobOutcomeKind::ApplyIncomplete | JobOutcomeKind::Interrupted
        )
        .then(|| PRIVATE.to_owned()),
    }
}

fn diagnostics_fixture() -> AppStateDto {
    AppStateDto {
        active_jobs: Vec::new(),
        active_job: None,
        maintenance_job: None,
        last_outcome: None,
        external_lock_holder: None,
        sync_start_blocked: None,
        db_exists: false,
        db_path: PRIVATE.into(),
        config_path: PRIVATE.into(),
        config_error: Some(PRIVATE.into()),
        auth: AuthStatusDto {
            gp_auth_detail: PRIVATE.into(),
            ..AuthStatusDto::default()
        },
        schedule: ScheduleDto::default(),
        live_watch: LiveWatchStatusDto::default(),
        album_count: 0,
        rev: 0,
        db_version: String::new(),
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
struct ActivityGeometry {
    viewport: Bounds<Pixels>,
    content: Bounds<Pixels>,
    lane: Bounds<Pixels>,
}

fn activity_geometry(cx: &mut VisualTestContext) -> Option<ActivityGeometry> {
    // Kit Sheet owns the single clipped body. Our selector tracks its
    // intrinsic content; the copy receipt is in Kit's stationary footer.
    Some(ActivityGeometry {
        viewport: cx.debug_bounds("scrollbar-overlay")?,
        content: cx.debug_bounds("studio-activity-scroll")?,
        lane: cx.debug_bounds("activity-notice-lane")?,
    })
}

fn scrolled_activity_geometry(cx: &mut VisualTestContext) -> Option<ActivityGeometry> {
    let before = activity_geometry(cx)?;
    let viewport_height = cx.update(|window, _| window.viewport_size().height);
    assert!(
        before.viewport.bottom() <= before.lane.top(),
        "native Sheet body must stop before the fixed footer"
    );
    assert!(
        before.lane.bottom() <= viewport_height,
        "the fixed footer must remain inside the native client"
    );
    assert!(
        before.content.bottom() > before.viewport.bottom(),
        "fixture overflows {before:?}"
    );
    scroll_activity(cx, before.viewport);

    let after = activity_geometry(cx)?;
    assert_eq!(after.viewport, before.viewport);
    assert_eq!(after.lane, before.lane);
    assert_eq!(after.content.size, before.content.size);
    assert!(
        after.content.top() < before.content.top(),
        "the real wheel must move the Activity content, not the viewport"
    );
    Some(after)
}

fn scroll_activity(cx: &mut VisualTestContext, viewport: Bounds<Pixels>) {
    let position = viewport.center();
    cx.simulate_mouse_move(position, None, Modifiers::none());
    cx.simulate_event(gpui::ScrollEvent {
        position,
        delta: gpui::ScrollDelta::Pixels(point(px(0.), px(-560.))),
        modifiers: Modifiers::none(),
        touch_phase: gpui::TouchPhase::Moved,
        source: gpui::ScrollSource::Pointer,
    });
    cx.run_until_parked();
}

fn diagnostics_bounds(cx: &mut VisualTestContext) -> Option<[Bounds<Pixels>; 2]> {
    Some([
        cx.debug_bounds("copy-diagnostics")?,
        cx.debug_bounds("retry-activity-status")?,
    ])
}

fn click_activity(cx: &mut VisualTestContext, id: &'static str) -> Option<()> {
    let position = cx.debug_bounds(id)?.center();
    cx.simulate_click(position, Modifiers::none());
    cx.run_until_parked();
    Some(())
}

fn press_enter(cx: &mut VisualTestContext, enter: &gpui::Keystroke) {
    cx.simulate_event(gpui::KeyDownEvent {
        keystroke: enter.clone(),
        is_held: false,
        prefer_character_input: false,
    });
    cx.simulate_event(gpui::KeyUpEvent {
        keystroke: enter.clone(),
    });
    cx.run_until_parked();
}

pub(super) fn activity_tree(cx: &mut VisualTestContext) -> Option<String> {
    cx.update(|window, app| {
        window.refresh();
        window.draw(app).clear(app);
        window.debug_a11y_tree_json()
    })
}

fn activity_dialog_tree(cx: &mut VisualTestContext) -> Option<String> {
    let raw = activity_tree(cx)?;
    let tree: serde_json::Value = serde_json::from_str(&raw).ok()?;
    let nodes = tree["nodes"].as_object()?;
    let (root_id, _) = nodes.iter().find(|(_, node)| {
        node["aria"]["role"] == "Dialog"
            && node["aria"]["label"]
                .as_str()
                .is_some_and(|label| matches!(label, "Activity" | "Hoạt động"))
    })?;
    let mut stack = vec![root_id.as_str()];
    let mut subset = serde_json::Map::new();
    while let Some(id) = stack.pop() {
        if subset.contains_key(id) {
            continue;
        }
        let Some(node) = nodes.get(id) else {
            continue;
        };
        subset.insert(id.to_owned(), node.clone());
        if let Some(children) = node["children"].as_array() {
            stack.extend(children.iter().filter_map(serde_json::Value::as_str));
        }
    }
    serde_json::to_string(&subset).ok()
}
