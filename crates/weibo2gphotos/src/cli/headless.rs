//! Terminal entry points for Studio's live feed, dashboard, issues, and cover shortlist.

use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use clap::{Args, Subcommand};
use serde::Serialize;
use w2g_core::config::load_config_doc;
use w2g_core::config_profiles::{
    ConfigDocument, MAX_WATCH_INTERVAL_MINUTES, MIN_WATCH_INTERVAL_MINUTES, validate_config_doc,
};
use w2g_core::credentials::{
    CredentialKey, NullCredentialStore, default_credential_store, resolve_credential_with,
};
use w2g_core::datetime::format_album_shard_title;
use w2g_core::shutdown::GracefulShutdown;
use w2g_db::{ReadOnlyDb, ReadOnlyPool};
use w2g_sync::discovery::feed::FeedDiscoveryConfig;
use w2g_sync::discovery::watch::{WatchPollRequest, poll_watch_feed};
use w2g_sync::maint::cover_picker::COVER_CELL_LIMIT;
use w2g_weibo::client::WeiboClient;

use super::dispatch::CliIo;
use super::foreground::{ForegroundMode, lock_foreground_app, write_job_failures};
use super::{OutputArgs, OutputFormat};
use crate::desktop::runtime::DesktopRuntime;
use crate::desktop::types::LiveWatchStatusDto;
use crate::error::AppError;
use crate::platform::signal::install_signal_handler;

#[derive(Debug, Args)]
pub struct WatchArgs {
    #[command(subcommand)]
    action: WatchAction,
}

#[derive(Debug, Subcommand)]
enum WatchAction {
    /// Preview unseen photo posts without enqueueing, uploading, or advancing the watermark.
    Check(OutputArgs),
    /// Watch continuously and sync new posts in the foreground (requires --apply).
    Run(WatchRunArgs),
}

#[derive(Debug, Args)]
struct WatchRunArgs {
    #[arg(
        long,
        help = "Allow the watcher to enqueue posts and sync photos; duplicate Trash requires safety.trash_displaced_duplicates"
    )]
    apply: bool,
    #[arg(
        long,
        help = "Override the configured polling interval in minutes (60 if unset in config.toml)",
        value_parser = clap::value_parser!(u32).range(i64::from(MIN_WATCH_INTERVAL_MINUTES)..=i64::from(MAX_WATCH_INTERVAL_MINUTES))
    )]
    interval_minutes: Option<u32>,
    #[command(flatten)]
    output: OutputArgs,
}

impl WatchArgs {
    pub(super) const fn output(&self) -> &OutputArgs {
        match &self.action {
            WatchAction::Check(output) => output,
            WatchAction::Run(args) => &args.output,
        }
    }
}

#[derive(Debug, Args)]
pub struct DashboardArgs {
    #[arg(long, value_parser = clap::value_parser!(i64).range(1..=90), default_value_t = 7, conflicts_with = "hours")]
    days: i64,
    #[arg(long, value_parser = clap::value_parser!(i64).range(1..=48))]
    hours: Option<i64>,
    #[command(flatten)]
    pub(super) output: OutputArgs,
}

#[derive(Debug, Args)]
pub struct CoverCandidatesArgs {
    #[arg(long)]
    album: String,
    #[command(flatten)]
    pub(super) output: OutputArgs,
}

#[derive(Serialize)]
struct WatchPreviewPost<'a> {
    uid: &'a str,
    post_id: &'a str,
}

#[derive(Serialize)]
struct WatchPreview<'a> {
    ok: bool,
    dry_run: bool,
    group_id: &'a str,
    pages_fetched: u64,
    posts_scanned: usize,
    reached_watermark: bool,
    seeded_only: bool,
    candidates: Vec<WatchPreviewPost<'a>>,
}

struct WatchContext<'a> {
    app_home: &'a Path,
    config_path: &'a Path,
    db_path: &'a Path,
    doc: ConfigDocument,
}

pub(super) fn watch(
    app_home: &Path,
    config_path: &Path,
    db_path: &Path,
    args: &WatchArgs,
    io: &mut CliIo<'_>,
) -> Result<i32, AppError> {
    if matches!(&args.action, WatchAction::Run(run) if !run.apply) {
        return Err(AppError::InvalidInput(
            "watch run requires --apply; use watch check for a read-only preview".to_owned(),
        ));
    }
    let ctx = WatchContext {
        app_home,
        config_path,
        db_path,
        doc: load_config_doc(config_path)?,
    };
    validate_config_doc(&ctx.doc)?;
    match &args.action {
        WatchAction::Check(_) => watch_check(&ctx, io),
        WatchAction::Run(run) => watch_run(&ctx, run, io),
    }
}

