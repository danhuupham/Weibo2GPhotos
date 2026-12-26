//! End-to-end mock cleanup/recovery controls in the first-profile Studio window.

use std::error::Error;

use gpui::{
    Entity, Modifiers, MouseButton, MouseDownEvent, MouseUpEvent, PlatformInput, VisualTestContext,
};
use w2g_core::models::PhotoStatus;
use w2g_core::pacing::RETRY_MUTATION;
use w2g_db::records::PostRecord;
use w2g_db::{PhotoRecord, SyncDatabase};
use w2g_sync::maint::photo_actions::{MANUAL_ARCHIVE_NOTE, MANUAL_TRASH_NOTE, PhotoActionKind};

use super::{PhotosPane, require, require_equal};
use crate::desktop::gpui_ui::{
    StudioRoot, StudioRoute, Workspace,
    first_profile_fixture::{
        FIRST, FIRST_PHOTO, FirstProfileFixture, PEER, PEER_ALIAS, PEER_SOURCE, RESTORE_FAILURE,
        SHARED_KEY, SHARED_MEDIA, SOURCE, UNSELECTED,
    },
    locale::tr,
    preferences::{Language, Style},
    theme,
};

type FixtureResult<T = ()> = Result<T, Box<dyn Error>>;

const ALIASES: [(&str, &str); 2] = [(SOURCE, FIRST_PHOTO), (PEER_SOURCE, PEER_ALIAS)];

pub(in crate::desktop::gpui_ui) fn run_first_profile_cleanup(
    studio: &Entity<StudioRoot>,
    cx: &mut VisualTestContext,
    remote: &FirstProfileFixture,
    db: &SyncDatabase,
) -> FixtureResult {
    remote.assert_mutations(&[]);
    let rows = FixtureRows::seed(db)?;
    cx.simulate_keystrokes("alt-4");
    cx.run_until_parked();
    let pane = studio.read_with(cx, |studio, _| -> FixtureResult<_> {
        require_equal(&studio.page, &Workspace::Photos)?;
        Ok(studio
            .photos
            .clone()
            .ok_or("open actual Photos workspace")?)
    })?;
    require(
        pane.read_with(cx, |pane, _| {
            !pane.loading && pane.error.is_none() && pane.page_items().len() == 3
        }),
        "Photos must settle with three fixture rows",
    )?;

    review_archive_and_trash(studio, &pane, cx, remote, db, &rows)?;
    recover_from_activity(studio, &pane, cx, remote, db, &rows)?;
    remote.assert_cleanup_exhausted();
    rows.assert_state(db, "uploaded", None)?;
    require_equal(&db.runs.get_recent_runs(1)?.len(), &0)?;
    Ok(())
}

struct FixtureRows {
    uploaded_at: [Option<String>; 2],
    peer: serde_json::Value,
}

impl FixtureRows {
    fn seed(db: &SyncDatabase) -> FixtureResult<Self> {
        for (uid, pid, album, dedup, media, ts) in [
            (
                SOURCE,
                FIRST_PHOTO,
                FIRST,
                SHARED_KEY,
                SHARED_MEDIA,
                1_700_000_002.,
            ),
            (
                PEER_SOURCE,
                PEER_ALIAS,
                PEER,
                SHARED_KEY,
                SHARED_MEDIA,
                1_700_000_001.,
            ),
            (
                PEER_SOURCE,
                UNSELECTED,
                PEER,
                "fixture-independent-key",
                "fixture-independent-media",
                1_700_000_000.,
            ),
        ] {
            let mut photo = PhotoRecord::new(pid, pid, PhotoStatus::Uploaded);
            photo.taken_ts = Some(ts);
            photo.dedup_key = Some(dedup.to_owned());
            photo.media_key = Some(media.to_owned());
            db.photos.record_batch_sync(
                uid,
                1,
                &[pid],
                &[photo],
                Some(album),
                &[PostRecord::new(pid)],
            )?;
        }
        let [first, second] = ALIASES.map(|(uid, pid)| -> FixtureResult<_> {
            let detail = db
                .query_photo_detail(uid, pid)?
                .ok_or("seeded alias missing")?;
            require_equal(detail.item.status.as_str(), "uploaded")?;
            require(
                detail.item.uploaded_at.is_some(),
                "seeded row retains upload timestamp",
            )?;
            Ok(detail.item.uploaded_at)
        });
        Ok(Self {
            uploaded_at: [first?, second?],
            peer: serde_json::to_value(
                db.query_photo_detail(PEER_SOURCE, UNSELECTED)?
                    .ok_or("seeded independent photo missing")?,
            )?,
        })
    }

