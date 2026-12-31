//! Cross-workspace `StudioRoot` UI test for compact Album Status virtual grid.

use std::sync::Arc;

use gpui::{AppContext as _, Modifiers, TestAppContext, point, px, size};
use w2g_desktop::runtime::DesktopRuntime;
use w2g_studio_core::route::{StudioRoute, Workspace};
use w2g_studio_monitor::album_status::{
    AlbumStatusPane,
    test_support::{DetailKind, FIXTURE_HAN, fixture_name},
};

use w2g_studio::StudioRoot;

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
    assert_numeric_column_edges(cx);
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
        assert_numeric_column_edges(cx);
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

#[cfg(feature = "studio-demo")]
#[gpui::test]
fn short_status_table_leaves_empty_space_unstriped_and_separates_the_drawer(
    cx: &mut TestAppContext,
) {
    use w2g_db::demo::{self, Scenario};
    use w2g_studio_core::theme;

    let temp = tempfile::tempdir().expect("isolated demo home");
    let path = temp.path().join("demo.sqlite3");
    demo::create(&path, Scenario::Errors, jiff::Timestamp::now()).expect("seed eight albums");
    let runtime = DesktopRuntime::demo(temp.path(), Scenario::Errors);
    cx.update(theme::init_kit);
    let (_, cx) = cx.add_window_view(|window, cx| AlbumStatusPane::new(runtime, window, cx));
    cx.simulate_resize(size(px(1600.), px(900.)));
    cx.run_until_parked();
    let last = cx.debug_bounds("status-row-7").expect("last album");
    let grid = cx
        .debug_bounds("album-status-roster")
        .expect("table viewport");
    assert!(last.bottom() + last.size.height < grid.bottom());
    assert!(cx.debug_bounds("table-filler:8").is_none());

    cx.simulate_click(last.center(), Modifiers::default());
    cx.run_until_parked();
    let header = cx
        .debug_bounds("status-destination-header")
        .expect("destination drawer");
    cx.update(|window, app| {
        use gpui_component::ActiveTheme as _;
        let scale = window.scale_factor();
        let top = header.top().scale(scale);
        let min_y = (header.top() - window.rem_size() * 2.).scale(scale);
        let x = header.center().x.scale(scale);
        assert!(
            window.painted_quads().iter().any(|quad| {
                let strip = quad.content_mask.bounds;
                let (y, left, right) = if quad.background.as_solid() == Some(app.theme().border)
                    && strip.size.height == px(1.).scale(scale)
                {
                    (strip.top(), strip.left(), strip.right())
                } else if quad.border_color == app.theme().border
                    && quad.border_widths.top == px(1.).scale(scale)
                {
                    (quad.bounds.top(), quad.bounds.left(), quad.bounds.right())
                } else {
                    return false;
                };
                left < x && right > x && y >= min_y && y < top
            }),
            "expected a painted divider above the saved-destination header"
        );
    });
}

fn assert_numeric_column_edges(cx: &mut gpui::VisualTestContext) {
    for (header, value) in [
        ("status-header-accounts", "status-cell-2-accounts"),
        ("status-header-uploaded", "status-cell-2-uploaded"),
        ("status-header-pending", "status-cell-2-pending"),
        ("status-header-posts", "status-cell-2-posts"),
        ("status-header-covers", "status-cell-2-covers"),
    ] {
        let heading = cx.debug_bounds(header).expect(header);
        let cell = cx.debug_bounds(value).expect(value);
        assert_eq!(heading.right(), cell.right(), "{header} and {value}");
    }
}