fn watch_check(ctx: &WatchContext<'_>, io: &mut CliIo<'_>) -> Result<i32, AppError> {
    let credential = resolve_credential_with(
        CredentialKey::WeiboCookie,
        default_credential_store().as_ref(),
    )?;
    if credential.value.is_none() {
        return Err(AppError::InvalidInput(
            "Live Feed Watch requires a personal WEIBO_COOKIE".to_owned(),
        ));
    }
    let db = ReadOnlyDb::open(ctx.db_path)?;
    let uids = db
        .list_configured_albums()?
        .into_iter()
        .flat_map(|album| album.uids)
        .collect();
    require_watch_albums(&uids)?;

    let shutdown = Arc::new(GracefulShutdown::new());
    let _signal = install_signal_handler(&shutdown);
    // Supply the resolved cookie but no writable store: preview never persists cookie rotation.
    let client = WeiboClient::builder()
        .app_home(ctx.app_home)
        .credential_store(Arc::new(NullCredentialStore))
        .resolved_weibo_cookie(credential)
        .stop_event(shutdown.stop_event.clone())
        .build()?;
    let cfg = FeedDiscoveryConfig::from_discovery_config(&ctx.doc.discovery);
    let request = WatchPollRequest {
        weibo: &client,
        cfg: &cfg,
        configured_uids: &uids,
        watermark: db.get_feed_watermark()?,
        stop_event: Some(&shutdown.stop_event),
        sleep_enabled: true,
        wall_page_delay: ctx.doc.discovery.wall_page_delay,
    };
    let outcome = poll_watch_feed(&request, &mut None, |uid, post_id| {
        db.is_post_known(uid, post_id)
    })?
    .ok_or_else(|| {
        AppError::InvalidInput("The chronological Weibo feed was unavailable".to_owned())
    })?;
    let preview = WatchPreview {
        ok: true,
        dry_run: true,
        group_id: &outcome.group_id,
        pages_fetched: outcome.pages_fetched,
        posts_scanned: outcome.posts_scanned,
        reached_watermark: outcome.reached_watermark,
        seeded_only: outcome.seeded_only,
        candidates: outcome
            .new_posts
            .iter()
            .map(|post| WatchPreviewPost {
                uid: &post.uid,
                post_id: &post.post_id,
            })
            .collect(),
    };
    if let Some(format) = io.format {
        format.write(io.out, &preview)?;
    } else {
        writeln!(
            io.out,
            "Scanned {} posts across {} pages; {} candidate(s)",
            preview.posts_scanned,
            preview.pages_fetched,
            preview.candidates.len()
        )?;
        if !preview.reached_watermark {
            writeln!(io.out, "Preview does not establish complete feed coverage.")?;
        }
        for post in &preview.candidates {
            writeln!(io.out, "{}\t{}", post.uid, post.post_id)?;
        }
    }
    Ok(0)
}

fn require_watch_albums<T>(uids: &std::collections::HashSet<T>) -> Result<(), AppError> {
    if uids.is_empty() {
        Err(AppError::InvalidInput(
            "Live Feed Watch requires at least one configured album with a Weibo UID".to_owned(),
        ))
    } else {
        Ok(())
    }
}

