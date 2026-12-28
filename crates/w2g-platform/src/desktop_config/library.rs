use super::{replace_strings, replace_value};
use std::{fs, io, path::Path};
use toml_edit::{DocumentMut, Item, Table, Value};
use w2g_core::config::parse_config_doc_str;
use w2g_core::config_profiles::{ConfigDocument, ConfigError, validate_config_doc};
use w2g_core::paths::write_bytes_atomic;

/// Patch changed fields in the locked file, preserving unrelated comments and omitted defaults.
pub fn edit_library_settings(
    path: &Path,
    edit: impl FnOnce(&mut ConfigDocument) -> Result<(), ConfigError>,
) -> Result<(), ConfigError> {
    let io_error = |source| ConfigError::Io {
        path: path.to_owned(),
        source,
    };
    let raw = match fs::read_to_string(path) {
        Ok(raw) => raw,
        Err(e) if e.kind() == io::ErrorKind::NotFound => String::new(),
        Err(e) => return Err(io_error(e)),
    };
    let mut doc = parse_config_doc_str(&raw)?;
    let old = toml_edit::ser::to_document(&doc)?;
    edit(&mut doc)?;
    validate_config_doc(&doc)?;
    let next = toml_edit::ser::to_document(&doc)?;
    let (bom, body) = raw
        .strip_prefix('\u{feff}')
        .map_or(("", raw.as_str()), |body| ("\u{feff}", body));
    let mut output = body
        .parse::<DocumentMut>()
        .map_err(|err| ConfigError::Validation(err.message().to_owned()))?;
    for (section, previous) in old.iter() {
        if previous.to_string() == next[section].to_string() {
            continue;
        }
        patch_section(&mut output, section, previous, &next[section])?;
    }
    let rendered = super::with_line_endings(bom, body, &output);
    let check = parse_config_doc_str(&rendered)?;
    if check != doc
        || !check
            .search_trash
            .keywords
            .keys()
            .eq(doc.search_trash.keywords.keys())
    {
        return Err(ConfigError::Validation(
            "Saving would change settings or keyword order.".into(),
        ));
    }
    if rendered != raw {
        write_bytes_atomic(path, rendered.as_bytes()).map_err(io_error)?;
    }
    Ok(())
}

fn patch_section(
    output: &mut DocumentMut,
    section: &str,
    old: &Item,
    next: &Item,
) -> Result<(), ConfigError> {
    let invalid = || ConfigError::Validation(format!("Cannot edit [{section}] in config.toml."));
    let before = old.as_table_like().ok_or_else(invalid)?;
    let after = next.as_table_like().ok_or_else(invalid)?;
    let entry = output.entry(section).or_insert(Item::Table(Table::new()));
    let inline = entry.is_inline_table();
    let target = entry.as_table_like_mut().ok_or_else(invalid)?;
    for (key, _) in before.iter() {
        if !after.contains_key(key) {
            target.remove(key);
        }
    }
    for (key, item) in after.iter() {
        if before
            .get(key)
            .is_some_and(|value| value.to_string() == item.to_string())
        {
            continue;
        }
        let value = item.as_value().ok_or_else(invalid)?;
        if let Value::Array(items) = value {
            let strings = items
                .iter()
                .map(|item| item.as_str().map(str::to_owned))
                .collect::<Option<Vec<_>>>()
                .ok_or_else(invalid)?;
            replace_strings(target, key, &strings);
        } else if let Value::InlineTable(entries) = value
            && !inline
            && !target.get(key).is_some_and(Item::is_inline_table)
        {
            // Rebuild in the requested order, retaining comments on unchanged rules.
            let mut table = target
                .remove(key)
                .and_then(|item| item.into_table().ok())
                .unwrap_or_default();
            let mut original = table.clone();
            table.clear();
            let previous = before
                .get(key)
                .and_then(Item::as_inline_table)
                .ok_or_else(invalid)?;
            for (name, value) in entries {
                if previous
                    .get(name)
                    .is_some_and(|old| old.to_string() == value.to_string())
                    && let Some((key, item)) = original.remove_entry(name)
                {
                    table.insert_formatted(&key, item);
                } else {
                    table.insert(name, Item::Value(value.clone()));
                }
            }
            target.insert(key, Item::Table(table));
        } else {
            replace_value(target, key, value.clone());
        }
    }
    Ok(())
}