    fn assert_state(&self, db: &SyncDatabase, status: &str, note: Option<&str>) -> FixtureResult {
        for ((uid, pid), uploaded_at) in ALIASES.iter().zip(&self.uploaded_at) {
            let detail = db
                .query_photo_detail(uid, pid)?
                .ok_or("selected alias missing")?;
            require_equal(detail.item.status.as_str(), status)?;
            require_equal(&detail.item.last_error.as_deref(), &note)?;
            require_equal(&detail.item.uploaded_at, uploaded_at)?;
            require_equal(&detail.dedup_key.as_deref(), &Some(SHARED_KEY))?;
            require_equal(&detail.media_key.as_deref(), &Some(SHARED_MEDIA))?;
        }
        let peer = db
            .query_photo_detail(PEER_SOURCE, UNSELECTED)?
            .ok_or("independent photo missing")?;
        require_equal(&serde_json::to_value(peer)?, &self.peer)?;
        Ok(())
    }
}

fn review_archive_and_trash(
    studio: &Entity<StudioRoot>,
    pane: &Entity<PhotosPane>,
    cx: &mut VisualTestContext,
    remote: &FirstProfileFixture,
    db: &SyncDatabase,
    rows: &FixtureRows,
) -> FixtureResult {
    use PhotoActionKind::{Archive, Trash, Unarchive};
    select_aliases(pane, cx, "uploaded")?;
    let before = w2g_db::db_version_token(&db.db_path);
    click(cx, "photos-album")?;
    click(cx, "photos-picker-choice-First synthetic profile")?;
    assert_review(pane, cx, Archive, 1, 0, 1)?;
    click(cx, "cleanup-apply")?;
    require(
        pane.read_with(cx, |pane, _| pane.cleanup_review.is_some() && !pane.busy),
        "hidden alias must block Apply",
    )?;
    click(cx, "cleanup-cancel")?;
    assert_alias_selection(pane, cx, "uploaded");
    remote.assert_mutations(&[]);
    require_equal(&w2g_db::db_version_token(&db.db_path), &before)?;

    click(cx, "photos-album")?;
    click(cx, "photos-picker-all")?;
    assert_review(pane, cx, Archive, 0, 1, 2)?;
    let opener = pane
        .read_with(cx, |pane, _| {
            pane.cleanup_opener
                .as_ref()
                .and_then(gpui::WeakFocusHandle::upgrade)
        })
        .ok_or("retain the visible cleanup review opener")?;
    click(cx, "cleanup-cancel")?;
    cx.update(|window, _| {
        require(
            opener.is_rendered(window) && opener.is_focused(window),
            "Cancel must restore its opener",
        )
    })?;
    assert_alias_selection(pane, cx, "uploaded");
    remote.assert_mutations(&[]);
    require_equal(&w2g_db::db_version_token(&db.db_path), &before)?;

    assert_review(pane, cx, Archive, 0, 1, 2)?;
    let (release, gate) = async_channel::bounded(1);
    pane.update(cx, |pane, _| pane.action_gate = Some(gate));
    click(cx, "cleanup-apply")?;
    require(
        pane.read_with(cx, |pane, _| pane.busy && pane.cleanup_review.is_none()),
        "accepted Apply closes review while mutation is pending",
    )?;
    assert_alias_selection(pane, cx, "uploaded");
    assert_stable_focus(pane, cx);
    remote.assert_mutations(&[]);
    require_equal(&w2g_db::db_version_token(&db.db_path), &before)?;
    open_activity(studio, pane, cx);
    cx.update(|window, app| {
        require(
            studio.read(app).activity_panel_focus.is_focused(window),
            "Activity owns focus while Archive is pending",
        )
    })?;
    release.try_send(())?;
    cx.run_until_parked();
    cx.update(|window, app| {
        let root = studio.read(app);
        require(
            root.activity_open && root.activity_panel_focus.is_focused(window),
            "Archive completion must not steal Activity focus",
        )?;
        require(
            !pane.read(app).busy,
            "Archive settled while Activity is open",
        )
    })?;
    cx.simulate_keystrokes("escape");
    cx.run_until_parked();
    require(
        !studio.read_with(cx, |studio, _| studio.activity_open),
        "Escape closed Activity",
    )?;
    assert_completed(pane, cx);
    remote.assert_mutations(&[Archive]);
    rows.assert_state(db, "uploaded", Some(MANUAL_ARCHIVE_NOTE))?;
    assert_receipt(cx, Language::En, "Archive: 2 applied, 0 skipped, 0 failed")?;

    select_aliases(pane, cx, "uploaded")?;
    unarchive_with_immediate_navigation(studio, pane, cx)?;
    assert_completed(pane, cx);
    remote.assert_mutations(&[Archive, Unarchive]);
    rows.assert_state(db, "uploaded", None)?;
    assert_receipt(
        cx,
        Language::En,
        "Unarchive: 2 applied, 0 skipped, 0 failed",
    )?;

    select_aliases(pane, cx, "uploaded")?;
    assert_review(pane, cx, Trash, 0, 1, 2)?;
    click(cx, "cleanup-apply")?;
    assert_completed(pane, cx);
    remote.assert_mutations(&[Archive, Unarchive, Trash]);
    rows.assert_state(db, "trashed", Some(MANUAL_TRASH_NOTE))?;
    assert_receipt(cx, Language::En, "Trash: 2 applied, 0 skipped, 0 failed")?;
    Ok(())
}