fn watch_run(
    ctx: &WatchContext<'_>,
    args: &WatchRunArgs,
    io: &mut CliIo<'_>,
) -> Result<i32, AppError> {
    let _lock = lock_foreground_app(ctx.db_path, ForegroundMode::Watch)?;
    let store = default_credential_store();
    let auth = crate::desktop::auth_probe::AuthProbe::with_credential_store(
        ctx.app_home.to_path_buf(),
        Arc::clone(&store),
    )
    .check_cached();
    if !auth.weibo_personal || !auth.weibo_ok || !auth.gp_auth_ok {
        return Err(AppError::InvalidInput(
            "watch run needs a valid personal WEIBO_COOKIE and configured GP_AUTH_DATA; see auth status".to_owned(),
        ));
    }
    crate::app_ops::upgrade_state_for_startup(ctx.db_path, ctx.app_home)?;
    let db = ReadOnlyDb::open(ctx.db_path)?;
    require_watch_albums(
        &db.list_configured_albums()?
            .into_iter()
            .flat_map(|album| album.uids)
            .collect(),
    )?;
    drop(db);

    let shutdown = Arc::new(GracefulShutdown::new());
    let _signal = install_signal_handler(&shutdown);
    let runtime = DesktopRuntime::with_credential_store(
        ctx.app_home.to_path_buf(),
        ctx.config_path.to_path_buf(),
        ctx.db_path.to_path_buf(),
        store,
        Arc::new(|| {}),
        Arc::new(|| {}),
    );
    let interval = args
        .interval_minutes
        .unwrap_or(ctx.doc.desktop.live_watch_interval_minutes);
    let failures = runtime.subscribe_job_failures();
    let result = runtime
        .start_live_watcher(Some(interval))
        .map_err(AppError::from)
        .and_then(|()| stream_watch_status(&runtime, &shutdown, &failures, io));
    runtime.shutdown_blocking();
    result?;
    write_job_failures(io, &failures)?;
    write_watch_event(io, "stopping", None)?;
    Ok(0)
}

fn stream_watch_status(
    runtime: &DesktopRuntime,
    shutdown: &GracefulShutdown,
    failures: &std::sync::mpsc::Receiver<crate::desktop::jobs::JobFailure>,
    io: &mut CliIo<'_>,
) -> Result<(), AppError> {
    let mut previous = None;
    while !shutdown.is_stopping() {
        write_job_failures(io, failures)?;
        let current = runtime.live_watch_status();
        if current.enabled && previous.as_ref() != Some(&current) {
            write_watch_event(io, "state", Some(&current))?;
            previous = Some(current);
        }
        let _ = shutdown.stop_event.wait_timeout(Duration::from_millis(200));
    }
    Ok(())
}

#[derive(Serialize)]
struct WatchEvent<'a> {
    event: &'a str,
    status: Option<&'a LiveWatchStatusDto>,
}

fn write_watch_event(
    io: &mut CliIo<'_>,
    event: &str,
    status: Option<&LiveWatchStatusDto>,
) -> Result<(), AppError> {
    let record = WatchEvent { event, status };
    match io.format {
        Some(OutputFormat::Json) => writeln!(io.out, "{}", serde_json::to_string(&record)?)?,
        Some(OutputFormat::Toon) => OutputFormat::Toon.write(io.out, &record)?,
        None => {
            if let Some(status) = status {
                writeln!(
                    io.out,
                    "{}: new posts={}, next={}",
                    status.state.as_str(),
                    status.last_new_posts,
                    status.next_check_at.as_deref().unwrap_or("-")
                )?;
                if let Some(error) = &status.last_error {
                    writeln!(io.err, "{error}")?;
                }
            } else {
                writeln!(io.out, "Stopping Live Feed Watch")?;
            }
        }
    }
    io.out.flush()?;
    Ok(())
}

pub(super) fn dashboard(
    path: &Path,
    args: &DashboardArgs,
    io: &mut CliIo<'_>,
) -> Result<i32, AppError> {
    let pool = ReadOnlyPool::with_actor(path, "cli-dashboard");
    let (summary, series) = pool.query_overview_bundle(args.days, args.hours, true)?;
    let summary = summary
        .ok_or_else(|| AppError::InvalidInput("Dashboard summary unavailable".to_owned()))?;
    if let Some(format) = io.format {
        format.write(
            io.out,
            &serde_json::json!({"ok": true, "summary": summary, "activity": series}),
        )?;
    } else {
        writeln!(
            io.out,
            "{} photos · {} albums · {} accounts",
            summary.photos_total, summary.albums_total, summary.users_total
        )?;
        for (status, count) in &summary.photos_by_status {
            writeln!(io.out, "{status}\t{count}")?;
        }
        writeln!(io.out, "\nTime\tUploaded\tProcessed")?;
        for bucket in &series.uploads_per_day {
            writeln!(
                io.out,
                "{}\t{}\t{}",
                bucket.day, bucket.count, bucket.processed
            )?;
        }
    }
    Ok(0)
}

pub(super) fn issues(path: &Path, io: &mut CliIo<'_>) -> Result<i32, AppError> {
    let report = ReadOnlyDb::open(path)?.query_failures()?;
    if let Some(format) = io.format {
        format.write(io.out, &serde_json::json!({"ok": true, "issues": report}))?;
    } else {
        writeln!(
            io.out,
            "{} retrying · {} failed{}",
            report.retrying_total,
            report.dead_total,
            if report.truncated { " (truncated)" } else { "" }
        )?;
        for class in &report.classes {
            writeln!(
                io.out,
                "{}\t{} retrying\t{} failed",
                class.class, class.retrying, class.dead
            )?;
        }
    }
    Ok(0)
}

