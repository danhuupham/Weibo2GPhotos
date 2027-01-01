use std::collections::{BTreeMap, HashSet};

use jiff::civil::Time;

use super::cleanup::validate_search_trash_section;
use super::{
    AlbumConfig, AlbumEntry, AlbumOverrides, ConfigDocument, ConfigError, MAX_INTERVAL_HOURS,
    MAX_WATCH_INTERVAL_MINUTES, MIN_WATCH_INTERVAL_MINUTES, ValidatedConfig,
};
use crate::constants::{
    MAX_CPU_THREADS, MAX_DOWNLOAD_CEILING, MAX_READY_POOL_MB, MAX_UPLOAD_CEILING,
    PIGEONHOLE_MAX_DISTANCE,
};
use crate::sina_cdn::is_safe_path_segment;

/// Validate a 24-hour `HH:MM` clock string (`00:00`..=`23:59`).
pub fn validate_hhmm(value: &str) -> Result<String, ConfigError> {
    let trimmed = value.trim();
    let parsed = Time::strptime("%H:%M", trimmed).ok();
    if parsed.is_some_and(|t| t.strftime("%H:%M").to_string() == trimmed) {
        return Ok(trimmed.to_owned());
    }
    Err(ConfigError::Validation(format!(
        "a run time must look like HH:MM, got {value:?}"
    )))
}

/// Validate a repeating schedule interval in hours (`0` = disabled, `1..=MAX_INTERVAL_HOURS`).
pub fn validate_interval_hours(hours: u32) -> Result<u32, ConfigError> {
    if hours <= MAX_INTERVAL_HOURS {
        return Ok(hours);
    }
    Err(ConfigError::Validation(format!(
        "interval hours must be between 0 and {MAX_INTERVAL_HOURS}, got {hours}"
    )))
}

/// An explicit interval start is an absolute, minute-aligned instant. Legacy
/// schedules with no start retain their independent daily/interval triggers.
pub fn validate_interval_start(
    times: &[String],
    hours: u32,
    raw: Option<&str>,
) -> Result<Option<String>, ConfigError> {
    let Some(raw) = raw else { return Ok(None) };
    let stamp = raw.parse::<jiff::Timestamp>().map_err(|_| {
        ConfigError::Validation("Interval start must be an RFC3339 timestamp with offset.".into())
    })?;
    if hours == 0
        || hours > MAX_INTERVAL_HOURS
        || !times.is_empty()
        || stamp.as_second().rem_euclid(60) != 0
        || stamp.subsec_nanosecond() != 0
    {
        return Err(ConfigError::Validation("An anchored interval requires 1–720 hours, a minute-aligned start, and no daily times.".into()));
    }
    Ok(Some(stamp.to_string()))
}

/// Validate a live feed watch interval in minutes (`MIN_WATCH_INTERVAL_MINUTES..=MAX_WATCH_INTERVAL_MINUTES`).
pub fn validate_watch_interval_minutes(minutes: u32) -> Result<u32, ConfigError> {
    if (MIN_WATCH_INTERVAL_MINUTES..=MAX_WATCH_INTERVAL_MINUTES).contains(&minutes) {
        return Ok(minutes);
    }
    Err(ConfigError::Validation(format!(
        "live watch interval minutes must be between {MIN_WATCH_INTERVAL_MINUTES} and {MAX_WATCH_INTERVAL_MINUTES}, got {minutes}"
    )))
}

/// Render names as a comma-separated list of single-quoted strings.
#[must_use]
pub fn quoted_names<'a>(names: impl IntoIterator<Item = &'a str>) -> String {
    names
        .into_iter()
        .map(|n| format!("'{n}'"))
        .collect::<Vec<_>>()
        .join(", ")
}

/// Normalize comma-separated CLI flag values, trimming whitespace and deduplicating in order.
#[must_use]
pub fn parse_csv_values(raw_values: &[String]) -> Vec<String> {
    let mut seen = HashSet::new();
    let mut out = Vec::new();
    for raw in raw_values {
        for part in raw.split(',') {
            let trimmed = part.trim();
            if !trimmed.is_empty() && seen.insert(trimmed.to_owned()) {
                out.push(trimmed.to_owned());
            }
        }
    }
    out
}

