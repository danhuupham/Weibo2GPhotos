//! Cross-workspace `StudioRoot` GPUI tests for Albums tabs, first profile journey, and roster.

use std::sync::Arc;

use gpui::{Entity, Focusable, KeyDownEvent, TestAppContext, VisualTestContext, px};
use gpui_component::{WindowExt as _, dialog::DialogEntrance};
use w2g_core::config::save_config_doc;
use w2g_core::config_profiles::ConfigDocument;
use w2g_core::credentials::MemoryCredentialStore;
use w2g_desktop::runtime::DesktopRuntime;
use w2g_desktop::types::BackendError;
use w2g_studio_albums::{AlbumsPane, test_support::*};
use w2g_studio_core::route::{ALBUM_TABS, StudioRoute, Workspace};

use crate::first_profile_fixture::FirstProfileFixture;
use w2g_studio::StudioRoot;

fn preview_test_runtime(
    albums: &[(&str, &str)],
) -> Result<(tempfile::TempDir, DesktopRuntime), Box<dyn std::error::Error>> {
    let tmp = tempfile::tempdir()?;
    let config = tmp.path().join("config.toml");
    save_config_doc(&config, &ConfigDocument::default())?;
    let runtime = DesktopRuntime::with_credential_store(
        tmp.path().to_path_buf(),
        config,
        tmp.path().join("state.sqlite3"),
        Arc::new(MemoryCredentialStore::new()),
        Arc::new(|| {}),
        Arc::new(|| {}),
    );
    for &(name, uid) in albums {
        let draft = AlbumDraft {
            name: name.to_owned(),
            uids_text: uid.to_owned(),
            ..AlbumDraft::default()
        };
        runtime.upsert_album_sync(draft.to_upsert_req().map_err(|problem| problem.text())?)?;
    }
    Ok((tmp, runtime))
}

fn press_keyboard_key(
    cx: &mut VisualTestContext,
    key: &'static str,
) -> Result<(), Box<dyn std::error::Error>> {
    let keystroke = gpui::Keystroke::parse(key)?;
    cx.simulate_event(KeyDownEvent {
        keystroke: keystroke.clone(),
        is_held: false,
        prefer_character_input: false,
    });
    cx.simulate_event(gpui::KeyUpEvent { keystroke });
    cx.run_until_parked();
    Ok(())
}

fn click_album_action(cx: &mut VisualTestContext, selector: &'static str) -> Result<(), String> {
    cx.run_until_parked();
    let target = cx
        .debug_bounds(selector)
        .ok_or_else(|| format!("{selector} was not rendered"))?;
    cx.simulate_click(target.center(), gpui::Modifiers::none());
    cx.run_until_parked();
    Ok(())
}

pub(super) fn check_album_receipt(
    cx: &mut VisualTestContext,
    language: w2g_studio_core::preferences::Language,
    expected: &str,
) {
    use w2g_studio_core::{preferences::Style, theme};
    let rendered: Result<bool, &str> = cx.update(|window, app| {
        let mut style = Style::current(app);
        style.language = language;
        theme::update(app, style, window.appearance());
        window.refresh();
        window.draw(app).clear(app);
        let tree = window
            .debug_a11y_tree_json()
            .ok_or("profile was not rendered")?;
        let tree: serde_json::Value =
            serde_json::from_str(&tree).map_err(|_parse_error| "invalid tree")?;
        let nodes = tree["nodes"].as_object().ok_or("missing nodes")?;
        Ok(nodes
            .values()
            .any(|node| node["aria"]["role"] == "Status" && node["aria"]["label"] == expected))
    });
    assert_eq!(rendered, Ok(true), "missing rendered receipt: {expected}");
}

fn focus_second_roster_row(pane: &Entity<AlbumsPane>, cx: &mut VisualTestContext) {
    pane.update_in(cx, |pane, window, cx| {
        pane.sync_roster_for_test(window, cx);
        pane.roster.update(cx, |state, cx| {
            state.set_selected_index(Some(gpui_component::IndexPath::new(1)), window, cx);
            cx.notify();
        });
        pane.roster.read(cx).focus_handle(cx).focus(window, cx);
    });
    cx.run_until_parked();
}

