//! CLI handlers for `album shards` and `album split`.

use std::io::Write;
use std::path::Path;

use serde::Serialize;
use w2g_core::config_profiles::parse_csv_values;
use w2g_core::constants::ALBUM_SPLIT_THRESHOLD;
use w2g_core::shutdown::StopEvent;
use w2g_db::ReadOnlyDb;
use w2g_gphotos::collections::remove_items_from_album_by_dedup_keys;
use w2g_gphotos::rpc::client::{ALBUM_ITEM_LIMIT, GPhotosClient};
use w2g_sync::maint::album_split::{
    AlbumShardsInfo, MembershipReport, SplitAlbumsSummary, inspect_album_shards,
    repair_shard_membership, split_albums_pass,
};
use w2g_sync::maint::prune_shells::{PruneShellsSummary, prune_album_shells};

use crate::cli::{
    AlbumPruneShellsArgs, AlbumRemoveItemsArgs, AlbumRepairShardsArgs, AlbumShardsArgs,
    AlbumSplitArgs,
};
use crate::error::AppError;

#[derive(Serialize)]
struct AlbumShardsJson<'a> {
    ok: bool,
    db_path: String,
    split_threshold: usize,
    hard_limit: usize,
    count: usize,
    albums: &'a [AlbumShardsInfo],
}

#[derive(Serialize)]
struct AlbumSplitJson<'a> {
    ok: bool,
    db_path: String,
    #[serde(flatten)]
    summary: &'a SplitAlbumsSummary,
}

fn render_shards_text(albums: &[AlbumShardsInfo], out: &mut dyn Write) -> Result<(), AppError> {
    if albums.is_empty() {
        writeln!(out, "No matching albums.")?;
        return Ok(());
    }
    for info in albums {
        let han = info.han.as_deref().map_or_default(|h| format!(" ({h})"));
        let flag = if info.needs_split {
            " [NEEDS SPLIT]"
        } else {
            ""
        };
        let shard_desc = if info.shards.is_empty() {
            String::new()
        } else {
            let parts: Vec<String> = info
                .shards
                .iter()
                .map(|s| format!("{} [{}]", s.title, s.album_id))
                .collect();
            format!("  shards=[{}]", parts.join(", "))
        };
        writeln!(
            out,
            "{}{han}  primary={}  total={}{flag}{shard_desc}",
            info.album_name, info.primary_uploaded, info.total_uploaded
        )?;
        if let Some(ref years) = info.years
            && !years.is_empty()
        {
            let yparts: Vec<String> = years
                .iter()
                .map(|y| format!("{}:{}", y.year, y.count))
                .collect();
            writeln!(out, "  years: {}", yparts.join(", "))?;
        }
    }
    Ok(())
}

/// Inspect uploaded counts, per-year breakdowns, and overflow shards (`album shards`).
pub(crate) fn cmd_album_shards(
    db_path: &Path,
    args: &AlbumShardsArgs,
    out: &mut dyn Write,
) -> Result<i32, AppError> {
    let albums = if db_path.is_file() {
        let ro = ReadOnlyDb::open(db_path)?;
        inspect_album_shards(
            &ro,
            &args.album,
            args.min_uploaded,
            args.by_year,
            ALBUM_SPLIT_THRESHOLD,
        )?
    } else {
        let requested = parse_csv_values(&args.album);
        if !requested.is_empty() {
            return Err(AppError::Sync(w2g_sync::SyncError::InvalidInput(format!(
                "Unknown album(s): {}",
                requested.join(", ")
            ))));
        }
        Vec::new()
    };

    if let Some(format) = args.output.format() {
        format.write(
            out,
            &AlbumShardsJson {
                ok: true,
                db_path: db_path.display().to_string(),
                split_threshold: ALBUM_SPLIT_THRESHOLD,
                hard_limit: ALBUM_ITEM_LIMIT,
                count: albums.len(),
                albums: &albums,
            },
        )?;
    } else {
        render_shards_text(&albums, out)?;
    }
    Ok(0)
}

