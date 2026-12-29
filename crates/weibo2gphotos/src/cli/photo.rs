//! AI-Agent-friendly CLI handlers for `weibo2gphotos photo {list, show, preview, set-cover, trash, archive, unarchive, restore, requeue}`.

use std::io::{BufRead, Write};
use std::path::Path;

use serde::Serialize;
use w2g_core::config_profiles::parse_csv_values;
use w2g_core::models::PhotoStatus;
use w2g_core::net::sina_cdn::{CdnClient, CdnError, ThumbSize, is_safe_path_segment, sina_url};
use w2g_core::shutdown::StopEvent;
use w2g_db::{
    DbError, PhotoDetail, PhotoFilterParams, PhotoItem, PhotoSortOrder, ReadOnlyDb,
    RequeueStatusSummary, SyncDatabase,
};
use w2g_sync::SyncError;
use w2g_sync::maint::cover_picker::PickerState;
use w2g_sync::maint::photo_actions::{
    PhotoActionItemResult, PhotoActionKind, PhotoActionOutcome, PhotoActionSummary,
    PhotoTargetSpec, apply_photo_action_pass,
};

use crate::cli::{
    PhotoListArgs, PhotoPreviewArgs, PhotoRequeueArgs, PhotoSetCoverArgs, PhotoShowArgs,
    PhotoTargetArgs,
};
use crate::error::AppError;

#[derive(Serialize)]
struct PhotoListJson<'a> {
    ok: bool,
    db_path: String,
    total: i64,
    page: i64,
    per_page: i64,
    pages: i64,
    items: PhotoRows<'a>,
}

#[derive(Serialize)]
#[serde(untagged)]
enum PhotoRows<'a> {
    Full(&'a [PhotoItem]),
    Brief(Vec<BriefPhoto<'a>>),
}

#[derive(Serialize)]
struct BriefPhoto<'a> {
    uid: &'a str,
    pid: &'a str,
    status: &'a str,
}

#[derive(Serialize)]
struct PhotoShowJson<'a> {
    ok: bool,
    db_path: String,
    weibo_url: String,
    photo: &'a PhotoDetail,
}

#[derive(Serialize)]
struct PhotoSetCoverJson<'a> {
    ok: bool,
    db_path: String,
    uid: &'a str,
    pid: &'a str,
    album_name: &'a str,
    media_key: &'a str,
}

#[derive(Serialize)]
struct PhotoActionJson<'a> {
    ok: bool,
    db_path: String,
    #[serde(flatten)]
    summary: &'a PhotoActionSummary,
}

#[derive(Serialize)]
struct PhotoRequeueJson<'a> {
    ok: bool,
    dry_run: bool,
    db_path: String,
    #[serde(flatten)]
    summary: &'a RequeueStatusSummary,
}

pub(crate) use w2g_desktop::formatting::format_weibo_url;

fn invalid_input(msg: impl Into<String>) -> AppError {
    AppError::Sync(SyncError::InvalidInput(msg.into()))
}

fn parse_target_pair(raw: &str) -> Result<(String, String), AppError> {
    let trimmed = raw.trim();
    let Some((uid, pid)) = trimmed.split_once(':') else {
        return Err(invalid_input(format!(
            "Invalid --target '{trimmed}'; expected UID:PID"
        )));
    };
    let u = uid.trim();
    let p = pid.trim();
    if u.is_empty() || p.is_empty() || p.contains(':') {
        return Err(invalid_input(format!(
            "Invalid --target '{trimmed}'; expected non-empty UID:PID"
        )));
    }
    Ok((u.to_owned(), p.to_owned()))
}

/// Parse `--target`, `--pid`, `--post-id`, `--uid`, and optional `--stdin` lines into [`PhotoTargetSpec`].
pub(crate) fn parse_photo_target_spec(
    args: &PhotoTargetArgs,
    stdin_reader: Option<&mut dyn BufRead>,
) -> Result<PhotoTargetSpec, AppError> {
    let mut targets = Vec::new();
    for raw in parse_csv_values(&args.target) {
        targets.push(parse_target_pair(&raw)?);
    }
    let mut pids = parse_csv_values(&args.pid);
    let post_ids = parse_csv_values(&args.post_id);

    if args.stdin
        && let Some(reader) = stdin_reader
    {
        for line_res in reader.lines() {
            let line = line_res?;
            let trimmed = line.trim();
            if trimmed.is_empty() || trimmed.starts_with('#') {
                continue;
            }
            if trimmed.contains(':') {
                targets.push(parse_target_pair(trimmed)?);
            } else {
                pids.push(trimmed.to_owned());
            }
        }
    }

    let spec = PhotoTargetSpec {
        targets,
        pids,
        post_ids,
        uid_filter: args
            .uid
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(ToOwned::to_owned),
    };
    if spec.is_empty() {
        return Err(invalid_input(
            "At least one --pid, --target, --post-id, or --stdin entry is required.",
        ));
    }
    Ok(spec)
}