#[gpui::test]
fn album_workspace_tabs_activate_only_on_commit_and_keep_the_dirty_route_guard(
    cx: &mut TestAppContext,
) {
    let temp = tempfile::tempdir().expect("isolated Studio home");
    let config = temp.path().join("config.toml");
    let db = temp.path().join("state.sqlite3");
    save_config_doc(&config, &ConfigDocument::default()).expect("seed empty config");
    let runtime = DesktopRuntime::with_credential_store(
        temp.path().to_path_buf(),
        config,
        db,
        Arc::new(MemoryCredentialStore::default()),
        Arc::new(|| {}),
        Arc::new(|| {}),
    );
    let initial = AlbumDraft {
        name: "Bảo Lam".to_owned(),
        uids_text: "123456".to_owned(),
        ..AlbumDraft::default()
    };
    runtime
        .upsert_album_sync(initial.to_upsert_req().expect("valid synthetic profile"))
        .expect("persist the baseline");
    let (root, cx) = cx.add_window_view(|window, cx| StudioRoot::in_kit(runtime, true, window, cx));
    cx.simulate_resize(gpui::size(px(960.), px(560.)));
    cx.run_until_parked();
    let studio = root
        .read_with(cx, |root, _| StudioRoot::entity(root))
        .expect("stock Kit Root contains Studio");
    cx.simulate_keystrokes("3");
    cx.run_until_parked();
    for selector in [
        ALBUM_TABS[1].2,
        ALBUM_TABS[0].2,
        "album-stage-1",
        "album-stage-0",
    ] {
        click_album_action(cx, selector).expect("activate a segmented album tab");
        let tab = cx.debug_bounds(selector).expect("active tab");
        cx.update(|window, _| {
            let tab = tab.scale(window.scale_factor());
            assert!(
                !window
                    .painted_underlines()
                    .iter()
                    .any(|line| tab.contains(&line.bounds.center())),
                "pointer focus must not underline {selector}"
            );
        });
    }
    let albums = studio.read_with(cx, |studio, _| studio.albums.clone().expect("Library pane"));
    cx.update(|window, app| {
        albums.update(app, |pane, cx| {
            pane.stage = Stage::Profile;
            pane.fields[Field::Name as usize]
                .read(cx)
                .focus_handle(cx)
                .focus(window, cx);
            cx.notify();
        });
    });
    cx.run_until_parked();
    cx.simulate_keystrokes("end");
    cx.simulate_input(" draft");
    assert_dirty_library(cx, &studio, &albums, None);
    assert_dirty_review_route(cx, &studio, &albums);
    assert!(!cx.simulate_close());
    assert!(studio.read_with(cx, |studio, _| studio.close_review_open()));
    cx.run_until_parked();
    assert_keep_editing_focus(cx, &studio);
    cx.simulate_keystrokes("escape");
    assert!(studio.read_with(cx, |studio, _| !studio.close_review_open()));
    assert_dirty_library(cx, &studio, &albums, None);

    let library =
        focus_library_without_activation(cx).expect("focus the Library tab without activating it");
    cx.simulate_keystrokes("right");
    let status = cx.update(|window, app| window.focused(app).expect("focus Album Status"));
    assert_ne!(status, library);
    assert_dirty_library(cx, &studio, &albums, None);
    for (key, target) in [
        ("home", &library),
        ("end", &status),
        ("left", &library),
        ("left", &status),
    ] {
        cx.simulate_keystrokes(key);
        cx.update(|window, _| assert!(target.is_focused(window)));
        assert_dirty_library(cx, &studio, &albums, None);
    }

    activate_album_tab(
        cx,
        gpui::Keystroke::parse("enter").expect("valid activation key"),
        &studio,
        &albums,
    );
    press_album_key(cx, "enter").expect("valid enter activation");
    assert_dirty_library(cx, &studio, &albums, None);
    let launcher = if cfg!(target_os = "macos") {
        "cmd-k"
    } else {
        "ctrl-k"
    };
    cx.simulate_keystrokes(launcher);
    assert!(studio.read_with(cx, |studio, _| studio.launcher_open()));
    cx.simulate_keystrokes("escape");
    assert!(studio.read_with(cx, |studio, _| !studio.launcher_open()));
    assert_dirty_library(cx, &studio, &albums, None);

    focus_library_without_activation(cx).expect("focus the Library tab without activating it");
    cx.simulate_keystrokes("end");
    activate_album_tab(
        cx,
        gpui::Keystroke::parse("space").expect("valid activation key"),
        &studio,
        &albums,
    );
    cx.simulate_keystrokes("escape");
    assert_dirty_library(cx, &studio, &albums, None);

    let status_tab = cx
        .debug_bounds(ALBUM_TABS[1].2)
        .expect("visible Album Status tab");
    cx.simulate_click(status_tab.center(), gpui::Modifiers::none());
    assert_dirty_library(cx, &studio, &albums, Some(Workspace::AlbumStatus));
    assert_keep_editing_focus(cx, &studio);
    cx.simulate_keystrokes("tab");
    assert_dirty_library(cx, &studio, &albums, Some(Workspace::AlbumStatus));
    press_album_key(cx, "enter").expect("valid enter activation");
    studio.read_with(cx, |studio, _| {
        assert_eq!(studio.page, Workspace::AlbumStatus);
        assert!(studio.pending_route.is_none());
    });
    albums.read_with(cx, |pane, _| {
        assert!(!pane.is_dirty());
        assert_eq!(pane.draft.name, "Bảo Lam");
    });
}

fn assert_dirty_review_route(
    cx: &mut VisualTestContext,
    studio: &Entity<StudioRoot>,
    albums: &Entity<AlbumsPane>,
) {
    assert!(
        click_album_action(cx, "add-album").is_ok(),
        "review a dirty transition to New"
    );
    assert!(albums.read_with(cx, |pane, _| matches!(
        pane.confirmation,
        Some(Confirmation::Discard { .. })
    )));

    // A newer unrelated overlay must survive closing the exact Albums
    // dialog beneath it, with neither dirty mutation nor a competing prompt.
    let unrelated = cx.update(|window, app| {
        window.open_dialog(app, |dialog, _, _| {
            dialog
                .title("Unrelated synthetic decision")
                .entrance(DialogEntrance::None)
        })
    });
    cx.run_until_parked();
    let unrelated_focus = cx.update(|window, app| window.focused(app));
    assert!(unrelated_focus.is_some());
    assert!(!cx.simulate_close());
    cx.run_until_parked();
    assert!(studio.read_with(cx, |studio, _| !studio.close_review_open()));
    assert!(albums.read_with(cx, |pane, _| pane.confirmation.is_none()));
    assert!(cx.update(gpui_component::WindowExt::has_active_dialog));
    assert_eq!(
        cx.update(|window, app| window.focused(app)),
        unrelated_focus
    );
    cx.update(|window, app| window.close_dialog_by_id(unrelated, app));
    cx.run_until_parked();
    assert!(cx.update(|window, app| !window.has_active_dialog(app)));
    assert_dirty_library(cx, studio, albums, None);
    assert!(click_album_action(cx, "add-album").is_ok());

    // A real window-manager Close must not leave the independent Kit
    // confirmation above the shell's dirty-close prompt.
    assert!(!cx.simulate_close());
    cx.run_until_parked();
    assert!(studio.read_with(cx, |studio, _| studio.close_review_open()));
    assert!(
        albums.read_with(cx, |pane, _| pane.confirmation.is_none()),
        "window close must cancel the active album review before presenting the dirty-close prompt"
    );
    assert_keep_editing_focus(cx, studio);
    cx.simulate_keystrokes("escape");
    cx.run_until_parked();
    assert_dirty_library(cx, studio, albums, None);

    assert!(
        click_album_action(cx, "add-album").is_ok(),
        "reopen a dirty transition review"
    );
    cx.simulate_keystrokes("alt-2");
    cx.run_until_parked();
    assert!(albums.read_with(cx, |pane, _| pane.confirmation.is_none()));
    assert_dirty_library(cx, studio, albums, Some(Workspace::Photos));
    assert_keep_editing_focus(cx, studio);
    cx.simulate_keystrokes("escape");
    cx.run_until_parked();
    assert_dirty_library(cx, studio, albums, None);
}

fn assert_dirty_library(
    cx: &mut VisualTestContext,
    studio: &Entity<StudioRoot>,
    albums: &Entity<AlbumsPane>,
    pending: Option<Workspace>,
) {
    studio.read_with(cx, |studio, _| {
        assert_eq!(studio.page, Workspace::Albums);
        assert_eq!(studio.pending_route, pending.map(StudioRoute::Workspace));
    });
    albums.read_with(cx, |pane, _| {
        assert!(pane.is_dirty());
        assert_eq!(pane.draft.name, "Bảo Lam draft");
    });
}

fn assert_keep_editing_focus(cx: &mut VisualTestContext, studio: &Entity<StudioRoot>) {
    cx.update(|window, app| {
        assert!(
            studio.read(app).discard_keep_focus.is_focused(window),
            "Keep editing must have initial focus in the discard dialog"
        );
    });
}

