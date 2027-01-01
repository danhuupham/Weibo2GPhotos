//! OS platform integration: process locks, credentials keyring, startup registry,
//! OS signals, session-end handling, thread priority, desktop config persistence,
//! and narrow Win32 window/process FFI wrappers.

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
#[cfg(all(windows, feature = "system-directml"))]
mod system_directml;
#[cfg(windows)]
pub mod update_native;
#[cfg(windows)]
pub mod win32;
pub mod workflow;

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
