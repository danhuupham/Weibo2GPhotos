//! Pure Weibo-to-Google-Photos caption formatting and caption repair orchestration.

use std::collections::HashMap;

use chrono::{DateTime, Utc};
use w2g_core::datetime::{
    format_display_datetime, parse_iso_naive_datetime, parse_offset_datetime,
};
use w2g_core::logging::{LogFieldValue, log_debug, log_info};
use w2g_core::models::CaptionPhotoRow;
use w2g_core::shutdown::StopEvent;
use w2g_gphotos::error::RpcError;
use w2g_gphotos::metadata::MetadataStore;
use w2g_gphotos::metadata::captions::{
    CAPTION_SYNC_CHUNK, CAPTION_WORKERS, PreparedCaption, apply_prepared_captions,
};
use w2g_gphotos::rpc::client::Client;

pub const DEFAULT_CAPTION_MAX_LENGTH: usize = 1000;
const CAPTION_FOOTER_SEPARATOR: &str = "\n\n—\n";
fn truncate_text(value: &str, limit: usize) -> String {
    if limit == 0 {
        return String::new();
    }
    let char_count = value.chars().count();
    if char_count <= limit {
        return value.to_owned();
    }
    if limit == 1 {
        return "…".to_owned();
    }
    let prefix: String = value.chars().take(limit - 1).collect();
    format!("{}…", prefix.trim_end())
}

fn join_footer(source: &str, posted_at: &str, source_url: &str) -> String {
    let meta = [source, posted_at]
        .into_iter()
        .filter(|s| !s.is_empty())
        .collect::<Vec<_>>()
        .join(" · ");
    if source_url.is_empty() {
        meta
    } else if meta.is_empty() {
        source_url.to_owned()
    } else {
        format!("{meta}\n{source_url}")
    }
}

fn fit_footer(source: &str, posted_at: &str, source_url: &str, max_length: usize) -> String {
    let mut footer = join_footer(source, posted_at, source_url);
    if footer.chars().count() <= max_length {
        return footer;
    }

    if !source.is_empty() {
        let without_source = join_footer("", posted_at, source_url);
        let sep_len = if posted_at.is_empty() {
            usize::from(!source_url.is_empty())
        } else {
            " · ".chars().count()
        };
        let without_len = without_source.chars().count();
        let trimmed_source = if max_length > without_len + sep_len {
            truncate_text(source, max_length - without_len - sep_len)
        } else {
            String::new()
        };
        footer = join_footer(&trimmed_source, posted_at, source_url);
        if footer.chars().count() <= max_length {
            return footer;
        }
    }

    if !source_url.is_empty() && source_url.chars().count() <= max_length {
        return source_url.to_owned();
    }

    truncate_text(&footer, max_length)
}

/// One photo whose caption is written, plus the Weibo post fields the text is built from.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct CaptionEntry {
    pub uid: String,
    pub pid: String,
    pub dedup_key: String,
    pub content: Option<String>,
    pub posted_at: Option<String>,
    pub source: Option<String>,
    pub source_url: Option<String>,
}

/// Build the Google Photos caption of one photo from its Weibo post.
#[must_use]
pub fn build_caption(
    content: Option<&str>,
    posted_at: Option<&str>,
    source: Option<&str>,
    source_url: Option<&str>,
    max_length: usize,
) -> String {
    let mut text = content.unwrap_or("").trim().to_owned();
    let clean_source = source.unwrap_or("").trim();
    let clean_posted_at = posted_at.unwrap_or("").trim();
    let clean_url = source_url.unwrap_or("").trim();
    let mut footer = join_footer(clean_source, clean_posted_at, clean_url);

    if text.is_empty() && footer.is_empty() {
        return String::new();
    }

    if max_length > 0 {
        if !footer.is_empty() && footer.chars().count() > max_length {
            footer = fit_footer(clean_source, clean_posted_at, clean_url, max_length);
            text.clear();
        } else {
            let footer_cost = if footer.is_empty() {
                0
            } else {
                footer.chars().count() + CAPTION_FOOTER_SEPARATOR.chars().count()
            };
            if max_length > footer_cost {
                let budget = max_length - footer_cost;
                if text.chars().count() > budget {
                    text = truncate_text(&text, budget);
                }
            } else {
                text.clear();
            }
        }
    }

    if !text.is_empty() && !footer.is_empty() {
        format!("{text}{CAPTION_FOOTER_SEPARATOR}{footer}")
    } else if !text.is_empty() {
        text
    } else {
        footer
    }
}

/// Format a stored ISO timestamp as `YYYY-MM-DD HH:MM` in UTC+07:00.
#[must_use]
pub fn format_posted_at(posted_at: Option<&str>) -> Option<String> {
    let raw = posted_at?;
    if raw.is_empty() {
        return None;
    }
    if let Some(dt) = parse_offset_datetime(raw) {
        return Some(format_display_datetime(dt));
    }
    if let Some(naive) = parse_iso_naive_datetime(raw, &["%Y-%m-%d %H:%M"]) {
        let utc = DateTime::<Utc>::from_naive_utc_and_offset(naive, Utc);
        return Some(format_display_datetime(utc.fixed_offset()));
    }
    Some(raw.to_owned())
}

/// Build the desktop link back to the original Weibo post.
#[must_use]
pub fn weibo_post_url(uid: Option<&str>, bid: Option<&str>) -> Option<String> {
    let u = uid.filter(|s| !s.is_empty())?;
    let b = bid.filter(|s| !s.is_empty())?;
    Some(format!("https://weibo.com/{u}/{b}"))
}