/// List or search indexed photos in `state.sqlite3` (`weibo2gphotos photo list`).
pub(crate) fn cmd_photo_list(
    db_path: &Path,
    args: &PhotoListArgs,
    out: &mut dyn Write,
) -> Result<i32, AppError> {
    let db = ReadOnlyDb::open(db_path)?;
    let order: PhotoSortOrder = args.order.into();
    let filter = PhotoFilterParams {
        album: args.album.as_deref(),
        uid: args.uid.as_deref(),
        status: args.status.as_deref(),
        q: args.q.as_deref(),
        order,
        page: args.page.max(1),
        per_page: args.per_page,
    };
    let page = match args
        .post_id
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        Some(post_id) => db.query_photos_by_post(&filter, post_id)?,
        None => db.query_photos(&filter)?,
    };

    if let Some(format) = args.output.format() {
        format.write(
            out,
            &PhotoListJson {
                ok: true,
                db_path: db_path.display().to_string(),
                total: page.total,
                page: page.page,
                per_page: page.per_page,
                pages: page.pages,
                items: if args.brief {
                    PhotoRows::Brief(
                        page.items
                            .iter()
                            .map(|item| BriefPhoto {
                                uid: &item.uid,
                                pid: &item.pid,
                                status: &item.status,
                            })
                            .collect(),
                    )
                } else {
                    PhotoRows::Full(&page.items)
                },
            },
        )?;
    } else {
        writeln!(
            out,
            "Photos: total={} page={}/{} (showing {})",
            page.total,
            page.page,
            page.pages,
            page.items.len()
        )?;
        for item in &page.items {
            if args.brief {
                writeln!(out, "  {}:{}  [{}]", item.uid, item.pid, item.status)?;
                continue;
            }
            let alb = item.album_name.as_deref().unwrap_or("-");
            let note = item
                .last_error
                .as_deref()
                .map_or_else(String::new, |n| format!("  note={n}"));
            writeln!(
                out,
                "  {}:{}  [{}]  album={}  post={}  score={:.1}{note}",
                item.uid, item.pid, item.status, alb, item.post_id, item.photo_score
            )?;
        }
    }
    Ok(0)
}

/// Resolve the owning UID of `pid`, honoring an explicit `--uid` and rejecting ambiguity.
fn resolve_photo_uid(
    db: &ReadOnlyDb,
    pid: &str,
    explicit_uid: Option<&str>,
) -> Result<String, AppError> {
    if let Some(uid) = explicit_uid.map(str::trim).filter(|s| !s.is_empty()) {
        return Ok(uid.to_owned());
    }
    let uids = db.query_photo_uids_by_pid(pid)?;
    match uids.as_slice() {
        [] => Err(AppError::Db(DbError::NotFound(format!(
            "Photo PID not found: {pid}"
        )))),
        [only] => Ok(only.clone()),
        many => Err(invalid_input(format!(
            "Photo PID '{pid}' matches multiple UIDs ({}); pass --uid to disambiguate.",
            many.join(", ")
        ))),
    }
}

/// Save a CDN-sized preview to a new file, leaving the DB and Google Photos unchanged.
pub(crate) fn cmd_photo_preview(
    db_path: &Path,
    args: &PhotoPreviewArgs,
    out: &mut dyn Write,
) -> Result<i32, AppError> {
    photo_preview_with(db_path, args, out, |url| {
        CdnClient::try_new()?.fetch_bytes(url)
    })
}