pub(crate) fn cmd_album_repair_shards(
    auth: &str,
    db_path: &Path,
    args: &AlbumRepairShardsArgs,
    stop: Option<&StopEvent>,
    out: &mut dyn Write,
) -> Result<i32, AppError> {
    #[derive(Serialize)]
    struct Report<'a> {
        ok: bool,
        album: &'a str,
        dry_run: bool,
        #[serde(flatten)]
        summary: &'a MembershipReport,
    }
    let client = GPhotosClient::new(auth, "", "", None)
        .map_err(w2g_sync::maint::MaintError::from_gphotos)?;
    let s = repair_shard_membership(&client, db_path, &args.album, args.apply, stop)?;
    let ok = s.unresolved == 0;
    if let Some(format) = args.output.format() {
        format.write(
            out,
            &Report {
                ok,
                album: &args.album,
                dry_run: !args.apply,
                summary: &s,
            },
        )?;
    } else {
        let mode = if args.apply { "Applied" } else { "Preview" };
        writeln!(
            out,
            "{mode} '{}': {} albums, {} additions, {} removals, {} duplicate photos, {} untracked memberships, {} unresolved photos.",
            args.album, s.albums, s.additions, s.removals, s.duplicates, s.untracked, s.unresolved
        )?;
    }
    Ok(i32::from(!ok))
}

fn render_split_text(sum: &SplitAlbumsSummary, out: &mut dyn Write) -> Result<(), AppError> {
    let mode = if sum.dry_run { "Dry-run" } else { "Split" };
    writeln!(
        out,
        "{mode}: evaluated={} planned={} split={} failed={} (threshold={}, rebalance={}).",
        sum.evaluated_albums,
        sum.planned_count,
        sum.split_count,
        sum.failed.len(),
        sum.threshold,
        sum.rebalance
    )?;
    for plan in &sum.plans {
        let shard_labels: Vec<String> = plan
            .new_shards
            .iter()
            .map(|s| format!("{} ({})", s.title, s.count))
            .collect();
        writeln!(
            out,
            "  {}: primary={} -> shards=[{}], new_primary={}",
            plan.album_name,
            plan.previous_primary_uploaded,
            shard_labels.join(", "),
            plan.new_primary_uploaded
        )?;
    }
    for (name, reason) in &sum.failed {
        writeln!(out, "  FAILED {name}: {reason}")?;
    }
    Ok(())
}

/// Preview or execute year-shard splits / rebalances (`album split`).
pub(crate) fn cmd_album_split(
    gp_auth_data: &str,
    db_path: &Path,
    args: &AlbumSplitArgs,
    stop_event: Option<&StopEvent>,
    out: &mut dyn Write,
) -> Result<i32, AppError> {
    let sum = split_albums_pass(
        gp_auth_data,
        db_path,
        &args.album,
        args.threshold,
        args.rebalance,
        args.rebuild,
        args.dry_run,
        stop_event,
    )?;
    if let Some(format) = args.output.format() {
        format.write(
            out,
            &AlbumSplitJson {
                ok: !sum.has_failures(),
                db_path: db_path.display().to_string(),
                summary: &sum,
            },
        )?;
    } else {
        render_split_text(&sum, out)?;
    }
    Ok(i32::from(sum.has_failures()))
}

#[derive(Serialize)]
struct AlbumPruneShellsJson<'a> {
    ok: bool,
    db_path: String,
    dry_run: bool,
    #[serde(flatten)]
    summary: &'a PruneShellsSummary,
}

fn render_prune_shells_text(
    sum: &PruneShellsSummary,
    dry_run: bool,
    out: &mut dyn Write,
) -> Result<(), AppError> {
    let mode = if dry_run { "Dry-run" } else { "Prune" };
    writeln!(
        out,
        "{mode}: scanned={} kept={} stale={} removed={} failed={}.",
        sum.scanned,
        sum.kept.len(),
        sum.stale.len(),
        sum.removed.len(),
        sum.failed.len()
    )?;
    for shell in &sum.stale {
        let action = if dry_run {
            "would remove"
        } else if sum.removed.contains(shell) {
            "removed"
        } else {
            "not removed"
        };
        let provenance = if shell.recorded {
            ""
        } else {
            " [unrecorded title]"
        };
        writeln!(
            out,
            "  {action}: {} -> {} ({}){provenance}",
            shell.album_name, shell.title, shell.album_id
        )?;
    }
    for failure in &sum.failed {
        writeln!(out, "  FAILED {failure}")?;
    }
    if dry_run && !sum.stale.is_empty() {
        writeln!(
            out,
            "Re-run with --apply to delete these albums (photos stay in your library)."
        )?;
    }
    Ok(())
}

