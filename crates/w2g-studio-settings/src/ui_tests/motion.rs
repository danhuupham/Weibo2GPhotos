//! Motion checks in the real Settings host with in-memory credentials and offline drivers.

use super::*;
use gpui::{Focusable, Pixels};
use gpui_component::ActiveTheme as _;
#[cfg(windows)]
use gpui_component::WindowExt as _;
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

fn active_sidebar_row(cx: &mut VisualTestContext) -> gpui::Quad {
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
        // GPUI paints rounded fills as a square interior plus masked corner
        // strips with identical bounds and color. Scene order is not stable
        // across renderers, so inspect all fragments of this exact row.
        assert!(
            quads.iter().any(|fragment| {
                fragment.bounds == row.bounds
                    && fragment.background == row.background
                    && fragment.corner_radii.top_left.0 > 0.
            }),
            "selected Settings item must paint a rounded edge"
        );
        assert!(
            !quads.iter().any(|q| {
                q.background.as_solid() == Some(app.theme().primary)
                    && q.bounds.left() < row.bounds.left()
                    && q.bounds.size.width.0 <= rem * 0.25
                    && q.bounds.size.height.0 > rem * 0.5
            }),
            "selection belongs to the row, not the sidebar edge"
        );
        *row
    })
}

#[gpui::test]
fn settings_sidebar_selection_follows_description_matches(cx: &mut TestAppContext) {
    let (pane, cx, _temp) = mount_settings_host(cx, Arc::default()).unwrap();
    let focus = pane.read_with(cx, |pane, app| pane.settings.focus_handle(app));
    cx.update(|window, app| focus.focus(window, app));
    cx.simulate_input("fi");
    redraw(cx);
    let visible =
        |cx: &mut VisualTestContext| pane.read_with(cx, |pane, _| pane.visible_page.get());
    // Only the Window size description matches on Appearance ("does not fit").
    assert_eq!(visible(cx), Some(Section::Appearance));
    let photos = Section::Library(w2g_desktop::config_service::ConfigGroup::Photos);
    let mut previous = active_sidebar_row(cx).bounds;
    let cleanup = Section::Library(w2g_desktop::config_service::ConfigGroup::Search);
    // A visible Cleanup control now also matches "fi" ("Edit custom filters").
    for (keys, page) in [
        ("tab down enter", photos),
        ("down enter", cleanup),
        ("down enter", Section::Storage),
    ] {
        cx.simulate_keystrokes(keys);
        redraw(cx);
        assert_eq!(visible(cx), Some(page));
        let row = active_sidebar_row(cx).bounds;
        // The Kit may place adjoining section and standalone rows flush; their
        // targets must still be distinct and non-overlapping.
        assert!(
            row.top() >= previous.bottom(),
            "{page:?}: {previous:?} -> {row:?}"
        );
        previous = row;
    }
    // Kit trims the query and keeps matches on both sides of Appearance.
    pane.update_in(cx, |pane, window, cx| {
        pane.settings
            .update(cx, |state, cx| state.set_query("  IN  ", window, cx));
    });
    redraw(cx);
    for (keys, page) in [
        ("home enter", Section::General),
        ("down enter", Section::Appearance),
        ("down enter", Section::Connections),
    ] {
        cx.simulate_keystrokes(keys);
        redraw(cx);
        assert_eq!(visible(cx), Some(page));
        active_sidebar_row(cx);
    }
}

#[gpui::test]
fn settings_selection_clips_to_scrolled_sidebar(cx: &mut TestAppContext) {
    let (_pane, cx, _temp) = mount_settings_host(cx, Arc::default()).unwrap();
    let row = active_sidebar_row(cx);
    let (scale, rem) = cx.update(|window, _| (window.scale_factor(), window.rem_size()));
    let center = row.bounds.center().y.0 / scale;
    let height = center - 12.;
    cx.simulate_resize(size(px(1200.), px(height)));
    redraw(cx);
    // Kit's search header is pt_3 + h_8. A rounded row's mask is not its viewport.
    let header = f32::from(rem * 2.75);
    let mut offset = 0.;
    // Leave the center just outside each edge, with part of the pill still visible.
    for target in [height + 2., header - 2.] {
        let next = center - target;
        cx.simulate_event(gpui::ScrollEvent {
            position: gpui::point(
                px(row.bounds.center().x.0 / scale),
                px((height + header) / 2.),
            ),
            delta: gpui::ScrollDelta::Pixels(gpui::point(px(0.), px(offset - next))),
            ..Default::default()
        });
        offset = next;
        redraw(cx);
        let row = active_sidebar_row(cx);
        let edge = px(if target > height { height } else { header }).scale(scale);
        assert!(row.bounds.top() < edge && edge < row.bounds.bottom());
        // GPUI splits each rounded fill into an interior and masked edge strips.
        let visible = cx
            .update(|window, _| window.painted_quads())
            .iter()
            .filter(|q| q.bounds == row.bounds && q.background == row.background)
            .map(|q| q.content_mask.bounds)
            .reduce(|a, b| a.union(&b))
            .unwrap();
        assert_eq!(
            if target > height {
                visible.bottom()
            } else {
                visible.top()
            },
            edge
        );
    }
}