fn photo_preview_with(
    db_path: &Path,
    args: &PhotoPreviewArgs,
    out: &mut dyn Write,
    fetch: impl FnOnce(&str) -> Result<Vec<u8>, CdnError>,
) -> Result<i32, AppError> {
    let pid = args.photo.pid.trim();
    if !is_safe_path_segment(pid) {
        return Err(invalid_input("--pid must be a single Weibo photo ID."));
    }
    if args.file.file_name().is_none() || args.file.try_exists()? {
        return Err(invalid_input(
            "--file must name a new file; previews never overwrite.",
        ));
    }
    let db = ReadOnlyDb::open(db_path)?;
    let uid = resolve_photo_uid(&db, pid, args.photo.uid.as_deref())?;
    let detail = db.query_photo_detail(&uid, pid)?.ok_or_else(|| {
        DbError::NotFound(format!("Photo {uid}:{pid} not found in state database."))
    })?;
    drop(db);
    let ext = detail.item.ext.trim_start_matches('.').to_ascii_lowercase();
    let suffix = match ext.as_str() {
        "png" => ".png",
        "webp" => ".webp",
        "gif" => ".gif",
        "jpeg" => ".jpeg",
        _ => ".jpg",
    };
    let url = sina_url(pid, suffix, ThumbSize::Preview.dir());
    let parent = args
        .file
        .parent()
        .filter(|path| !path.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    let mut temp = tempfile::NamedTempFile::new_in(parent)?;
    let bytes = fetch(&url)?;
    temp.write_all(&bytes)?;
    temp.persist_noclobber(&args.file)
        .map_err(|error| error.error)?;
    if let Some(format) = args.photo.output.format() {
        format.write(
            out,
            &serde_json::json!({
                "ok": true, "uid": uid, "pid": pid, "file": args.file, "size_bytes": bytes.len()
            }),
        )?;
    } else {
        writeln!(
            out,
            "Saved preview to {} ({} bytes)",
            args.file.display(),
            bytes.len()
        )?;
    }
    Ok(0)
}

/// Inspect full stored metadata for one photo (`weibo2gphotos photo show`).
pub(crate) fn cmd_photo_show(
    db_path: &Path,
    args: &PhotoShowArgs,
    out: &mut dyn Write,
) -> Result<i32, AppError> {
    let pid = args.pid.trim();
    if pid.is_empty() {
        return Err(invalid_input("--pid must not be empty."));
    }
    let db = ReadOnlyDb::open(db_path)?;
    let uid = resolve_photo_uid(&db, pid, args.uid.as_deref())?;

    let Some(detail) = db.query_photo_detail(&uid, pid)? else {
        return Err(AppError::Db(DbError::NotFound(format!(
            "Photo {uid}:{pid} not found in state database."
        ))));
    };
    let weibo_url = format_weibo_url(&detail);

    if let Some(format) = args.output.format() {
        format.write(
            out,
            &PhotoShowJson {
                ok: true,
                db_path: db_path.display().to_string(),
                weibo_url,
                photo: &detail,
            },
        )?;
    } else {
        writeln!(out, "UID: {}", detail.item.uid)?;
        writeln!(out, "PID: {}", detail.item.pid)?;
        writeln!(out, "Status: {}", detail.item.status)?;
        writeln!(
            out,
            "Album: {}",
            detail.item.album_name.as_deref().unwrap_or("-")
        )?;
        writeln!(out, "Post ID: {}", detail.item.post_id)?;
        writeln!(out, "Weibo URL: {weibo_url}")?;
        writeln!(
            out,
            "Dedup key: {}",
            detail.dedup_key.as_deref().unwrap_or("-")
        )?;
        writeln!(
            out,
            "Note/Error: {}",
            detail.item.last_error.as_deref().unwrap_or("-")
        )?;
    }
    Ok(0)
}

/// Set one uploaded photo as its album's cover in `state.sqlite3` (`photo set-cover`).
///
/// Mirrors the Desktop Studio `Photo Loupe` action: resolve `(uid, pid)` in `state.sqlite3`, route
/// the title to the main album or its year shard, then store the media key. Run `set-covers`
/// afterwards to apply the cover to Google Photos.
pub(crate) fn cmd_photo_set_cover(
    db_path: &Path,
    args: &PhotoSetCoverArgs,
    out: &mut dyn Write,
) -> Result<i32, AppError> {
    let pid = args.pid.trim();
    if pid.is_empty() {
        return Err(invalid_input("--pid must not be empty."));
    }
    let db = ReadOnlyDb::open(db_path)?;
    let uid = resolve_photo_uid(&db, pid, args.uid.as_deref())?;
    drop(db);
    let (target, _) =
        PickerState::new(db_path.to_path_buf()).pick_cover_target_blocking(&uid, pid)?;
    let album_name = target.title;
    let media_key = target.record.media_key;
    if let Some(format) = args.output.format() {
        format.write(
            out,
            &PhotoSetCoverJson {
                ok: true,
                db_path: db_path.display().to_string(),
                uid: &uid,
                pid,
                album_name: &album_name,
                media_key: &media_key,
            },
        )?;
    } else {
        writeln!(
            out,
            "Set cover for '{album_name}' -> {media_key} ({uid}:{pid})"
        )?;
    }
    Ok(0)
}

fn format_item_target(item: &PhotoActionItemResult) -> String {
    match (&item.uid, &item.pid, &item.post_id) {
        (Some(u), Some(p), _) => format!("{u}:{p}"),
        (None, Some(p), _) => p.clone(),
        (_, None, Some(post)) => format!("post:{post}"),
        (Some(u), None, None) => u.clone(),
        (None, None, None) => "<unknown>".to_owned(),
    }
}

fn render_action_text(summary: &PhotoActionSummary, out: &mut dyn Write) -> Result<(), AppError> {
    let prefix = if summary.dry_run { "[dry-run] " } else { "" };
    writeln!(
        out,
        "{prefix}Photo {}: requested={} eligible={} applied={} skipped={} failed={}",
        summary.action.as_str(),
        summary.requested,
        summary.eligible,
        summary.applied,
        summary.skipped,
        summary.failed
    )?;
    let unrecorded = summary.acknowledged_unrecorded();
    if unrecorded != 0 {
        writeln!(
            out,
            "Google Photos acknowledged the batch, but the local checkpoint failed. Individual remote changes are unconfirmed. Selected entries in this batch: {unrecorded}. Check Google Photos and the local library before retrying."
        )?;
    }
    for item in &summary.items {
        let outcome = match item.outcome {
            PhotoActionOutcome::Applied => "applied",
            PhotoActionOutcome::AcknowledgedUnrecorded => "acknowledged_unrecorded",
            PhotoActionOutcome::DryRunEligible => "eligible",
            PhotoActionOutcome::Skipped => "skipped",
            PhotoActionOutcome::Failed => "failed",
        };
        let reason = item
            .reason
            .as_deref()
            .map_or_else(String::new, |r| format!(" ({r})"));
        writeln!(out, "  [{outcome}] {}{reason}", format_item_target(item))?;
    }
    Ok(())
}

/// Resolved target and auth inputs for one photo action invocation.
#[derive(Clone, Copy)]
pub(crate) struct PhotoActionParams<'a> {
    pub(crate) gp_auth_data: &'a str,
    pub(crate) db_path: &'a Path,
    pub(crate) action: PhotoActionKind,
    pub(crate) args: &'a PhotoTargetArgs,
    pub(crate) note: Option<&'a str>,
    pub(crate) stop_event: Option<&'a StopEvent>,
}

