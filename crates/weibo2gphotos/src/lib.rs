//! Thin Windows Desktop Studio, headless CLI dispatch, platform integration, and tooling crate
//! built on top of the headless [`w2g_sync`] engine.

pub(crate) mod app_ops;
pub mod cli;
pub mod desktop;
pub mod error;
pub(crate) mod formatting;
pub mod platform;
pub mod services;
