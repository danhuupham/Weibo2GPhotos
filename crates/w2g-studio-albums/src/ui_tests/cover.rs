use crate::cover::grid::{
    COVER_GRID_GAP, COVER_PREVIEW_IMAGE_SELECTOR, MAX_COVER_COLUMNS, MAX_COVER_TILE,
    MIN_COVER_TILE, cell_matches_saved_cover, cover_candidate_preview, cover_grid_metrics,
};
use crate::cover::*;
use crate::{AlbumsPane, Confirmation, Stage};
use gpui::{Context, ElementId, RenderImage, div, prelude::*, px};
use gpui::{
    KeyDownEvent, KeyUpEvent, Keystroke, Modifiers, MouseButton, Render, TestAppContext,
    VisualTestContext, Window, point, size,
};
use image::{Frame, Rgba, RgbaImage};
use std::path::Path;
use std::sync::Arc;
use w2g_core::config::save_config_doc;
use w2g_core::config_profiles::{AlbumEntry, ConfigDocument};
use w2g_core::credentials::MemoryCredentialStore;
use w2g_db::ReadOnlyDb;
use w2g_db::records::CoverSlotKey;
use w2g_desktop::runtime::DesktopRuntime;
use w2g_studio_core::locale::message;
use w2g_studio_core::theme::paint_scope;
use w2g_sync::maint::cover_picker::{PickerAlbum, PickerCell};

#[gpui::test]
fn saved_profile_keeps_destination_draft_and_focus_through_refresh(cx: &mut TestAppContext) {
    use gpui::Focusable;
    use w2g_studio_core::preferences::{Language, Style};
    const ALBUM: &str = "Binding fixture";
    const DESTINATION: &str = "fixture-destination";
    cx.update(|app| {
        let mut style = Style::current(app);
        style.language = Language::En;
        style.size = 18;
        style.reduce_motion = true;
        app.set_global(style);
    });
    let clock = cx.executor();
    let (_home, db_path, albums, cx) =
        open_cover_fixture(cx, &[(ALBUM, "222222")]).expect("open unbound Profile");
    cx.simulate_resize(size(px(960.), px(560.)));
    click_cover_control(cx, "album-stage-1");
    cx.simulate_accessibility_activation();
    let scroll = albums.read_with(cx, |pane, _| pane.stage_scroll.clone());
    scroll.set_offset(point(px(0.), -scroll.max_offset().y));
    draw_album_frame(cx);
    let destination_focus =
        albums.read_with(cx, |pane, app| pane.destination.read(app).focus_handle(app));
    cx.update(|window, app| destination_focus.focus(window, app));
    cx.simulate_input(DESTINATION);
    draw_album_frame(cx);
    let before = (scroll.offset(), scroll.max_offset());
    assert!(before.0.y < px(0.), "scrolled Profile binding form");
    albums.read_with(cx, |pane, app| {
        assert_eq!(
            pane.destination.read(app).value(),
            DESTINATION,
            "typed into the visible field"
        );
    });
    assert!(cx.update(|window, _| destination_focus.is_focused(window)));
    let db_token = w2g_db::db_version_token(&db_path);

    albums.update_in(cx, AlbumsPane::refresh);
    draw_album_frame(cx);
    let mut saw_roster_read = false;
    let mut saw_binding_read = false;
    for _ in 0..256 {
        let (roster_pending, binding_pending) = albums.read_with(cx, |pane, app| {
            assert_eq!(pane.selected.as_deref(), Some(ALBUM));
            assert_eq!(pane.destination.read(app).value(), DESTINATION);
            assert!(pane.confirmation.is_none() && !pane.writing);
            assert!(pane.covers.focused.primary_id.is_none());
            (pane.loading, pane.covers.loading)
        });
        let tree = cx
            .update(|window, _| window.debug_a11y_tree_json())
            .expect("Profile accessibility tree");
        let tree: serde_json::Value = serde_json::from_str(&tree).expect("parse tree");
        let nodes = tree["nodes"].as_object().expect("accessibility nodes");
        assert!(
            nodes.values().any(|node| {
                node["aria"]["role"] == "TextInput"
                    && node["aria"]["label"] == "Google Photos album ID"
                    && node["aria"]["value"] == DESTINATION
            }),
            "retain rendered destination input and unsaved text (roster_pending={roster_pending}, binding_pending={binding_pending})"
        );
        let review_id = format!("{:?}", ElementId::from("review-binding"));
        let review = nodes
            .values()
            .find(|node| node["element_id"] == review_id && node["aria"]["role"] == "Button")
            .expect("retain Review destination control");
        let refreshing = roster_pending || binding_pending;
        assert_eq!(
            review["aria"]["on_action"]
                .as_array()
                .is_some_and(|actions| actions.iter().any(|action| action == "Click")),
            !refreshing,
            "enable review only when both reads finish"
        );
        let status_id = format!("{:?}", ElementId::from("album-binding-refresh"));
        assert_eq!(
            nodes.values().any(|node| {
                node["element_id"] == status_id
                    && node["aria"]["role"] == "Status"
                    && node["aria"]["label"] == "Checking local binding…"
            }),
            refreshing,
            "announce the local read without moving controls"
        );
        assert_eq!((scroll.offset(), scroll.max_offset()), before);
        assert!(cx.update(|window, _| destination_focus.is_focused(window)));
        saw_roster_read |= roster_pending;
        saw_binding_read |= binding_pending;
        if !roster_pending && !binding_pending {
            break;
        }
        assert!(clock.tick(), "refresh must still be runnable");
        draw_album_frame(cx);
    }
    assert!(saw_roster_read && saw_binding_read, "sample both reads");
    albums.read_with(cx, |pane, _| {
        assert!(!pane.loading && !pane.covers.loading, "refresh settled");
        assert!(pane.covers.focus_error.is_none());
    });
    cx.run_until_parked();
    cx.simulate_keystrokes("tab");
    press_enter(cx, &Keystroke::parse("enter").expect("enter"));
    albums.read_with(cx, |pane, _| {
        assert!(
            matches!(
                &pane.confirmation,
                Some(Confirmation::Bind { name, destination, .. })
                    if name == ALBUM && destination == DESTINATION
            ),
            "the retained draft still opens the exact local review"
        );
    });
    cx.simulate_keystrokes("escape");
    albums.read_with(cx, |pane, _| {
        assert!(pane.confirmation.is_none() && !pane.writing);
    });
    assert_eq!(w2g_db::db_version_token(&db_path), db_token);
}

#[gpui::test]
fn cover_apply_and_refresh_feedback_keep_gallery_geometry(cx: &mut TestAppContext) {
    use w2g_studio_core::preferences::{Language, Style};

    for (language, text_size) in [(Language::En, 14), (Language::Vi, 18)] {
        cx.update(|app| {
            let mut style = Style::current(app);
            style.language = language;
            style.size = text_size;
            style.reduce_motion = true;
            app.set_global(style);
        });
        assert!(
            check_cover_apply_geometry(cx, text_size).is_some(),
            "{language:?} {text_size}px fixture"
        );
    }
}

type CoverGeometry = (
    Vec<gpui::Bounds<gpui::Pixels>>,
    gpui::Point<gpui::Pixels>,
    usize,
    Option<i32>,
);

fn cover_geometry(
    albums: &gpui::Entity<AlbumsPane>,
    cx: &mut VisualTestContext,
) -> Option<CoverGeometry> {
    let bounds = [
        "album-roster-row-0",
        "album-stage-content",
        "cover-candidate-19",
        "cover-candidate-36",
        "cover-binding",
        "cover-this-album",
        "apply-covers",
        "cover-feedback-zone",
    ]
    .into_iter()
    .map(|selector| cx.debug_bounds(selector))
    .collect::<Option<Vec<_>>>()?;
    let (scroll, page, target) = albums.read_with(cx, |pane, _| {
        (
            pane.stage_scroll.offset(),
            pane.covers.page,
            pane.covers.target,
        )
    });
    Some((bounds, scroll, page, target))
}

fn check_cover_apply_geometry(cx: &mut TestAppContext, text_size: u8) -> Option<()> {
    const ALBUM: &str = "Bộ ảnh kiểm thử chọn bìa";
    let (_home, db_path, albums, cx) = open_cover_fixture(cx, &[(ALBUM, "222222")]).ok()?;
    seed_cover_sheet_candidates(&db_path, ALBUM, &albums, cx).ok()?;
    let db = w2g_db::SyncDatabase::open(&db_path).ok()?;
    db.albums.set_cover_pick("222222", "cover-pid-01").ok()?;
    drop(db);
    albums.update_in(cx, AlbumsPane::refresh);
    cx.simulate_resize(size(px(960.), px(560.)));
    cx.simulate_accessibility_activation();
    cx.run_until_parked();
    let rem = cx.update(|window, _| window.rem_size());
    assert_eq!(rem, px(f32::from(text_size)), "actual Kit text scale");
    click_cover_control(cx, "cover-page-next");
    let gallery_focus = cover_test_focus(
        cx,
        &[
            "cover-target-0",
            "cover-page-prev",
            "cover-jump-saved",
            "cover-candidate-19",
        ],
    )?;
    let footer_focus = cover_test_focus(cx, &["cover-force", "apply-covers"])?;
    assert!(accessibility_gallery_buttons(cx)? >= 4);
    let scroll = albums.read_with(cx, |pane, _| pane.stage_scroll.clone());
    scroll.set_offset(point(px(0.), -scroll.max_offset().y.min(px(12.))));
    draw_album_frame(cx);
    let before = cover_geometry(&albums, cx)?;
    let first_album = cx.debug_bounds("album-roster-row-0")?;
    let roster_footer = cx.debug_bounds("album-roster-footer")?;
    let stage_content = cx.debug_bounds("album-stage-content")?;
    let feedback = cx.debug_bounds("cover-feedback-zone")?;
    assert!(
        first_album.bottom() <= roster_footer.top(),
        "keep the roster usable"
    );
    assert!(
        stage_content.bottom() <= feedback.top(),
        "keep cover feedback below the stage viewport"
    );
    assert_eq!(before.2, 1);
    let db_token = w2g_db::db_version_token(&db_path);
    let apply = albums.read_with(cx, |pane, _| pane.apply_cover_focus.clone());

    click_cover_control(cx, "apply-covers");
    assert!(cx.debug_bounds("album-confirm").is_some());
    assert_eq!(cover_geometry(&albums, cx)?, before, "opening Apply review");
    click_under_cover_review(cx)?;
    assert_eq!(accessibility_gallery_buttons(cx)?, 0);
    traverse_cover_review(cx, &albums, &gallery_focus, &footer_focus)?;
    reject_stale_gallery_actions(cx, &albums)?;
    assert_eq!(
        w2g_db::db_version_token(&db_path),
        db_token,
        "the overlay blocks picks"
    );
    cx.simulate_keystrokes("escape");
    cx.run_until_parked();
    assert!(cx.debug_bounds("album-confirm").is_none());
    assert!(
        cx.update(|window, _| apply.is_focused(window)),
        "Escape returns to Apply"
    );
    assert_eq!(cover_geometry(&albums, cx)?, before, "keyboard cancel");
    assert_eq!(w2g_db::db_version_token(&db_path), db_token);

    check_cover_dispatch_outcomes(&albums, cx, &before)?;
    assert_eq!(w2g_db::db_version_token(&db_path), db_token);

    check_cached_cover_warning(&albums, cx, &before)?;
    Some(())
}

