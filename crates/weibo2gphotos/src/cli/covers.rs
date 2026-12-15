//! Thin CLI wrappers around headless [`w2g_sync::maint`] album cover and sort-order services.

use std::collections::HashSet;
use std::path::Path;

use serde::Serialize;
use w2g_core::shutdown::StopEvent;
use w2g_sync::maint::set_covers::{CoverPlanItem, set_covers_with_stop_and_progress};
use w2g_sync::maint::set_sort_order::set_sort_order_with_stop;

use crate::cli::dispatch::CliIo;
use crate::error::AppError;

#[derive(Serialize)]
struct CoverPlanItemJson<'a> {
    album_name: &'a str,
    album_id: &'a str,
    media_key: &'a str,
    pid: &'a str,
    filename: &'a str,
    taken_at: &'a str,
    photo_score: f64,
    dedup_key: Option<&'a str>,
}

impl<'a> From<&'a CoverPlanItem> for CoverPlanItemJson<'a> {
    fn from(item: &'a CoverPlanItem) -> Self {
        Self {
            album_name: &item.album_name,
            album_id: &item.album_id,
            media_key: &item.media_key,
            pid: &item.pid,
            filename: &item.filename,
            taken_at: &item.taken_at,
            photo_score: item.photo_score,
            dedup_key: item.dedup_key.as_deref(),
        }
    }
}

#[derive(Serialize)]
struct SetCoversJson<'a> {
    ok: bool,
    dry_run: bool,
    no_matching_albums: bool,
    planned: Vec<CoverPlanItemJson<'a>>,
    applied: Vec<CoverPlanItemJson<'a>>,
    skipped: Vec<CoverPlanItemJson<'a>>,
    unresolved: &'a [String],
    failed: &'a [String],
}

#[derive(Serialize)]
struct SortOrderTargetJson<'a> {
    album_name: &'a str,
    album_id: &'a str,
}

#[derive(Serialize)]
struct SetSortOrderJson<'a> {
    ok: bool,
    dry_run: bool,
    targets: Vec<SortOrderTargetJson<'a>>,
    updated: &'a [String],
    missing_album_ids: &'a [String],
    failed: &'a [String],
}

/// Auth, paths, filters, and flags for one `set-covers` invocation.
#[derive(Clone, Copy)]
pub(crate) struct SetCoversParams<'a> {
    pub(crate) gp_auth_data: &'a str,
    pub(crate) db_path: &'a Path,
    pub(crate) album_filters: &'a [String],
    pub(crate) dry_run: bool,
    pub(crate) force: bool,
    pub(crate) as_json: bool,
    pub(crate) stop_event: Option<&'a StopEvent>,
}

/// Apply chosen covers from `state.sqlite3` to Google Photos albums (`set-covers`).
pub(crate) fn cmd_set_covers(
    params: SetCoversParams<'_>,
    io: &mut CliIo<'_>,
) -> Result<i32, AppError> {
    let SetCoversParams {
        gp_auth_data,
        db_path,
        album_filters,
        dry_run,
        force,
        as_json,
        stop_event,
    } = params;
    let summary = set_covers_with_stop_and_progress(
        gp_auth_data,
        db_path,
        album_filters,
        dry_run,
        stop_event,
        force,
        None,
    )?;
    if as_json {
        let payload = SetCoversJson {
            ok: !summary.has_failures(),
            dry_run,
            no_matching_albums: summary.no_matching_albums,
            planned: summary
                .planned
                .iter()
                .map(CoverPlanItemJson::from)
                .collect(),
            applied: summary
                .applied
                .iter()
                .map(CoverPlanItemJson::from)
                .collect(),
            skipped: summary
                .skipped
                .iter()
                .map(CoverPlanItemJson::from)
                .collect(),
            unresolved: &summary.unresolved,
            failed: &summary.failed,
        };
        io.write_json(&payload)?;
        return Ok(i32::from(summary.has_failures()));
    }
    if summary.no_matching_albums {
        writeln!(
            io.err,
            "Error: no selected album has a cover pick in {}.",
            db_path.display()
        )?;
        return Ok(1);
    }
    for msg in &summary.unresolved {
        writeln!(io.err, "{msg}")?;
    }
    if dry_run {
        let skipped_keys: HashSet<(&str, &str, &str)> = summary
            .skipped
            .iter()
            .map(|item| {
                (
                    item.album_name.as_str(),
                    item.album_id.as_str(),
                    item.pid.as_str(),
                )
            })
            .collect();
        for item in &summary.planned {
            let key = (
                item.album_name.as_str(),
                item.album_id.as_str(),
                item.pid.as_str(),
            );
            if skipped_keys.contains(&key) {
                continue;
            }
            writeln!(
                io.out,
                "[dry-run] {} -> {} ({}, score {:.2})",
                item.album_name, item.filename, item.pid, item.photo_score
            )?;
        }
        if !summary.skipped.is_empty() {
            writeln!(
                io.out,
                "[dry-run] Skipped {} already-applied cover(s).",
                summary.skipped.len()
            )?;
        }
    } else {
        for item in &summary.applied {
            writeln!(
                io.out,
                "Set cover for '{}' -> {}",
                item.album_name, item.filename
            )?;
        }
        if !summary.skipped.is_empty() {
            writeln!(
                io.out,
                "Skipped {} already-applied cover(s).",
                summary.skipped.len()
            )?;
        }
        for album_name in &summary.failed {
            writeln!(io.err, "Failed to set cover for '{album_name}'")?;
        }
    }
    Ok(i32::from(summary.has_failures()))
}

/// Set Google Photos albums to `"Newest first"` order (`set-sort-order`).
pub(crate) fn cmd_set_sort_order(
    gp_auth_data: &str,
    db_path: &Path,
    album_filters: &[String],
    dry_run: bool,
    as_json: bool,
    io: &mut CliIo<'_>,
    stop_event: Option<&StopEvent>,
) -> Result<i32, AppError> {
    let summary =
        set_sort_order_with_stop(gp_auth_data, db_path, album_filters, dry_run, stop_event)?;
    if as_json {
        let targets = summary
            .targets
            .iter()
            .map(|(album_name, album_id)| SortOrderTargetJson {
                album_name,
                album_id,
            })
            .collect();
        let payload = SetSortOrderJson {
            ok: !summary.has_failures(),
            dry_run,
            targets,
            updated: &summary.updated,
            missing_album_ids: &summary.missing_album_ids,
            failed: &summary.failed,
        };
        io.write_json(&payload)?;
        return Ok(i32::from(summary.has_failures()));
    }
    for name in &summary.missing_album_ids {
        writeln!(
            io.err,
            "Error: no Google Photos album id is known for '{name}'."
        )?;
    }
    if dry_run {
        for (name, id) in &summary.targets {
            writeln!(
                io.out,
                "[dry-run] Would set 'Newest first' for '{name}' ({id})"
            )?;
        }
        return Ok(i32::from(summary.has_failures()));
    }
    if summary.targets.is_empty() {
        writeln!(io.out, "No albums require sort order update.")?;
        return Ok(i32::from(summary.has_failures()));
    }
    for name in &summary.updated {
        writeln!(io.out, "Marked '{name}' as Newest first.")?;
    }
    for name in &summary.failed {
        writeln!(io.err, "Failed to set sort order for '{name}'.")?;
    }
    Ok(i32::from(summary.has_failures()))
}
