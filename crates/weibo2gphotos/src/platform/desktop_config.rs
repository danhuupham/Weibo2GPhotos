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
    let Some(array) = table.get_mut(key).and_then(Item::as_array_mut) else {
        let array = times
            .iter()
            .map(String::as_str)
            .collect::<toml_edit::Array>();
        replace_value(table, key, Value::from(array));
        return;
    };

    // TOML stores a same-line comment after the comma in the next item's prefix
    // (or in the array's trailing whitespace). Carry it with the preceding time.
    let mut entries = Vec::<(Value, String)>::with_capacity(array.len());
    let mut insertion_prefix = None;
    for mut value in array.iter().cloned() {
        let prefix = value
            .decor()
            .prefix()
            .and_then(toml_edit::RawString::as_str)
            .unwrap_or_default();
        if let Some((_, indent)) = prefix.rsplit_once('\n') {
            insertion_prefix.get_or_insert_with(|| format!("\n{indent}"));
        }
        if let Some((_, comment)) = entries.last_mut()
            && let Some((line, rest)) = take_inline_time_comment(prefix)
        {
            line.clone_into(comment);
            let rest = rest.to_owned();
            value.decor_mut().set_prefix(rest);
        }
        entries.push((value, String::new()));
    }
    let mut trailing = array.trailing().as_str().unwrap_or_default();
    if array.trailing_comma()
        && let Some((_, comment)) = entries.last_mut()
        && let Some((line, rest)) = take_inline_time_comment(trailing)
    {
        line.clone_into(comment);
        trailing = rest;
    }

    let mut trailing = trailing.to_owned();
    let same_len = entries.len() == times.len();
    let retained: Vec<_> = times
        .iter()
        .map(|time| {
            entries
                .iter()
                .position(|(value, _)| value.as_str().is_some_and(|old| old.trim() == time))
                .map(|index| entries.remove(index))
        })
        .collect();
    let mut removed = entries.into_iter();
    let mut after_comma = String::new();
    array.clear();
    for (time, retained) in times.iter().zip(retained) {
        let (mut value, next_comment) = if let Some(pair) = retained {
            pair
        } else {
            let mut value = Value::from(time.as_str());
            if let Some((old, comment)) = same_len.then(|| removed.next()).flatten() {
                *value.decor_mut() = old.decor().clone();
                (value, comment)
            } else {
                if let Some(prefix) = &insertion_prefix {
                    value.decor_mut().set_prefix(prefix.clone());
                }
                (value, String::new())
            }
        };
        if value.as_str() != Some(time) {
            let mut normalized = Value::from(time.as_str());
            normalized.decor_mut().clone_from(value.decor());
            value = normalized;
        }
        if !after_comma.is_empty() {
            let prefix = value
                .decor()
                .prefix()
                .and_then(toml_edit::RawString::as_str)
                .unwrap_or(" ");
            let prefix = attach_inline_time_comment(&after_comma, prefix);
            value.decor_mut().set_prefix(prefix);
        }
        array.push_formatted(value);
        after_comma = next_comment;
    }
    if !after_comma.is_empty() {
        array.set_trailing_comma(true);
        trailing = attach_inline_time_comment(&after_comma, &trailing);
    }
    array.set_trailing(trailing);
}

fn take_inline_time_comment(text: &str) -> Option<(&str, &str)> {
    let newline = text.find('\n')?;
    let (line, rest) = text.split_at_checked(newline)?;
    line.trim_start()
        .starts_with('#')
        .then_some((line.trim_end_matches('\r'), rest))
}

fn attach_inline_time_comment(comment: &str, whitespace: &str) -> String {
    let separator = if whitespace.starts_with(['\r', '\n']) {
        ""
    } else {
        "\n"
    };
    format!("{comment}{separator}{whitespace}")
}