fn check_cover_dispatch_outcomes(
    albums: &gpui::Entity<AlbumsPane>,
    cx: &mut VisualTestContext,
    before: &CoverGeometry,
) -> Option<()> {
    let failure = "Synthetic maintenance lock is held. ".repeat(24);
    check_cover_dispatch_geometry(albums, cx, before, Err(failure))?;
    albums.update(cx, |pane, cx| {
        pane.covers.focus_error = Some("Synthetic candidate read error. ".repeat(24));
        cx.notify();
    });
    cx.run_until_parked();
    assert_eq!(&cover_geometry(albums, cx)?, before, "cached read failure");
    check_cover_dispatch_geometry(albums, cx, before, Ok("Started Apply Covers".into()))?;
    Some(())
}

fn cover_test_focus(
    cx: &mut VisualTestContext,
    selectors: &[&'static str],
) -> Option<Vec<gpui::FocusHandle>> {
    let handles: Vec<_> = selectors
        .iter()
        .map(|selector| {
            focus_control_without_click(cx, selector)?;
            cx.update(|window, app| window.focused(app))
        })
        .collect::<Option<_>>()?;
    assert!(
        handles
            .iter()
            .enumerate()
            .all(|(i, focus)| !handles[..i].contains(focus))
    );
    Some(handles)
}

fn accessibility_gallery_buttons(cx: &mut VisualTestContext) -> Option<usize> {
    let tree = cx.update(|window, _| window.debug_a11y_tree_json())?;
    let tree: serde_json::Value = serde_json::from_str(&tree).ok()?;
    Some(
        tree["nodes"]
            .as_object()?
            .values()
            .filter(|node| {
                node["aria"]["role"] == "Button"
                    && node["element_id"].as_str().is_some_and(|id| {
                        [
                            "cover-candidate:",
                            "cover-target",
                            "cover-page-prev",
                            "cover-page-next",
                            "cover-jump-saved",
                        ]
                        .iter()
                        .any(|kind| id.contains(kind))
                    })
            })
            .count(),
    )
}

fn traverse_cover_review(
    cx: &mut VisualTestContext,
    albums: &gpui::Entity<AlbumsPane>,
    gallery: &[gpui::FocusHandle],
    footer: &[gpui::FocusHandle],
) -> Option<()> {
    let cancel = albums.read_with(cx, |pane, _| pane.cancel_focus.clone());
    // The Kit modal owns both Tab directions, not just the gallery.
    let controls = cover_test_focus(cx, &["album-confirm-cancel", "album-confirm"])?;
    assert_eq!(controls[0], cancel);
    cx.simulate_keystrokes("tab");
    assert!(cx.update(|window, _| cancel.is_focused(window)));
    cx.simulate_keystrokes("shift-tab");
    assert!(cx.update(|window, _| controls[1].is_focused(window)));
    for _ in 0..8 {
        cx.simulate_keystrokes("tab");
        let focus = cx.update(|window, app| window.focused(app))?;
        assert!(controls.contains(&focus), "Tab remains inside the modal");
        assert!(
            !gallery.contains(&focus) && !footer.contains(&focus),
            "no underlying action receives focus"
        );
    }
    Some(())
}

fn reject_stale_gallery_actions(
    cx: &mut VisualTestContext,
    albums: &gpui::Entity<AlbumsPane>,
) -> Option<()> {
    albums.update_in(cx, |pane, window, cx| {
        let review = pane.confirmation.as_ref().map(Confirmation::review_id)?;
        let album = pane.covers.current()?;
        let cell = pane.covers.page_slice(album).2.first()?.clone();
        let slot = CoverSlotKey {
            album_num: album.album_num,
            start_year: album.start_year,
        };
        let target = pane.covers.target;
        pane.set_cover_page(0, cx);
        pane.set_cover_target(slot.start_year.saturating_add(1), cx);
        pane.pick_cover(cell, slot, window, cx);
        assert!(!pane.covers.picking);
        assert_eq!(pane.covers.page, 1);
        assert_eq!(pane.covers.target, target);
        assert_eq!(
            pane.confirmation.as_ref().map(Confirmation::review_id),
            Some(review)
        );
        Some(())
    })
}

fn click_under_cover_review(cx: &mut VisualTestContext) -> Option<()> {
    let confirm = cx.debug_bounds("album-confirm")?;
    let cancel = cx.debug_bounds("album-confirm-cancel")?;
    let stage = cx.debug_bounds("album-stage-content")?;
    let mut points = [
        "cover-candidate-19",
        "cover-candidate-20",
        "cover-candidate-25",
        "cover-candidate-28",
    ]
    .into_iter()
    .filter_map(|tile| cx.debug_bounds(tile).map(|bounds| bounds.center()));
    let position = points.find(|point| {
        stage.contains(point) && !confirm.contains(point) && !cancel.contains(point)
    })?;
    cx.simulate_click(position, Modifiers::none());
    cx.run_until_parked();
    assert!(
        cx.debug_bounds("album-confirm").is_some(),
        "shield is not a dismissal"
    );
    Some(())
}

fn check_cover_dispatch_geometry(
    albums: &gpui::Entity<AlbumsPane>,
    cx: &mut VisualTestContext,
    before: &CoverGeometry,
    result: Result<String, String>,
) -> Option<()> {
    let diagnostic = result.as_ref().err().cloned();
    let failed = diagnostic.is_some();
    let cached_warning = cx.debug_bounds("cover-cached-error").is_some();
    let apply = albums.read_with(cx, |pane, _| pane.apply_cover_focus.clone());
    let (send, receive) = async_channel::bounded(1);
    albums.update(cx, |pane, _| pane.covers.job_result = Some(receive));
    click_cover_control(cx, "apply-covers");
    click_cover_control(cx, "album-confirm");
    assert!(albums.read_with(cx, |pane, _| pane.covers.applying));
    assert!(
        !cx.update(|window, _| apply.is_focused(window)),
        "do not focus disabled Apply"
    );
    let pending = cx.debug_bounds("cover-job-pending")?;
    if cached_warning {
        let warning = cx.debug_bounds("cover-cached-error")?;
        let viewport = cx.debug_bounds("cover-feedback-viewport")?;
        let min_line_height = cx.update(|window, _| window.rem_size() * 1.25 + px(2.));
        assert!(
            viewport.size.height >= min_line_height,
            "single-line feedback must not clip while busy: {viewport:?} < {min_line_height:?}"
        );
        assert!(
            pending.bottom() <= warning.top(),
            "progress stays above the retained warning"
        );
    }
    assert_eq!(&cover_geometry(albums, cx)?, before, "dispatch pending");

    assert!(
        send.try_send(result).is_ok(),
        "provide the offline dispatch result"
    );
    cx.run_until_parked();
    assert!(!albums.read_with(cx, |pane, _| pane.covers.applying));
    assert!(cx.debug_bounds("cover-job-pending").is_none());
    assert_eq!(&cover_geometry(albums, cx)?, before, "settled result");
    let scroll = albums.read_with(cx, |pane, _| pane.covers.feedback_scroll.clone());
    let viewport = check_cover_feedback_bounds(cx, &scroll, failed, cached_warning)?;
    check_cover_receipt_languages(cx, diagnostic.as_deref())?;
    if failed {
        check_cover_feedback_scroll(albums, cx, before, &scroll, viewport)?;
    }
    Some(())
}

fn check_cover_receipt_languages(
    cx: &mut VisualTestContext,
    diagnostic: Option<&str>,
) -> Option<()> {
    use w2g_studio_core::preferences::{Language, Style};
    use w2g_studio_core::theme;

    let original = cx.update(|_, app| Style::current(app).language);
    let other = if original == Language::Vi {
        Language::En
    } else {
        Language::Vi
    };
    for language in [original, other, original] {
        cx.update(|window, app| {
            let mut style = Style::current(app);
            style.language = language;
            theme::update(app, style, window.appearance());
        });
        draw_album_frame(cx);
        let expected = diagnostic.unwrap_or(if language == Language::Vi {
            "Đã bắt đầu cập nhật ảnh bìa."
        } else {
            "Cover update started."
        });
        check_cover_feedback_announcement(cx, expected)?;
    }
    Some(())
}

fn check_cover_feedback_bounds(
    cx: &mut VisualTestContext,
    scroll: &gpui::ScrollHandle,
    failed: bool,
    cached_warning: bool,
) -> Option<gpui::Bounds<gpui::Pixels>> {
    let zone = cx.debug_bounds("cover-feedback-zone")?;
    let viewport = cx.debug_bounds("cover-feedback-viewport")?;
    assert_eq!(scroll.bounds(), viewport, "fill the clipped feedback slot");
    assert_eq!(
        viewport.intersect(&zone),
        viewport,
        "stay inside the roster"
    );
    assert_eq!(scroll.offset().y, px(0.), "start at the newest receipt");
    let message = cx.debug_bounds("cover-job-notice")?;
    assert!(
        message.top() >= viewport.top() && message.top() < viewport.bottom(),
        "newest starts visibly: failed={failed}, {message:?} in {viewport:?}"
    );
    let visible = message.intersect(&viewport);
    if failed {
        assert!(
            visible.size.height > px(0.) && visible.size.height < message.size.height,
            "long error must start visibly and overflow: {message:?} in {viewport:?}"
        );
        assert!(
            scroll.max_offset().y > px(0.),
            "the full error is scrollable"
        );
    } else {
        assert_eq!(
            visible,
            message,
            "short receipt must fit: {message:?} in {viewport:?}, offset {:?}",
            scroll.offset()
        );
    }
    if cached_warning {
        let warning = cx.debug_bounds("cover-cached-error")?;
        assert!(
            message.bottom() <= warning.top(),
            "show the new result before the older warning"
        );
    }
    Some(viewport)
}

fn check_cover_feedback_announcement(
    cx: &mut VisualTestContext,
    expected_message: &str,
) -> Option<()> {
    let tree = cx.update(|window, _| window.debug_a11y_tree_json())?;
    let tree: serde_json::Value = serde_json::from_str(&tree).ok()?;
    let nodes = tree["nodes"].as_object()?;
    assert_eq!(
        nodes
            .values()
            .filter(|node| {
                node["aria"]["role"] == "Status" && node["aria"]["label"] == expected_message
            })
            .count(),
        1,
        "show the complete and actionable result exactly once",
    );
    Some(())
}

fn check_cover_feedback_scroll(
    albums: &gpui::Entity<AlbumsPane>,
    cx: &mut VisualTestContext,
    before: &CoverGeometry,
    scroll: &gpui::ScrollHandle,
    viewport: gpui::Bounds<gpui::Pixels>,
) -> Option<()> {
    let first_top = cx.debug_bounds("cover-job-notice")?.top();
    click_cover_control(cx, "cover-feedback");
    cx.simulate_event(gpui::ScrollEvent {
        position: viewport.center(),
        delta: gpui::ScrollDelta::Pixels(point(px(0.), px(-12.))),
        ..Default::default()
    });
    draw_album_frame(cx);
    let wheel_top = cx.debug_bounds("cover-job-notice")?.top();
    assert!(wheel_top < first_top && scroll.offset().y < px(0.));
    assert_eq!(scroll.bounds(), viewport);
    assert_eq!(
        &cover_geometry(albums, cx)?,
        before,
        "wheel stays in feedback"
    );

    cx.simulate_keystrokes("pagedown");
    draw_album_frame(cx);
    assert!(cx.debug_bounds("cover-job-notice")?.top() < wheel_top);
    assert_eq!(scroll.bounds(), viewport);
    assert_eq!(
        &cover_geometry(albums, cx)?,
        before,
        "keys stay in feedback"
    );
    Some(())
}

fn check_cached_cover_warning(
    albums: &gpui::Entity<AlbumsPane>,
    cx: &mut VisualTestContext,
    before: &CoverGeometry,
) -> Option<()> {
    assert!(cx.debug_bounds("cover-cached-error").is_some());
    let retry = albums.read_with(cx, |pane, _| pane.retry_cover_focus.clone());
    click_cover_control(cx, "cover-feedback");
    cx.simulate_keystrokes("tab");
    assert!(
        cx.update(|window, _| retry.is_focused(window)),
        "Tab reaches cached Retry"
    );
    press_enter(cx, &Keystroke::parse("enter").ok()?);
    assert!(cx.debug_bounds("cover-cached-error").is_none());
    assert_eq!(
        &cover_geometry(albums, cx)?,
        before,
        "successful read-only retry"
    );
    Some(())
}

fn click_cover_control(cx: &mut VisualTestContext, selector: &'static str) {
    let clicked = cx
        .debug_bounds(selector)
        .map(|bounds| cx.simulate_click(bounds.center(), Modifiers::none()));
    assert!(clicked.is_some(), "expected visible {selector}");
    cx.run_until_parked();
}

fn press_enter(cx: &mut VisualTestContext, keystroke: &Keystroke) {
    cx.simulate_event(KeyDownEvent {
        keystroke: keystroke.clone(),
        is_held: false,
        prefer_character_input: false,
    });
    cx.simulate_event(KeyUpEvent {
        keystroke: keystroke.clone(),
    });
    cx.run_until_parked();
}

const PREVIEW_SELECTORS: [&str; 3] = [
    "cover-preview-ready",
    "cover-preview-unavailable",
    "cover-preview-loading",
];

struct CandidatePreviews {
    width: f32,
    image_width: u32,
    image_height: u32,
}

fn border_fixture(width: u32, height: u32) -> Arc<RenderImage> {
    let image = RgbaImage::from_fn(width, height, |x, y| {
        // BGRA: distinct vertical and horizontal borders let a native
        // fixture distinguish a centered crop from a stretched image.
        Rgba(if x < width / 6 || x >= width - width / 6 {
            [16, 16, 240, 255]
        } else if y < height / 6 || y >= height - height / 6 {
            [240, 16, 16, 255]
        } else {
            [56, 145, 70, 255]
        })
    });
    Arc::new(RenderImage::new([Frame::new(image)]))
}

impl Render for CandidatePreviews {
    fn render(&mut self, _: &mut Window, cx: &mut Context<'_, Self>) -> impl IntoElement {
        let thumbnails = [
            Some(Some(border_fixture(self.image_width, self.image_height))),
            Some(None),
            None,
        ];
        div()
            .debug_selector(|| "cover-tile-fixture".to_owned())
            .w(px(self.width))
            .flex()
            .flex_col()
            .children(
                PREVIEW_SELECTORS
                    .into_iter()
                    .zip(thumbnails)
                    .map(|(selector, thumbnail)| {
                        cover_candidate_preview(thumbnail.as_ref(), true, cx)
                            .debug_selector(|| selector.to_owned())
                    }),
            )
    }
}

#[gpui::test]
fn cover_previews_fill_their_tracks_and_stay_square(cx: &mut TestAppContext) {
    cx.update(|cx| {
        if !cx.has_global::<gpui_component::Theme>() {
            gpui_component::init(cx);
        }
        cx.set_reduce_motion(true);
    });
    for width in [76., 92., 100., 128., 148., 174., 240.] {
        for (image_width, image_height) in [(24, 48), (48, 24)] {
            let (_, cx) = cx.add_window_view(move |_, _| CandidatePreviews {
                width,
                image_width,
                image_height,
            });
            cx.update(|window, cx| window.draw(cx).clear(cx));
            let tile = cx
                .debug_bounds("cover-tile-fixture")
                .expect("paint the real preview fixture container");
            for selector in PREVIEW_SELECTORS {
                let preview = cx
                    .debug_bounds(selector)
                    .expect("paint the candidate preview");
                assert_eq!(
                    preview.size,
                    size(px(width), px(width)),
                    "tile width {width}, {selector}"
                );
                assert_eq!(
                    preview.center().x,
                    tile.center().x,
                    "tile width {width}, {selector}"
                );
            }
            assert_eq!(
                cx.debug_bounds("cover-thumbnail-pulse"),
                cx.debug_bounds(PREVIEW_SELECTORS[2])
            );
            let well = cx
                .debug_bounds(PREVIEW_SELECTORS[0])
                .expect("paint the ready preview well");
            let img = cx
                .debug_bounds(COVER_PREVIEW_IMAGE_SELECTOR)
                .expect("paint the ready preview image");
            assert_eq!(
                img, well,
                "{image_width}×{image_height} image in a {width}px track must crop inside the well"
            );
        }
    }
}

fn seed_cover_sheet_candidates(
    db_path: &Path,
    album: &str,
    albums: &gpui::Entity<AlbumsPane>,
    cx: &mut VisualTestContext,
) -> Result<(), w2g_db::DbError> {
    use w2g_core::models::PhotoStatus;
    use w2g_db::records::{PhotoRecord, PostRecord};
    use w2g_sync::maint::cover_picker::COVER_CELL_LIMIT;

    let db = w2g_db::SyncDatabase::open(db_path)?;
    let photos: Vec<_> = (1..=COVER_CELL_LIMIT)
        .map(|n| {
            let mut photo = PhotoRecord::new(
                format!("cover-pid-{n:02}"),
                "cover-post",
                PhotoStatus::Uploaded,
            );
            photo.media_key = Some(format!("media-{n:02}"));
            photo.dedup_key = Some(format!("dedup-{n:02}"));
            photo.photo_score = 100.0 - n as f64;
            photo
        })
        .collect();
    db.photos.record_batch_sync(
        "222222",
        1,
        &["cover-post"],
        &photos,
        Some(album),
        &[PostRecord::new("cover-post")],
    )?;
    drop(db);

    // Use a local thumbnail stub so tests never touch Sina CDN across reloads.
    albums.update_in(cx, |pane, window, cx| {
        pane.covers.thumbnail_stub = Some(Arc::new(|pid| {
            let even = pid
                .rsplit('-')
                .next()
                .and_then(|n| n.parse::<usize>().ok())
                .is_some_and(|n| n % 2 == 0);
            let (w, h) = if even { (24, 48) } else { (48, 24) };
            Some(border_fixture(w, h))
        }));
        pane.refresh(window, cx);
    });
    cx.run_until_parked();
    Ok(())
}

#[test]
fn cover_grid_metrics_maximizes_square_tiles_within_budget() {
    for (width, height, count, must_fit_height) in [
        (1132., 564., 18, true),
        (972., 564., 18, true),
        (828., 412., 18, true),
        (1452., 744., 18, true),
        (1132., 564., 12, true),
        (1132., 564., 3, true),
        (594., 140., 18, false),
        (60., 60., 1, false),
        (60., 60., 0, false),
    ] {
        let (cols, tile) = cover_grid_metrics(width, height, count);
        assert!((1..=MAX_COVER_COLUMNS).contains(&cols));
        assert!((MIN_COVER_TILE..=MAX_COVER_TILE).contains(&tile));
        let grid_w = cols as f32 * tile + cols.saturating_sub(1) as f32 * COVER_GRID_GAP;
        assert!(
            width < MIN_COVER_TILE || grid_w <= width + 0.01,
            "{width}x{height} ({count}): grid width {grid_w} exceeds {width}"
        );
        if must_fit_height {
            let rows = count.div_ceil(cols);
            let grid_h = rows as f32 * tile + rows.saturating_sub(1) as f32 * COVER_GRID_GAP;
            assert!(
                grid_h <= height + 0.01,
                "{width}x{height} ({count}): grid height {grid_h} exceeds {height}"
            );
        }
    }
}

fn seed_album_photos(
    db_path: &Path,
    album: &str,
    uid: &str,
    prefix: &str,
    count: usize,
) -> Result<(), w2g_db::DbError> {
    use w2g_core::models::PhotoStatus;
    use w2g_db::records::{PhotoRecord, PostRecord};

    let db = w2g_db::SyncDatabase::open(db_path)?;
    let photos: Vec<_> = (1..=count)
        .map(|n| {
            let mut photo = PhotoRecord::new(
                format!("{prefix}-pid-{n:02}"),
                format!("{prefix}-post"),
                PhotoStatus::Uploaded,
            );
            photo.media_key = Some(format!("{prefix}-media-{n:02}"));
            photo.dedup_key = Some(format!("{prefix}-dedup-{n:02}"));
            photo.photo_score = 100.0 - n as f64;
            photo
        })
        .collect();
    db.photos.record_batch_sync(
        uid,
        1,
        &[&format!("{prefix}-post")],
        &photos,
        Some(album),
        &[PostRecord::new(format!("{prefix}-post"))],
    )?;
    Ok(())
}

fn read_album_cover(db_path: &Path, album: &str) -> Result<Option<String>, w2g_db::DbError> {
    Ok(ReadOnlyDb::open(db_path)?
        .query_cover_targets(Some(album), 1)?
        .into_iter()
        .find(|t| t.album_name == album)
        .and_then(|t| t.media_key))
}

fn swap_first_cover_cells(albums: &gpui::Entity<AlbumsPane>, cx: &mut VisualTestContext) {
    albums.update(cx, |pane, cx| {
        let album_num = pane.covers.focused.album_num;
        let target = pane.covers.target;
        if let Some(album) = pane
            .covers
            .focused
            .picker
            .albums
            .iter_mut()
            .find(|a| Some(a.album_num) == album_num && Some(a.start_year) == target)
        {
            album.cells.swap(0, 1);
        }
        cx.notify();
    });
    cx.run_until_parked();
}

fn focus_control_without_click(cx: &mut VisualTestContext, selector: &'static str) -> Option<()> {
    // Navigate to the actual Kit button by keyboard, not pointer-down:
    // pointer-down must never select or focus a cover.
    let candidate = selector
        .strip_prefix("cover-candidate-")
        .and_then(|number| number.parse::<usize>().ok());
    cx.simulate_accessibility_activation();
    let expected_id = if let Some(rest) = selector.strip_prefix("cover-target-") {
        let idx = rest.parse::<usize>().ok()?;
        format!("{:?}", ElementId::from(("cover-target", idx)))
    } else {
        format!("{:?}", ElementId::from(selector))
    };
    let named_prefix = format!("{selector:?}");
    for _ in 0..96 {
        let matched = cx.update(|window, app| {
            window.refresh();
            window.draw(app).clear(app);
            let raw = window.debug_a11y_tree_json()?;
            let tree: serde_json::Value = serde_json::from_str(&raw).ok()?;
            let id = tree["gpui_focus"].as_str()?;
            let node = &tree["nodes"][id];
            if let Some(number) = candidate {
                let _palette = paint_scope(app);
                let label = node["aria"]["label"].as_str()?;
                return Some(
                    label == message("Cover candidate {}: pick locally", &[&number])
                        || label == message("Cover candidate {}: local pick", &[&number]),
                );
            }
            let element_id = node["element_id"].as_str()?;
            Some(element_id == expected_id.as_str() || element_id.contains(&named_prefix))
        });
        if matched == Some(true) {
            return Some(());
        }
        cx.simulate_keystrokes("tab");
        cx.run_until_parked();
    }
    None
}

type CoverFixture<'a> = (
    tempfile::TempDir,
    std::path::PathBuf,
    gpui::Entity<AlbumsPane>,
    &'a mut VisualTestContext,
);

