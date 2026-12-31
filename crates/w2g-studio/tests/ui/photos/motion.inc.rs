use std::sync::atomic::{AtomicUsize, Ordering};

#[derive(Default)]
struct CountedThumbnails(AtomicUsize);

impl w2g_desktop::dashboard_cache::CdnFetcher for CountedThumbnails {
    fn fetch_bytes(&self, _: &str) -> Result<Vec<u8>, w2g_core::net::sina_cdn::CdnError> {
        self.0.fetch_add(1, Ordering::Relaxed);
        Ok(w2g_studio_core::assets::W2G_LOGO_PNG.to_vec())
    }
}

fn motion_gallery(
    cx: &mut TestAppContext,
    count: i64,
) -> (
    tempfile::TempDir,
    Entity<PhotosPane>,
    Arc<CountedThumbnails>,
    &mut VisualTestContext,
) {
    let home = tempfile::tempdir().unwrap();
    let path = home.path().join("state.sqlite3");
    seed_cleanup_pages(&path, count - 1).unwrap();
    let mut runtime = DesktopRuntime::with_credential_store(
        home.path().to_path_buf(),
        home.path().join("config.toml"),
        path,
        Arc::new(w2g_core::credentials::MemoryCredentialStore::default()),
        Arc::new(|| {}),
        Arc::new(|| {}),
    );
    let cdn = Arc::new(CountedThumbnails::default());
    runtime.fixture_cdn = Some(cdn.clone());
    let (root, cx) = cx.add_window_view(|window, cx| StudioRoot::in_kit(runtime, true, window, cx));
    // Keep the fifth row (tile 21) in the painted viewport with five large columns.
    cx.simulate_resize(size(px(1280.), px(1600.)));
    cx.run_until_parked();
    cx.simulate_keystrokes("2");
    settle_gallery_layout(cx);
    let studio = root.read_with(cx, |root, _| StudioRoot::entity(root).unwrap());
    let pane = studio.read_with(cx, |studio, _| studio.photos.clone().unwrap());
    (home, pane, cdn, cx)
}

#[gpui::test]
fn gallery_motion_staggers_only_twenty_tiles_and_fades_decoded_thumbnails(cx: &mut TestAppContext) {
    let (_home, pane, cdn, cx) = motion_gallery(cx, 21);
    let reads = || cdn.0.load(Ordering::Relaxed);
    let query = pane.read_with(cx, |pane, _| pane.query_id);
    assert_eq!(reads(), 21);
    let tiles = |cx: &mut VisualTestContext| {
        ["photos-media-0", "photos-media-19", "photos-media-20"]
            .map(|id| cx.debug_bounds(id).expect(id))
    };
    // Tile 21's image fades independently of the entrance, even while tile 20 waits.
    let [first, last, capped] = tiles(cx);
    assert_eq!(cx.debug_bounds("photos-thumb-20-start"), Some(capped));
    crate::advance_motion(cx, 20);
    let [entering, waiting, steady] = tiles(cx);
    assert!(entering.top() < first.top());
    assert_eq!(waiting.top(), last.top());
    assert_eq!(steady.top(), capped.top());
    assert_eq!(cx.debug_bounds("photos-thumb-20-fading"), Some(steady));
    // The last animated slot starts at 19 × 16 ms. Sample its first 20 ms.
    crate::advance_motion(cx, 304);
    let [ready, delayed, steady] = tiles(cx);
    assert!(ready.top() < entering.top());
    assert!(delayed.top() < last.top());
    assert_eq!(steady.top(), capped.top());
    assert_eq!(cx.debug_bounds("photos-thumb-20-visible"), Some(steady));
    cx.update(|window, app| {
        let pane = pane.read(app);
        let image = pane.thumbnails[&photo_key(&pane.page_items()[20])]
            .as_ref()
            .unwrap();
        assert!(window.has_image_atlas_entry(image));
        let quads = window.painted_quads();
        let alpha = |bounds: gpui::Bounds<gpui::Pixels>| {
            let area = bounds.scale(window.scale_factor());
            quads
                .iter()
                .filter(|quad| quad.bounds == area)
                .filter_map(|quad| quad.background.as_solid())
                .map(|color| color.a)
                .fold(0., f32::max)
        };
        let [first, last, capped] = [ready, delayed, steady].map(alpha);
        assert!(
            0. < last && last < capped,
            "delayed {last}, capped {capped}"
        );
        assert_eq!(first, capped);
    });
    crate::advance_motion(cx, 300);
    let [settled_first, settled_last, settled_capped] = tiles(cx);
    assert_eq!(settled_first, ready);
    assert!(settled_last.top() < delayed.top());
    assert_eq!(settled_capped, steady);
    crate::assert_motion_idle(cx);
    assert_eq!(pane.read_with(cx, |pane, _| pane.query_id), query);
    assert_eq!(reads(), 21);
}

