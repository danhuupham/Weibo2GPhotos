#[gpui::test]
fn cover_pick_motion_confirms_the_saved_tile_then_leaves_only_the_badge(cx: &mut TestAppContext) {
    let (_home, db_path, _albums, cx) = open_full_cover_sheet(cx);
    crate::advance_motion(cx, 500);
    assert!(cx.debug_bounds("cover-pick-ring").is_none());
    let saved_cover = || {
        ReadOnlyDb::open(&db_path)
            .unwrap()
            .query_cover_targets(Some("Full cover sheet"), 1)
            .unwrap()
            .remove(0)
            .media_key
    };
    let ring_alpha = |cx: &mut VisualTestContext| {
        let ring = cx
            .debug_bounds("cover-pick-ring")
            .expect("confirmation ring");
        let tile = cx.debug_bounds("cover-candidate-1").unwrap();
        assert_eq!(tile.intersect(&ring), ring);
        cx.update(|window, _| {
            let bounds = ring.scale(window.scale_factor());
            window
                .painted_quads()
                .iter()
                .find(|quad| quad.bounds == bounds && quad.border_widths != Default::default())
                .expect("painted confirmation border")
                .border_color
                .a
        })
    };
    let badge_inset = |cx: &mut VisualTestContext, candidate| {
        let tile = cx.debug_bounds(candidate).unwrap();
        let badge = cx.debug_bounds("cover-picked-badge").unwrap();
        assert_eq!(tile.intersect(&badge), badge);
        badge.top() - tile.top()
    };

    click_cover_control(cx, "cover-candidate-1");
    assert_eq!(saved_cover().as_deref(), Some("media-01"));
    let start = ring_alpha(cx);
    let inset = badge_inset(cx, "cover-candidate-1");
    crate::advance_motion(cx, 100);
    let fading = ring_alpha(cx);
    assert!(0. < fading && fading < start);
    assert!(badge_inset(cx, "cover-candidate-1") < inset);
    crate::advance_motion(cx, 500);
    assert!(cx.debug_bounds("cover-pick-ring").is_none());
    let settled = badge_inset(cx, "cover-candidate-1");
    crate::assert_motion_idle(cx);

    cx.update(|_, app| app.set_reduce_motion(true));
    click_cover_control(cx, "cover-candidate-2");
    assert_eq!(saved_cover().as_deref(), Some("media-02"));
    assert_eq!(badge_inset(cx, "cover-candidate-2"), settled);
    assert!(cx.debug_bounds("cover-pick-ring").is_none());
    crate::assert_motion_idle(cx);
}