fn open_cover_fixture<'a>(
    cx: &'a mut TestAppContext,
    albums_to_seed: &[(&str, &str)],
) -> Result<CoverFixture<'a>, Box<dyn std::error::Error>> {
    let temp = tempfile::tempdir()?;
    let config = temp.path().join("config.toml");
    let db_path = temp.path().join("fixture.sqlite3");
    save_config_doc(&config, &ConfigDocument::default())?;
    let db = w2g_db::SyncDatabase::open(&db_path)?;
    for &(name, uid) in albums_to_seed {
        db.albums
            .create_album_entry(&AlbumEntry::new(name, vec![uid.to_owned()]))?;
    }
    drop(db);
    let runtime = DesktopRuntime::with_credential_store(
        temp.path().to_path_buf(),
        config,
        db_path.clone(),
        Arc::new(MemoryCredentialStore::default()),
        Arc::new(|| {}),
        Arc::new(|| {}),
    );
    let (albums, cx) =
        super::test_window::add_album_view(cx, |window, cx| AlbumsPane::new(runtime, window, cx))?;
    cx.simulate_resize(size(px(1600.), px(900.)));
    cx.run_until_parked();
    Ok((temp, db_path, albums, cx))
}

#[gpui::test]
fn cover_workers_pause_off_workspace_and_resume_the_same_queue(cx: &mut TestAppContext) {
    use std::sync::atomic::{AtomicUsize, Ordering};

    let (_home, _db, pane, cx) = open_cover_fixture(cx, &[("Synthetic album", "300001")]).unwrap();
    cx.run_until_parked();
    let requested = Arc::new(AtomicUsize::new(0));
    pane.update(cx, |pane, cx| {
        let count = Arc::clone(&requested);
        pane.covers.thumbnail_stub = Some(Arc::new(move |_| {
            count.fetch_add(1, Ordering::Relaxed);
            Some(border_fixture(300, 300))
        }));
        pane.covers.thumbnail_queue = (0..18)
            .map(|cell| PickerCell {
                cell,
                uid: "300001".to_owned(),
                pid: format!("synthetic-{cell}"),
                ext: ".png".to_owned(),
                media_key: None,
            })
            .collect();
        pane.next_thumbnail(cx);
        assert_eq!(pane.covers.thumbnails_running, 4);
        pane.leave_workspace(cx);
    });
    cx.run_until_parked();
    let retained = pane.read_with(cx, |pane, _| {
        pane.covers
            .thumbnails
            .values()
            .filter_map(|image| image.as_ref()?.as_bytes(0))
            .map(<[u8]>::len)
            .sum::<usize>()
    });
    assert_eq!(
        (requested.load(Ordering::Relaxed), retained),
        (4, 4 * 300 * 300 * 4),
        "leaving Albums must not drain the remaining cover queue"
    );
    pane.update_in(cx, |pane, window, cx| {
        pane.enter_workspace();
        pane.refresh(window, cx);
    });
    cx.run_until_parked();
    assert_eq!(requested.load(Ordering::Relaxed), 18);
}