// A navigation event can follow a pointer action before the next Photos frame.
// Hold the real mutation while observing the first rendered Loupe focus.
fn unarchive_with_immediate_navigation(
    studio: &Entity<StudioRoot>,
    pane: &Entity<PhotosPane>,
    cx: &mut VisualTestContext,
) -> FixtureResult {
    let (release, gate) = async_channel::bounded(1);
    pane.update(cx, |pane, _| pane.action_gate = Some(gate));
    let position = cx
        .debug_bounds("Unarchive")
        .ok_or("visible Unarchive action")?
        .center();
    cx.update(|window, app| {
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
        require(pane.read(app).busy, "real pointer action started")?;
        studio.update(app, |studio, cx| {
            studio.navigate(StudioRoute::Workspace(Workspace::Dashboard), window, cx);
            studio.navigate(
                StudioRoute::OpenPhoto {
                    uid: SOURCE.to_owned(),
                    pid: FIRST_PHOTO.to_owned(),
                },
                window,
                cx,
            );
        });
        window.refresh();
        window.draw(app).clear(app);
        require(
            pane.read(app).loupe_is_open(),
            "real route opened the Loupe",
        )?;
        require(
            pane.read(app).loupe_focus.contains_focused(window, app),
            "first Loupe frame must own focus immediately after a pending cleanup",
        )
    })?;
    cx.run_until_parked();
    cx.update(|window, app| {
        require(
            pane.read(app).busy && pane.read(app).loupe_focus.contains_focused(window, app),
            "Loupe keeps focus while Unarchive is pending",
        )
    })?;
    release.try_send(())?;
    cx.run_until_parked();
    cx.update(|window, app| {
        require(
            !pane.read(app).busy && pane.read(app).loupe_focus.contains_focused(window, app),
            "Unarchive completion must not steal Loupe focus",
        )
    })?;
    cx.simulate_keystrokes("escape");
    cx.run_until_parked();
    require(
        !pane.read_with(cx, |pane, _| pane.loupe_is_open()),
        "Escape closed Loupe",
    )?;
    Ok(())
}

