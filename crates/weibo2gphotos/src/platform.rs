//! Windows/OS platform integration: embedded assets, process locks, session-end handling, signals, startup registry, and desktop settings persistence.

pub mod assets;
pub mod cpu;
pub mod desktop_config;
pub mod keyring;
#[cfg(target_os = "linux")]
mod linux_credentials;
pub mod lock;
#[cfg(windows)]
pub mod session;
pub mod signal;
pub mod startup;

/// Process-local singleton worker thread names omitted from structured `thread=` log fields.
pub const SINGLETON_LOG_THREADS: &[&str] = &[
    "main",
    "w2g-reporter",
    "w2g-discovery-all-albums",
    "w2g-metadata",
    "w2g-prefetch",
    "w2g-stage",
    "w2g-desktop-watcher",
    "w2g-session-end",
];