fn draw_album_frame(cx: &mut VisualTestContext) {
    cx.update(|window, cx| {
        window.refresh();
        window.draw(cx).clear(cx);
    });
}

// Sample both actual reads (roster, then focused candidates) instead of
// draining the executor before the loading and retained state can be drawn.
fn check_cover_refresh_interval(
    albums: &gpui::Entity<AlbumsPane>,
    cx: &mut VisualTestContext,
    clock: &gpui::BackgroundExecutor,
    mut check: impl FnMut(&mut VisualTestContext),
) {
    let generation_before = albums.read_with(cx, |pane, _| pane.covers.generation);
    albums.update_in(cx, AlbumsPane::refresh);
    draw_album_frame(cx);
    let mut saw_roster_read = false;
    let mut saw_candidate_read = false;
    for _ in 0..256 {
        check(cx);
        let (roster_pending, candidates_pending) =
            albums.read_with(cx, |pane, _| (pane.loading, pane.covers.loading));
        saw_roster_read |= roster_pending;
        saw_candidate_read |= candidates_pending;
        assert_eq!(
            cx.debug_bounds("cover-refresh-loading").is_some(),
            roster_pending || candidates_pending,
        );
        if !roster_pending && !candidates_pending {
            break;
        }
        assert!(clock.tick(), "refresh task must still be runnable");
        draw_album_frame(cx);
    }
    assert!(saw_roster_read && saw_candidate_read, "sample both reads");
    albums.read_with(cx, |pane, _| {
        assert!(!pane.loading && !pane.covers.loading, "refresh settled");
        assert_eq!(pane.covers.generation, generation_before + 1);
        assert!(pane.covers.focus_error.is_none());
    });
    cx.run_until_parked();
    check(cx);
}

#[gpui::test]
fn settled_empty_cover_sheet_stays_visible_through_refresh(cx: &mut TestAppContext) {
    use w2g_studio_core::preferences::{Language, Style};
    cx.update(|app| {
        let mut style = Style::current(app);
        style.language = Language::En;
        style.reduce_motion = true;
        app.set_global(style);
    });
    let clock = cx.executor();
    let (_home, db_path, albums, cx) =
        open_cover_fixture(cx, &[("Empty fixture", "222222")]).expect("open empty Cover");
    cx.simulate_accessibility_activation();
    let db_token = w2g_db::db_version_token(&db_path);
    for (width, height) in [(960., 560.), (1440., 900.)] {
        cx.simulate_resize(size(px(width), px(height)));
        cx.run_until_parked();
        let target = cx.debug_bounds("cover-target-0").expect("known Main slot");
        let scope = cx.debug_bounds("cover-this-album").expect("scope selector");
        let stage = cx.debug_bounds("album-stage-content").expect("cover stage");
        check_cover_refresh_interval(&albums, cx, &clock, |cx| {
            assert_eq!(cx.debug_bounds("cover-target-0"), Some(target));
            assert_eq!(cx.debug_bounds("cover-this-album"), Some(scope));
            assert_eq!(cx.debug_bounds("album-stage-content"), Some(stage));
            assert!(
                cx.debug_bounds("cover-candidates-loading").is_none(),
                "settled empty gallery must not become a first-load skeleton"
            );
            let tree = cx
                .update(|window, _| window.debug_a11y_tree_json())
                .expect("accessibility tree for Cover");
            let tree: serde_json::Value = serde_json::from_str(&tree).expect("parse tree");
            let nodes = tree["nodes"].as_object().expect("accessibility nodes");
            let empty_id = format!("{:?}", ElementId::from("album-cover-status"));
            assert!(
                nodes.values().any(|node| {
                    node["element_id"] == empty_id && node["aria"]["role"] == "Status"
                }),
                "retain the settled empty card"
            );
            let refresh_id = format!("{:?}", ElementId::from("cover-refresh-loading"));
            assert_eq!(
                nodes.values().any(|node| {
                    node["element_id"] == refresh_id
                        && node["aria"]["role"] == "Status"
                        && node["aria"]["label"] == "Loading cover candidates…"
                }),
                albums.read_with(cx, |pane, _| pane.loading || pane.covers.loading),
                "announce the read without a skeleton"
            );
            albums.read_with(cx, |pane, _| {
                assert_eq!(pane.selected.as_deref(), Some("Empty fixture"));
                assert!(
                    pane.covers
                        .current()
                        .is_some_and(|album| album.cells.is_empty())
                );
            });
        });
    }
    assert_eq!(w2g_db::db_version_token(&db_path), db_token);
}

