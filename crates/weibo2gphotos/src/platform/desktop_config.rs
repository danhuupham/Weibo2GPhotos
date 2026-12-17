//! Desktop app persistent preference helpers.

use std::{fs, io, path::Path};

use toml_edit::{DocumentMut, Item, Table, TableLike, Value};
use w2g_core::config::parse_config_doc_str;
use w2g_core::config_profiles::validate_config_doc;
pub use w2g_core::config_profiles::{
    ConfigError, DEFAULT_WATCH_INTERVAL_MINUTES, DesktopSettings, MAX_INTERVAL_HOURS,
    MAX_WATCH_INTERVAL_MINUTES, MIN_WATCH_INTERVAL_MINUTES, validate_hhmm, validate_interval_hours,
    validate_watch_interval_minutes,
};
use w2g_core::paths::write_bytes_atomic;

/// Atomically update desktop preferences without rewriting unrelated TOML.
/// Callers hold the config lock across the update.
pub fn save_desktop_settings(
    config_path: &Path,
    desktop: &DesktopSettings,
) -> Result<(), ConfigError> {
    edit_desktop_settings(config_path, false, |_| Ok(desktop.clone())).map(|_| ())
}

/// Validate a desktop edit against the entire document, then optionally save it.
pub(crate) fn edit_desktop_settings(
    path: &Path,
    dry_run: bool,
    edit: impl FnOnce(&DesktopSettings) -> Result<DesktopSettings, ConfigError>,
) -> Result<(DesktopSettings, bool), ConfigError> {
    let io_error = |source| ConfigError::Io {
        path: path.to_path_buf(),
        source,
    };
    let raw = match fs::read_to_string(path) {
        Ok(text) => text,
        Err(e) if e.kind() == io::ErrorKind::NotFound => String::new(),
        Err(e) => return Err(io_error(e)),
    };
    let mut doc = parse_config_doc_str(&raw)?;
    let old = doc.desktop;
    doc.desktop = edit(&old)?;
    validate_config_doc(&doc)?;
    let changed = old != doc.desktop;
    if changed && !dry_run {
        let rendered = render_desktop_edit(&raw, &old, &doc.desktop)?;
        if parse_config_doc_str(&rendered)? != doc {
            return Err(ConfigError::Validation(
                "Schedule edit did not preserve config.toml; no changes were written.".to_owned(),
            ));
        }
        write_bytes_atomic(path, rendered.as_bytes()).map_err(io_error)?;
    }
    Ok((doc.desktop, changed))
}

fn render_desktop_edit(
    raw: &str,
    old: &DesktopSettings,
    next: &DesktopSettings,
) -> Result<String, ConfigError> {
    let (bom, body) = raw
        .strip_prefix('\u{feff}')
        .map_or(("", raw), |body| ("\u{feff}", body));
    let mut editable = body.parse::<DocumentMut>().map_err(|e| {
        ConfigError::Validation(format!("Cannot edit config.toml: {}", e.message()))
    })?;
    let table = editable
        .entry("desktop")
        .or_insert(Item::Table(Table::new()))
        .as_table_like_mut()
        .ok_or_else(|| {
            ConfigError::Validation("config.toml [desktop] must be a table.".to_owned())
        })?;

    macro_rules! patch {
        ($field:ident) => {
            patch!($field, std::convert::identity);
        };
        ($field:ident, $convert:path) => {
            if old.$field != next.$field {
                replace_value(
                    table,
                    stringify!($field),
                    Value::from($convert(next.$field)),
                );
            }
        };
    }
    patch!(close_to_tray);
    patch!(auto_sync_enabled);
    patch!(auto_sync_interval_hours, i64::from);
    patch!(auto_trash_enabled);
    patch!(auto_trash_interval_hours, i64::from);
    patch!(live_watch_enabled);
    patch!(live_watch_interval_minutes, i64::from);
    for (name, before, after) in [
        (
            "auto_sync_times",
            &old.auto_sync_times,
            &next.auto_sync_times,
        ),
        (
            "auto_trash_times",
            &old.auto_trash_times,
            &next.auto_trash_times,
        ),
    ] {
        if before != after {
            replace_times(table, name, after);
        }
    }

    let mut body_out = editable.to_string();
    if body.contains("\r\n") && body.matches("\r\n").count() == body.matches('\n').count() {
        body_out = body_out.replace('\n', "\r\n");
    }
    Ok(format!("{bom}{body_out}"))
}

fn replace_value(table: &mut dyn TableLike, key: &str, mut value: Value) {
    if let Some(old) = table.get_mut(key).and_then(Item::as_value_mut) {
        *value.decor_mut() = old.decor().clone();
        *old = value;
    } else {
        table.insert(key, Item::Value(value));
    }
}

fn replace_times(table: &mut dyn TableLike, key: &str, times: &[String]) {
    if let Some(array) = table
        .get_mut(key)
        .and_then(Item::as_array_mut)
        .filter(|array| array.len() == times.len())
    {
        for (index, time) in times.iter().enumerate() {
            if array.get(index).and_then(Value::as_str) != Some(time) {
                array.replace(index, time.as_str());
            }
        }
    } else {
        let array = times
            .iter()
            .map(String::as_str)
            .collect::<toml_edit::Array>();
        replace_value(table, key, Value::from(array));
    }
}