/// Execute `photo {trash, archive, unarchive, restore}` using an explicit optional stdin reader.
pub(crate) fn cmd_photo_action_with_reader(
    params: PhotoActionParams<'_>,
    stdin_reader: Option<&mut dyn BufRead>,
    out: &mut dyn Write,
) -> Result<i32, AppError> {
    let PhotoActionParams {
        gp_auth_data,
        db_path,
        action,
        args,
        note,
        stop_event,
    } = params;
    let spec = parse_photo_target_spec(args, stdin_reader)?;
    let summary = apply_photo_action_pass(
        gp_auth_data,
        db_path,
        None,
        action,
        &spec,
        note,
        args.dry_run,
        stop_event,
    )?;

    let ok = summary.is_successful();
    if let Some(format) = args.output.format() {
        format.write(
            out,
            &PhotoActionJson {
                ok,
                db_path: db_path.display().to_string(),
                summary: &summary,
            },
        )?;
    } else {
        render_action_text(&summary, out)?;
    }
    Ok(i32::from(!ok))
}

/// Reset rejected or failed photos of one status back to `pending` (`weibo2gphotos photo requeue`).
pub(crate) fn cmd_photo_requeue(
    db_path: &Path,
    args: &PhotoRequeueArgs,
    out: &mut dyn Write,
) -> Result<i32, AppError> {
    let status = args
        .status
        .trim()
        .to_ascii_lowercase()
        .parse::<PhotoStatus>()
        .map_err(|e| invalid_input(e.to_string()))?;
    if !db_path.is_file() {
        return Err(AppError::Db(DbError::NotFound(
            db_path.display().to_string(),
        )));
    }
    let db = SyncDatabase::open_existing(db_path)?;
    let summary = db.photos.requeue_photos_by_status(
        status,
        args.album.as_deref(),
        args.uid.as_deref(),
        args.dry_run,
    )?;
    if let Some(format) = args.output.format() {
        format.write(
            out,
            &PhotoRequeueJson {
                ok: true,
                dry_run: args.dry_run,
                db_path: db_path.display().to_string(),
                summary: &summary,
            },
        )?;
    } else if args.dry_run {
        writeln!(
            out,
            "Dry run: {} {} photo(s) across {} UID(s) would be requeued to pending.",
            summary.matched,
            summary.status.as_str(),
            summary.affected_uids,
        )?;
    } else {
        writeln!(
            out,
            "Requeued {} of {} {} photo(s) to pending across {} UID(s) and {} post(s).",
            summary.requeued,
            summary.matched,
            summary.status.as_str(),
            summary.affected_uids,
            summary.affected_posts,
        )?;
    }
    Ok(0)
}