#[derive(Serialize)]
struct AlbumRemoveItemsJson<'a> {
    ok: bool,
    db_path: String,
    album: String,
    album_id: String,
    dry_run: bool,
    requested: usize,
    matched: usize,
    removed: usize,
    /// Requested dedup keys not present in the album.
    missing: &'a [String],
    /// `(dedup_key, album_item_key)` pairs matched in the album.
    items: &'a [(String, String)],
}

/// Preview or remove specific photos from a Google Photos album (`album remove-items`).
/// Photos stay in the library; only album membership is removed.
pub(crate) fn cmd_album_remove_items(
    gp_auth_data: &str,
    db_path: &Path,
    args: &AlbumRemoveItemsArgs,
    stop_event: Option<&StopEvent>,
    out: &mut dyn Write,
) -> Result<i32, AppError> {
    let mut dedup_keys = parse_csv_values(&args.dedup_key);
    let mut seen: std::collections::HashSet<String> = std::collections::HashSet::new();
    dedup_keys.retain(|key| seen.insert(key.clone()));
    if dedup_keys.is_empty() {
        return Err(AppError::Maint(
            w2g_sync::maint::error::MaintError::InvalidInput(
                "At least one --dedup-key is required.".to_owned(),
            ),
        ));
    }
    let album_id = {
        let ro = ReadOnlyDb::open(db_path)?;
        ro.get_album_id(&args.album)?
            .filter(|id| !id.trim().is_empty())
            .ok_or_else(|| {
                AppError::Sync(w2g_sync::SyncError::InvalidInput(format!(
                    "Album '{}' has no Google Photos album id in state.sqlite3.",
                    args.album
                )))
            })?
    };
    let client = GPhotosClient::new(gp_auth_data, "", "", None)
        .map_err(|err| AppError::Maint(w2g_sync::maint::error::MaintError::from(err)))?;
    let dry_run = !args.apply;
    let report =
        remove_items_from_album_by_dedup_keys(&client, &album_id, &dedup_keys, dry_run, stop_event)
            .map_err(|err| AppError::Maint(w2g_sync::maint::error::MaintError::from(err)))?;
    let complete = report.missing.is_empty();
    if let Some(format) = args.output.format() {
        format.write(
            out,
            &AlbumRemoveItemsJson {
                ok: complete,
                db_path: db_path.display().to_string(),
                album: args.album.clone(),
                album_id,
                dry_run,
                requested: dedup_keys.len(),
                matched: report.matched.len(),
                removed: report.removed,
                missing: &report.missing,
                items: &report.matched,
            },
        )?;
    } else {
        let mode = if dry_run { "Dry-run" } else { "Remove" };
        writeln!(
            out,
            "{mode}: album='{}' requested={} matched={} removed={} missing={}.",
            args.album,
            dedup_keys.len(),
            report.matched.len(),
            report.removed,
            report.missing.len()
        )?;
        for (dedup_key, album_item_key) in &report.matched {
            writeln!(out, "  {dedup_key} -> {album_item_key}")?;
        }
        for dedup_key in &report.missing {
            writeln!(out, "  MISSING {dedup_key}")?;
        }
        if dry_run && !report.matched.is_empty() {
            writeln!(
                out,
                "Re-run with --apply to remove these items (photos stay in your library)."
            )?;
        }
    }
    Ok(i32::from(!complete))
}

/// Preview or delete superseded Google Photos album shells (`album prune-shells`).
pub(crate) fn cmd_album_prune_shells(
    gp_auth_data: &str,
    db_path: &Path,
    args: &AlbumPruneShellsArgs,
    stop_event: Option<&StopEvent>,
    out: &mut dyn Write,
) -> Result<i32, AppError> {
    let sum = prune_album_shells(gp_auth_data, db_path, &args.album, args.apply, stop_event)?;
    if let Some(format) = args.output.format() {
        format.write(
            out,
            &AlbumPruneShellsJson {
                ok: !sum.has_failures(),
                db_path: db_path.display().to_string(),
                dry_run: !args.apply,
                summary: &sum,
            },
        )?;
    } else {
        render_prune_shells_text(&sum, !args.apply, out)?;
    }
    Ok(i32::from(sum.has_failures()))
}