fn focus_library_without_activation(cx: &mut VisualTestContext) -> Option<gpui::FocusHandle> {
    let library = cx.debug_bounds(ALBUM_TABS[0].2)?;
    let modifiers = gpui::Modifiers::none();
    let outside = gpui::point(px(2.), px(2.));
    // Stock tabs take focus at pointer-down. Release away from the tab so
    // the following navigation starts with focus but without activation.
    cx.simulate_mouse_move(library.center(), None, modifiers);
    cx.simulate_mouse_down(library.center(), gpui::MouseButton::Left, modifiers);
    cx.simulate_mouse_move(outside, Some(gpui::MouseButton::Left), modifiers);
    cx.simulate_mouse_up(outside, gpui::MouseButton::Left, modifiers);
    cx.update(|window, app| window.focused(app))
}

fn activate_album_tab(
    cx: &mut VisualTestContext,
    keystroke: gpui::Keystroke,
    studio: &Entity<StudioRoot>,
    albums: &Entity<AlbumsPane>,
) {
    cx.simulate_event(KeyDownEvent {
        keystroke: keystroke.clone(),
        is_held: false,
        prefer_character_input: false,
    });
    assert_dirty_library(cx, studio, albums, None);
    cx.simulate_event(gpui::KeyUpEvent { keystroke });
    assert_dirty_library(cx, studio, albums, Some(Workspace::AlbumStatus));
    assert_keep_editing_focus(cx, studio);
}

#[cfg(debug_assertions)]
#[gpui::test]
fn first_saved_profile_reviews_binding_and_preview_without_starting_sync(cx: &mut TestAppContext) {
    use crate::first_profile_fixture::{
        DESTINATION, FIRST, MALFORMED, PEER, PEER_DESTINATION, PEER_SOURCE, REFUSED, SOURCE,
    };
    use std::sync::atomic::{AtomicBool, Ordering};
    use w2g_db::SyncDatabase;
    use w2g_studio_core::{locale, preferences::Language};

    let _locale = locale::lock_component_locale_for_test();
    let (_home, mut runtime) = preview_test_runtime(&[(PEER, PEER_SOURCE)]).expect("seed peer");
    // The credential store stays empty: no accidental live client can authenticate.
    // The real Confirm still acquires both locks, reads that store and runs the
    // actual collection verifier and guarded database write over this backend.
    let remote = Arc::new(FirstProfileFixture::new());
    runtime.fixture_gphotos = Some(Arc::<FirstProfileFixture>::clone(&remote));
    runtime.fixture_cdn = Some(Arc::<FirstProfileFixture>::clone(&remote));
    let preview_remote = Arc::<FirstProfileFixture>::clone(&remote);
    runtime.fixture_first_page = Some(Arc::new(move |uid| preview_remote.first_page(uid)));
    let db = SyncDatabase::open(runtime.db_path()).expect("open disposable library");
    db.albums
        .set_album_id(PEER, PEER_DESTINATION)
        .expect("seed peer binding");
    let observed = runtime.clone();
    let sync_started = Arc::new(AtomicBool::new(false));
    let record_sync = Arc::clone(&sync_started);
    let (pane, studio, cx) = open_first_profile_journey(
        cx,
        runtime,
        Arc::new(move |_, _| {
            record_sync.store(true, Ordering::Relaxed);
            Err(BackendError::internal("preview must not dispatch sync"))
        }),
    )
    .expect("open the real Studio Library");
    enter_new_profile(&pane, cx, FIRST, SOURCE).expect("type the new local profile");
    assert!(db.albums.album_num_for_name(FIRST).unwrap().is_none());
    click_album_action(cx, "save-profile").expect("save the new local profile");
    let first_num = db
        .albums
        .album_num_for_name(FIRST)
        .unwrap()
        .expect("new saved profile");
    check_album_receipt(cx, Language::En, "Album profile saved.");
    let saved = w2g_db::db_version_token(&db.db_path);
    let profiles = [(FIRST, SOURCE), (PEER, PEER_SOURCE)]
        .map(|(name, uid)| w2g_core::config_profiles::AlbumEntry::new(name, vec![uid.to_owned()]));
    assert_eq!(db.albums.list_configured_albums().unwrap(), profiles);
    assert!(db.albums.get_album_id(FIRST).unwrap().is_none());
    review_first_binding(&pane, cx, FIRST, first_num, DESTINATION)
        .expect("review the exact first binding");
    click_album_action(cx, "album-confirm-cancel").expect("cancel first binding");
    assert!(!pane.read_with(cx, |pane, _| pane.confirmation.is_some() || pane.writing));
    remote.assert_reads(&[]);
    check_album_receipt(cx, Language::En, "Album profile saved.");
    assert!(db.albums.get_album_id(FIRST).unwrap().is_none());
    assert_eq!(w2g_db::db_version_token(&db.db_path), saved);
    assert!(profile_journey_has_no_photo_work(&db, &observed).unwrap());
    assert!(!sync_started.load(Ordering::Relaxed));
    remote.assert_preview_reads(&[]);

    assert_rejected_first_bindings(&pane, cx, &remote, &db, first_num, &saved, &profiles)
        .expect("rejected binding checks");
    let bound = assert_accepted_first_binding(&pane, cx, &remote, &db, first_num, &saved)
        .expect("accepted binding checks");
    assert!(!sync_started.load(Ordering::Relaxed));
    assert!(profile_journey_has_no_photo_work(&db, &observed).unwrap());
    select_profile_roster_row(&pane, cx, PEER).expect("select distinct peer");
    select_profile_roster_row(&pane, cx, FIRST).expect("reselect first profile");
    remote.assert_preview_reads(&[]);
    click_album_action(cx, "preview-selected-album").expect("check only the selected saved source");
    assert!(pane.read_with(cx, |pane, _| pane.confirmation.is_none()));
    remote.assert_preview_reads(&[SOURCE]);
    assert!(pane.read_with(cx, |pane, _| matches!(&pane.notice, Some(Ok(AlbumPreviewReceipt { name, report })) if name == FIRST && report.new_ids == 2 && report.unknown == 1 && report.tracked_here == 0 && report.tracked_elsewhere == 0)));
    check_album_receipt(
        cx,
        Language::En,
        "“Aster Vale” · Untracked: 2 · Tracked for this source: 0 · Tracked for another source: 0 · Entries without a photo ID: 1. Counts are per source, before screening.",
    );
    assert!(!sync_started.load(Ordering::Relaxed));
    assert!(profile_journey_has_no_photo_work(&db, &observed).unwrap());
    assert_bound_profile_snapshot(&db, &profiles).expect("exact local profile bindings");
    assert_eq!(w2g_db::db_version_token(&db.db_path), bound);
    remote.assert_reads(&[REFUSED, MALFORMED, PEER_DESTINATION, DESTINATION]);

    // The separate core first-sync test exercises upload orchestration. Seed
    // the corresponding post-sync entries here so this same window exercises
    // the actual cleanup and recovery controls without a live sync.
    crate::first_profile_cleanup::run_first_profile_cleanup(&studio, cx, &remote, &db)
        .expect("first profile cleanup and recovery journey");
    assert!(!sync_started.load(Ordering::Relaxed));
    let app = observed.app_state_sync();
    assert_eq!(app.activity_jobs().count(), 0);
    assert!(app.last_outcome.is_none());
    remote.assert_preview_reads(&[SOURCE]);
    remote.assert_reads(&[REFUSED, MALFORMED, PEER_DESTINATION, DESTINATION]);
    assert_bound_profile_snapshot(&db, &profiles).expect("exact local profile bindings");
}

