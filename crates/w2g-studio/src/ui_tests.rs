//! Cross-workspace GPUI UI test suite mounting `StudioRoot`.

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

mod activity;
mod album_status;
mod albums;
mod cover;
mod dashboard;
mod first_profile_cleanup;
mod first_profile_fixture;
mod keyboard_sync;
mod loupe;
mod photos;
mod root;
mod settings;