pub(super) fn cover_candidates(
    path: &Path,
    args: &CoverCandidatesArgs,
    io: &mut CliIo<'_>,
) -> Result<i32, AppError> {
    let album = args.album.trim();
    if album.is_empty() {
        return Err(AppError::InvalidInput("--album cannot be empty".to_owned()));
    }
    let albums: Vec<_> = ReadOnlyDb::open(path)?
        .query_cover_targets(Some(album), COVER_CELL_LIMIT)?
        .into_iter()
        .filter(|target| target.album_name == album)
        .collect();
    if albums.is_empty() {
        return Err(AppError::InvalidInput(format!(
            "No cover targets found for album {album}"
        )));
    }
    let targets: Vec<_> = albums
        .iter()
        .map(|target| {
            let primary = target.start_year == i32::MIN;
            CoverTarget {
                name: if primary {
                    album.to_owned()
                } else {
                    format_album_shard_title(album, target.start_year, target.end_year)
                },
                year_range: (!primary).then_some([target.start_year, target.end_year]),
                has_cover: target.media_key.is_some(),
                candidates: target
                    .candidates
                    .iter()
                    .map(|photo| CoverPhoto {
                        uid: &photo.uid,
                        pid: &photo.pid,
                        photo_score: photo.photo_score,
                    })
                    .collect(),
            }
        })
        .collect();
    if let Some(format) = io.format {
        format.write(
            io.out,
            &serde_json::json!({"ok": true, "album": album, "targets": targets}),
        )?;
    } else {
        for target in targets {
            writeln!(
                io.out,
                "{}: {} candidate(s)",
                target.name,
                target.candidates.len()
            )?;
            for photo in target.candidates {
                writeln!(
                    io.out,
                    "{}\t{}\t{:.3}",
                    photo.uid, photo.pid, photo.photo_score
                )?;
            }
        }
    }
    Ok(0)
}

#[derive(Serialize)]
struct CoverTarget<'a> {
    name: String,
    year_range: Option<[i32; 2]>,
    has_cover: bool,
    candidates: Vec<CoverPhoto<'a>>,
}

#[derive(Serialize)]
struct CoverPhoto<'a> {
    uid: &'a str,
    pid: &'a str,
    photo_score: f64,
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::desktop::types::LiveWatchState;
    use std::time::Instant;

    #[test]
    fn foreground_watcher_overrides_disabled_config_without_saving_it() {
        let home = tempfile::tempdir().unwrap();
        let config = home.path().join("config.toml");
        let runtime = DesktopRuntime::with_credential_store(
            home.path().to_path_buf(),
            config.clone(),
            home.path().join("state.sqlite3"),
            Arc::new(NullCredentialStore),
            Arc::new(|| {}),
            Arc::new(|| {}),
        );
        let interval = MIN_WATCH_INTERVAL_MINUTES;
        runtime.start_live_watcher(Some(interval)).unwrap();
        let deadline = Instant::now() + Duration::from_secs(3);
        let status = loop {
            let status = runtime.live_watch_status();
            if status.state == LiveWatchState::NeedsCookie || Instant::now() >= deadline {
                break status;
            }
            std::thread::sleep(Duration::from_millis(10));
        };
        runtime.shutdown_blocking();
        assert_eq!(status.state, LiveWatchState::NeedsCookie);
        assert_eq!(status.interval_minutes, interval);
        assert!(!config.exists());
    }

    #[test]
    fn watch_json_events_are_one_record_per_line() {
        let mut out = Vec::new();
        let mut err = Vec::new();
        let mut io = CliIo {
            format: Some(OutputFormat::Json),
            out: &mut out,
            err: &mut err,
        };
        write_watch_event(&mut io, "state", Some(&LiveWatchStatusDto::default())).unwrap();
        write_watch_event(&mut io, "stopping", None).unwrap();
        let text = String::from_utf8(out).unwrap();
        let events: Vec<serde_json::Value> = text
            .lines()
            .map(|line| serde_json::from_str(line).unwrap())
            .collect();
        assert_eq!(events.len(), 2);
        assert_eq!(events[0]["event"], "state");
        assert_eq!(events[1]["event"], "stopping");
    }
}