#[cfg(debug_assertions)]
fn assert_bound_profile_snapshot(
    db: &w2g_db::SyncDatabase,
    profiles: &[w2g_core::config_profiles::AlbumEntry],
) -> Result<(), Box<dyn std::error::Error>> {
    use super::require_equal;
    use crate::first_profile_fixture::{DESTINATION, FIRST, PEER, PEER_DESTINATION};

    require_equal(
        &db.albums.get_album_id(FIRST)?.as_deref(),
        &Some(DESTINATION),
    )?;
    require_equal(
        &db.albums.get_album_id(PEER)?.as_deref(),
        &Some(PEER_DESTINATION),
    )?;
    require_equal(db.albums.list_configured_albums()?.as_slice(), profiles)?;
    Ok(())
}

#[cfg(debug_assertions)]
fn assert_rejected_first_bindings(
    pane: &Entity<AlbumsPane>,
    cx: &mut VisualTestContext,
    remote: &FirstProfileFixture,
    db: &w2g_db::SyncDatabase,
    first_num: u32,
    saved: &str,
    profiles: &[w2g_core::config_profiles::AlbumEntry],
) -> Result<(), Box<dyn std::error::Error>> {
    use super::{require, require_equal};
    use crate::first_profile_fixture::{
        DESTINATION, FIRST, MALFORMED, PEER, PEER_DESTINATION, REFUSED,
    };
    use w2g_studio_core::preferences::Language;

    review_first_binding(pane, cx, FIRST, first_num, DESTINATION)?;
    let raw_tree = cx
        .update(|window, _| window.debug_a11y_tree_json())
        .ok_or("capture Bind review a11y tree")?;
    let parsed_tree: serde_json::Value = serde_json::from_str(&raw_tree)?;
    let destination_exposes_a11y = parsed_tree["nodes"].as_object().is_some_and(|nodes| {
        nodes.values().any(|node| {
            node["aria"]["label"].as_str() == Some("Google Photos album ID")
                || node["aria"]["on_action"].as_array().is_some_and(|actions| {
                    actions.iter().any(|item| item.as_str() == Some("SetValue"))
                })
        })
    });
    require(
        !destination_exposes_a11y,
        "background destination input exposes no a11y node or SetValue while Bind modal is open",
    )?;
    cx.simulate_input(MALFORMED);
    cx.run_until_parked();
    require_equal(
        pane.read_with(cx, |pane, app| {
            pane.destination.read(app).value().to_string()
        })
        .as_str(),
        DESTINATION,
    )?;
    require(
        pane.read_with(cx, |pane, _| pane.confirmation.is_some()),
        "blocked background edit leaves the open review dialog intact",
    )?;
    click_album_action(cx, "album-confirm-cancel")?;
    require(
        pane.read_with(cx, |pane, _| pane.confirmation.is_none()),
        "cancelling the review closes the dialog",
    )?;
    require(
        cx.debug_bounds("album-confirm").is_none(),
        "cancelled review can no longer be confirmed",
    )?;
    remote.assert_reads(&[]);
    require_equal(w2g_db::db_version_token(&db.db_path).as_str(), saved)?;

    // Use the real review and Confirm for every negative control. A valid,
    // readable but already-owned destination must still be rejected locally.
    for (id, reason, reads) in [
        (
            "https://example.invalid/fixture",
            "Paste the album ID only, without the Google Photos URL.",
            &[][..],
        ),
        (REFUSED, "Fixture album is not readable", &[REFUSED][..]),
        (
            MALFORMED,
            "Google Photos did not return album data for this ID",
            &[REFUSED, MALFORMED][..],
        ),
        (
            PEER_DESTINATION,
            "Choose a distinct, unused Google Photos album ID.",
            &[REFUSED, MALFORMED, PEER_DESTINATION][..],
        ),
    ] {
        review_first_binding(pane, cx, FIRST, first_num, id)?;
        click_album_action(cx, "album-confirm")?;
        let problem = pane
            .read_with(cx, |pane, _| match &pane.notice {
                Some(Err(AlbumProblem::Verbatim(error)))
                    if !pane.writing && pane.confirmation.is_none() =>
                {
                    Some(error.clone())
                }
                _ => None,
            })
            .ok_or("rejected Confirm must settle with an error")?;
        require(
            problem.contains(reason),
            &format!("expected error for {id}: {reason}, got {problem}"),
        )?;
        check_album_receipt(cx, Language::En, &problem);
        remote.assert_reads(reads);
        require(
            db.albums.get_album_id(FIRST)?.is_none(),
            "rejected Confirm must leave profile unbound",
        )?;
        require_equal(
            &db.albums.get_album_id(PEER)?.as_deref(),
            &Some(PEER_DESTINATION),
        )?;
        require_equal(db.albums.list_configured_albums()?.as_slice(), profiles)?;
        require_equal(w2g_db::db_version_token(&db.db_path).as_str(), saved)?;
    }
    Ok(())
}

#[cfg(debug_assertions)]
fn assert_accepted_first_binding(
    pane: &Entity<AlbumsPane>,
    cx: &mut VisualTestContext,
    remote: &FirstProfileFixture,
    db: &w2g_db::SyncDatabase,
    first_num: u32,
    saved: &str,
) -> Result<String, Box<dyn std::error::Error>> {
    use super::{require, require_equal};
    use crate::first_profile_fixture::{
        DESTINATION, FIRST, MALFORMED, PEER, PEER_DESTINATION, REFUSED,
    };
    use w2g_studio_core::preferences::Language;

    review_first_binding(pane, cx, FIRST, first_num, DESTINATION)?;
    click_album_action(cx, "album-confirm")?;
    remote.assert_reads(&[REFUSED, MALFORMED, PEER_DESTINATION, DESTINATION]);
    remote.assert_binding_exhausted();
    require(
        !pane.read_with(cx, |pane, _| pane.writing || pane.confirmation.is_some()),
        "accepted Confirm settled and review closed",
    )?;
    require(
        pane.read_with(cx, |pane, app| {
            pane.destination.read(app).value().is_empty()
        }),
        "accepted Confirm clears destination input",
    )?;
    require_equal(
        &db.albums.get_album_id(FIRST)?.as_deref(),
        &Some(DESTINATION),
    )?;
    require_equal(
        &db.albums.get_album_id(PEER)?.as_deref(),
        &Some(PEER_DESTINATION),
    )?;
    check_album_receipt(cx, Language::Vi, "Đã lưu đích chính.");
    check_album_receipt(cx, Language::En, "Primary destination saved.");
    let bound = w2g_db::db_version_token(&db.db_path);
    require(bound != saved, "Confirm must persist a real local binding")?;
    Ok(bound)
}