/// Construct a [`CaptionEntry`] from Weibo post fields.
#[must_use]
pub fn make_caption_entry(
    uid: &str,
    pid: &str,
    dedup_key: &str,
    content: Option<&str>,
    posted_at: Option<&str>,
    source: Option<&str>,
    bid: Option<&str>,
) -> CaptionEntry {
    CaptionEntry {
        uid: uid.to_owned(),
        pid: pid.to_owned(),
        dedup_key: dedup_key.to_owned(),
        content: content.map(ToOwned::to_owned),
        posted_at: posted_at.map(ToOwned::to_owned),
        source: source.map(ToOwned::to_owned),
        source_url: weibo_post_url(Some(uid), bid),
    }
}

/// Convert persisted [`CaptionPhotoRow`]s into [`CaptionEntry`] items.
#[must_use]
pub fn caption_entries_from_rows(rows: &[CaptionPhotoRow]) -> Vec<CaptionEntry> {
    rows.iter()
        .map(|row| {
            make_caption_entry(
                &row.uid,
                &row.pid,
                &row.dedup_key,
                row.content.as_deref(),
                row.posted_at.as_deref(),
                row.source.as_deref(),
                row.bid.as_deref(),
            )
        })
        .collect()
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
struct CaptionCacheKey<'a> {
    content: Option<&'a str>,
    posted_at: Option<&'a str>,
    source: Option<&'a str>,
    source_url: Option<&'a str>,
}

/// Format [`CaptionEntry`] items into deduplicated [`PreparedCaption`] payloads for RPC execution.
#[must_use]
pub fn prepare_captions(entries: &[CaptionEntry]) -> Vec<PreparedCaption> {
    let mut prepared = Vec::new();
    let mut cache: HashMap<CaptionCacheKey<'_>, String> = HashMap::new();
    for entry in entries {
        if entry.dedup_key.is_empty() {
            continue;
        }
        let key = CaptionCacheKey {
            content: entry.content.as_deref(),
            posted_at: entry.posted_at.as_deref(),
            source: entry.source.as_deref(),
            source_url: entry.source_url.as_deref(),
        };
        let caption = cache
            .entry(key)
            .or_insert_with(|| {
                let formatted = format_posted_at(entry.posted_at.as_deref());
                build_caption(
                    entry.content.as_deref(),
                    formatted.as_deref(),
                    entry.source.as_deref(),
                    entry.source_url.as_deref(),
                    DEFAULT_CAPTION_MAX_LENGTH,
                )
            })
            .clone();
        prepared.push(PreparedCaption {
            uid: entry.uid.clone(),
            pid: entry.pid.clone(),
            dedup_key: entry.dedup_key.clone(),
            caption,
        });
    }
    prepared
}

/// Apply captions for the given uploaded photos concurrently across `workers` threads.
pub fn apply_captions_for_photos(
    gp_client: &Client,
    db: &dyn MetadataStore,
    entries: &[CaptionEntry],
    stop_event: Option<&StopEvent>,
    workers: usize,
) -> Result<usize, RpcError> {
    let eff_workers = if workers == 0 {
        CAPTION_WORKERS
    } else {
        workers
    };
    let prepared = prepare_captions(entries);
    apply_prepared_captions(gp_client, db, &prepared, eff_workers, stop_event, 0, None)
}

/// Apply captions for every uploaded photo in `db` that is still missing one.
pub fn sync_missing_captions(
    gp_client: &Client,
    db: &dyn MetadataStore,
    limit: usize,
    stop_event: Option<&StopEvent>,
    workers: usize,
) -> Result<usize, RpcError> {
    if stop_event.is_some_and(StopEvent::is_set) {
        return Ok(0);
    }
    let rows = db.get_photos_needing_caption(limit)?;
    if rows.is_empty() {
        log_debug(
            "commit.caption_format",
            Some("no_missing_captions"),
            &[],
            "No uploaded photo is missing its Google Photos caption.",
        );
        return Ok(0);
    }
    let entries = caption_entries_from_rows(&rows);
    let total = entries.len();
    log_info(
        "commit.caption_format",
        Some("caption_repair_start"),
        &[("total", LogFieldValue::from(total))],
        &format!("Applying missing Google Photos captions for {total} uploaded photo(s)..."),
    );

    let mut log_progress = |checked: usize, applied_so_far: usize| {
        if stop_event.is_some_and(StopEvent::is_set) || total <= CAPTION_SYNC_CHUNK {
            return;
        }
        log_info(
            "commit.caption_format",
            Some("caption_repair_progress"),
            &[
                ("checked", LogFieldValue::from(checked)),
                ("total", LogFieldValue::from(total)),
                ("applied", LogFieldValue::from(applied_so_far)),
            ],
            &format!(
                "Caption repair progress: {checked}/{total} checked ({applied_so_far} applied)."
            ),
        );
    };

    let eff_workers = if workers == 0 {
        CAPTION_WORKERS
    } else {
        workers
    };
    let prepared = prepare_captions(&entries);
    let applied = apply_prepared_captions(
        gp_client,
        db,
        &prepared,
        eff_workers,
        stop_event,
        CAPTION_SYNC_CHUNK,
        Some(&mut log_progress),
    )?;
    log_info(
        "commit.caption_format",
        Some("caption_repair_done"),
        &[
            ("applied", LogFieldValue::from(applied)),
            ("total", LogFieldValue::from(total)),
        ],
        &format!("Applied {applied} of {total} missing Google Photos caption(s)."),
    );
    Ok(applied)
}
