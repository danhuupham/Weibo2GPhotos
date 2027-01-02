//! Desktop app persistent preference helpers.

mod library;
pub use library::edit_library_settings;

use std::{fs, io, path::Path};

use toml_edit::{DocumentMut, Item, Table, TableLike, Value};
use w2g_core::config::parse_config_doc_str;
pub use w2g_core::config_profiles::{
    ConfigError, DEFAULT_WATCH_INTERVAL_MINUTES, DesktopSettings, MAX_INTERVAL_HOURS,
    MAX_WATCH_INTERVAL_MINUTES, MIN_WATCH_INTERVAL_MINUTES, validate_hhmm, validate_interval_hours,
    validate_watch_interval_minutes,
};
use w2g_core::config_profiles::{ScheduledCleanup, SearchTrashConfig, validate_config_doc};
use w2g_core::paths::write_bytes_atomic;

/// Atomically update desktop preferences without rewriting unrelated TOML.
/// Callers hold the config lock across the update.
pub fn save_desktop_settings(
    config_path: &Path,
    desktop: &DesktopSettings,
) -> Result<(), ConfigError> {
    edit_schedule_settings(config_path, |_, cleanup| Ok((desktop.clone(), cleanup))).map(|_| ())
}

/// Validate a schedule and cleanup-mode edit against the entire document before saving.
pub fn edit_schedule_settings(
    path: &Path,
    edit: impl FnOnce(
        &DesktopSettings,
        ScheduledCleanup,
    ) -> Result<(DesktopSettings, ScheduledCleanup), ConfigError>,
) -> Result<(DesktopSettings, SearchTrashConfig, bool), ConfigError> {
    edit_schedule_before_commit(
        path,
        |old, rules| edit(old, rules.scheduled_cleanup),
        || Ok(()),
    )
}

/// Run a separately validated startup change immediately before committing the schedule.
pub fn edit_schedule_before_commit(
    path: &Path,
    edit: impl FnOnce(
        &DesktopSettings,
        &SearchTrashConfig,
    ) -> Result<(DesktopSettings, ScheduledCleanup), ConfigError>,
    before_commit: impl FnOnce() -> Result<(), ConfigError>,
) -> Result<(DesktopSettings, SearchTrashConfig, bool), ConfigError> {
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
    let old_desktop = doc.desktop;
    let old_cleanup = doc.search_trash.scheduled_cleanup;
    let (next_desktop, next_cleanup) = edit(&old_desktop, &doc.search_trash)?;
    doc.desktop = next_desktop;
    doc.search_trash.scheduled_cleanup = next_cleanup;
    validate_config_doc(&doc)?;
    let changed = old_desktop != doc.desktop || old_cleanup != next_cleanup;
    if changed {
        let rendered =
            render_schedule_edit(&raw, &old_desktop, &doc.desktop, old_cleanup, next_cleanup)?;
        if parse_config_doc_str(&rendered)? != doc {
            return Err(ConfigError::Validation(
                "Schedule edit did not preserve config.toml; no changes were written.".to_owned(),
            ));
        }
        before_commit()?;
        write_bytes_atomic(path, rendered.as_bytes()).map_err(io_error)?;
    } else {
        before_commit()?;
    }
    Ok((doc.desktop, doc.search_trash, changed))
}

fn render_schedule_edit(
    raw: &str,
    old: &DesktopSettings,
    next: &DesktopSettings,
    old_cleanup: ScheduledCleanup,
    next_cleanup: ScheduledCleanup,
) -> Result<String, ConfigError> {
    let (bom, body) = raw
        .strip_prefix('\u{feff}')
        .map_or(("", raw), |body| ("\u{feff}", body));
    let mut editable = body.parse::<DocumentMut>().map_err(|e| {
        ConfigError::Validation(format!("Cannot edit config.toml: {}", e.message()))
    })?;
    if old != next {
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
        if old.auto_trash_enabled != next.auto_trash_enabled {
            replace_value(
                table,
                "cleanup_enabled",
                Value::from(next.auto_trash_enabled),
            );
            table.remove("auto_trash_enabled");
        }
        patch!(auto_trash_interval_hours, i64::from);
        for (name, before, after) in [
            (
                "auto_sync_interval_start",
                &old.auto_sync_interval_start,
                &next.auto_sync_interval_start,
            ),
            (
                "auto_trash_interval_start",
                &old.auto_trash_interval_start,
                &next.auto_trash_interval_start,
            ),
        ] {
            if before != after {
                if let Some(value) = after {
                    replace_value(table, name, Value::from(value.as_str()));
                } else {
                    table.remove(name);
                }
            }
        }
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
                replace_strings(table, name, after);
            }
        }
    }
    if old_cleanup != next_cleanup {
        let table = editable
            .entry("search_trash")
            .or_insert(Item::Table(Table::new()))
            .as_table_like_mut()
            .ok_or_else(|| {
                ConfigError::Validation("config.toml [search_trash] must be a table.".to_owned())
            })?;
        replace_value(
            table,
            "scheduled_cleanup",
            Value::from(next_cleanup.as_str()),
        );
        table.remove("scheduled_archive_allow_all_albums");
        table.remove("scheduled_search_allow_all_albums");
    }

    Ok(with_line_endings(bom, body, &editable))
}