#[cfg(debug_assertions)]
fn open_first_profile_journey(
    cx: &mut TestAppContext,
    runtime: DesktopRuntime,
    start_sync: StartScopedSync,
) -> Result<
    (
        Entity<AlbumsPane>,
        Entity<StudioRoot>,
        &mut VisualTestContext,
    ),
    String,
> {
    use w2g_studio_core::{
        preferences::{Language, Style},
        theme,
    };

    let (root, cx) = cx.add_window_view(|window, cx| StudioRoot::in_kit(runtime, true, window, cx));
    cx.simulate_resize(gpui::size(px(1440.), px(1200.)));
    cx.update(|window, app| {
        let mut style = Style::current(app);
        style.language = Language::En;
        style.reduce_motion = true;
        theme::update(app, style, window.appearance());
    });
    cx.simulate_accessibility_activation();
    cx.run_until_parked();
    let studio = root
        .read_with(cx, |root, _| StudioRoot::entity(root))
        .ok_or("Kit hosts Studio")?;
    cx.simulate_keystrokes("3");
    cx.run_until_parked();
    let pane = studio
        .read_with(cx, |studio, _| studio.albums.clone())
        .ok_or("open Library pane")?;
    pane.update(cx, |pane, _| pane.start_sync = start_sync);
    Ok((pane, studio, cx))
}

#[cfg(debug_assertions)]
fn enter_new_profile(
    pane: &Entity<AlbumsPane>,
    cx: &mut VisualTestContext,
    name: &str,
    source: &str,
) -> Result<(), String> {
    click_album_action(cx, "add-album")?;
    if !pane.read_with(cx, |pane, _| pane.creating) {
        return Err("New did not open a draft profile".to_owned());
    }
    for (field, value) in [(Field::Name, name), (Field::Uids, source)] {
        let focus = pane.read_with(cx, |pane, app| {
            pane.fields[field as usize].read(app).focus_handle(app)
        });
        cx.update(|window, app| focus.focus(window, app));
        cx.simulate_input(value);
    }
    Ok(())
}

#[cfg(debug_assertions)]
fn type_binding_id(
    pane: &Entity<AlbumsPane>,
    cx: &mut VisualTestContext,
    value: &str,
) -> Result<(), String> {
    let scroll = pane.read_with(cx, |pane, _| pane.stage_scroll.clone());
    scroll.set_offset(gpui::point(px(0.), -scroll.max_offset().y));
    cx.update(|window, app| {
        window.refresh();
        window.draw(app).clear(app);
    });
    let focus = pane.read_with(cx, |pane, app| pane.destination.read(app).focus_handle(app));
    cx.update(|window, app| focus.focus(window, app));
    cx.simulate_keystrokes("ctrl-a");
    cx.simulate_input(value);
    cx.run_until_parked();
    if !pane.read_with(cx, |pane, app| pane.destination.read(app).value() == value) {
        return Err("destination input did not accept the typed ID".to_owned());
    }
    Ok(())
}

#[cfg(debug_assertions)]
fn press_album_key(cx: &mut VisualTestContext, key: &'static str) -> Result<(), String> {
    let keystroke = gpui::Keystroke::parse(key).map_err(|err| err.to_string())?;
    cx.simulate_event(KeyDownEvent {
        keystroke: keystroke.clone(),
        is_held: false,
        prefer_character_input: false,
    });
    cx.simulate_event(gpui::KeyUpEvent { keystroke });
    cx.run_until_parked();
    Ok(())
}

#[cfg(debug_assertions)]
fn review_first_binding(
    pane: &Entity<AlbumsPane>,
    cx: &mut VisualTestContext,
    name: &str,
    number: u32,
    value: &str,
) -> Result<(), String> {
    type_binding_id(pane, cx, value)?;
    // Follow the real destination field's next tab stop, as in the refresh regression.
    cx.simulate_keystrokes("tab");
    press_album_key(cx, "enter")?;
    let exact = pane.read_with(cx, |pane, _| {
        matches!(&pane.confirmation, Some(Confirmation::Bind { name: reviewed_name, album_num, destination, .. }) if reviewed_name == name && *album_num == number && destination == value)
    });
    let label = profile_dialog_label(cx)?;
    let expected = format!(
        "Check access to Google Photos album “{value}” and save it as the primary destination for “{name}”? This will not upload photos."
    );
    if !exact || label != expected {
        return Err(format!("expected {expected}, observed {label}"));
    }
    Ok(())
}

#[cfg(debug_assertions)]
fn profile_dialog_label(cx: &mut VisualTestContext) -> Result<String, String> {
    fn detail<'a>(
        nodes: &'a serde_json::Map<String, serde_json::Value>,
        node: &serde_json::Value,
    ) -> Option<&'a str> {
        node["children"].as_array()?.iter().find_map(|id| {
            let child = nodes.get(id.as_str()?)?;
            if child["element_id"]
                .as_str()
                .is_some_and(|id| id.contains("album-review-detail"))
            {
                child["aria"]["value"].as_str()
            } else {
                detail(nodes, child)
            }
        })
    }
    let text = cx
        .update(|window, app| {
            window.refresh();
            window.draw(app).clear(app);
            window.debug_a11y_tree_json()
        })
        .ok_or("capture profile review")?;
    let tree: serde_json::Value = serde_json::from_str(&text).map_err(|err| err.to_string())?;
    let nodes = tree["nodes"]
        .as_object()
        .ok_or("no accessible review tree")?;
    let mut dialogs = nodes
        .values()
        .filter(|node| node["aria"]["role"] == "Dialog");
    let dialog = dialogs.next().ok_or("profile review missing")?;
    if dialogs.next().is_some() {
        return Err("ambiguous profile review".into());
    }
    detail(nodes, dialog)
        .map(str::to_owned)
        .ok_or_else(|| "exact scoped profile review detail missing".to_owned())
}

#[cfg(debug_assertions)]
fn select_profile_roster_row(
    pane: &Entity<AlbumsPane>,
    cx: &mut VisualTestContext,
    name: &str,
) -> Result<(), String> {
    let index = pane
        .read_with(cx, |pane, _| {
            pane.albums.iter().position(|entry| entry.name == name)
        })
        .ok_or("profile missing from roster")?;
    let selector = match index {
        0 => "album-roster-row-0",
        1 => "album-roster-row-1",
        _ => return Err("expected exactly two fixture profiles".to_owned()),
    };
    click_album_action(cx, selector)?;
    if !pane.read_with(cx, |pane, _| pane.selected.as_deref() == Some(name)) {
        return Err(format!("profile {name} was not selected"));
    }
    Ok(())
}