fn recover_from_activity(
    studio: &Entity<StudioRoot>,
    pane: &Entity<PhotosPane>,
    cx: &mut VisualTestContext,
    remote: &FirstProfileFixture,
    db: &SyncDatabase,
    rows: &FixtureRows,
) -> FixtureResult {
    use PhotoActionKind::{Archive, Restore, Trash, Unarchive};
    open_activity(studio, pane, cx);
    click(cx, "activity-route-Open trash")?;
    require(
        studio.read_with(cx, |studio, _| {
            studio.page == Workspace::Photos && !studio.activity_open
        }),
        "Open Trash route returns to Photos",
    )?;
    require(
        pane.read_with(cx, |pane, _| {
            pane.filters.status == "trashed" && pane.page_items().len() == ALIASES.len()
        }),
        "Trash view contains exactly the two trashed aliases",
    )?;
    select_aliases(pane, cx, "trashed")?;
    let before = w2g_db::db_version_token(&db.db_path);
    click(cx, "Restore")?;
    require(
        pane.read_with(cx, |pane, _| !pane.busy && !pane.loading),
        "failed Restore settles",
    )?;
    assert_stable_focus(pane, cx);
    assert_alias_selection(pane, cx, "trashed");
    rows.assert_state(db, "trashed", Some(MANUAL_TRASH_NOTE))?;
    require_equal(&w2g_db::db_version_token(&db.db_path), &before)?;
    let mut expected = vec![Archive, Unarchive, Trash];
    expected.extend(std::iter::repeat_n(Restore, RETRY_MUTATION.attempts));
    remote.assert_mutations(&expected);
    assert_receipt(
        cx,
        Language::En,
        &format!("No restore request was confirmed. 0 skipped, 2 failed. • {RESTORE_FAILURE}"),
    )?;

    // Retry the same retained rows at compact width in Vietnamese, using
    // the real localized control rather than directly invoking the action.
    cx.simulate_resize(gpui::size(gpui::px(960.), gpui::px(900.)));
    cx.update(|window, app| {
        let mut style = Style::current(app);
        style.language = Language::Vi;
        theme::update(app, style, window.appearance());
    });
    cx.run_until_parked();
    assert_alias_selection(pane, cx, "trashed");
    click(cx, tr("Restore"))?;
    assert_completed(pane, cx);
    expected.push(Restore);
    remote.assert_mutations(&expected);
    rows.assert_state(db, "uploaded", None)?;
    require(
        pane.read_with(cx, |pane, _| pane.page_items().is_empty()),
        "accepted Restore empties the Trash view",
    )?;
    assert_receipt(
        cx,
        Language::Vi,
        "Google Photos đã tiếp nhận yêu cầu khôi phục theo lô nhưng chưa xác nhận từng ảnh. Trong các mục đã chọn: 2 thuộc lô đã tiếp nhận, 0 bị bỏ qua, 0 gặp lỗi.",
    )?;
    open_activity(studio, pane, cx);
    cx.simulate_keystrokes("escape");
    cx.run_until_parked();
    require(
        !studio.read_with(cx, |studio, _| studio.activity_open),
        "Escape closed Activity",
    )?;
    assert_stable_focus(pane, cx);
    assert_receipt(
        cx,
        Language::En,
        "Google Photos accepted restore batches without confirming individual photos. Selected entries: 2 in accepted batches; 0 skipped; 0 failed.",
    )?;
    Ok(())
}

fn assert_alias_selection(pane: &Entity<PhotosPane>, cx: &mut VisualTestContext, status: &str) {
    pane.read_with(cx, |pane, _| {
        assert_eq!(pane.selection.selected.len(), ALIASES.len());
        for (uid, pid) in ALIASES {
            assert_eq!(
                pane.selection
                    .selected
                    .get(&(uid.to_owned(), pid.to_owned()))
                    .map(String::as_str),
                Some(status)
            );
        }
    });
}