#[gpui::test]
fn pending_cover_tiles_keep_reviewed_identity_without_activation(cx: &mut TestAppContext) {
    use w2g_studio_core::preferences::{Language, Style};
    const ALBUM: &str = "Synthetic pending tiles";
    cx.update(|app| {
        let mut style = Style::current(app);
        style.language = Language::En;
        app.set_global(style);
    });
    let (_home, db_path, albums, cx) =
        open_cover_fixture(cx, &[(ALBUM, "222222")]).expect("mount offline cover");
    seed_cover_sheet_candidates(&db_path, ALBUM, &albums, cx).expect("seed covers");
    let db = w2g_db::SyncDatabase::open(&db_path).expect("fixture database");
    db.albums
        .set_cover_pick("222222", "cover-pid-01")
        .expect("seed first pick");
    drop(db);
    albums.update_in(cx, AlbumsPane::refresh);
    cx.run_until_parked();
    cx.simulate_accessibility_activation();
    focus_control_without_click(cx, "cover-candidate-2").expect("focus second cover");
    let focus = cx
        .update(|window, app| window.focused(app))
        .expect("cover focus");
    let initial_token = w2g_db::db_version_token(&db_path);

    albums.update(cx, |pane, cx| {
        pane.covers.applying = true;
        cx.notify();
    });
    cx.run_until_parked();
    let tree = cx
        .update(|window, _| window.debug_a11y_tree_json())
        .expect("cover tree");
    let tree: serde_json::Value = serde_json::from_str(&tree).expect("parse cover tree");
    let nodes = tree["nodes"].as_object().expect("nodes");
    for (label, toggled) in [
        ("Cover candidate 1: local pick", "True"),
        ("Cover candidate 2: pick locally", "False"),
    ] {
        let mut matches = nodes
            .values()
            .filter(|node| node["aria"]["role"] == "Button" && node["aria"]["label"] == label);
        let node = matches
            .next()
            .expect("pending visible candidate retains its exact accessible name");
        assert!(matches.next().is_none());
        assert_eq!(node["aria"]["toggled"], toggled);
        assert!(
            !node["aria"]["on_action"]
                .as_array()
                .is_some_and(|actions| { actions.iter().any(|action| action == "Click") })
        );
    }
    assert!(cx.update(|window, _| focus.is_focused(window)));
    cx.simulate_keystrokes("enter");
    click_cover_control(cx, "cover-candidate-2");
    assert_eq!(w2g_db::db_version_token(&db_path), initial_token);
    assert!(!albums.read_with(cx, |pane, _| pane.covers.picking));
    albums.update(cx, |pane, cx| {
        pane.covers.applying = false;
        cx.notify();
    });
    cx.run_until_parked();
    assert!(focus_control_without_click(cx, "cover-candidate-2").is_some());
}

#[gpui::test]
fn loaded_cover_sheet_retains_second_page_through_refresh(cx: &mut TestAppContext) {
    const ALBUM: &str = "Cover refresh fixture";
    let clock = cx.executor();
    let (_home, db_path, albums, cx) =
        open_cover_fixture(cx, &[(ALBUM, "222222")]).expect("open Cover");
    seed_cover_sheet_candidates(&db_path, ALBUM, &albums, cx).expect("seed local candidates");
    let db = w2g_db::SyncDatabase::open(&db_path).expect("open fixture database");
    db.albums
        .set_cover_pick("222222", "cover-pid-01")
        .expect("seed saved cover");
    drop(db);
    albums.update_in(cx, AlbumsPane::refresh);
    cx.run_until_parked();
    click_cover_control(cx, "cover-page-next");
    let db_token = w2g_db::db_version_token(&db_path);

    for (width, height, must_scroll) in [(960., 560., true), (1440., 900., false)] {
        cx.simulate_resize(size(px(width), px(height)));
        cx.run_until_parked();
        let scroll = albums.read_with(cx, |pane, _| pane.stage_scroll.clone());
        scroll.set_offset(point(px(0.), -scroll.max_offset().y.min(px(12.))));
        draw_album_frame(cx);
        let before = cover_geometry(&albums, cx).expect("loaded second-page geometry");
        assert_eq!(before.2, 1);
        if must_scroll {
            assert!(before.1.y < px(0.), "compact scroll fixture");
        }
        let thumbnail_generation = albums.read_with(cx, |pane, _| pane.covers.tile_generation);
        let saved_cover = cx.debug_bounds("cover-jump-saved").expect("off-page cover");
        check_cover_refresh_interval(&albums, cx, &clock, |cx| {
            assert_eq!(cover_geometry(&albums, cx).as_ref(), Some(&before));
            assert_eq!(cx.debug_bounds("cover-jump-saved"), Some(saved_cover));
            assert!(cx.debug_bounds("cover-candidates-loading").is_none());
            assert!(cx.debug_bounds("cover-thumbnails-loading").is_none());
            albums.read_with(cx, |pane, _| {
                assert_eq!(pane.selected.as_deref(), Some(ALBUM));
                assert_eq!(pane.covers.tile_generation, thumbnail_generation);
                let current = pane.covers.current().expect("retain target");
                assert_eq!(
                    current.cover_cell.as_ref().map(|cell| cell.pid.as_str()),
                    Some("cover-pid-01")
                );
                let (_, _, visible) = pane.covers.page_slice(current);
                assert_eq!(visible.len(), COVER_PAGE_SIZE);
                assert_eq!(
                    visible.first().map(|cell| cell.pid.as_str()),
                    Some("cover-pid-19")
                );
                assert!(visible.iter().all(|cell| {
                    pane.covers
                        .thumbnails
                        .get(&cell.pid)
                        .is_some_and(Option::is_some)
                }));
            });
        });
    }
    assert_eq!(w2g_db::db_version_token(&db_path), db_token);
}

#[gpui::test]
fn album_skeletons_only_replace_missing_content_and_leave_controls_in_place(
    cx: &mut TestAppContext,
) {
    use w2g_studio_core::preferences::{Language, Style};
    cx.update(|cx| {
        let mut style = Style::current(cx);
        style.language = Language::En;
        style.reduce_motion = true;
        cx.set_global(style);
    });
    let (_temp, db_path, albums, cx) =
        open_cover_fixture(cx, &[("Album", "500001")]).expect("open an offline album fixture");
    cx.simulate_resize(size(px(1440.), px(900.)));
    cx.simulate_accessibility_activation();
    seed_album_photos(&db_path, "Album", "500001", "local", 2).expect("seed local candidates");
    albums.update_in(cx, |pane, window, cx| {
        pane.covers.thumbnail_stub = Some(Arc::new(|_| Some(border_fixture(24, 24))));
        pane.refresh(window, cx);
    });
    cx.run_until_parked();
    draw_album_frame(cx);
    let tile = cx.debug_bounds("cover-candidate-1").expect("ready tile");
    let action = cx
        .debug_bounds("cover-this-album")
        .expect("fixed scope control");

    let (roster, focused, thumbs) = albums.update(cx, |pane, cx| {
        pane.loading = true;
        pane.covers.loading = true;
        cx.notify();
        (
            std::mem::take(&mut pane.albums),
            std::mem::take(&mut pane.covers.focused),
            std::mem::take(&mut pane.covers.thumbnails),
        )
    });
    draw_album_frame(cx);
    for selector in [
        "album-roster-loading",
        "cover-candidates-loading",
        "cover-binding-loading",
    ] {
        assert!(cx.debug_bounds(selector).is_some(), "{selector}");
    }
    assert!(cx.debug_bounds("cover-candidate-1").is_none());
    assert_eq!(
        cx.debug_bounds("cover-candidates-loading")
            .expect("pending row")
            .top(),
        tile.top(),
        "the first row must stay put when the target buttons arrive"
    );
    assert_eq!(cx.debug_bounds("cover-this-album"), Some(action));
    let a11y = cx.update(|window, _| {
        window
            .debug_a11y_tree_json()
            .expect("pending accessibility tree")
    });
    let tree: serde_json::Value =
        serde_json::from_str(&a11y).expect("parse Album accessibility tree");
    let nodes = tree["nodes"].as_object().expect("accessibility node map");
    assert!(
        !nodes
            .values()
            .any(|node| { node["aria"]["role"] == "Button" && node["aria"]["label"] == "Main" }),
        "unloaded targets must not appear as buttons"
    );
    for (id, label) in [
        ("album-roster-loading", "Loading albums…"),
        ("cover-candidates-loading", "Loading cover candidates…"),
        ("cover-binding-loading", "Checking saved destination…"),
    ] {
        let element = format!("{:?}", ElementId::from(id));
        assert!(
            nodes.values().any(|node| node["element_id"] == element
                && node["aria"]["role"] == "Status"
                && node["aria"]["label"] == label),
            "missing semantic status: {id}"
        );
    }

    albums.update(cx, |pane, cx| {
        pane.albums = roster;
        pane.covers.focused = focused;
        cx.notify();
    });
    draw_album_frame(cx);
    for selector in [
        "album-roster-loading",
        "cover-candidates-loading",
        "cover-binding-loading",
    ] {
        assert!(
            cx.debug_bounds(selector).is_none(),
            "refresh retains data: {selector}"
        );
    }
    assert!(cx.debug_bounds("album-roster-row-0").is_some());
    assert!(cx.debug_bounds("cover-thumbnails-loading").is_some());
    assert!(cx.debug_bounds("cover-thumbnail-pulse").is_some());
    assert_eq!(cx.debug_bounds("cover-candidate-1"), Some(tile));

    albums.update(cx, |pane, cx| {
        pane.loading = false;
        pane.covers.loading = false;
        pane.covers.thumbnails = thumbs;
        pane.covers
            .thumbnails
            .insert("local-pid-01".to_owned(), None);
        cx.notify();
    });
    draw_album_frame(cx);
    assert!(cx.debug_bounds("cover-thumbnails-loading").is_none());
    assert!(cx.debug_bounds("cover-thumbnail-pulse").is_none());
    assert_eq!(cx.debug_bounds("cover-candidate-1"), Some(tile));
    assert_eq!(cx.debug_bounds("cover-this-album"), Some(action));
}

