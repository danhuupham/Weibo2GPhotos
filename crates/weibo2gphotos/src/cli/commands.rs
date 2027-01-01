//! Subcommand handlers outside core sync/DB maintenance (lookups, covers, albums).

use std::io::Write;
use std::path::Path;

use serde::Serialize;
use w2g_core::config::{AlbumUidMap, load_config_doc};
use w2g_core::config_profiles::{AlbumEntry, validate_config_doc};
use w2g_core::datetime::format_album_shard_title;
use w2g_core::text::vietnamese_fold;
use w2g_db::{ReadOnlyDb, SyncDatabase};
use w2g_gphotos::collections::reconcile_album_titles;
use w2g_gphotos::rpc::client::GPhotosClient;
use w2g_weibo::client::WeiboClient;

use crate::cli::OutputFormat;
pub(crate) use crate::cli::covers::{SetCoversParams, cmd_set_covers, cmd_set_sort_order};
use crate::cli::dispatch::CliIo;
use crate::cli::weibo::{
    FindUidCliOptions, WeiboFollowCliOptions, has_empty_find_uid_input, render_find_uid_init_error,
    render_weibo_follow_init_error, run_find_uid_cli, run_weibo_follow_cli,
    write_empty_find_uid_input,
};
use crate::error::AppError;
use w2g_desktop::app_ops::{
    sync_search_trash_after_album_remove, sync_search_trash_after_album_rename,
    warn_config_sync_failed,
};
use w2g_desktop::services::sino_vietnamese::{
    HanMode, format_han_result, format_reverse_result, han_to_sino_vietnamese,
    sino_vietnamese_to_han,
};
use w2g_platform::lock::{ProcessLock, acquire_config_lock, acquire_run_lock_for_db};

#[derive(Serialize)]
struct AlbumListJson<'a> {
    ok: bool,
    db_path: String,
    total: usize,
    count: usize,
    offset: usize,
    next_offset: Option<usize>,
    albums: &'a [AlbumEntry],
}

#[derive(Serialize)]
struct AlbumSetJson<'a> {
    ok: bool,
    db_path: String,
    album: &'a AlbumEntry,
    count: usize,
    remote_rename: RemoteRenameJson,
}

/// Outcome of remote title reconciliation after an `album set` save (always reported
/// so agents see whether Google Photos titles were attempted, skipped, or failed).
#[derive(Serialize, Default)]
struct RemoteRenameJson {
    attempted: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    skipped_reason: Option<String>,
    renamed: Vec<String>,
    already_matching: usize,
    failed: Vec<(String, String)>,
}

impl RemoteRenameJson {
    fn skipped(reason: &str) -> Self {
        Self {
            skipped_reason: Some(reason.to_owned()),
            ..Self::default()
        }
    }
}

/// Reconcile remote Google Photos titles (primary + shards) with the saved album name.
/// Runs after the DB commit, mirroring the `[search_trash]` sync pattern; re-running
/// `album set` re-attempts any titles left mismatched by a partial failure.
fn reconcile_remote_titles(
    gp_auth_data: Option<&str>,
    db: &SyncDatabase,
    saved_name: &str,
) -> RemoteRenameJson {
    let Some(auth) = gp_auth_data.filter(|value| !value.trim().is_empty()) else {
        return RemoteRenameJson::skipped("gp_auth_unavailable");
    };
    let mut expected: Vec<(String, String)> = Vec::new();
    if let Ok(Some(primary_id)) = db.albums.get_album_id(saved_name)
        && !primary_id.trim().is_empty()
    {
        expected.push((primary_id, saved_name.to_owned()));
    }
    if let Ok(shards) = db.albums.get_album_shards(saved_name) {
        for shard in &shards {
            if !shard.album_id.trim().is_empty() {
                expected.push((
                    shard.album_id.clone(),
                    format_album_shard_title(saved_name, shard.start_year, shard.end_year),
                ));
            }
        }
    }
    if expected.is_empty() {
        return RemoteRenameJson::skipped("no_remote_collections");
    }
    let client = match GPhotosClient::new(auth, "", "", None) {
        Ok(client) => client,
        Err(err) => {
            return RemoteRenameJson {
                attempted: true,
                failed: vec![(String::new(), format!("gp_client_init_failed: {err}"))],
                ..RemoteRenameJson::default()
            };
        }
    };
    match reconcile_album_titles(&client, &expected, None) {
        Ok(report) => RemoteRenameJson {
            attempted: true,
            skipped_reason: None,
            renamed: report.renamed,
            already_matching: report.already_matching,
            failed: report.failed,
        },
        Err(err) => RemoteRenameJson {
            attempted: true,
            failed: vec![(String::new(), err.to_string())],
            ..RemoteRenameJson::default()
        },
    }
}

