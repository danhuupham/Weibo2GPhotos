//! Native Desktop Studio, headless CLI dispatch, platform integration, and tooling crate
//! built on top of the headless [`w2g_sync`] engine.

#[cfg(any(windows, all(feature = "gpui-studio", target_os = "linux")))]
rust_i18n::i18n!("locales", fallback = "en");

pub(crate) mod app_ops;
pub mod cli;
pub mod desktop;
pub mod error;
pub(crate) mod formatting;
pub mod platform;
pub mod services;
