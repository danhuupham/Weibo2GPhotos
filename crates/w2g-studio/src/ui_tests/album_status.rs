//! Cross-workspace `StudioRoot` UI test for compact Album Status virtual grid.

use std::sync::Arc;

use gpui::{AppContext as _, Modifiers, TestAppContext, point, px, size};
use w2g_desktop::runtime::DesktopRuntime;
use w2g_studio_core::route::{StudioRoute, Workspace};
use w2g_studio_monitor::album_status::{
    AlbumStatusPane,
    test_support::{DetailKind, FIXTURE_HAN, fixture_name},
};

use crate::root::StudioRoot;

#[gpui::test]
fn kit_status_uses_one_virtual_grid_with_full_labels_in_the_compact_studio(
    cx: &mut TestAppContext,
) {
    let temp = tempfile::tempdir().expect("isolated album status fixture");
    let runtime = DesktopRuntime::with_credential_store(
        temp.path().to_path_buf(),
        temp.path().join("config.toml"),
        temp.path().join("state.sqlite3"),
        Arc::new(w2g_core::credentials::MemoryCredentialStore::default()),
        Arc::new(|| {}),
        Arc::new(|| {}),
    );
    let (root, cx) = cx.add_window_view(|window, cx| StudioRoot::in_kit(runtime, true, window, cx));
    cx.simulate_resize(size(px(960.), px(560.)));
    let studio = root
        .read_with(cx, |root, _| StudioRoot::entity(root))
        .expect("Kit hosts Studio");
    let pane = cx.update(|window, app| {
        studio.update(app, |studio, cx| {
            let pane = cx.new(|cx| AlbumStatusPane::with_compact_fixture(window, cx));
            studio.status = Some(pane.clone());
            studio.navigate(StudioRoute::Workspace(Workspace::AlbumStatus), window, cx);
            pane
        })
    });
    cx.run_until_parked();

    pane.read_with(cx, |pane, app| {
        let snap = pane.test_snapshot(app);
        assert_eq!(snap.row_count, 560);
        assert_eq!(snap.table_selected_row, Some(0));
        assert_eq!(snap.column_count, 9);
        assert_eq!(
            snap.first_cell_label.as_deref(),
            Some(format!("{} · {FIXTURE_HAN}", fixture_name(0)).as_str()),
        );
        assert_eq!(snap.visible_rows.start, 0);
        assert!(
            (3..32).contains(&snap.visible_rows.len()),
            "compact visible range: {:?}",
            snap.visible_rows
        );
        assert_eq!(snap.horizontal_max_x, px(0.));
    });
    assert!(cx.debug_bounds("status-row-559").is_none());
    let row = cx
        .debug_bounds("status-row-2")
        .expect("row two is actually drawn");
    cx.simulate_click(row.center(), Modifiers::default());
    cx.run_until_parked();
    pane.read_with(cx, |pane, app| {
        let snap = pane.test_snapshot(app);
        assert_eq!(
            snap.selected_name.as_deref(),
            Some(fixture_name(2).as_str())
        );
        assert_eq!(snap.detail, DetailKind::Error);
        assert_eq!(snap.table_selected_row, Some(2));
    });
    cx.simulate_keystrokes("enter");
    cx.run_until_parked();
    assert!(pane.read_with(cx, |pane, app| {
        pane.test_snapshot(app).detail == DetailKind::Saved { shard_count: 1 }
    }));

    // Use the stock horizontal viewport, which covers the header and
    // begins at the first leaf column (Album).
    let header = pane.read_with(cx, |pane, app| pane.test_snapshot(app).horizontal_bounds);
    assert!(header.size.height > px(8.));
    cx.simulate_click(
        point(header.origin.x + px(24.), header.center().y),
        Modifiers::default(),
    );
    cx.run_until_parked();
    pane.read_with(cx, |pane, app| {
        let snap = pane.test_snapshot(app);
        assert_eq!(snap.table_selected_row, Some(2));
        assert_eq!(snap.detail, DetailKind::Saved { shard_count: 1 });
    });

    cx.simulate_keystrokes("escape");
    cx.run_until_parked();
    pane.read_with(cx, |pane, app| {
        let snap = pane.test_snapshot(app);
        assert_eq!(snap.detail, DetailKind::Closed);
        assert_eq!(snap.table_selected_row, Some(2));
    });
    for (width, height) in [(1024., 768.), (1600., 900.), (960., 560.)] {
        cx.simulate_resize(size(px(width), px(height)));
        cx.run_until_parked();
        pane.read_with(cx, |pane, app| {
            let snap = pane.test_snapshot(app);
            assert_eq!(
                snap.selected_name.as_deref(),
                Some(fixture_name(2).as_str())
            );
            assert_eq!(snap.table_selected_row, Some(2));
            assert_eq!(snap.horizontal_max_x, px(0.));
            let available = f32::from(snap.horizontal_bounds.size.width);
            assert!(
                (0.0..12.0).contains(&(available - snap.col_widths_sum)),
                "{} of {available} at {width}",
                snap.col_widths_sum
            );
        });
    }
}