#[gpui::test]
fn settings_selection_is_immediate_while_content_slides_then_stops(cx: &mut TestAppContext) {
    let (pane, cx, _temp) = mount_settings_host(cx, Arc::default()).unwrap();
    reduced(cx, false);
    let start = active_sidebar_row(cx).bounds;
    let focus = pane.read_with(cx, |pane, app| pane.settings.focus_handle(app));
    cx.update(|window, app| focus.focus(window, app));
    cx.simulate_keystrokes("tab end enter");
    redraw(cx);
    let target = active_sidebar_row(cx).bounds;
    assert!(target.top() > start.bottom());
    let down = top(cx, "settings-storage-content");
    assert!(tick(cx, 45) > 0);
    assert_eq!(active_sidebar_row(cx).bounds, target);
    assert!(tick(cx, 600) > 0);
    assert_eq!(active_sidebar_row(cx).bounds, target);
    assert!(down > top(cx, "settings-storage-content"));
    assert_eq!(tick(cx, 500), 0);
    cx.simulate_keystrokes("home enter");
    redraw(cx);
    let first = active_sidebar_row(cx).bounds;
    assert!(first.bottom() < start.top());
    let up = top(cx, "settings-general-content");
    assert!(tick(cx, 600) > 0);
    assert!(up < top(cx, "settings-general-content"));
    assert_eq!(tick(cx, 500), 0);
    pane.update_in(cx, |pane, window, cx| {
        pane.settings
            .update(cx, |state, cx| state.set_query("diagnostics", window, cx));
    });
    redraw(cx);
    assert_eq!(pane.read_with(cx, |pane, _| pane.section_epoch), 2);
    assert_eq!(
        pane.read_with(cx, |p, _| p.visible_page.get()),
        Some(Section::Storage)
    );
    assert_eq!(active_sidebar_row(cx).bounds, first);
    reduced(cx, true);
    pane.update_in(cx, |pane, window, cx| {
        pane.open_section(Section::Schedule, window, cx)
    });
    redraw(cx);
    assert!(active_sidebar_row(cx).bounds.top() > start.bottom());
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
    assert!(!cx.update(|_, app| app.reduce_motion()));
    assert_eq!(tick(cx, 0), 0);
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

// The General startup configuration feedback is only rendered on Windows.
#[cfg(windows)]
#[gpui::test]
fn feedback_unmounts_without_an_exit_frame(cx: &mut TestAppContext) {
    let (pane, cx, _temp) = mount_settings_host(cx, Arc::default()).unwrap();
    pane.update_in(cx, |pane, window, cx| {
        pane.open_section(Section::General, window, cx);
        pane.general_error = Some("Save failed".into());
    });
    redraw(cx);
    reduced(cx, false);
    tick(cx, 600);
    let unavailable = |cx: &mut VisualTestContext, enabled: bool| {
        pane.update(cx, |pane, cx| {
            pane.app.as_mut().unwrap().config_error = enabled.then(|| "Invalid config".into());
            cx.notify();
        });
        redraw(cx);
    };
    unavailable(cx, true);
    assert!(tick(cx, 150) > 0);
    assert!(tree(cx).unwrap().contains("Configuration unavailable"));
    assert_eq!(tick(cx, 0), 0);
    unavailable(cx, false);
    assert_eq!(tick(cx, 0), 0);
    assert!(!tree(cx).unwrap().contains("Configuration unavailable"));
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
    tick(cx, 600);
    let closed = top(cx, "trash-scope");
    toggle(cx);
    let open = top(cx, "trash-scope");
    assert!(open > closed);
    assert!(tick(cx, 40) > 0);
    assert_eq!(top(cx, "trash-scope"), open);
    assert!(tick(cx, 600) > 0);
    assert!(tree(cx).unwrap().contains("Included albums"));
    assert_eq!(tick(cx, 0), 0);
    toggle(cx);
    assert_eq!(top(cx, "trash-scope"), closed);
    assert!(!tree(cx).unwrap().contains("Included albums"));
    // Kit still animates the checkbox mark independently of the input.
    tick(cx, 600);
    assert_eq!(tick(cx, 0), 0);
    reduced(cx, true);
    toggle(cx);
    assert_eq!(top(cx, "trash-scope"), open);
    toggle(cx);
    assert_eq!(top(cx, "trash-scope"), closed);
    assert_eq!(tick(cx, 0), 0);
}

#[gpui::test]
fn trash_keyword_filters_unmount_without_an_exit_frame(cx: &mut TestAppContext) {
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
    click(cx, "library-add").unwrap();
    cx.simulate_input("poster");
    cx.simulate_keystrokes("tab");
    reduced(cx, false);
    tick(cx, 600);
    let toggle = |cx: &mut VisualTestContext| {
        cx.simulate_keystrokes("enter");
        cx.simulate_event(gpui::KeyUpEvent {
            keystroke: gpui::Keystroke::parse("enter").unwrap(),
        });
        redraw(cx);
    };
    toggle(cx);
    let start = top(cx, "keyword-limit-0");
    assert!(tick(cx, 150) > 0);
    assert!(top(cx, "keyword-limit-0") > start);
    assert!(tree(cx).unwrap().contains("Hide filters"));
    assert_eq!(tick(cx, 0), 0);
    toggle(cx);
    assert_eq!(tick(cx, 0), 0);
    assert!(cx.debug_bounds("keyword-limit-0").is_none());
    assert!(tree(cx).unwrap().contains("Album filters"));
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
    for (enabled, state, invalid, dot, pulse) in [
        (false, LiveWatchState::Watching, false, false, false),
        (true, LiveWatchState::Watching, false, true, false),
        (true, LiveWatchState::Polling, false, true, true),
        (true, LiveWatchState::Syncing, false, true, true),
        (true, LiveWatchState::Backoff, false, false, false),
        (true, LiveWatchState::Polling, true, false, false),
        (true, LiveWatchState::Watching, true, false, false),
    ] {
        pane.update(cx, |pane, cx| {
            let app = pane.app.as_mut().unwrap();
            app.config_error = invalid.then(|| "Invalid configuration".into());
            let watch = &mut app.live_watch;
            watch.enabled = enabled;
            watch.state = state;
            watch.next_check_at = Some("2099-12-31 09:00:00".into());
            cx.notify();
        });
        redraw(cx);
        tick(cx, 180);
        assert_eq!(
            cx.debug_bounds("settings-watch-pulse-dot").is_some(),
            dot,
            "{state:?}"
        );
        assert_eq!(
            cx.debug_bounds("settings-watch-pulse").is_some(),
            pulse,
            "{state:?}"
        );
        assert_eq!(tick(cx, 500), 0, "{state:?}, config error: {invalid}");
        reduced(cx, true);
        assert!(cx.debug_bounds("settings-watch-pulse").is_none());
        assert_eq!(tick(cx, 500), 0);
        reduced(cx, false);
    }
    assert_eq!(tick(cx, 500), 0);
}

#[cfg(windows)]
fn assert_slide(cx: &mut VisualTestContext) {
    let start = top(cx, "dialog-0");
    assert!(tick(cx, 220) > 0);
    let dy = top(cx, "dialog-0") - start;
    assert!(
        dy > Pixels::default() && dy < cx.update(|w, _| w.rem_size() * 0.5),
        "{dy:?}"
    );
}

#[cfg(windows)]
fn assert_phase(cx: &mut VisualTestContext, body: &'static str) {
    let start = top(cx, body) - top(cx, "dialog-0");
    assert!(tick(cx, 160) > 0);
    let end = top(cx, body) - top(cx, "dialog-0");
    assert!(start > end && start - end <= cx.update(|w, _| w.rem_size() * 0.3));
}

#[cfg(windows)]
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

#[cfg(windows)]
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
