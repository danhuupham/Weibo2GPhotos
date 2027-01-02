//! Cross-workspace GPUI UI test suite mounting `StudioRoot`.

#![forbid(unsafe_code)]
#![cfg(debug_assertions)]

pub(crate) fn require(condition: bool, message: &str) -> Result<(), String> {
    if condition {
        Ok(())
    } else {
        Err(message.to_owned())
    }
}

pub(crate) fn require_equal<L, R>(actual: &L, expected: &R) -> Result<(), String>
where
    L: PartialEq<R> + std::fmt::Debug + ?Sized,
    R: std::fmt::Debug + ?Sized,
{
    if actual == expected {
        Ok(())
    } else {
        Err(format!("expected {expected:?}, got {actual:?}"))
    }
}

fn advance_motion(cx: &mut gpui::VisualTestContext, millis: u64) -> usize {
    cx.background_executor
        .advance_clock(std::time::Duration::from_millis(millis));
    let callbacks = cx.update(gpui::Window::simulate_next_frame);
    cx.run_until_parked();
    callbacks
}

#[track_caller]
fn assert_motion_idle(cx: &mut gpui::VisualTestContext) {
    assert_eq!(advance_motion(cx, 32), 0, "unexpected animation frame");
}

fn settle_dialog_motion(cx: &mut gpui::VisualTestContext) {
    advance_motion(cx, 220);
    cx.update(|window, app| window.draw(app).clear(app));
}

fn open_other_dialog(cx: &mut gpui::VisualTestContext) -> gpui_component::dialog::DialogId {
    use gpui_component::WindowExt as _;
    let id = cx.update(|window, app| {
        window.open_dialog(app, |dialog, _, _| {
            dialog
                .title("Synthetic unrelated decision")
                .entrance(gpui_component::dialog::DialogEntrance::None)
        })
    });
    cx.run_until_parked();
    id
}

#[cfg(test)]
mod activity;
#[cfg(test)]
mod agent;
#[cfg(test)]
mod album_status;
#[cfg(test)]
mod albums;
#[cfg(test)]
mod cover;
#[cfg(test)]
mod dashboard;
#[cfg(test)]
mod dialog_motion;
#[cfg(test)]
mod first_profile_cleanup;
#[cfg(test)]
mod first_profile_fixture;
#[cfg(test)]
mod keyboard_sync;
#[cfg(test)]
mod loupe;
#[cfg(test)]
mod photos;
#[cfg(test)]
mod root;
#[cfg(test)]
mod settings;