#[gpui::test]
fn cover_tile_rejects_stale_release_single_picks_on_enter_and_retries_failed_thumbs(
    cx: &mut TestAppContext,
) {
    const ALBUM_A: &str = "Album Alpha";
    const ALBUM_B: &str = "Album Beta";
    let (_temp, db_path, albums, cx) =
        open_cover_fixture(cx, &[(ALBUM_A, "300001"), (ALBUM_B, "300002")])
            .expect("open two-album cover fixture");

    seed_album_photos(&db_path, ALBUM_A, "300001", "a", 4).expect("seed A photos");
    seed_album_photos(&db_path, ALBUM_B, "300002", "b", 4).expect("seed B photos");
    albums.update_in(cx, |pane, window, cx| {
        pane.covers.thumbnail_stub = Some(Arc::new(|_| Some(border_fixture(24, 24))));
        pane.refresh(window, cx);
    });
    cx.run_until_parked();

    // 1. Stale mouse release after replacing slot 0's photo must not save any pick.
    let pos = cx
        .debug_bounds("cover-candidate-1")
        .expect("cell 1 bounds")
        .center();
    let mods = Modifiers::none();
    cx.simulate_mouse_move(pos, None, mods);
    cx.simulate_mouse_down(pos, MouseButton::Left, mods);
    swap_first_cover_cells(&albums, cx);
    assert_eq!(
        cx.debug_bounds("cover-candidate-2").map(|b| b.center()),
        Some(pos)
    );
    cx.simulate_mouse_up(pos, MouseButton::Left, mods);
    cx.run_until_parked();
    assert_eq!(read_album_cover(&db_path, ALBUM_A).expect("read A"), None);
    swap_first_cover_cells(&albums, cx);

    // 2. Held Enter repeats do not pick early; key-up picks Album A once and leaves Album B untouched.
    focus_control_without_click(cx, "cover-candidate-1").expect("focus Album A cell 1");
    let enter = Keystroke::parse("enter").expect("enter keystroke");
    cx.simulate_event(KeyDownEvent {
        keystroke: enter.clone(),
        is_held: false,
        prefer_character_input: false,
    });
    for _ in 0..2 {
        cx.simulate_event(KeyDownEvent {
            keystroke: enter.clone(),
            is_held: true,
            prefer_character_input: false,
        });
    }
    cx.run_until_parked();
    assert_eq!(read_album_cover(&db_path, ALBUM_A).expect("read A"), None);
    assert_eq!(read_album_cover(&db_path, ALBUM_B).expect("read B"), None);
    cx.simulate_event(KeyUpEvent {
        keystroke: enter.clone(),
    });
    cx.run_until_parked();
    assert_eq!(
        read_album_cover(&db_path, ALBUM_A)
            .expect("read A")
            .as_deref(),
        Some("a-media-01")
    );
    assert_eq!(read_album_cover(&db_path, ALBUM_B).expect("read B"), None);
    albums.read_with(cx, |pane, _| {
        assert_eq!(pane.selected.as_deref(), Some(ALBUM_B));
    });

    // 3. Changing focus or switching albums between key-down and key-up must not pick.
    focus_control_without_click(cx, "cover-candidate-1").expect("focus Album B cell 1");
    cx.simulate_event(KeyDownEvent {
        keystroke: enter.clone(),
        is_held: false,
        prefer_character_input: false,
    });
    cx.simulate_keystrokes("tab");
    cx.simulate_event(KeyUpEvent {
        keystroke: enter.clone(),
    });
    cx.run_until_parked();
    assert_eq!(read_album_cover(&db_path, ALBUM_B).expect("read B"), None);

    focus_control_without_click(cx, "cover-candidate-2").expect("focus Album B cell 2");
    cx.simulate_event(KeyDownEvent {
        keystroke: enter.clone(),
        is_held: false,
        prefer_character_input: false,
    });
    albums.update_in(cx, |pane, window, cx| {
        pane.select(Some(ALBUM_A.to_owned()), window, cx);
        pane.load_covers(cx);
    });
    cx.run_until_parked();
    cx.simulate_event(KeyUpEvent { keystroke: enter });
    cx.run_until_parked();
    assert_eq!(read_album_cover(&db_path, ALBUM_B).expect("read B"), None);
    assert_eq!(
        read_album_cover(&db_path, ALBUM_A)
            .expect("read A")
            .as_deref(),
        Some("a-media-01")
    );
    albums.update_in(cx, |pane, window, cx| {
        pane.select(Some(ALBUM_B.to_owned()), window, cx);
        pane.load_covers(cx);
    });
    cx.run_until_parked();

    // 4. queue_thumbnails clears failed `None` entries while keeping valid cached thumbnails.
    albums.update(cx, |pane, cx| {
        pane.stage = Stage::Profile;
        pane.covers
            .thumbnails
            .insert("b-pid-01".to_owned(), Some(border_fixture(24, 24)));
        pane.covers.thumbnails.insert("b-pid-02".to_owned(), None);
        pane.queue_thumbnails(cx);
        assert!(pane.covers.thumbnails.contains_key("b-pid-01"));
        assert!(!pane.covers.thumbnails.contains_key("b-pid-02"));
        assert!(
            pane.covers
                .thumbnail_queue
                .iter()
                .any(|c| c.pid == "b-pid-02")
        );
        assert!(
            pane.covers
                .thumbnail_queue
                .iter()
                .all(|c| c.pid != "b-pid-01")
        );
    });
}

#[gpui::test]
fn clicking_force_moves_keyboard_focus_off_previous_cover_action(cx: &mut TestAppContext) {
    let (_temp, _db_path, albums, cx) =
        open_cover_fixture(cx, &[("Focus fixture", "400001")]).expect("open cover fixture");
    albums.update(cx, |pane, _| {
        pane.covers.job_trace = Some(Vec::new());
    });

    let enter = Keystroke::parse("enter").expect("enter keystroke");
    let space = Keystroke::parse("space").expect("space keystroke");
    let previous = "apply-covers";
    {
        focus_control_without_click(cx, previous).expect("focus previous cover action");
        click_cover_control(cx, "cover-force");
        let after_click = albums.read_with(cx, |pane, _| {
            assert!(pane.confirmation.is_none());
            assert!(pane.covers.job_trace.as_ref().is_some_and(Vec::is_empty));
            pane.covers.force
        });
        // Clicking Force moves focus off Preview/Apply so Enter/Space never fires them.
        press_enter(cx, &enter);
        press_enter(cx, &space);
        albums.read_with(cx, |pane, _| {
            assert_eq!(pane.covers.force, after_click);
            assert!(pane.confirmation.is_none());
            assert!(
                pane.covers.job_trace.as_ref().is_some_and(Vec::is_empty),
                "Enter/Space after clicking Force must not start {previous}"
            );
        });
        // Focusing Force via keyboard toggles it with Enter and Space without starting Preview/Apply.
        focus_control_without_click(cx, "cover-force").expect("focus Force via keyboard");
        press_enter(cx, &enter);
        albums.read_with(cx, |pane, _| {
            assert_eq!(pane.covers.force, !after_click, "Enter on focused Force");
            assert!(pane.confirmation.is_none());
            assert!(pane.covers.job_trace.as_ref().is_some_and(Vec::is_empty));
        });
        press_enter(cx, &space);
        albums.read_with(cx, |pane, _| {
            assert_eq!(pane.covers.force, after_click, "Space on focused Force");
            assert!(pane.confirmation.is_none());
            assert!(pane.covers.job_trace.as_ref().is_some_and(Vec::is_empty));
        });
    }
}

fn assert_outside_ranked_cover_visible(
    albums: &gpui::Entity<AlbumsPane>,
    cx: &mut VisualTestContext,
    pid: &str,
    expect_last: &'static str,
) -> Option<()> {
    assert!(cx.debug_bounds("cover-current-saved").is_some());
    assert!(cx.debug_bounds("cover-picked-badge").is_some());
    assert!(cx.debug_bounds("cover-jump-saved").is_none());
    albums.read_with(cx, |pane, _| {
        assert!(
            pane.covers.thumbnails.get(pid).is_some_and(Option::is_some),
            "saved outside-36 cover thumbnail must load"
        );
    });
    let stage = cx.debug_bounds("album-stage-content")?;
    let last = cx.debug_bounds(expect_last)?;
    assert!(last.bottom() <= stage.bottom());
    Some(())
}

#[gpui::test]
fn cover_pagination_shows_ranks_19_to_36_resets_on_album_switch_and_keeps_saved_cover(
    cx: &mut TestAppContext,
) {
    const FULL: &str = "Album Full";
    const SMALL: &str = "Album Small";
    let (_temp, db_path, albums, cx) =
        open_cover_fixture(cx, &[(FULL, "500001"), (SMALL, "500002")])
            .expect("open two-album pagination fixture");
    seed_album_photos(&db_path, FULL, "500001", "full", 40).expect("seed 40 photos");
    seed_album_photos(&db_path, SMALL, "500002", "small", 12).expect("seed 12 photos");
    albums.update_in(cx, |pane, window, cx| {
        pane.covers.thumbnail_stub = Some(Arc::new(|_| Some(border_fixture(24, 24))));
        pane.refresh(window, cx);
    });
    cx.run_until_parked();

    // Page 1 shows ranks 1..=18 and Next; clicking Next shows ranks 19..=36 without repeats.
    let page1_pids = albums.read_with(cx, |pane, _| {
        let album = pane.covers.current().expect("focused full album");
        assert_eq!(album.cells.len(), 36);
        let (page, total, slice) = pane.covers.page_slice(album);
        assert_eq!((page, total, slice.len()), (0, 2, 18));
        slice.iter().map(|c| c.pid.clone()).collect::<Vec<_>>()
    });
    assert!(cx.debug_bounds("cover-candidate-1").is_some());
    assert!(cx.debug_bounds("cover-candidate-18").is_some());
    assert!(cx.debug_bounds("cover-candidate-19").is_none());
    click_cover_control(cx, "cover-page-next");
    let page2_pids = albums.read_with(cx, |pane, _| {
        let album = pane.covers.current().expect("focused full album");
        let (page, total, slice) = pane.covers.page_slice(album);
        assert_eq!((page, total, slice.len()), (1, 2, 18));
        slice.iter().map(|c| c.pid.clone()).collect::<Vec<_>>()
    });
    assert_eq!(page1_pids.first().map(String::as_str), Some("full-pid-01"));
    assert_eq!(page1_pids.last().map(String::as_str), Some("full-pid-18"));
    assert_eq!(page2_pids.first().map(String::as_str), Some("full-pid-19"));
    assert_eq!(page2_pids.last().map(String::as_str), Some("full-pid-36"));
    assert!(page2_pids.iter().all(|pid| !page1_pids.contains(pid)));
    assert!(cx.debug_bounds("cover-candidate-18").is_none());
    let stage = cx
        .debug_bounds("album-stage-content")
        .expect("stage bounds");
    let last_p2 = cx.debug_bounds("cover-candidate-36").expect("rank 36 tile");
    assert!(last_p2.bottom() <= stage.bottom());

    // Switching to a <=18 album resets to page 1 and hides Next; switching back stays on page 1.
    click_cover_control(cx, "album-roster-row-1");
    albums.read_with(cx, |pane, _| {
        assert_eq!(pane.selected.as_deref(), Some(SMALL));
        assert_eq!(pane.covers.page, 0);
    });
    assert!(cx.debug_bounds("cover-page-next").is_none());
    assert!(cx.debug_bounds("cover-candidate-12").is_some());

    click_cover_control(cx, "album-roster-row-0");
    albums.read_with(cx, |pane, _| {
        assert_eq!(pane.selected.as_deref(), Some(FULL));
        assert_eq!(pane.covers.page, 0);
    });
    assert!(cx.debug_bounds("cover-candidate-1").is_some());
    assert!(cx.debug_bounds("cover-candidate-19").is_none());

    // A saved cover outside the ranked 36 stays visible as Current cover on page 1 and page 2.
    let db = w2g_db::SyncDatabase::open(&db_path).expect("open db");
    db.albums
        .set_cover_pick("500001", "full-pid-40")
        .expect("pick rank-40 cover outside top 36");
    drop(db);
    albums.update_in(cx, AlbumsPane::refresh);
    cx.run_until_parked();
    assert_outside_ranked_cover_visible(&albums, cx, "full-pid-40", "cover-candidate-18")
        .expect("page 1 outside-36 saved cover");
    click_cover_control(cx, "cover-page-next");
    assert_outside_ranked_cover_visible(&albums, cx, "full-pid-40", "cover-candidate-36")
        .expect("page 2 outside-36 saved cover");

    // Picking rank 25 on page 2 saves it, auto-advances to Album Small on page 1,
    // and returning to Album Full starts on page 1 with a Show page 2 shortcut to rank 25.
    click_cover_control(cx, "cover-candidate-25");
    assert_eq!(
        read_album_cover(&db_path, FULL)
            .expect("read saved rank 25 cover")
            .as_deref(),
        Some("full-media-25")
    );
    albums.read_with(cx, |pane, _| {
        assert_eq!(pane.selected.as_deref(), Some(SMALL));
        assert_eq!(pane.covers.page, 0);
    });
    click_cover_control(cx, "album-roster-row-0");
    albums.read_with(cx, |pane, _| assert_eq!(pane.covers.page, 0));
    assert!(cx.debug_bounds("cover-current-saved").is_some());
    click_cover_control(cx, "cover-jump-saved");
    albums.read_with(cx, |pane, _| assert_eq!(pane.covers.page, 1));
    assert!(cx.debug_bounds("cover-current-saved").is_none());
    assert!(cx.debug_bounds("cover-picked-badge").is_some());
    click_cover_control(cx, "cover-page-prev");
    albums.read_with(cx, |pane, _| assert_eq!(pane.covers.page, 0));
    assert!(cx.debug_bounds("cover-current-saved").is_some());
}