/// Split a comma-separated string into trimmed, non-empty owned tokens.
#[must_use]
pub fn split_comma_tokens(raw: &str) -> Vec<String> {
    raw.split(',')
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToOwned::to_owned)
        .collect()
}

/// Normalize comma-separated UID string into validated plain tokens, deduplicated in order.
pub fn parse_uid_list_str(raw: &str) -> Result<Vec<String>, ConfigError> {
    let mut seen = HashSet::new();
    let candidates: Vec<String> = split_comma_tokens(raw)
        .into_iter()
        .filter(|token| seen.insert(token.clone()))
        .collect();
    validate_uids(&candidates)?;
    Ok(candidates)
}

/// Normalize a list of UID entries (supporting comma-separated tokens) and validate each UID.
pub fn normalize_uids(raw: &[String]) -> Result<Vec<String>, ConfigError> {
    let candidates: Vec<String> = raw
        .iter()
        .flat_map(|item| split_comma_tokens(item))
        .collect();
    validate_uids(&candidates)?;
    Ok(candidates)
}

fn validate_uids(candidates: &[String]) -> Result<(), ConfigError> {
    for uid in candidates {
        if !is_safe_path_segment(uid) {
            return Err(ConfigError::Validation(format!(
                "Invalid Weibo UID '{uid}': a UID must be plain letters, digits, '-' or '_'."
            )));
        }
    }
    Ok(())
}

/// Parse one aspect-ratio entry into a positive finite `(width, height)` pair.
///
/// Accepts `"W:H"`, `"W/H"`, `"WxH"` and bare decimal ratios (`"1.5"` becomes `(1.5, 1.0)`),
/// matching the syntax the screening filter understands.
pub fn parse_aspect_ratio_item(raw: &str) -> Result<(f64, f64), String> {
    let s = raw.trim();
    if s.is_empty() {
        return Err("empty aspect ratio".to_owned());
    }
    let (w, h) = if let Some((left, right)) = s
        .split_once(':')
        .or_else(|| s.split_once('/'))
        .or_else(|| s.split_once('x'))
    {
        let left = left.trim();
        let right = right.trim();
        let w: f64 = left
            .parse()
            .map_err(|err| format!("invalid aspect ratio number '{left}': {err}"))?;
        let h: f64 = right
            .parse()
            .map_err(|err| format!("invalid aspect ratio number '{right}': {err}"))?;
        (w, h)
    } else {
        let ratio: f64 = s
            .parse()
            .map_err(|err| format!("invalid aspect ratio '{s}': {err}"))?;
        (ratio, 1.0)
    };
    if !w.is_finite() || !h.is_finite() || w <= 0.0 || h <= 0.0 {
        return Err(format!(
            "aspect ratio '{s}' must have a positive finite width and height"
        ));
    }
    Ok((w, h))
}

fn validate_aspect_ratio_entries(entries: &[String], where_ctx: &str) -> Result<(), ConfigError> {
    for entry in entries {
        parse_aspect_ratio_item(entry).map_err(|reason| {
            ConfigError::Validation(format!(
                "Invalid aspect ratio '{entry}' {where_ctx}: {reason}. \
                 Use 'W:H', 'W/H', 'WxH' or a decimal ratio like '1.5'."
            ))
        })?;
    }
    Ok(())
}

/// Normalize a slice of aspect-ratio strings (splitting any comma-separated entries).
#[must_use]
pub fn normalize_aspect_ratio_list(items: &[String]) -> Vec<String> {
    let mut out = Vec::new();
    for item in items {
        for part in item.split(',') {
            let trimmed = part.trim();
            if !trimmed.is_empty() {
                out.push(trimmed.to_owned());
            }
        }
    }
    out
}