#[cfg(debug_assertions)]
fn profile_journey_has_no_photo_work(
    db: &w2g_db::SyncDatabase,
    runtime: &DesktopRuntime,
) -> Result<bool, w2g_db::DbError> {
    let page = w2g_db::ReadOnlyDb::open(&db.db_path)?
        .query_photos(&w2g_db::queries::PhotoFilterParams::default())?;
    let app = runtime.app_state_sync();
    Ok(page.total == 0
        && db.discovery.count_pending_photos(None)? == 0
        && db.runs.get_recent_runs(1)?.is_empty()
        && app.activity_jobs().count() == 0
        && app.last_outcome.is_none())
}

#[gpui::test]
fn screening_choices_form_one_control_and_edit_only_the_draft(cx: &mut TestAppContext) {
    use w2g_studio_albums::TriBool;
    let _locale = w2g_studio_core::locale::lock_component_locale_for_test();
    // Exercise the choices immediately, without a partially revealed hit target.
    cx.update(|app| app.set_reduce_motion(true));
    let (_home, runtime) = preview_test_runtime(&[("Studio profile", "123456")]).expect("profile");
    let observed = runtime.clone();
    let before = observed.get_config_sync();
    let (root, cx) = cx.add_window_view(|window, cx| StudioRoot::in_kit(runtime, true, window, cx));
    cx.simulate_resize(gpui::size(px(1600.), px(900.)));
    cx.simulate_accessibility_activation();
    cx.run_until_parked();
    let studio = root.read_with(cx, |root, _| StudioRoot::entity(root).expect("Studio"));
    cx.simulate_keystrokes("3");
    cx.run_until_parked();
    let pane = studio.read_with(cx, |studio, _| studio.albums.clone().expect("Library pane"));
    click_album_action(cx, "album-stage-1").expect("open Profile");
    assert!(cx.debug_bounds("profile-solo").is_none());
    click_album_action(cx, "profile-toggle-screening").expect("show override options");
    press_keyboard_key(cx, "space").expect("collapse the focused header");
    assert!(cx.debug_bounds("profile-solo").is_none());
    press_keyboard_key(cx, "enter").expect("expand the focused header");
    cx.update(|window, app| window.draw(app).clear(app));
    let stage = cx.debug_bounds("album-stage-content").unwrap();
    for id in ["profile-solo", "profile-favorite"] {
        let bounds = cx.debug_bounds(id).expect("profile dropdown");
        assert!(
            stage.contains(&bounds.center()),
            "{bounds:?} outside {stage:?}"
        );
    }
    click_album_action(cx, "profile-solo").expect("open single-face dropdown");
    click_album_action(cx, "profile-choice-on").expect("enable single-face filter");
    assert!(
        pane.read_with(cx, |pane, _| pane.draft.solo_only == TriBool::True
            && pane.is_dirty())
    );
    click_album_action(cx, "profile-toggle-screening").expect("collapse custom options");
    assert!(cx.debug_bounds("profile-solo").is_none());
    let tree = cx.update(|window, app| {
        window.draw(app).clear(app);
        window.debug_a11y_tree_json().unwrap()
    });
    let tree: serde_json::Value = serde_json::from_str(&tree).unwrap();
    assert!(tree["nodes"].as_object().unwrap().values().any(|node| {
        let aria = &node["aria"];
        aria["role"] == "Button"
            && aria["expanded"] == false
            && aria["label"] == w2g_studio_core::locale::tr("Screening and favorites · Custom")
    }));
    click_album_action(cx, "profile-toggle-screening").expect("reopen custom options");
    cx.update(|window, app| window.draw(app).clear(app));
    assert!(pane.read_with(cx, |pane, _| pane.draft.solo_only == TriBool::True));
    click_album_action(cx, "profile-solo").expect("open current override");
    click_album_action(cx, "profile-choice-inherit").expect("restore inheritance");
    assert!(
        pane.read_with(cx, |pane, _| pane.draft.solo_only == TriBool::Inherit
            && !pane.is_dirty())
    );
    assert_eq!(observed.get_config_sync(), before);
}

#[gpui::test]
fn roster_first_enter_works_after_pointer_release_while_unmounted(cx: &mut TestAppContext) {
    cx.update(gpui_component::init);
    let (_home, runtime) =
        preview_test_runtime(&[("A synthetic", "123456"), ("B synthetic", "987654")])
            .expect("offline fixture");
    let observed = runtime.clone();
    let before = observed.get_config_sync();
    let (root, cx) = cx.add_window_view(|window, cx| StudioRoot::in_kit(runtime, true, window, cx));
    cx.simulate_resize(gpui::size(px(1440.), px(900.)));
    cx.run_until_parked();
    let studio = root
        .read_with(cx, |root, _| StudioRoot::entity(root))
        .expect("stock Kit Root contains Studio");
    cx.simulate_keystrokes("alt-3");
    cx.run_until_parked();
    let pane = studio.read_with(cx, |studio, _| studio.albums.clone().expect("Library pane"));
    pane.update_in(cx, |pane, window, cx| {
        pane.show_album("A synthetic".to_owned(), window, cx);
    });
    focus_second_roster_row(&pane, cx);

    let pressed = cx.debug_bounds("album-roster-row-1").unwrap().center();
    cx.simulate_event(gpui::MouseDownEvent {
        position: pressed,
        modifiers: gpui::Modifiers::none(),
        button: gpui::MouseButton::Left,
        click_count: 1,
        first_mouse: false,
    });
    // Unlike a release over the retained list, a release in another
    // workspace cannot run the roster's pointer cleanup handlers.
    cx.simulate_keystrokes("alt-1");
    cx.run_until_parked();
    assert!(studio.read_with(cx, |studio, _| studio.page == Workspace::Dashboard));
    assert!(cx.debug_bounds("album-roster-row-1").is_none());
    cx.simulate_event(gpui::MouseUpEvent {
        position: pressed,
        modifiers: gpui::Modifiers::none(),
        button: gpui::MouseButton::Left,
        click_count: 1,
    });
    cx.simulate_keystrokes("alt-3");
    cx.run_until_parked();
    assert!(studio.read_with(cx, |studio, _| studio.page == Workspace::Albums));
    assert!(pane.read_with(cx, |pane, _| {
        pane.selected.as_deref() == Some("A synthetic") && !pane.is_dirty()
    }));
    focus_second_roster_row(&pane, cx);
    press_keyboard_key(cx, "enter").expect("first roster confirmation");
    assert!(pane.read_with(cx, |pane, _| {
        pane.selected.as_deref() == Some("B synthetic") && pane.confirmation.is_none()
    }));
    assert_eq!(observed.get_config_sync(), before);
}

