//! Motion checks in the real Settings host with in-memory credentials and offline drivers.

use super::*;
use gpui::{Focusable, Pixels};
use gpui_component::{ActiveTheme as _, WindowExt as _};
use std::time::Duration;
use w2g_desktop::types::LiveWatchState;

fn tick(cx: &mut VisualTestContext, millis: u64) -> usize {
    cx.background_executor
        .advance_clock(Duration::from_millis(millis));
    let frames = cx.update(|window, app| window.simulate_next_frame(app));
    cx.run_until_parked();
    frames
}

fn reduced(cx: &mut VisualTestContext, reduced: bool) {
    cx.update(|window, app| {
        window.simulate_next_frame(app);
        app.set_reduce_motion(reduced);
        window.refresh();
    });
    cx.run_until_parked();
}

fn top(cx: &mut VisualTestContext, id: &'static str) -> Pixels {
    cx.debug_bounds(id)
        .unwrap_or_else(|| panic!("missing {id}"))
        .top()
}

fn rail(cx: &mut VisualTestContext) -> (f32, f32) {
    cx.update(|window, app| {
        let scale = window.scale_factor();
        let rem = window.rem_size().scale(scale).0;
        let quads = window.painted_quads();
        let row = quads
            .iter()
            .find(|q| {
                q.background.as_solid() == Some(app.theme().sidebar_accent)
                    && q.bounds.size.width.0 > rem * 5.
                    && q.bounds.size.height.0 > rem
            })
            .expect("Kit active item fill");
        let pill = quads
            .iter()
            .find(|q| {
                q.background.as_solid() == Some(app.theme().primary)
                    && q.bounds.origin.x < row.bounds.origin.x
                    && q.bounds.size.width.0 <= rem * 0.25
                    && q.bounds.size.height.0 > rem * 0.5
            })
            .expect("settings-rail-indicator");
        (row.bounds.center().y.0, pill.bounds.center().y.0)
    })
}

#[gpui::test]
fn settings_rail_tracks_keyboard_selection_and_direction_then_stops(cx: &mut TestAppContext) {
    let (pane, cx, _temp) = mount_settings_host(cx, Arc::default()).unwrap();
    reduced(cx, false);
    let (row, start) = rail(cx);
    assert!((row - start).abs() <= 1.);
    let focus = pane.read_with(cx, |pane, app| pane.settings.focus_handle(app));
    cx.update(|window, app| focus.focus(window, app));
    cx.simulate_keystrokes("tab end enter");
    redraw(cx);
    let (target, first) = rail(cx);
    assert!(target > row && first == start);
    let down = top(cx, "settings-storage-content");
    assert!(tick(cx, 45) > 0);
    let (_, moving) = rail(cx);
    assert!(moving > start && moving < target);
    assert!(tick(cx, 600) > 0);
    assert!((rail(cx).1 - target).abs() <= 1.);
    assert!(down > top(cx, "settings-storage-content"));
    assert_eq!(tick(cx, 500), 0);
    cx.simulate_keystrokes("home enter");
    redraw(cx);
    let up = top(cx, "settings-at-login");
    assert!(tick(cx, 600) > 0);
    assert!(up < top(cx, "settings-at-login"));
    assert_eq!(tick(cx, 500), 0);
    pane.update_in(cx, |pane, window, cx| {
        pane.settings
            .update(cx, |state, cx| state.set_query("diagnostics", window, cx));
    });
    redraw(cx);
    assert_eq!(pane.read_with(cx, |pane, _| pane.section_epoch), 2);
    let (filtered, indicator) = rail(cx);
    assert!((filtered - indicator).abs() <= 1.);
    reduced(cx, true);
    pane.update_in(cx, |pane, window, cx| {
        pane.open_section(Section::Schedule, window, cx)
    });
    redraw(cx);
    let (row, pill) = rail(cx);
    assert!((row - pill).abs() <= 1.);
    assert_eq!(tick(cx, 500), 0);
}

