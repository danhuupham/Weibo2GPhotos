//! Shared checks for the actual Kit dialog surface, not the backdrop or its contents.

use gpui::{Bounds, Pixels, VisualTestContext};
use gpui_component::{ActiveTheme as _, WindowExt as _};

use crate::{advance_motion, settle_dialog_motion};

fn surface(cx: &mut VisualTestContext) -> (Bounds<Pixels>, f32) {
    let bounds = cx.debug_bounds("dialog-0").expect("mounted Kit dialog");
    let alpha = cx.update(|window, _| {
        let physical = bounds.scale(window.scale_factor());
        window
            .painted_quads()
            .into_iter()
            .filter(|quad| {
                quad.bounds.size == physical.size && quad.bounds.contains(&physical.center())
            })
            .filter_map(|quad| quad.background.as_solid())
            .map(|color| color.a)
            .fold(0., f32::max)
    });
    (bounds, alpha)
}

#[track_caller]
pub(super) fn assert_fade_slide(cx: &mut VisualTestContext, reduced: bool) {
    cx.run_until_parked();
    let travel = cx.update(|window, app| {
        assert!(window.has_active_dialog(app));
        assert_eq!(app.reduce_motion(), reduced);
        app.theme()
            .motion_tokens()
            .distance_short
            .to_pixels(window.rem_size())
    });
    let (start, first_alpha) = surface(cx);
    let rest = if reduced {
        assert_eq!(first_alpha, 1.);
        start
    } else {
        assert_eq!(first_alpha, 0.);
        assert!(advance_motion(cx, 32) > 0);
        let (entering, alpha) = surface(cx);
        assert!(0. < alpha && alpha < 1., "entrance alpha {alpha}");
        settle_dialog_motion(cx);
        let (rest, alpha) = surface(cx);
        assert_eq!(alpha, 1.);
        assert_eq!(rest.size, start.size);
        assert_eq!(rest.top() - start.top(), travel);
        assert!(start.top() < entering.top() && entering.top() < rest.top());
        rest
    };

    cx.simulate_keystrokes("escape");
    cx.run_until_parked();
    assert!(!cx.update(|window, app| window.has_active_dialog(app)));
    if !reduced {
        assert_eq!(surface(cx), (rest, 1.));
        assert!(advance_motion(cx, 32) > 0);
        let (exiting, alpha) = surface(cx);
        assert!(0. < alpha && alpha < 1., "exit alpha {alpha}");
        assert!(start.top() < exiting.top() && exiting.top() < rest.top());
        settle_dialog_motion(cx);
    }
    assert!(cx.debug_bounds("dialog-0").is_none());
}
