//! Native Desktop Studio, headless CLI dispatch, and binary host built on
//! [`w2g_platform`] and [`w2g_desktop`].

#![forbid(unsafe_code)]

#[cfg(any(windows, all(feature = "gpui-studio", target_os = "linux")))]
rust_i18n::i18n!("locales", fallback = "en");

pub mod assets;
pub mod cli;
pub mod desktop;
pub mod error;