#[derive(Serialize)]
struct AlbumRemoveJson<'a> {
    ok: bool,
    removed: bool,
    name: &'a str,
    db_path: String,
    count: usize,
}

/// Load configured albums for `Settings` construction from `state.sqlite3` when present.
pub(crate) fn load_configured_albums_for_settings(
    db_path: &Path,
) -> Result<Vec<AlbumEntry>, AppError> {
    if db_path.try_exists()? {
        return Ok(ReadOnlyDb::open(db_path)?.list_configured_albums()?);
    }
    Ok(Vec::new())
}

fn load_uid_to_album_strict(db_path: &Path) -> Result<AlbumUidMap, AppError> {
    if !db_path.is_file() {
        return Ok(AlbumUidMap::new());
    }
    Ok(ReadOnlyDb::open(db_path)?.uid_to_album_map()?)
}

fn load_uid_to_album_best_effort(db_path: &Path) -> AlbumUidMap {
    if db_path.is_file()
        && let Ok(ro) = ReadOnlyDb::open(db_path)
        && let Ok(map) = ro.uid_to_album_map()
    {
        return map;
    }
    AlbumUidMap::new()
}

/// Refuse an album DB write when an existing config.toml cannot be read or validated.
pub(super) fn preload_config_for_album_write(config_path: &Path) -> Result<(), AppError> {
    if !config_path.exists() {
        return Ok(());
    }
    let doc = load_config_doc(config_path)?;
    validate_config_doc(&doc)?;
    Ok(())
}

/// Look up Weibo accounts by Chinese name/pinyin or UID (`find-uid`).
#[must_use]
pub(crate) fn cmd_find_uid(
    app_home: &Path,
    db_path: &Path,
    mut opts: FindUidCliOptions,
    io: &mut CliIo<'_>,
) -> i32 {
    opts.limit = opts.limit.max(1);
    opts.post_limit = opts
        .post_limit
        .clamp(1, w2g_weibo::find_uid::MAX_POST_SEARCH_LIMIT);
    if has_empty_find_uid_input(&opts) {
        return write_empty_find_uid_input(opts.format, io.out, io.err);
    }

    let album_map = load_uid_to_album_best_effort(db_path);
    let client = match WeiboClient::builder().app_home(app_home).build() {
        Ok(c) => c,
        Err(err) => {
            return render_find_uid_init_error(&opts, &err, io.out, io.err);
        }
    };
    run_find_uid_cli(&client, &opts, &album_map, io.out, io.err, &mut |d| {
        std::thread::sleep(d);
    })
}

/// Check or follow configured Weibo UIDs (`weibo-follow`).
pub(crate) fn cmd_weibo_follow(
    app_home: &Path,
    db_path: &Path,
    opts: &WeiboFollowCliOptions,
    io: &mut CliIo<'_>,
) -> Result<i32, AppError> {
    let album_map = load_uid_to_album_strict(db_path)?;
    let client = match WeiboClient::builder()
        .app_home(app_home)
        .require_personal_cookie()
        .build()
    {
        Ok(c) => c,
        Err(err) => {
            return Ok(render_weibo_follow_init_error(
                opts, &album_map, &err, io.out, io.err,
            ));
        }
    };
    let code = run_weibo_follow_cli(&client, opts, &album_map, io.out, io.err, &mut |d| {
        std::thread::sleep(d);
    });
    Ok(code)
}

