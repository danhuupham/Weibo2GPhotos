//! Desktop Studio UI and native shell built on top of [`w2g_desktop`].

#[cfg(feature = "studio-demo")]
pub mod demo;
#[cfg(any(windows, all(feature = "gpui-studio", target_os = "linux")))]
pub(crate) mod gpui_ui;
#[cfg(any(windows, all(feature = "gpui-studio", target_os = "linux")))]
pub(crate) mod shell;