#[cfg(debug_assertions)]
fn dispatch_without_settling(cx: &mut VisualTestContext, selector: &'static str) {
    use gpui::{MouseButton, MouseDownEvent, MouseUpEvent, PlatformInput};

    let position = cx.debug_bounds(selector).expect(selector).center();
    cx.update(|window, app| {
        window.dispatch_event(
            PlatformInput::MouseDown(MouseDownEvent {
                position,
                button: MouseButton::Left,
                click_count: 1,
                ..Default::default()
            }),
            app,
        );
        window.dispatch_event(
            PlatformInput::MouseUp(MouseUpEvent {
                position,
                button: MouseButton::Left,
                click_count: 1,
                ..Default::default()
            }),
            app,
        );
        window.refresh();
        window.draw(app).clear(app);
    });
}

#[cfg(debug_assertions)]
fn open_overlay_without_settling(cx: &mut VisualTestContext, key: &'static str) {
    use gpui::PlatformInput;

    let keystroke = gpui::Keystroke::parse(key).expect("overlay shortcut");
    cx.update(|window, app| {
        window.dispatch_event(
            PlatformInput::KeyDown(KeyDownEvent {
                keystroke,
                is_held: false,
                prefer_character_input: false,
            }),
            app,
        );
        window.refresh();
        window.draw(app).clear(app);
    });
}

#[cfg(debug_assertions)]
#[gpui::test]
fn album_and_cover_problems_survive_workspace_navigation_until_dismissed(cx: &mut TestAppContext) {
    use w2g_studio_core::notices::{NoticeEvent, NoticeLevel, NoticeSource};

    let (_home, runtime) = preview_test_runtime(&[("First", "700001"), ("Peer", "700002")])
        .expect("isolated profiles");
    let (pane, studio, cx) = open_first_profile_journey(
        cx,
        runtime.clone(),
        Arc::new(|_, _| panic!("Receipt navigation must not dispatch Sync")),
    )
    .expect("open Albums");
    let saved = w2g_db::db_version_token(runtime.db_path());
    let navigate = |cx: &mut VisualTestContext, workspace| {
        studio.update_in(cx, |studio, window, cx| {
            studio.navigate(StudioRoute::Workspace(workspace), window, cx);
        });
        cx.run_until_parked();
        assert_eq!(studio.read_with(cx, |studio, _| studio.page), workspace);
    };
    let show = |cx: &mut VisualTestContext, source, level, text: &'static str| {
        pane.update(cx, |_, cx| {
            cx.emit(NoticeEvent::Show(source, level, text.into()));
        });
        cx.run_until_parked();
    };
    let check = |cx: &mut VisualTestContext, selector, text: &str, visible| {
        cx.run_until_parked();
        let tree = cx
            .update(|window, app| {
                window.draw(app).clear(app);
                window.debug_a11y_tree_json()
            })
            .expect("read the rendered receipt");
        assert_eq!(tree.contains(text), visible, "{text}: {tree}");
        assert_eq!(cx.debug_bounds(selector).is_some(), visible, "{selector}");
    };

    for (stage, source, selector, dismiss) in [
        (
            Stage::Profile,
            NoticeSource::Albums,
            "studio-notice-albums",
            "dismiss-studio-notice-albums",
        ),
        (
            Stage::Covers,
            NoticeSource::Cover,
            "studio-notice-cover",
            "dismiss-studio-notice-cover",
        ),
    ] {
        pane.update_in(cx, |pane, window, cx| {
            pane.change_stage_for_test(stage, window, cx);
        });
        for (level, text, retained) in [
            (NoticeLevel::Warning, "Synthetic scope warning", true),
            (NoticeLevel::Error, "Synthetic scope error", true),
            (NoticeLevel::Success, "Synthetic scope success", false),
        ] {
            show(cx, source, level, text);
            check(cx, selector, text, true);
            navigate(cx, Workspace::Dashboard);
            check(cx, selector, text, false);
            navigate(cx, Workspace::Albums);
            check(cx, selector, text, retained);
            if retained {
                click_album_action(cx, dismiss).expect("dismiss the actual receipt");
                check(cx, selector, text, false);
                navigate(cx, Workspace::Dashboard);
                navigate(cx, Workspace::Albums);
                check(cx, selector, text, false);
            }
        }
    }

    // Both scopes may hold a result while only the highest-priority card is
    // mounted. Departure must preserve a queued problem and clear a queued success.
    const WARNING: &str = "Synthetic queued album warning";
    const ERROR: &str = "Synthetic first cover error";
    show(cx, NoticeSource::Albums, NoticeLevel::Warning, WARNING);
    show(cx, NoticeSource::Cover, NoticeLevel::Error, ERROR);
    check(cx, "studio-notice-cover", ERROR, true);
    check(cx, "studio-notice-albums", WARNING, false);
    navigate(cx, Workspace::Dashboard);
    check(cx, "studio-notice-cover", ERROR, false);
    check(cx, "studio-notice-albums", WARNING, false);
    navigate(cx, Workspace::Albums);
    click_album_action(cx, "dismiss-studio-notice-cover").expect("dismiss first problem");
    check(cx, "studio-notice-albums", WARNING, true);

    const SUCCESS: &str = "Synthetic queued cover success";
    show(cx, NoticeSource::Cover, NoticeLevel::Success, SUCCESS);
    check(cx, "studio-notice-cover", SUCCESS, false);
    navigate(cx, Workspace::Dashboard);
    navigate(cx, Workspace::Albums);
    check(cx, "studio-notice-albums", WARNING, true);
    click_album_action(cx, "dismiss-studio-notice-albums").expect("dismiss queued warning");
    check(cx, "studio-notice-cover", SUCCESS, false);

    // Selecting a different album explicitly invalidates the old action scope.
    show(cx, NoticeSource::Cover, NoticeLevel::Error, ERROR);
    check(cx, "studio-notice-cover", ERROR, true);
    pane.update_in(cx, |pane, window, cx| {
        pane.show_album("Peer".to_owned(), window, cx);
        pane.show_album("First".to_owned(), window, cx);
    });
    cx.run_until_parked();
    check(cx, "studio-notice-cover", ERROR, false);
    assert!(runtime.app_state_sync().active_jobs.is_empty());
    assert_eq!(w2g_db::db_version_token(runtime.db_path()), saved);
}