fn float_bounds(key: &str) -> Option<(f64, Option<f64>)> {
    match key {
        "face_confidence_threshold" | "multi_face_confidence_threshold" | "min_face_ratio" => {
            Some((0.0, Some(1.0)))
        }
        "favorite_min_score" | "min_score" => Some((0.0, Some(100.0))),
        "wall_page_delay" => Some((0.0, Some(3600.0))),
        _ => None,
    }
}

/// Validate a finite floating-point configuration value against its domain bounds.
pub fn validate_float(key: &str, value: f64, where_ctx: &str) -> Result<f64, ConfigError> {
    if !value.is_finite() {
        return Err(ConfigError::Validation(format!(
            "'{key}' {where_ctx} must be a finite number, got {value}."
        )));
    }
    if let Some((low, high)) = float_bounds(key) {
        if let Some(high) = high {
            if !(low..=high).contains(&value) {
                return Err(ConfigError::Validation(format!(
                    "'{key}' {where_ctx} must be between {low} and {high}, got {value}."
                )));
            }
        } else if value < low {
            return Err(ConfigError::Validation(format!(
                "'{key}' {where_ctx} must be >= {low}, got {value}."
            )));
        }
    }
    Ok(value)
}

fn validate_phash_threshold(key: &str, value: u32) -> Result<u32, ConfigError> {
    if value > PIGEONHOLE_MAX_DISTANCE {
        return Err(ConfigError::Validation(format!(
            "'{key}' in config.toml must be between 0 and {PIGEONHOLE_MAX_DISTANCE}, got {value}."
        )));
    }
    Ok(value)
}

fn validate_scalar_and_desktop_settings(doc: &ConfigDocument) -> Result<Vec<String>, ConfigError> {
    if doc.runtime.ready_pool_mb > MAX_READY_POOL_MB {
        return Err(ConfigError::Validation(format!(
            "'ready_pool_mb' in [runtime] must be between 0 and {MAX_READY_POOL_MB}, got {}.",
            doc.runtime.ready_pool_mb
        )));
    }
    for (key, value, max) in [
        (
            "download_ceiling",
            doc.runtime.download_ceiling,
            MAX_DOWNLOAD_CEILING,
        ),
        (
            "upload_ceiling",
            doc.runtime.upload_ceiling,
            MAX_UPLOAD_CEILING,
        ),
        ("cpu_threads", doc.runtime.cpu_threads, MAX_CPU_THREADS),
    ] {
        if value > max {
            return Err(ConfigError::Validation(format!(
                "'{key}' in [runtime] must be between 0 and {max}, got {value}."
            )));
        }
    }
    validate_float(
        "wall_page_delay",
        doc.discovery.wall_page_delay,
        "in [discovery]",
    )?;
    let trimmed_gid = doc.discovery.feed_group_id.trim();
    if !trimmed_gid.is_empty() && !trimmed_gid.parse::<i64>().is_ok_and(|n| n > 0) {
        return Err(ConfigError::Validation(format!(
            "'feed_group_id' in [discovery] must be empty or a positive 64-bit integer ID, got '{trimmed_gid}'."
        )));
    }
    validate_float(
        "face_confidence_threshold",
        doc.screening.face_confidence_threshold,
        "in [screening]",
    )?;
    validate_float(
        "min_face_ratio",
        doc.screening.min_face_ratio,
        "in [screening]",
    )?;
    validate_float(
        "multi_face_confidence_threshold",
        doc.screening.multi_face_confidence_threshold,
        "in [screening]",
    )?;
    validate_float("min_score", doc.favorites.min_score, "in [favorites]")?;

    for raw_time in &doc.desktop.auto_sync_times {
        validate_hhmm(raw_time).map_err(|err| {
            ConfigError::Validation(format!("Invalid [desktop] auto_sync_times entry: {err}"))
        })?;
    }
    validate_interval_hours(doc.desktop.auto_sync_interval_hours).map_err(|err| {
        ConfigError::Validation(format!("Invalid [desktop] auto_sync_interval_hours: {err}"))
    })?;
    for raw_time in &doc.desktop.auto_trash_times {
        validate_hhmm(raw_time).map_err(|err| {
            ConfigError::Validation(format!("Invalid [desktop] auto_trash_times entry: {err}"))
        })?;
    }
    validate_interval_hours(doc.desktop.auto_trash_interval_hours).map_err(|err| {
        ConfigError::Validation(format!(
            "Invalid [desktop] auto_trash_interval_hours: {err}"
        ))
    })?;
    validate_interval_start(
        &doc.desktop.auto_sync_times,
        doc.desktop.auto_sync_interval_hours,
        doc.desktop.auto_sync_interval_start.as_deref(),
    )?;
    validate_interval_start(
        &doc.desktop.auto_trash_times,
        doc.desktop.auto_trash_interval_hours,
        doc.desktop.auto_trash_interval_start.as_deref(),
    )?;
    validate_watch_interval_minutes(doc.desktop.live_watch_interval_minutes).map_err(|err| {
        ConfigError::Validation(format!(
            "Invalid [desktop] live_watch_interval_minutes: {err}"
        ))
    })?;

    let aspect_ratios = normalize_aspect_ratio_list(&doc.screening.aspect_ratios);
    validate_aspect_ratio_entries(&aspect_ratios, "in [screening] 'aspect_ratios'")?;
    if doc.screening.uses_aspect_ratio_filter() && aspect_ratios.is_empty() {
        return Err(ConfigError::Validation(
            "The aspect-ratio filter is enabled but [screening] 'aspect_ratios' yields no allowed ratio: \
             every photo would be rejected. List ratios like '3:2', '4:3' or disable the filter."
                .to_owned(),
        ));
    }
    Ok(aspect_ratios)
}

