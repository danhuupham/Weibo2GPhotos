//! GPUI Desktop Studio application shell.

#![forbid(unsafe_code)]
#![cfg(any(windows, all(feature = "gpui-studio", target_os = "linux")))]

pub(crate) mod activity_sheet;
#[cfg(feature = "studio-demo")]
pub mod demo;
mod icons;
pub(crate) mod launcher;
#[cfg(feature = "studio-demo")]
pub(crate) mod native_typography;
pub mod root;
pub(crate) mod shell;

pub use root::StudioRoot;
pub use shell::window::run_desktop_app;

#[cfg(all(feature = "gpui-ui-test", debug_assertions))]
#[doc(hidden)]
pub mod test_support {
    #[cfg(windows)]
    pub use crate::root::{TrayLanguage, observe_tray_language};
    pub use crate::root::{logo_target_px, render_scaled_logo};
    pub use crate::shell::window::window_options;
}
