//! Pure core domain vocabulary, configuration, media magic, pacing, shutdown, and logging.

#![forbid(unsafe_code)]
#![warn(
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss,
    clippy::cast_possible_wrap
)]

mod invariants;

pub mod cleanup_notes;
pub mod config;
pub mod config_profiles;
pub mod constants;
pub mod credentials;
pub mod datetime;
pub mod logging;
pub mod media_magic;
pub mod models;
#[cfg(feature = "net")]
pub mod net;
pub mod pacing;
pub mod paths;
pub mod shutdown;
pub mod sina_cdn;
pub mod text;

pub use invariants::{
    compile_regex, compile_regex_set, lock_mutex, wait_condvar, wait_condvar_timeout,
    wait_condvar_while,
};
