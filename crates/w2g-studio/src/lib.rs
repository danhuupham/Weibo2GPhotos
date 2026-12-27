//! GPUI Desktop Studio application shell.

#![forbid(unsafe_code)]
#![cfg(any(windows, all(feature = "gpui-studio", target_os = "linux")))]

pub(crate) mod activity_sheet;
#[cfg(feature = "studio-demo")]
pub mod demo;
pub(crate) mod launcher;
#[cfg(feature = "studio-demo")]
pub(crate) mod native_typography;
pub mod root;
pub(crate) mod shell;
#[cfg(test)]
#[cfg(all(feature = "gpui-ui-test", debug_assertions))]
mod ui_tests;

pub use root::StudioRoot;
pub use shell::window::run_desktop_app;