fn seed_year_photos(
    db_path: &Path,
    album: &str,
    uid: &str,
    prefix: &str,
    year: i32,
    base_score: f64,
    count: usize,
) -> Result<(), w2g_db::DbError> {
    use w2g_core::models::PhotoStatus;
    use w2g_db::records::{PhotoRecord, PostRecord};

    let db = w2g_db::SyncDatabase::open(db_path)?;
    let ts = w2g_core::datetime::display_year_start_unix_secs(year).unwrap_or_default() as f64;
    let photos: Vec<_> = (1..=count)
        .map(|n| {
            let mut photo = PhotoRecord::new(
                format!("{prefix}-pid-{n:02}"),
                format!("{prefix}-post"),
                PhotoStatus::Uploaded,
            );
            photo.media_key = Some(format!("{prefix}-media-{n:02}"));
            photo.dedup_key = Some(format!("{prefix}-dedup-{n:02}"));
            photo.photo_score = base_score - n as f64;
            photo.taken_ts = Some(ts + n as f64);
            photo
        })
        .collect();
    db.photos.record_batch_sync(
        uid,
        1,
        &[&format!("{prefix}-post")],
        &photos,
        Some(album),
        &[PostRecord::new(format!("{prefix}-post"))],
    )?;
    Ok(())
}

#[gpui::test]
fn cover_pagination_boundary_keyboard_and_shard_reset(cx: &mut TestAppContext) {
    const ALBUM: &str = "Boundary & shards";
    let (_temp, db_path, albums, cx) =
        open_cover_fixture(cx, &[(ALBUM, "600001")]).expect("open boundary fixture");
    let db = w2g_db::SyncDatabase::open(&db_path).expect("open db");
    let album_num = db
        .albums
        .album_num_for_name(ALBUM)
        .expect("query album num")
        .expect("saved album num");
    db.albums
        .upsert_album_shard(ALBUM, 2020, 2021, "shard-id-2020", false)
        .expect("insert year shard");
    drop(db);
    seed_year_photos(&db_path, ALBUM, "600001", "main", 2025, 100.0, 18).expect("seed 18 main");
    seed_year_photos(&db_path, ALBUM, "600001", "y20", 2020, 100.0, 20).expect("seed 20 shard");
    albums.update_in(cx, |pane, window, cx| {
        pane.covers.thumbnail_stub = Some(Arc::new(|_| Some(border_fixture(24, 24))));
        pane.refresh(window, cx);
    });
    cx.run_until_parked();

    // Exact 18-candidate boundary hides Next; adding a 19th shows Next with rank 19 on page 2.
    assert!(cx.debug_bounds("cover-page-next").is_none());
    seed_year_photos(&db_path, ALBUM, "600001", "extra", 2025, 50.0, 1).expect("seed 19th main");
    albums.update_in(cx, AlbumsPane::refresh);
    cx.run_until_parked();
    assert!(cx.debug_bounds("cover-page-next").is_some());

    // Keyboard Enter on Next, disabled button no-ops, Space on Previous, Enter on Show page 2.
    let enter = Keystroke::parse("enter").expect("enter");
    let space = Keystroke::parse("space").expect("space");
    click_cover_control(cx, "cover-page-prev");
    albums.read_with(cx, |pane, _| assert_eq!(pane.covers.page, 0));
    focus_control_without_click(cx, "cover-page-next").expect("focus Next");
    press_enter(cx, &enter);
    albums.read_with(cx, |pane, _| assert_eq!(pane.covers.page, 1));
    assert!(cx.debug_bounds("cover-candidate-19").is_some());
    assert!(cx.debug_bounds("cover-candidate-18").is_none());
    assert!(cx.debug_bounds("cover-candidate-20").is_none());
    click_cover_control(cx, "cover-page-next");
    albums.read_with(cx, |pane, _| assert_eq!(pane.covers.page, 1));
    focus_control_without_click(cx, "cover-page-prev").expect("focus Previous");
    press_enter(cx, &space);
    albums.read_with(cx, |pane, _| assert_eq!(pane.covers.page, 0));

    // Save rank 19 and jump to page 2 via keyboard Enter on Show page 2.
    let db = w2g_db::SyncDatabase::open(&db_path).expect("open db");
    db.albums
        .set_cover_pick("600001", "extra-pid-01")
        .expect("pick rank 19");
    drop(db);
    albums.update_in(cx, AlbumsPane::refresh);
    cx.run_until_parked();
    focus_control_without_click(cx, "cover-jump-saved").expect("focus Show page 2");
    press_enter(cx, &enter);
    albums.read_with(cx, |pane, _| assert_eq!(pane.covers.page, 1));

    // Switching to the year-shard chip resets page 2 -> page 1.
    click_cover_control(cx, "cover-target-1");
    albums.read_with(cx, |pane, _| {
        assert_eq!(pane.covers.target, Some(2020));
        assert_eq!(pane.covers.page, 0);
    });
    // Auto-advancing from page 2 of a shard to an unpicked primary slot also resets to page 1.
    let db = w2g_db::SyncDatabase::open(&db_path).expect("open db");
    db.albums
        .remove_cover(album_num, i32::MIN)
        .expect("clear primary cover");
    drop(db);
    albums.update_in(cx, AlbumsPane::refresh);
    cx.run_until_parked();
    click_cover_control(cx, "cover-page-next");
    albums.read_with(cx, |pane, _| assert_eq!(pane.covers.page, 1));
    click_cover_control(cx, "cover-candidate-19");
    albums.read_with(cx, |pane, _| {
        assert_eq!(pane.covers.target, Some(i32::MIN));
        assert_eq!(pane.covers.page, 0);
    });
}

#[gpui::test]
fn cover_current_strip_and_notice_fit_all_standard_desktop_sizes(cx: &mut TestAppContext) {
    const ALBUM: &str = "Strip fit";
    let (_temp, db_path, albums, cx) =
        open_cover_fixture(cx, &[(ALBUM, "700001")]).expect("open strip fit fixture");
    seed_album_photos(&db_path, ALBUM, "700001", "fit", 40).expect("seed 40 photos");
    let db = w2g_db::SyncDatabase::open(&db_path).expect("open db");
    db.albums
        .set_cover_pick("700001", "fit-pid-40")
        .expect("pick outside top 36");
    drop(db);
    albums.update_in(cx, |pane, window, cx| {
        pane.covers.thumbnail_stub = Some(Arc::new(|pid| {
            (pid != "fit-pid-40").then(|| border_fixture(24, 24))
        }));
        pane.notice = Some(Ok(crate::AlbumReceipt::Label(
            "Primary destination saved. Preview before uploading.",
        )));
        pane.refresh(window, cx);
    });
    cx.run_until_parked();

    for (width, height, must_fit) in [
        (1280., 720., true),
        (1440., 900., true),
        (1600., 900., true),
        (1920., 1080., true),
        (960., 560., false),
    ] {
        cx.simulate_resize(size(px(width), px(height)));
        cx.run_until_parked();
        assert!(
            cx.debug_bounds("cover-current-saved").is_some(),
            "{width}x{height}: missing inline Current cover pill"
        );
        let stage = cx
            .debug_bounds("album-stage-content")
            .expect("stage bounds");
        let outside_first = cx
            .debug_bounds("cover-candidate-1")
            .expect("first tile with outside-36 cover");
        let last = cx
            .debug_bounds("cover-candidate-18")
            .expect("last tile on page 1");
        if must_fit {
            assert!(
                last.bottom() <= stage.bottom(),
                "{width}x{height}: last {last:?} overflows stage {stage:?} with pill + notice"
            );
            assert!(
                last.right() <= stage.right(),
                "{width}x{height}: last {last:?} overflows stage right {stage:?}"
            );
            // Switching to page 2 keeps the exact same grid origin and tile size.
            click_cover_control(cx, "cover-page-next");
            let page2_first = cx
                .debug_bounds("cover-candidate-19")
                .expect("first tile on page 2");
            assert_eq!(
                page2_first, outside_first,
                "{width}x{height}: Current cover pill must not shift or shrink the grid"
            );
            click_cover_control(cx, "cover-page-prev");
        }
    }

    // Switching from a page-1 cover (pill hidden) to page 2 (pill visible) causes zero layout shift.
    cx.simulate_resize(size(px(1600.), px(900.)));
    cx.run_until_parked();
    click_cover_control(cx, "cover-candidate-5");
    assert!(cx.debug_bounds("cover-current-saved").is_none());
    let p1_first = cx.debug_bounds("cover-candidate-1").expect("page 1 first");
    click_cover_control(cx, "cover-page-next");
    assert!(cx.debug_bounds("cover-current-saved").is_some());
    let p2_first = cx.debug_bounds("cover-candidate-19").expect("page 2 first");
    assert_eq!(
        p2_first, p1_first,
        "showing inline Current cover pill on page 2 must not shift or shrink tiles"
    );
}