/// Convert Chinese characters to Sino-Vietnamese or reverse-lookup Han characters (`sino-vietnamese`).
pub(crate) fn cmd_sino_vietnamese(
    text: &str,
    reverse: bool,
    han_mode: HanMode,
    format: Option<OutputFormat>,
    out: &mut dyn Write,
) -> Result<i32, AppError> {
    if reverse {
        let res = sino_vietnamese_to_han(text, han_mode)?;
        if let Some(format) = format {
            format.write(out, &res)?;
        } else {
            writeln!(out, "{}", format_reverse_result(&res))?;
        }
    } else {
        let res = han_to_sino_vietnamese(text)?;
        if let Some(format) = format {
            format.write(out, &res)?;
        } else {
            writeln!(out, "{}", format_han_result(&res))?;
        }
    }
    Ok(0)
}

/// List configured albums in `state.sqlite3` (`album list`).
pub(crate) fn cmd_album_list(
    db_path: &Path,
    format: Option<OutputFormat>,
    filter: Option<&str>,
    limit: Option<usize>,
    offset: usize,
    out: &mut dyn Write,
) -> Result<i32, AppError> {
    let needle = filter.map(vietnamese_fold);
    let albums = load_configured_albums_for_settings(db_path)?;
    let albums: Vec<AlbumEntry> = albums
        .into_iter()
        .filter(|album| {
            needle.as_deref().is_none_or(|f| {
                let matches = |value: &str| vietnamese_fold(value).contains(f);
                matches(&album.name)
                    || album.han.as_deref().is_some_and(matches)
                    || album.uids.iter().any(|uid| matches(uid))
            })
        })
        .collect();
    let total = albums.len();
    // Filtering preserves the database's stable sort (Vietnamese sort key,
    // then original album_num order). Page only after computing the matched total.
    let start = offset.min(total);
    let count = limit.unwrap_or(total - start).min(total - start);
    let end = start + count;
    let albums = &albums[start..end];
    // A zero-size request is a count-only query, not a continuation.
    let next_offset = (count > 0 && end < total).then_some(end);
    if let Some(format) = format {
        let payload = AlbumListJson {
            ok: true,
            db_path: db_path.display().to_string(),
            total,
            count,
            offset,
            next_offset,
            albums,
        };
        format.write(out, &payload)?;
    } else if total == 0 {
        if filter.is_some() {
            writeln!(out, "No albums match the filter.")?;
        } else {
            writeln!(out, "No albums configured in {}.", db_path.display())?;
        }
    } else {
        for (idx, album) in albums.iter().enumerate() {
            let han_str = album.han.as_deref().map_or_default(|h| format!(" ({h})"));
            writeln!(
                out,
                "#{:>3}  {}{han_str}  uids=[{}]",
                start + idx + 1,
                album.name,
                album.uids.join(", ")
            )?;
        }
        if count < total {
            writeln!(out, "Showing {count} of {total} albums (offset {offset}).")?;
        }
        if let Some(next) = next_offset {
            writeln!(out, "Next page: --offset {next}")?;
        }
    }
    Ok(0)
}

/// Inputs for one `album set` CLI invocation.
#[derive(Clone, Copy)]
pub(crate) struct AlbumSetParams<'a> {
    pub(crate) app_home: &'a Path,
    pub(crate) config_path: &'a Path,
    pub(crate) db_path: &'a Path,
    pub(crate) create_only: bool,
    pub(crate) rename_from: Option<&'a str>,
    pub(crate) name: &'a str,
    pub(crate) han: Option<&'a str>,
    pub(crate) uids: &'a [String],
    /// `GP_AUTH_DATA` used to reconcile remote album titles after the DB save.
    pub(crate) gp_auth_data: Option<&'a str>,
}

/// Run lock for an album mutation (config OS lock already held); on
/// contention emit the lock error and return `None` (caller exits 2).
fn acquire_album_run_lock(
    db_path: &Path,
    app_home: &Path,
    io: &mut CliIo<'_>,
) -> Option<ProcessLock> {
    match acquire_run_lock_for_db(db_path, app_home) {
        Ok(lock) => Some(lock),
        Err(err) => {
            io.emit_failure(&err.to_string());
            None
        }
    }
}