fn select_aliases(
    pane: &Entity<PhotosPane>,
    cx: &mut VisualTestContext,
    status: &str,
) -> FixtureResult {
    require(
        pane.read_with(cx, |pane, _| pane.selection.selected.is_empty()),
        "selection must start empty",
    )?;
    let indices = pane.read_with(cx, |pane, _| {
        pane.page_items()
            .iter()
            .enumerate()
            .filter_map(|(idx, item)| {
                ALIASES
                    .contains(&(item.uid.as_str(), item.pid.as_str()))
                    .then_some(idx)
            })
            .collect::<Vec<_>>()
    });
    require_equal(&indices.len(), &ALIASES.len())?;
    let selectors = ["photos-select-0", "photos-select-1", "photos-select-2"];
    for idx in indices {
        click(cx, selectors[idx])?;
    }
    assert_alias_selection(pane, cx, status);
    Ok(())
}

fn assert_review(
    pane: &Entity<PhotosPane>,
    cx: &mut VisualTestContext,
    kind: PhotoActionKind,
    hidden: usize,
    actionable: usize,
    visible: usize,
) -> FixtureResult {
    click(
        cx,
        match kind {
            PhotoActionKind::Archive => "Review Archive",
            PhotoActionKind::Trash => "Review Trash",
            _ => return Err("only destructive/reviewed actions belong here".into()),
        },
    )?;
    pane.read_with(cx, |pane, _| {
        let review = pane
            .cleanup_review
            .as_ref()
            .ok_or("open actual cleanup review")?;
        require_equal(&review.kind, &kind)?;
        require_equal(&review.hidden, &hidden)?;
        let preview = review
            .result
            .as_ref()
            .ok_or("cleanup preview has not settled")?
            .as_ref()
            .map_err(String::as_str)?;
        require_equal(&preview.actionable_count(), &actionable)?;
        require_equal(&preview.items().len(), &visible)?;
        require(!pane.busy, "cleanup review does not mutate")?;
        Ok(())
    })
}

fn assert_completed(pane: &Entity<PhotosPane>, cx: &mut VisualTestContext) {
    pane.read_with(cx, |pane, _| {
        assert!(!pane.busy && !pane.loading && pane.cleanup_review.is_none());
        assert!(pane.selection.selected.is_empty());
    });
    assert_stable_focus(pane, cx);
}

fn assert_stable_focus(pane: &Entity<PhotosPane>, cx: &mut VisualTestContext) {
    cx.update(|window, app| {
        let focus = &pane.read(app).focus;
        assert!(
            focus.is_rendered(window) && focus.is_focused(window),
            "action must retain keyboard focus on the persistent Photos pane"
        );
    });
}

fn open_activity(
    studio: &Entity<StudioRoot>,
    pane: &Entity<PhotosPane>,
    cx: &mut VisualTestContext,
) {
    cx.run_until_parked();
    assert!(!studio.read_with(cx, |studio, _| studio.activity_open));
    assert_stable_focus(pane, cx);
    cx.simulate_keystrokes("ctrl-j");
    cx.run_until_parked();
    assert!(
        studio.read_with(cx, |studio, _| studio.activity_open),
        "Ctrl+J must open Activity after dispatching cleanup"
    );
    assert!(
        studio.read_with(cx, |studio, app| studio.dashboard.read(app).app.is_some()),
        "Activity opened but the status snapshot did not settle"
    );
}

fn click(cx: &mut VisualTestContext, selector: &'static str) -> FixtureResult {
    let bounds = cx
        .debug_bounds(selector)
        .ok_or_else(|| format!("missing {selector}"))?;
    cx.simulate_click(bounds.center(), Modifiers::default());
    cx.run_until_parked();
    Ok(())
}

fn assert_receipt(cx: &mut VisualTestContext, language: Language, expected: &str) -> FixtureResult {
    let tree = cx
        .update(|window, app| {
            let mut style = Style::current(app);
            if style.language != language {
                style.language = language;
                theme::update(app, style, window.appearance());
            }
            window.refresh();
            window.draw(app).clear(app);
            window.debug_a11y_tree_json()
        })
        .ok_or("capture the rendered Photos receipt")?;
    require(
        cx.debug_bounds("studio-notice-message-photos").is_some(),
        "Photos receipt is visibly rendered",
    )?;
    require(
        tree.contains(expected),
        &format!("missing receipt: {expected}"),
    )?;
    Ok(())
}