#[gpui::test]
fn saved_cover_matches_exact_source_photo_when_media_key_is_shared(cx: &mut TestAppContext) {
    use w2g_core::models::PhotoStatus;
    use w2g_db::records::{PhotoRecord, PostRecord};

    const ALBUM: &str = "Shared key";
    let (_temp, db_path, albums, cx) =
        open_cover_fixture(cx, &[(ALBUM, "800001")]).expect("open shared-key fixture");
    let db = w2g_db::SyncDatabase::open(&db_path).expect("open db");
    let photos: Vec<_> = (1..=40)
        .map(|n| {
            let mut photo =
                PhotoRecord::new(format!("dup-pid-{n:02}"), "dup-post", PhotoStatus::Uploaded);
            let shared = matches!(n, 1 | 25 | 40);
            photo.media_key = Some(if shared {
                "shared-mk".to_owned()
            } else {
                format!("unique-mk-{n:02}")
            });
            photo.dedup_key = Some(format!("dup-dedup-{n:02}"));
            photo.photo_score = 100.0 - f64::from(n);
            photo
        })
        .collect();
    db.photos
        .record_batch_sync(
            "800001",
            1,
            &["dup-post"],
            &photos,
            Some(ALBUM),
            &[PostRecord::new("dup-post")],
        )
        .expect("seed 40 photos with shared media_key");
    // Case A: save rank-40 photo outside top 36 while rank 1 & rank 25 share its media_key.
    db.albums
        .set_cover_pick("800001", "dup-pid-40")
        .expect("pick rank-40 cover");
    drop(db);
    cx.simulate_accessibility_activation();
    albums.update_in(cx, |pane, window, cx| {
        pane.covers.thumbnail_stub = Some(Arc::new(|_| Some(border_fixture(24, 24))));
        pane.refresh(window, cx);
    });
    cx.run_until_parked();

    let pill = cx
        .debug_bounds("cover-current-saved")
        .expect("saved rank-40 photo must remain visible even though rank 1 shares its key");
    let badge = cx.debug_bounds("cover-picked-badge").expect("picked badge");
    let rank1 = cx.debug_bounds("cover-candidate-1").expect("rank 1 tile");
    assert!(pill.contains(&badge.center()));
    assert!(!rank1.contains(&badge.center()));
    assert!(cx.debug_bounds("cover-jump-saved").is_none());
    albums.read_with(cx, |pane, _| {
        assert!(
            pane.covers
                .thumbnails
                .get("dup-pid-40")
                .is_some_and(Option::is_some)
        );
    });
    let a11y = cx.update(|window, _| window.debug_a11y_tree_json().expect("a11y tree"));
    assert!(a11y.contains("Cover candidate 1: pick locally"));
    assert!(!a11y.contains("Cover candidate 1: local pick"));

    // Page 2 must also keep rank-40 in Current cover and not badge rank 25.
    click_cover_control(cx, "cover-page-next");
    let pill_p2 = cx.debug_bounds("cover-current-saved").expect("page 2 pill");
    let badge_p2 = cx.debug_bounds("cover-picked-badge").expect("page 2 badge");
    let rank25 = cx.debug_bounds("cover-candidate-25").expect("rank 25 tile");
    assert!(pill_p2.contains(&badge_p2.center()));
    assert!(!rank25.contains(&badge_p2.center()));
    assert!(cx.debug_bounds("cover-jump-saved").is_none());

    // Case B: save rank-25 on page 2 while rank-1 on page 1 shares its media_key.
    let db = w2g_db::SyncDatabase::open(&db_path).expect("open db");
    db.albums
        .set_cover_pick("800001", "dup-pid-25")
        .expect("pick rank-25 cover");
    drop(db);
    click_cover_control(cx, "cover-page-prev");
    albums.update_in(cx, AlbumsPane::refresh);
    cx.run_until_parked();
    let pill_b = cx
        .debug_bounds("cover-current-saved")
        .expect("rank-25 pill on page 1");
    let badge_b = cx.debug_bounds("cover-picked-badge").expect("badge");
    let rank1_b = cx.debug_bounds("cover-candidate-1").expect("rank 1");
    assert!(pill_b.contains(&badge_b.center()));
    assert!(!rank1_b.contains(&badge_b.center()));
    click_cover_control(cx, "cover-jump-saved");
    albums.read_with(cx, |pane, _| assert_eq!(pane.covers.page, 1));
    assert!(cx.debug_bounds("cover-current-saved").is_none());
    let rank25_tile = cx.debug_bounds("cover-candidate-25").expect("rank 25");
    let tile_badge = cx
        .debug_bounds("cover-picked-badge")
        .expect("rank 25 badge");
    assert!(rank25_tile.contains(&tile_badge.center()));

    // Case C: legacy payloads without `cover_cell` still fall back to matching `media_key`.
    let legacy_cell = PickerCell {
        cell: 1,
        uid: "800001".to_owned(),
        pid: "legacy-pid".to_owned(),
        ext: ".jpg".to_owned(),
        media_key: Some("legacy-mk".to_owned()),
    };
    let legacy_album = PickerAlbum {
        album_num: 1,
        start_year: i32::MIN,
        end_year: i32::MAX,
        album_name: "Legacy".to_owned(),
        cells: vec![legacy_cell.clone()],
        cover: Some("legacy-mk".to_owned()),
        cover_cell: None,
        picked: true,
    };
    assert!(cell_matches_saved_cover(&legacy_album, &legacy_cell));
}

#[gpui::test]
fn switching_between_cover_and_profile_keeps_tabs_header_and_roster_stationary(
    cx: &mut TestAppContext,
) {
    const ALBUM: &str = "Stable Layout Album";
    let (_home, db_path, albums, cx) =
        open_cover_fixture(cx, &[(ALBUM, "500001")]).expect("mount Cover fixture");
    seed_cover_sheet_candidates(&db_path, ALBUM, &albums, cx).expect("seed candidates");

    let stable_geometry = |cx: &mut VisualTestContext| {
        let stage_content = cx
            .debug_bounds("album-stage-content")
            .expect("album-stage-content");
        (
            cx.debug_bounds("album-stage-0").expect("Cover tab"),
            cx.debug_bounds("album-stage-1").expect("Profile tab"),
            cx.debug_bounds("album-roster-row-0").expect("roster row"),
            cx.debug_bounds("album-roster-footer")
                .expect("roster footer"),
            stage_content.top(),
        )
    };

    for (width, height) in [(960., 560.), (1440., 900.)] {
        cx.simulate_resize(size(px(width), px(height)));
        draw_album_frame(cx);
        let on_cover = stable_geometry(cx);

        click_cover_control(cx, "album-stage-1");
        albums.update(cx, |pane, cx| {
            pane.notice = Some(Ok(crate::AlbumReceipt::Label("Profile saved.")));
            cx.notify();
        });
        draw_album_frame(cx);
        assert_eq!(
            stable_geometry(cx),
            on_cover,
            "{width}x{height}: switching Cover -> Profile must not shift tabs, roster, or stage top"
        );
        // Scrolling Profile all the way down must keep the pinned Profile notice visible.
        let scroll = albums.read_with(cx, |pane, _| pane.stage_scroll.clone());
        scroll.set_offset(point(px(0.), -scroll.max_offset().y));
        draw_album_frame(cx);
        let notice = cx
            .debug_bounds("album-profile-notice")
            .expect("pinned profile notice");
        assert!(
            notice.top() >= px(0.) && notice.bottom() <= px(height),
            "{width}x{height}: pinned profile notice {notice:?} must stay visible while scrolled"
        );
        assert_eq!(
            stable_geometry(cx),
            on_cover,
            "{width}x{height}: scrolling Profile must keep shared header and roster stationary"
        );

        click_cover_control(cx, "album-stage-0");
        draw_album_frame(cx);
        assert_eq!(
            stable_geometry(cx),
            on_cover,
            "{width}x{height}: switching Profile -> Cover must not shift tabs, roster, or stage top"
        );
    }
}

#[gpui::test]
fn cover_binding_status_renders_untruncated_at_18px_serif_in_english_and_vietnamese(
    cx: &mut TestAppContext,
) {
    use w2g_studio_core::{
        preferences::{Language, Style, Typeface},
        theme,
    };

    const ALBUM: &str = "Typography Cover Album";

    let _locale = w2g_studio_core::locale::lock_component_locale_for_test();
    let (_home, db_path, albums, cx) =
        open_cover_fixture(cx, &[(ALBUM, "500002")]).expect("mount Cover fixture");
    cx.update(|_, app| {
        let _ = app.text_system().add_fonts(vec![std::borrow::Cow::Borrowed(
            w2g_studio_core::assets::DISPLAY_FONT_TTF,
        )]);
    });
    seed_cover_sheet_candidates(&db_path, ALBUM, &albums, cx).expect("seed candidates");

    for language in [Language::En, Language::Vi] {
        cx.update(|window, app| {
            let mut style = Style::default();
            style.language = language;
            style.font = Typeface::Serif;
            style.size = 18;
            theme::update(app, style, window.appearance());
        });
        for (width, height) in [(960., 560.), (1440., 900.)] {
            cx.simulate_resize(size(px(width), px(height)));
            draw_album_frame(cx);
            let stage = cx
                .debug_bounds("album-stage-content")
                .expect("album-stage-content");
            let binding = cx.debug_bounds("cover-binding").expect("cover-binding");
            let label = albums.read_with(cx, |pane, _| pane.cover_binding_label());
            let shaped_width = cx.update(|window, _| {
                let mut run_font = gpui::font(Typeface::Serif.family());
                run_font.weight = gpui::FontWeight::SEMIBOLD;
                let font_size = window.rem_size() * 0.75;
                let run = gpui::TextRun {
                    len: label.len(),
                    font: run_font,
                    color: gpui::black(),
                    background_color: None,
                    underline: None,
                    strikethrough: None,
                };
                window
                    .text_system()
                    .shape_line(label.into(), font_size, &[run], None)
                    .width
            });
            assert!(
                binding.right() <= stage.right() + px(1.),
                "{language:?} {width}x{height}: cover-binding {binding:?} overflows stage {stage:?}"
            );
            assert!(
                binding.size.width >= shaped_width,
                "{language:?} {width}x{height}: cover-binding width {:?} must fit full 18px IBM Plex Serif label ({label:?}, {shaped_width:?}) without truncation",
                binding.size.width
            );
        }
    }
}
