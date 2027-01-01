//! Shared GPUI Studio primitives: i18n locales, bundled assets, themes,
//! device-local preferences, typed routes, notices, thumbnails, diagnostics,
//! sync plan inspector, and input widgets.

#![forbid(unsafe_code)]
#![cfg(any(windows, all(feature = "gpui-studio", target_os = "linux")))]

rust_i18n::i18n!("locales", fallback = "en");

pub mod appearance;
pub mod assets;
pub mod clipboard;
pub mod diagnostics;
pub mod gif_preview;
pub mod icons;
pub mod input;
pub mod locale;
pub mod motion;
pub mod notices;
pub mod preferences;
pub mod route;
pub mod sync_plan;
pub mod theme;
pub mod thumbnails;