#[gpui::test]
fn preview_actions_enter_once_and_unmount_on_cancel(cx: &mut TestAppContext) {
    let (pane, cx, _temp) = mount_settings_host(cx, Arc::default()).unwrap();
    pane.update_in(cx, |pane, window, cx| {
        pane.open_section(Section::Appearance, window, cx)
    });
    redraw(cx);
    reduced(cx, false);
    let preview = |pane: &mut SettingsPane, cx: &mut Context<'_, SettingsPane>| {
        let mut style = Style::current(cx);
        style.size = 18;
        pane.preview(style, cx);
    };
    pane.update(cx, preview);
    redraw(cx);
    let start = top(cx, "apply-style");
    assert!(tick(cx, 32) > 0);
    let mid = top(cx, "apply-style");
    assert!(tick(cx, 150) > 0);
    let end = top(cx, "apply-style");
    assert!(start > mid && mid > end);
    pane.update(cx, preview);
    redraw(cx);
    assert_eq!(end, top(cx, "apply-style"));
    click(cx, "cancel-style").unwrap();
    assert!(cx.debug_bounds("apply-style").is_none());
    assert!(!tree(cx).unwrap().contains("Cancel preview"));
    reduced(cx, true);
    pane.update(cx, preview);
    redraw(cx);
    assert_eq!(top(cx, "apply-style"), end);
    click(cx, "cancel-style").unwrap();
    assert!(cx.debug_bounds("cancel-style").is_none());
    assert_eq!(tick(cx, 500), 0);
}

#[gpui::test]
fn trash_rule_disclosure_settles_and_respects_reduced_motion(cx: &mut TestAppContext) {
    let (pane, cx, _temp) = mount_settings_host(cx, Arc::default()).unwrap();
    cx.simulate_resize(size(px(1200.), px(1500.)));
    pane.update_in(cx, |pane, window, cx| {
        pane.open_section(
            Section::Library(w2g_desktop::config_service::ConfigGroup::Search),
            window,
            cx,
        )
    });
    redraw(cx);
    reduced(cx, false);
    let toggle = |cx: &mut VisualTestContext| {
        let bounds = cx.debug_bounds("shared-limit-albums").unwrap();
        cx.simulate_click(
            gpui::point(bounds.left() + px(10.), bounds.center().y),
            Modifiers::default(),
        );
        redraw(cx);
    };
    let closed = top(cx, "trash-scope");
    toggle(cx);
    assert!(tick(cx, 40) > 0);
    let mid = top(cx, "trash-scope");
    assert!(tick(cx, 600) > 0);
    let open = top(cx, "trash-scope");
    assert!(mid < open && open > closed);
    assert_eq!(tick(cx, 500), 0);
    reduced(cx, true);
    toggle(cx);
    assert_eq!(top(cx, "trash-scope"), closed);
    assert_eq!(tick(cx, 500), 0);
}

fn halo(cx: &mut VisualTestContext) -> Option<f32> {
    cx.update(|window, app| {
        let primary = app.theme().primary;
        let rem = window.rem_size().scale(window.scale_factor()).0;
        window.painted_quads().into_iter().find_map(|q| {
            let border = q.border_color;
            (q.border_widths != Default::default()
                && q.bounds.size.width.0 <= rem
                && border.h == primary.h
                && border.s == primary.s
                && border.l == primary.l
                && border.a > 0.
                && border.a < primary.a)
                .then_some(border.a)
        })
    })
}

#[gpui::test]
fn auth_and_watch_halos_only_run_while_active(cx: &mut TestAppContext) {
    let (pane, cx, _temp) = mount_settings_host(cx, Arc::default()).unwrap();
    reduced(cx, false);
    let auth = |cx: &mut VisualTestContext, status| {
        pane.update(cx, |pane, cx| {
            pane.app.as_mut().unwrap().auth.weibo_status = status;
            cx.notify();
        });
        redraw(cx);
    };
    auth(cx, ConnectionStatus::Checking);
    let alpha = halo(cx).expect("auth check");
    tick(cx, 70);
    assert!(halo(cx).unwrap() < alpha);
    reduced(cx, true);
    assert!(halo(cx).is_none());
    assert_eq!(tick(cx, 500), 0);
    reduced(cx, false);
    auth(cx, ConnectionStatus::Configured);
    assert!(halo(cx).is_none());
    assert_eq!(tick(cx, 500), 0);
    pane.update_in(cx, |pane, window, cx| {
        pane.open_section(Section::Schedule, window, cx)
    });
    redraw(cx);
    tick(cx, 650);
    for (enabled, state, active) in [
        (false, LiveWatchState::Watching, false),
        (true, LiveWatchState::Watching, true),
        (true, LiveWatchState::Polling, true),
        (true, LiveWatchState::Syncing, true),
        (true, LiveWatchState::Backoff, false),
    ] {
        pane.update(cx, |pane, cx| {
            let watch = &mut pane.app.as_mut().unwrap().live_watch;
            watch.enabled = enabled;
            watch.state = state;
            cx.notify();
        });
        redraw(cx);
        tick(cx, 180);
        assert_eq!(halo(cx).is_some(), active, "{state:?}");
        reduced(cx, true);
        assert!(halo(cx).is_none());
        assert_eq!(tick(cx, 500), 0);
        reduced(cx, false);
    }
    assert_eq!(tick(cx, 500), 0);
}

