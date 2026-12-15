//! Desktop app persistent preference helpers.

use std::path::Path;

use w2g_core::config::{load_config_doc, save_config_doc};
pub use w2g_core::config_profiles::{
    ConfigError, DEFAULT_WATCH_INTERVAL_MINUTES, DesktopSettings, MAX_INTERVAL_HOURS,
    MAX_WATCH_INTERVAL_MINUTES, MIN_WATCH_INTERVAL_MINUTES, validate_hhmm, validate_interval_hours,
    validate_watch_interval_minutes,
};

/// Atomically update the `[desktop]` section in `config_path` via temp file + rename.
pub fn save_desktop_settings(
    config_path: &Path,
    desktop: &DesktopSettings,
) -> Result<(), ConfigError> {
    let mut doc = load_config_doc(config_path)?;
    doc.desktop = desktop.clone();
    save_config_doc(config_path, &doc)
}