#[cfg(debug_assertions)]
#[gpui::test]
fn album_admission_receipts_survive_overlays_but_not_reselection(cx: &mut TestAppContext) {
    use std::sync::atomic::{AtomicUsize, Ordering};
    use w2g_platform::lock::ProcessLock;
    use w2g_studio_core::notices::NoticeSource;

    let (home, runtime) = preview_test_runtime(&[("First", "700001"), ("Peer", "700002")])
        .expect("isolated profiles");
    let db = runtime.db_path().to_path_buf();
    let mut lock = ProcessLock::new(home.path().join(".weibo2gphotos.lock"));
    lock.acquire().expect("hold actual run lock");
    let calls = Arc::new(AtomicUsize::new(0));
    let count = Arc::clone(&calls);
    let sync_runtime = runtime.clone();
    let starter: StartScopedSync = Arc::new(move |req, sources| {
        assert_eq!(req.album.as_deref(), Some("First"));
        assert_eq!(sources, ["700001"]);
        count.fetch_add(1, Ordering::Relaxed);
        sync_runtime.start_album_sync(&req, sources).map(|_| ())
    });
    let (pane, studio, cx) =
        open_first_profile_journey(cx, runtime.clone(), starter).expect("open Albums");
    // A lock already held when the pane refreshes disables live Sync.
    dispatch_without_settling(cx, "sync-selected-album");
    assert!(!pane.read_with(cx, |pane, _| pane.sync_starting));
    assert_eq!(calls.load(Ordering::Relaxed), 0);
    lock.release();
    pane.update_in(cx, |pane, window, cx| pane.refresh(window, cx));
    cx.run_until_parked();
    let saved = w2g_db::db_version_token(&db);
    let displayed = |cx: &VisualTestContext| {
        studio.read_with(cx, |studio, app| {
            studio
                .notices
                .read(app)
                .test_displayed_text(NoticeSource::Albums)
        })
    };
    let launcher = if cfg!(target_os = "macos") {
        "cmd-k"
    } else {
        "ctrl-k"
    };
    for (i, key) in ["ctrl-j", launcher].into_iter().enumerate() {
        dispatch_without_settling(cx, "sync-selected-album");
        assert!(pane.read_with(cx, |pane, _| pane.sync_starting));
        // The lock arrives after the enabled click but before its worker runs.
        lock.acquire()
            .expect("race another process at live admission");
        open_overlay_without_settling(cx, key);
        assert!(studio.read_with(cx, |studio, _| if i == 0 {
            studio.activity_open
        } else {
            studio.launcher_open()
        }));
        assert_eq!(calls.load(Ordering::Relaxed), i);
        cx.run_until_parked();
        lock.release();
        assert_eq!(calls.load(Ordering::Relaxed), i + 1);
        assert!(!pane.read_with(cx, |pane, _| pane.sync_starting));
        assert!(
            displayed(cx).is_none(),
            "overlay must redact the pending receipt"
        );
        cx.simulate_keystrokes("escape");
        pane.update_in(cx, |pane, window, cx| pane.refresh(window, cx));
        cx.run_until_parked();
        assert!(
            displayed(cx).is_some_and(|text| text.contains("Another weibo2gphotos run")),
            "admission failed without a job; returning to the same album must show the reason"
        );
    }

    for leave_workspace in [false, true] {
        dispatch_without_settling(cx, "sync-selected-album");
        assert!(pane.read_with(cx, |pane, _| pane.sync_starting));
        // The lock arrives after the enabled click but before its worker runs.
        lock.acquire()
            .expect("race another process at live admission");
        if leave_workspace {
            studio.update_in(cx, |studio, window, cx| {
                studio.navigate(StudioRoute::Workspace(Workspace::Dashboard), window, cx);
                studio.navigate(StudioRoute::Workspace(Workspace::Albums), window, cx);
            });
        } else {
            pane.update_in(cx, |pane, window, cx| {
                pane.show_album("Peer".to_owned(), window, cx);
                pane.show_album("First".to_owned(), window, cx);
            });
        }
        cx.run_until_parked();
        lock.release();
        pane.update_in(cx, |pane, window, cx| pane.refresh(window, cx));
        cx.run_until_parked();
        assert_eq!(
            pane.read_with(cx, |pane, _| pane.selected.clone())
                .as_deref(),
            Some("First")
        );
        assert!(
            displayed(cx).is_none(),
            "actual departure invalidates an old scoped receipt"
        );
    }
    assert_eq!(calls.load(Ordering::Relaxed), 4);
    assert!(runtime.app_state_sync().active_jobs.is_empty());
    assert!(runtime.app_state_sync().last_outcome.is_none());
    assert_eq!(w2g_db::db_version_token(&db), saved);
}

#[cfg(debug_assertions)]
#[gpui::test]
fn cover_admission_receipts_respect_workspace_and_exact_album_scope(cx: &mut TestAppContext) {
    use w2g_platform::lock::ProcessLock;
    use w2g_studio_core::notices::NoticeSource;

    let (home, runtime) = preview_test_runtime(&[("First", "700001"), ("Peer", "700002")])
        .expect("isolated profiles");
    let db = runtime.db_path().to_path_buf();
    let mut lock = ProcessLock::new(home.path().join(".weibo2gphotos.lock"));
    lock.acquire().expect("hold actual run lock");
    let (pane, studio, cx) = open_first_profile_journey(
        cx,
        runtime.clone(),
        Arc::new(|_, _| panic!("Cover must never dispatch Sync Album")),
    )
    .expect("open Cover");
    let saved = w2g_db::db_version_token(&db);

    // Start with a real UI review; dispatch Confirm but pause before its admission task runs.
    for (all_albums, overlay, reselect, expect_receipt) in [
        (false, true, false, true),
        (false, false, true, false),
        (true, false, false, true),
    ] {
        pane.update_in(cx, |pane, window, cx| {
            pane.show_album("First".to_owned(), window, cx);
            pane.change_cover_scope_for_test(all_albums, cx);
        });
        cx.run_until_parked();
        click_album_action(cx, "apply-covers").expect("open exact cover review");
        dispatch_without_settling(cx, "album-confirm");
        assert!(cx.debug_bounds("cover-job-pending").is_some());
        if overlay {
            open_overlay_without_settling(cx, "ctrl-j");
            assert!(studio.read_with(cx, |studio, _| studio.activity_open));
        } else {
            pane.update_in(cx, |pane, window, cx| {
                pane.show_album("Peer".to_owned(), window, cx);
                if reselect {
                    pane.show_album("First".to_owned(), window, cx);
                }
            });
        }
        cx.run_until_parked();
        assert!(cx.debug_bounds("cover-job-pending").is_none());
        let displayed = |cx: &VisualTestContext| {
            studio.read_with(cx, |studio, app| {
                studio
                    .notices
                    .read(app)
                    .test_displayed_text(NoticeSource::Cover)
            })
        };
        if overlay {
            assert!(displayed(cx).is_none(), "redacted while Activity is open");
            cx.simulate_keystrokes("escape");
            cx.run_until_parked();
        }
        assert_eq!(
            displayed(cx).is_some_and(|text| text.contains("Another weibo2gphotos run")),
            expect_receipt,
            "All is independent of selection, exact album scope is not"
        );
    }
    assert!(runtime.app_state_sync().active_jobs.is_empty());
    assert!(runtime.app_state_sync().last_outcome.is_none());
    assert_eq!(w2g_db::db_version_token(&db), saved);
}
