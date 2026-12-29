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
mod album_status;
#[cfg(test)]
mod albums;
#[cfg(test)]
mod cover;
#[cfg(test)]
mod dashboard;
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