/// Add, update, or rename a configured album entry atomically in `state.sqlite3` (`album set`).
pub(crate) fn cmd_album_set(
    params: AlbumSetParams<'_>,
    io: &mut CliIo<'_>,
) -> Result<i32, AppError> {
    let AlbumSetParams {
        app_home,
        config_path,
        db_path,
        create_only,
        rename_from,
        name,
        han,
        uids,
        gp_auth_data,
    } = params;
    let _config_lock = acquire_config_lock(config_path)?;
    let Some(_run_lock) = acquire_album_run_lock(db_path, app_home, io) else {
        return Ok(2);
    };
    preload_config_for_album_write(config_path)?;
    let db = SyncDatabase::open(db_path)?;
    let saved = if create_only {
        db.albums.create_album_with_unowned_uids(&AlbumEntry {
            name: name.to_owned(),
            han: han.map(str::to_owned),
            uids: uids.to_vec(),
            overrides: Default::default(),
        })?
    } else {
        db.albums
            .upsert_album_preserving_metadata(rename_from, name, han, uids.to_vec())?
    };
    if let Err(err) = sync_search_trash_after_album_rename(config_path, rename_from, &saved.name) {
        warn_config_sync_failed("cli.album", "album rename", &err);
        let _ = writeln!(
            io.err,
            "Warning: state.sqlite3 was updated but [search_trash] in config.toml needs a manual sync: {err}"
        );
    }
    let remote_rename = if create_only {
        RemoteRenameJson::skipped("no_remote_collections")
    } else {
        reconcile_remote_titles(gp_auth_data, &db, &saved.name)
    };
    if !remote_rename.failed.is_empty() {
        let _ = writeln!(
            io.err,
            "Warning: state.sqlite3 was updated but {} remote album title(s) could not be renamed; re-run `album set` to retry.",
            remote_rename.failed.len()
        );
    }
    if let Some(format) = io.format {
        let count = db.albums.list_configured_albums()?.len();
        let payload = AlbumSetJson {
            ok: true,
            db_path: db_path.display().to_string(),
            album: &saved,
            count,
            remote_rename,
        };
        format.write(io.out, &payload)?;
    } else {
        writeln!(
            io.out,
            "Saved album '{}' (uids=[{}]) in {}.",
            saved.name,
            saved.uids.join(", "),
            db_path.display()
        )?;
    }
    Ok(0)
}

/// Remove a configured album entry atomically from `state.sqlite3` (`album remove`).
pub(crate) fn cmd_album_remove(
    app_home: &Path,
    config_path: &Path,
    db_path: &Path,
    name: &str,
    io: &mut CliIo<'_>,
) -> Result<i32, AppError> {
    let _config_lock = acquire_config_lock(config_path)?;
    let Some(_run_lock) = acquire_album_run_lock(db_path, app_home, io) else {
        return Ok(2);
    };
    preload_config_for_album_write(config_path)?;
    let db = SyncDatabase::open(db_path)?;
    let removed = db.albums.remove_configured_album(name)?;
    if let Err(err) = sync_search_trash_after_album_remove(config_path, name, removed) {
        warn_config_sync_failed("cli.album", "album remove", &err);
        let _ = writeln!(
            io.err,
            "Warning: state.sqlite3 was updated but [search_trash] in config.toml needs a manual sync: {err}"
        );
    }
    if let Some(format) = io.format {
        let count = db.albums.list_configured_albums()?.len();
        let payload = AlbumRemoveJson {
            ok: removed,
            removed,
            name,
            db_path: db_path.display().to_string(),
            count,
        };
        format.write(io.out, &payload)?;
    } else if removed {
        writeln!(io.out, "Removed album '{name}' from {}.", db_path.display())?;
    } else {
        writeln!(io.err, "Album '{name}' not found in {}.", db_path.display())?;
    }
    Ok(i32::from(!removed))
}