#[gpui::test]
fn gallery_motion_is_skipped_for_reduced_motion(cx: &mut TestAppContext) {
    cx.update(|app| app.set_reduce_motion(true));
    let (_home, _pane, cdn, cx) = motion_gallery(cx, 2);
    let first = cx.debug_bounds("photos-media-0").unwrap();
    let second = cx.debug_bounds("photos-media-1").unwrap();
    assert_eq!(first.top(), second.top());
    assert_eq!(cx.debug_bounds("photos-thumb-0-visible"), Some(first));
    assert_eq!(cx.debug_bounds("photos-thumb-1-visible"), Some(second));
    crate::assert_motion_idle(cx);
    assert_eq!(cdn.0.load(Ordering::Relaxed), 2);
}

#[gpui::test]
fn selection_bar_motion_reverses_on_reselection_without_moving_the_grid(cx: &mut TestAppContext) {
    let (_home, pane, _cdn, cx) = motion_gallery(cx, 2);
    crate::advance_motion(cx, 600);
    let layout = |cx: &mut VisualTestContext| {
        ["photos-media-0", "photos-query-tools"].map(|id| cx.debug_bounds(id).expect(id))
    };
    let bar = |cx: &mut VisualTestContext| cx.debug_bounds("photos-selection-bar");
    let original = layout(cx);
    assert!(bar(cx).is_none());
    click_cleanup_control(cx, "photos-select-0").unwrap();
    let start = bar(cx).unwrap();
    crate::advance_motion(cx, 180);
    let present = bar(cx).unwrap();
    assert!(start.left() > present.left());
    assert_eq!(layout(cx), original);
    click_cleanup_control(cx, "photos-clear").unwrap();
    cx.update(|window, app| {
        let pane = pane.read(app);
        assert!(pane.selection.selected.is_empty());
        assert!(pane.focus.is_focused(window));
    });
    crate::advance_motion(cx, 70);
    let exiting = bar(cx).unwrap();
    assert!(present.left() < exiting.left() && exiting.left() < start.left());
    click_cleanup_control(cx, "photos-select-0").unwrap();
    assert_eq!(bar(cx), Some(exiting));
    assert_eq!(
        pane.read_with(cx, |pane, _| pane.selection.selected.len()),
        1
    );
    crate::advance_motion(cx, 180);
    assert_eq!(bar(cx), Some(present));
    assert_eq!(layout(cx), original);
    click_cleanup_control(cx, "photos-clear").unwrap();
    crate::advance_motion(cx, 500);
    assert!(bar(cx).is_none());
    assert_eq!(layout(cx), original);
    crate::assert_motion_idle(cx);

    cx.update(|_, app| app.set_reduce_motion(true));
    click_cleanup_control(cx, "photos-select-0").unwrap();
    assert_eq!(bar(cx), Some(present));
    crate::assert_motion_idle(cx);
    click_cleanup_control(cx, "photos-clear").unwrap();
    assert!(bar(cx).is_none());
    assert_eq!(layout(cx), original);
    crate::assert_motion_idle(cx);
}
