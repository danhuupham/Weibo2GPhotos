use std::sync::Arc;

use gpui::{
    Entity, FocusHandle, Modifiers, MouseButton, TestAppContext, VisualTestContext, px, size,
};

use w2g_studio_core::{
    locale,
    preferences::Language,
    route::{StudioRoute, Workspace},
};
use w2g_studio_photos::{PhotosPane, test_support::*};

use super::photos::{make_cleanup_fixture, seed_cleanup_pages};
use super::{require, require_equal};
use w2g_db::queries::{PhotoItem, PhotosPage};
use w2g_desktop::runtime::DesktopRuntime;
use w2g_studio::StudioRoot;

const WIDE_VIEWPORT: [f32; 2] = [1280., 800.];
const COMPACT_VIEWPORT: [f32; 2] = [960., 560.];

type LoupeFixture<'a> = (
    tempfile::TempDir,
    Entity<StudioRoot>,
    Entity<PhotosPane>,
    &'a mut VisualTestContext,
);

fn fixture(
    cx: &mut TestAppContext,
    [width, height]: [f32; 2],
) -> Result<LoupeFixture<'_>, Box<dyn std::error::Error>> {
    let temp = tempfile::tempdir()?;
    let db_path = temp.path().join("empty.sqlite3");
    drop(w2g_db::SyncDatabase::open(&db_path)?);
    let first = make_cleanup_fixture(&temp.path().join("photo-fixture.sqlite3"))?;
    let mut second = first.clone();
    // Same PID, different UID: an index or PID alone cannot restore the opener.
    "200".clone_into(&mut second.uid);
    let runtime = offline_runtime(DesktopRuntime::with_credential_store(
        temp.path().to_path_buf(),
        temp.path().join("config.toml"),
        db_path,
        Arc::new(w2g_core::credentials::MemoryCredentialStore::default()),
        Arc::new(|| {}),
        Arc::new(|| {}),
    ));
    let (root, cx) = cx.add_window_view(|window, cx| StudioRoot::in_kit(runtime, true, window, cx));
    let studio = root
        .read_with(cx, |root, _| StudioRoot::entity(root))
        .ok_or("Kit Root did not contain Studio")?;
    cx.simulate_resize(size(px(width), px(height)));
    cx.update(|window, app| {
        window.activate_window();
        studio.update(app, |studio, cx| {
            studio.navigate(StudioRoute::Workspace(Workspace::Photos), window, cx);
        });
    });
    cx.run_until_parked();
    let pane = studio
        .read_with(cx, |studio, _| studio.photos.clone())
        .ok_or("Photos did not mount")?;
    install_tiles(&pane, cx, first, second);
    cx.run_until_parked();
    Ok((temp, studio, pane, cx))
}

fn install_tiles(
    pane: &Entity<PhotosPane>,
    cx: &mut VisualTestContext,
    first: PhotoItem,
    second: PhotoItem,
) {
    pane.update(cx, |pane, cx| {
        assert!(!pane.loading);
        for photo in [&first, &second] {
            pane.thumbnails
                .insert(photo_key(photo), Err("synthetic offline tile".to_owned()));
        }
        // The empty runtime DB intentionally returns missing details without media I/O.
        pane.page = Some(PhotosPage {
            items: vec![first, second],
            total: 2,
            page: 1,
            per_page: pane.filters.per_page,
            pages: 1,
        });
        cx.notify();
    });
}

fn focused(cx: &mut VisualTestContext) -> Option<FocusHandle> {
    cx.update(|window, cx| {
        window.draw(cx).clear(cx);
        window.focused(cx)
    })
}

fn open_first_tile(cx: &mut VisualTestContext) -> Result<FocusHandle, &'static str> {
    let position = cx
        .debug_bounds("photos-media-0")
        .ok_or("first Inspect tile missing")?
        .center();
    let modifiers = Modifiers::default();
    cx.simulate_mouse_move(position, None, modifiers);
    cx.simulate_mouse_down(position, MouseButton::Left, modifiers);
    let opener = focused(cx).ok_or("Inspect tile did not take focus")?;
    cx.simulate_mouse_up(position, MouseButton::Left, modifiers);
    Ok(opener)
}

fn assert_photo(pane: &Entity<PhotosPane>, cx: &mut VisualTestContext, expected_uid: &str) {
    pane.read_with(cx, |pane, _| {
        let target = pane
            .loupe
            .target
            .as_ref()
            .map(|(uid, pid)| (uid.as_str(), pid.as_str()));
        assert_eq!(
            target,
            Some((expected_uid, "current-page")),
            "Loupe is open"
        );
    });
}

fn load_fixture_detail(
    temp: &tempfile::TempDir,
    pane: &Entity<PhotosPane>,
    cx: &mut VisualTestContext,
) -> Result<(), Box<dyn std::error::Error>> {
    cx.run_until_parked();
    let detail = w2g_db::ReadOnlyDb::open(temp.path().join("photo-fixture.sqlite3"))?
        .query_photo_detail("100", "current-page")?
        .ok_or("missing persisted photo detail")?;
    pane.update(cx, |pane, cx| {
        pane.loupe.error = None;
        pane.loupe.detail = Some(detail);
        cx.notify();
    });
    cx.run_until_parked();
    Ok(())
}

include!("loupe/viewport_and_loading.inc.rs");

include!("loupe/keyboard_reveal.inc.rs");

include!("loupe/cleanup_actions.inc.rs");

include!("loupe/focus_and_opener.inc.rs");
include!("loupe/dialog_motion.inc.rs");

include!("loupe/filters_and_selection.inc.rs");

include!("loupe/route_lifecycle.inc.rs");