#[cfg(test)]
mod tests {
    use std::io::Cursor;

    use super::*;

    fn empty_target_args() -> PhotoTargetArgs {
        PhotoTargetArgs {
            pid: Vec::new(),
            target: Vec::new(),
            post_id: Vec::new(),
            uid: None,
            stdin: false,
            dry_run: true,
            output: crate::cli::OutputArgs {
                json: true,
                toon: false,
            },
        }
    }

    #[test]
    fn parse_photo_target_spec_reads_stdin_lines_and_validates_targets() {
        let mut args = empty_target_args();
        args.stdin = true;
        args.pid = vec!["p1,p2".to_owned()];
        let mut input = Cursor::new("# comment\n\n p3 \n u9:p4 \n");
        let spec = parse_photo_target_spec(&args, Some(&mut input)).unwrap();
        assert_eq!(
            spec.pids,
            vec!["p1".to_owned(), "p2".to_owned(), "p3".to_owned()]
        );
        assert_eq!(spec.targets, vec![("u9".to_owned(), "p4".to_owned())]);

        let mut bad = empty_target_args();
        bad.target = vec!["missing_colon".to_owned()];
        assert!(parse_photo_target_spec(&bad, None).is_err());

        let mut bad_stdin = empty_target_args();
        bad_stdin.stdin = true;
        let mut bad_input = Cursor::new("u1:p1:extra\n");
        assert!(parse_photo_target_spec(&bad_stdin, Some(&mut bad_input)).is_err());

        assert!(parse_photo_target_spec(&empty_target_args(), None).is_err());
    }
}

#[cfg(test)]
mod preview_tests {
    use super::*;
    use clap::Parser;
    use w2g_core::config_profiles::AlbumEntry;
    use w2g_db::records::{PhotoRecord, PostRecord};

    #[test]
    fn preview_uses_cdn_size_and_never_overwrites_output() {
        let temp = tempfile::tempdir().unwrap();
        let db_path = temp.path().join("state.sqlite3");
        let image_path = temp.path().join("preview.jpg");
        let db = SyncDatabase::open(&db_path).unwrap();
        db.albums
            .upsert_album_entry(None, AlbumEntry::new("Preview", vec!["100".to_owned()]))
            .unwrap();
        let photo = PhotoRecord::new("fixture_pid", "fixture_post", PhotoStatus::Uploaded);
        db.photos
            .record_batch_sync(
                "100",
                1,
                &["fixture_post"],
                &[photo],
                Some("Preview"),
                &[PostRecord::new("fixture_post")],
            )
            .unwrap();
        drop(db);

        let cli = crate::cli::Cli::try_parse_from([
            "weibo2gphotos",
            "photo",
            "preview",
            "--pid",
            "fixture_pid",
            "--file",
            image_path.to_str().unwrap(),
            "--json",
        ])
        .unwrap();
        let Some(crate::cli::Commands::Photo(crate::cli::PhotoCmdArgs {
            action: crate::cli::PhotoSubcommand::Preview(args),
        })) = cli.command
        else {
            panic!("expected photo preview");
        };
        let mut out = Vec::new();
        let result = photo_preview_with(&db_path, &args, &mut out, |url| {
            assert!(url.contains("/mw1024/fixture_pid."));
            Ok(b"mock-cdn-bytes".to_vec())
        });
        assert_eq!(result.unwrap(), 0);
        assert_eq!(std::fs::read(&image_path).unwrap(), b"mock-cdn-bytes");

        let denied = photo_preview_with(&db_path, &args, &mut Vec::new(), |_| {
            panic!("existing file should be rejected before CDN fetch");
        });
        assert!(denied.is_err());
        assert_eq!(std::fs::read(&image_path).unwrap(), b"mock-cdn-bytes");
    }
}