/// Validate and normalize one [`AlbumEntry`] into `(normalized_entry, runtime_album_config)`.
///
/// Pass the active screening aspect ratios in `default_ratios` when the aspect-ratio filter
/// is enabled (or `&[]` when disabled) so an empty `aspect_ratios` override is rejected cleanly.
pub fn validate_album_entry(
    entry: &AlbumEntry,
    default_ratios: &[String],
) -> Result<(AlbumEntry, AlbumConfig), ConfigError> {
    let album_name = entry.name.trim();
    if album_name.is_empty() {
        return Err(ConfigError::Validation(
            "Album name must be a non-empty string.".to_owned(),
        ));
    }
    validate_aspect_ratio_entries(default_ratios, "in default screening ratios")?;

    let han = entry
        .han
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToOwned::to_owned);

    let uids = normalize_uids(&entry.uids)?;
    if uids.is_empty() {
        return Err(ConfigError::Validation(format!(
            "Album '{album_name}' lists no UID in its 'uids' list."
        )));
    }
    let mut seen_uids = HashSet::with_capacity(uids.len());
    for uid in &uids {
        if !seen_uids.insert(uid.as_str()) {
            return Err(ConfigError::Validation(format!(
                "Duplicate Weibo UID '{uid}' in album '{album_name}'."
            )));
        }
    }

    let where_ctx = format!("for album '{album_name}'");
    if let Some(v) = entry.overrides.face_confidence_threshold {
        validate_float("face_confidence_threshold", v, &where_ctx)?;
    }
    if let Some(v) = entry.overrides.min_face_ratio {
        validate_float("min_face_ratio", v, &where_ctx)?;
    }
    if let Some(v) = entry.overrides.multi_face_confidence_threshold {
        validate_float("multi_face_confidence_threshold", v, &where_ctx)?;
    }
    if let Some(v) = entry.overrides.favorite_min_score {
        validate_float("favorite_min_score", v, &where_ctx)?;
    }

    let album_ratios = entry
        .overrides
        .aspect_ratios
        .as_ref()
        .map(|items| normalize_aspect_ratio_list(items));
    if let Some(ratios) = &album_ratios {
        validate_aspect_ratio_entries(ratios, &format!("for album '{album_name}'"))?;
    }
    if !default_ratios.is_empty() && album_ratios.as_ref().is_some_and(Vec::is_empty) {
        return Err(ConfigError::Validation(format!(
            "Album '{album_name}' parses its 'aspect_ratios' override to an empty list; \
             the enabled aspect-ratio filter would reject every photo in it. \
             List ratios like '3:2', '4:3' or remove the override."
        )));
    }

    let normalized = AlbumEntry {
        name: album_name.to_owned(),
        han,
        uids: uids.clone(),
        overrides: AlbumOverrides {
            aspect_ratios: album_ratios.clone(),
            ..entry.overrides
        },
    };
    let config = normalized.to_album_config(album_ratios);
    Ok((normalized, config))
}