fn assert_slide(cx: &mut VisualTestContext) {
    let start = top(cx, "dialog-0");
    assert!(tick(cx, 220) > 0);
    let dy = top(cx, "dialog-0") - start;
    assert!(
        dy > Pixels::default() && dy < cx.update(|w, _| w.rem_size() * 0.5),
        "{dy:?}"
    );
}

fn assert_phase(cx: &mut VisualTestContext, body: &'static str) {
    let start = top(cx, body) - top(cx, "dialog-0");
    assert!(tick(cx, 160) > 0);
    let end = top(cx, body) - top(cx, "dialog-0");
    assert!(start > end && start - end <= cx.update(|w, _| w.rem_size() * 0.3));
}

#[gpui::test]
fn qr_motion_tracks_scan_and_drops_live_halo_during_exit(cx: &mut TestAppContext) {
    use image::{ImageFormat, RgbaImage};
    let mut png = Vec::new();
    RgbaImage::new(24, 24)
        .write_to(&mut std::io::Cursor::new(&mut png), ImageFormat::Png)
        .unwrap();
    let driver = Arc::new(qr_test_driver::StubQrDriver {
        png,
        starts: Default::default(),
        last_stop: Default::default(),
        serialized: String::new(),
    });
    let (_, cx, _temp) = mount_qr_settings_pane(cx, Arc::default(), &driver).unwrap();
    reduced(cx, false);
    click(cx, "weibo-qr-signin").unwrap();
    assert_slide(cx);
    assert!(cx.debug_bounds("weibo-qr-expired-frame").is_some());
    assert!(halo(cx).is_none());
    click(cx, "weibo-qr-refresh").unwrap();
    assert_phase(cx, "weibo-qr-dialog-body");
    assert!(halo(cx).is_some());
    click(cx, "weibo-qr-cancel").unwrap();
    assert!(!cx.update(|window, app| window.has_active_dialog(app)));
    assert!(halo(cx).is_none());
    tick(cx, 220);
    assert!(cx.debug_bounds("weibo-qr-dialog-body").is_none());
}

#[gpui::test]
fn google_motion_tracks_verification_and_stops_at_confirmation(cx: &mut TestAppContext) {
    use google_test_driver::{StepBehavior, StubGoogleDriver, sample_gp_cred};
    use w2g_gphotos::embedded_auth::VerifiedGooglePhotosAuth;
    let verified = VerifiedGooglePhotosAuth::from_verified_credential(&sample_gp_cred(
        "motion@example.com",
        "aas_et/FakeVerifiedCredential",
    ))
    .unwrap();
    let driver = Arc::new(StubGoogleDriver {
        steps: std::sync::Mutex::new([StepBehavior::Verify(verified)].into()),
        seen_tokens: Default::default(),
    });
    let (pane, cx, _temp) = mount_google_settings_pane(cx, Arc::default(), driver).unwrap();
    reduced(cx, false);
    click(cx, "google-photos-signin").unwrap();
    assert_slide(cx);
    // Hold the intermediate state for a full frame; the offline driver completes
    // within the same input turn when the real Verify button is clicked below.
    let phase = |cx: &mut VisualTestContext, phase| {
        pane.update(cx, |pane, cx| {
            pane.google_signin.as_mut().unwrap().phase = phase;
            cx.notify();
        });
        redraw(cx);
    };
    phase(cx, crate::google_auth::GoogleAuthDialogPhase::Verifying);
    assert_phase(cx, "google-auth-dialog-body");
    assert!(halo(cx).is_some());
    phase(
        cx,
        crate::google_auth::GoogleAuthDialogPhase::Input { error: None },
    );
    submit_google_token(&pane, cx, "oauth2_4/0ASyntheticStudioMotionToken999").unwrap();
    assert!(cx.debug_bounds("google-auth-verified-card").is_some());
    assert_phase(cx, "google-auth-dialog-body");
    assert!(halo(cx).is_none());
    click(cx, "google-auth-back").unwrap();
    assert_phase(cx, "google-auth-dialog-body");
    cx.simulate_keystrokes("escape");
    tick(cx, 220);
    assert!(cx.debug_bounds("google-auth-dialog-body").is_none());
}