fn with_line_endings(bom: &str, body: &str, editable: &DocumentMut) -> String {
    let mut body_out = editable.to_string();
    if body.contains("\r\n") && body.matches("\r\n").count() == body.matches('\n').count() {
        body_out = body_out.replace('\n', "\r\n");
    }
    format!("{bom}{body_out}")
}

fn replace_value(table: &mut dyn TableLike, key: &str, mut value: Value) {
    if let Some(old) = table.get_mut(key).and_then(Item::as_value_mut) {
        *value.decor_mut() = old.decor().clone();
        *old = value;
    } else {
        table.insert(key, Item::Value(value));
    }
}

fn replace_strings(table: &mut dyn TableLike, key: &str, strings: &[String]) {
    let Some(array) = table.get_mut(key).and_then(Item::as_array_mut) else {
        let array = strings
            .iter()
            .map(String::as_str)
            .collect::<toml_edit::Array>();
        replace_value(table, key, Value::from(array));
        return;
    };

    // TOML stores a same-line comment after the comma in the next item's prefix
    // (or in the array's trailing whitespace). Carry it with the preceding item.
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
            && let Some((line, rest)) = take_inline_comment(prefix)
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
        && let Some((line, rest)) = take_inline_comment(trailing)
    {
        line.clone_into(comment);
        trailing = rest;
    }

    let mut trailing = trailing.to_owned();
    let same_len = entries.len() == strings.len();
    let retained: Vec<_> = strings
        .iter()
        .map(|item| {
            entries
                .iter()
                .position(|(value, _)| value.as_str().is_some_and(|old| old.trim() == item))
                .map(|index| entries.remove(index))
        })
        .collect();
    let mut removed = entries.into_iter();
    let mut after_comma = String::new();
    array.clear();
    for (item, retained) in strings.iter().zip(retained) {
        let (mut value, next_comment) = if let Some(pair) = retained {
            pair
        } else {
            let mut value = Value::from(item.as_str());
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
        if value.as_str() != Some(item) {
            let mut normalized = Value::from(item.as_str());
            normalized.decor_mut().clone_from(value.decor());
            value = normalized;
        }
        if !after_comma.is_empty() {
            let prefix = value
                .decor()
                .prefix()
                .and_then(toml_edit::RawString::as_str)
                .unwrap_or(" ");
            let prefix = attach_inline_comment(&after_comma, prefix);
            value.decor_mut().set_prefix(prefix);
        }
        array.push_formatted(value);
        after_comma = next_comment;
    }
    if !after_comma.is_empty() {
        array.set_trailing_comma(true);
        trailing = attach_inline_comment(&after_comma, &trailing);
    }
    array.set_trailing(trailing);
}

fn take_inline_comment(text: &str) -> Option<(&str, &str)> {
    let newline = text.find('\n')?;
    let (line, rest) = text.split_at_checked(newline)?;
    line.trim_start()
        .starts_with('#')
        .then_some((line.trim_end_matches('\r'), rest))
}

fn attach_inline_comment(comment: &str, whitespace: &str) -> String {
    let separator = if whitespace.starts_with(['\r', '\n']) {
        ""
    } else {
        "\n"
    };
    format!("{comment}{separator}{whitespace}")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn legacy_cleanup_stays_off_until_its_ordinary_switch_is_reenabled() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.toml");
        let legacy = "[desktop]\nauto_trash_enabled = true\nauto_trash_interval_hours = 2\nauto_trash_interval_start = '2026-10-31T09:00:00+07:00'\n[search_trash]\nscheduled_cleanup = 'archive_to_trash'\n";
        fs::write(&path, legacy).unwrap();
        let (desk, _, changed) = edit_schedule_settings(&path, |d, mode| {
            assert!(!d.auto_trash_enabled);
            assert_eq!(mode, ScheduledCleanup::Both);
            Ok((d.clone(), mode))
        })
        .unwrap();
        assert!(!changed);
        assert_eq!(fs::read_to_string(&path).unwrap(), legacy);
        let (enabled, _, _) = edit_schedule_settings(&path, |d, mode| {
            Ok((
                DesktopSettings {
                    auto_trash_enabled: true,
                    ..d.clone()
                },
                mode,
            ))
        })
        .unwrap();
        assert_eq!(
            enabled.auto_trash_interval_start,
            desk.auto_trash_interval_start
        );
        let output = fs::read_to_string(path).unwrap();
        assert!(
            output.contains("cleanup_enabled = true") && !output.contains("auto_trash_enabled")
        );
        assert!(
            parse_config_doc_str(&output)
                .unwrap()
                .desktop
                .auto_trash_enabled
        );
    }

    #[test]
    fn edit_schedule_settings_preserves_toml_layouts_bom_and_crlf() {
        let dir = tempfile::tempdir().unwrap();

        // Missing [search_trash] with unchanged [desktop] inserts only [search_trash].
        let only_cleanup = dir.path().join("only_cleanup.toml");
        fs::write(&only_cleanup, "[runtime]\ndownload_ceiling = 4\n").unwrap();
        let (_, search_trash, changed) = edit_schedule_settings(&only_cleanup, |d, _| {
            Ok((d.clone(), ScheduledCleanup::Both))
        })
        .unwrap();
        assert!(changed);
        assert_eq!(search_trash.scheduled_cleanup, ScheduledCleanup::Both);
        let text = fs::read_to_string(&only_cleanup).unwrap();
        assert!(!text.contains("[desktop]"), "{text}");
        assert!(text.contains("scheduled_cleanup = \"both\""), "{text}");
        assert!(!text.contains("scheduled_archive_allow_all_albums"));
        assert!(!text.contains("scheduled_search_allow_all_albums"));

        // Changed [desktop] with unchanged scheduled_cleanup does not insert [search_trash].
        let only_desktop = dir.path().join("only_desktop.toml");
        fs::write(&only_desktop, "[runtime]\ndownload_ceiling = 4\n").unwrap();
        let (_, _, changed) = edit_schedule_settings(&only_desktop, |d, mode| {
            let mut next = d.clone();
            next.close_to_tray = false;
            Ok((next, mode))
        })
        .unwrap();
        assert!(changed);
        let text = fs::read_to_string(&only_desktop).unwrap();
        assert!(text.contains("[desktop]"), "{text}");
        assert!(!text.contains("[search_trash]"), "{text}");

        // Inline search_trash table is updated without clobbering sibling keys.
        let inline = dir.path().join("inline.toml");
        fs::write(
            &inline,
            "search_trash = { keywords = { poster = \"all\" } }\n",
        )
        .unwrap();
        edit_schedule_settings(&inline, |d, _| Ok((d.clone(), ScheduledCleanup::Both))).unwrap();
        let parsed = parse_config_doc_str(&fs::read_to_string(&inline).unwrap()).unwrap();
        assert_eq!(
            parsed.search_trash.keywords["poster"],
            w2g_core::config_profiles::KeywordScope::All
        );
        assert_eq!(
            parsed.search_trash.scheduled_cleanup,
            ScheduledCleanup::Both
        );

        // Implicit parent [search_trash] (only child subtable present) materializes cleanly.
        let implicit = dir.path().join("implicit.toml");
        fs::write(
            &implicit,
            "[search_trash.keywords]\nposter = { except = [\"Album A\"] }\n",
        )
        .unwrap();
        edit_schedule_settings(&implicit, |d, _| Ok((d.clone(), ScheduledCleanup::Both))).unwrap();
        let parsed = parse_config_doc_str(&fs::read_to_string(&implicit).unwrap()).unwrap();
        assert_eq!(
            parsed.search_trash.scheduled_cleanup,
            ScheduledCleanup::Both
        );

        // BOM + CRLF + inline comment on scheduled_cleanup are preserved without doubling \r.
        let bom_crlf = dir.path().join("bom_crlf.toml");
        let original = "\u{feff}[search_trash]\r\nkeywords = { poster = \"all\" }\r\nscheduled_cleanup = \"search_and_trash\" # keep comment\r\n";
        fs::write(&bom_crlf, original).unwrap();
        edit_schedule_settings(&bom_crlf, |d, _| Ok((d.clone(), ScheduledCleanup::Both))).unwrap();
        let updated = fs::read_to_string(&bom_crlf).unwrap();
        assert!(updated.starts_with('\u{feff}'));
        assert!(updated.contains("scheduled_cleanup = \"both\" # keep comment\r\n"));
        assert!(!updated.contains("\r\r\n"));
    }
}