fn validate_phash_section(doc: &ConfigDocument) -> Result<BTreeMap<String, u32>, ConfigError> {
    let same_uid = validate_phash_threshold("same_uid_threshold", doc.phash.same_uid_threshold)?;
    let cross_uid = validate_phash_threshold("cross_uid_threshold", doc.phash.cross_uid_threshold)?;
    if same_uid > cross_uid {
        return Err(ConfigError::Validation(format!(
            "'phash.same_uid_threshold' ({same_uid}) must not exceed 'phash.cross_uid_threshold' ({cross_uid}) in config.toml."
        )));
    }

    let mut phash_same_uid_overrides = BTreeMap::new();
    for (raw_threshold, raw_uids) in &doc.phash.same_uid_overrides {
        let threshold_key = raw_threshold.trim();
        let parsed: u32 = threshold_key.parse().map_err(|err| {
            ConfigError::Validation(format!(
                "'phash.same_uid_overrides' key '{raw_threshold}' in config.toml is not a valid threshold: {err}."
            ))
        })?;
        let threshold = validate_phash_threshold(
            &format!("phash.same_uid_overrides['{threshold_key}']"),
            parsed,
        )?;
        if threshold > cross_uid {
            return Err(ConfigError::Validation(format!(
                "'phash.same_uid_overrides' threshold '{threshold_key}' ({threshold}) must not exceed \
                 'phash.cross_uid_threshold' ({cross_uid}) in config.toml."
            )));
        }
        for raw_uid in raw_uids {
            let uid = raw_uid.trim();
            if uid.is_empty() || !is_safe_path_segment(uid) {
                return Err(ConfigError::Validation(format!(
                    "'phash.same_uid_overrides' entries in config.toml list '{raw_uid}', which is not a valid Weibo UID."
                )));
            }
            if phash_same_uid_overrides
                .insert(uid.to_owned(), threshold)
                .is_some()
            {
                return Err(ConfigError::Validation(format!(
                    "'phash.same_uid_overrides' lists duplicate UID '{uid}' in config.toml."
                )));
            }
        }
    }

    Ok(phash_same_uid_overrides)
}

/// Validate a [`ConfigDocument`] and produce its normalized runtime sections.
pub fn validate_config_doc(doc: &ConfigDocument) -> Result<ValidatedConfig, ConfigError> {
    let aspect_ratios = validate_scalar_and_desktop_settings(doc)?;
    let phash_same_uid_overrides = validate_phash_section(doc)?;
    Ok(ValidatedConfig {
        aspect_ratios,
        phash_same_uid_overrides,
        search_trash: validate_search_trash_section(&doc.search_trash)?,
    })
}

#[cfg(test)]
mod interval_start_tests {
    use super::*;

    #[test]
    fn interval_start_is_an_absolute_minute_without_daily_slots() {
        let start = "2027-01-01T03:00:00+07:00";
        assert_eq!(
            validate_interval_start(&[], 6, Some(start))
                .unwrap()
                .as_deref(),
            Some("2026-12-31T20:00:00Z")
        );
        for hours in [0, 721] {
            assert!(validate_interval_start(&[], hours, Some(start)).is_err());
        }
        assert!(validate_interval_start(&["03:00".into()], 6, Some(start)).is_err());
        assert!(validate_interval_start(&[], 6, Some("2027-01-01T03:00:01Z")).is_err());
        assert_eq!(
            validate_interval_start(&["03:00".into()], 6, None).unwrap(),
            None
        );
    }
}
