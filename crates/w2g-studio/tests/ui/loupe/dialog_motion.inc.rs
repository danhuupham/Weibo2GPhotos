fn motion_photo() -> Arc<gpui::RenderImage> {
    Arc::new(gpui::RenderImage::new([image::Frame::new(
        image::RgbaImage::from_pixel(48, 64, image::Rgba([30, 90, 180, 255])),
    )]))
}

#[gpui::test]
fn dialog_motion_loupe_steps_keep_the_dialog_and_focus_still(cx: &mut TestAppContext) {
    let (_home, _studio, pane, cx) = fixture(cx, WIDE_VIEWPORT).expect("mount Loupe");
    pane.update(cx, |pane, cx| {
        for thumbnail in pane.thumbnails.values_mut() {
            *thumbnail = Ok(motion_photo());
        }
        cx.notify();
    });
    cx.run_until_parked();
    crate::advance_motion(cx, 500);
    let image = |cx: &mut VisualTestContext| cx.debug_bounds(LOUPE_IMAGE_SELECTOR).unwrap();
    for reduced in [false, true] {
        cx.update(|_, app| app.set_reduce_motion(reduced));
        let opener = open_first_tile(cx).unwrap();
        crate::dialog_motion::assert_fade_slide(cx, reduced);
        assert_eq!(focused(cx).as_ref(), Some(&opener));
        activate_focused_control(cx).unwrap();
        crate::settle_dialog_motion(cx);
        let focus = pane.read_with(cx, |pane, _| pane.loupe_focus.clone());
        let dialog = cx.debug_bounds("dialog-0").unwrap();
        let rest = image(cx);
        for (key, uid, direction) in [("right", "200", 1.), ("left", "100", -1.)] {
            cx.simulate_keystrokes(key);
            assert_photo(&pane, cx, uid);
            let start = image(cx);
            if reduced {
                assert_eq!(start, rest);
            } else {
                assert!(crate::advance_motion(cx, 32) > 0);
                let midway = image(cx);
                assert!((start.left() - midway.left()) * direction > px(0.));
                assert!((midway.left() - rest.left()) * direction > px(0.));
                assert_eq!(cx.debug_bounds("dialog-0"), Some(dialog));
                assert_eq!(focused(cx).as_ref(), Some(&focus));
                crate::settle_dialog_motion(cx);
            }
            assert_eq!(image(cx), rest);
            assert_eq!(cx.debug_bounds("dialog-0"), Some(dialog));
            assert_eq!(focused(cx).as_ref(), Some(&focus));
            crate::assert_motion_idle(cx);
        }
        cx.simulate_keystrokes("escape");
        crate::settle_dialog_motion(cx);
    }
}

#[gpui::test]
fn dialog_motion_loupe_reopens_from_the_keyboard_during_exit(cx: &mut TestAppContext) {
    let (_home, _studio, pane, cx) = fixture(cx, WIDE_VIEWPORT).expect("mount Loupe");
    let opener = open_first_tile(cx).unwrap();
    let old = motion_photo();
    pane.update(cx, |pane, cx| {
        pane.loupe.preview = Some(Ok(Arc::clone(&old)));
        cx.notify();
    });
    cx.run_until_parked();
    crate::settle_dialog_motion(cx);
    assert!(cx.update(|window, _| window.has_image_atlas_entry(&old)));
    cx.simulate_keystrokes("escape");
    assert_eq!(focused(cx).as_ref(), Some(&opener));
    crate::advance_motion(cx, 32);
    activate_focused_control(cx).unwrap();
    assert!(cx.debug_bounds("dialog-1").is_some());
    assert!(cx.update(|window, _| window.has_image_atlas_entry(&old)));
    cx.simulate_keystrokes("right");
    assert_photo(&pane, cx, "200");
    assert!(pane.read_with(cx, |pane, _| pane.loupe.preview.is_none()));
    crate::settle_dialog_motion(cx);
    assert!(cx.debug_bounds("dialog-1").is_none());
    assert!(cx.debug_bounds(LOUPE_IMAGE_SELECTOR).is_none());
    assert!(!cx.update(|window, _| window.has_image_atlas_entry(&old)));
    assert_eq!(Arc::strong_count(&old), 1);
    assert!(cx.update(|window, app| pane.read(app).loupe_focus.is_focused(window)));
    assert_photo(&pane, cx, "200");
    cx.simulate_keystrokes("escape");
    assert_eq!(focused(cx).as_ref(), Some(&opener));
    crate::settle_dialog_motion(cx);
    crate::assert_motion_idle(cx);
}
