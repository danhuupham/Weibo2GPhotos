//! Headless CLI for the shared scheduler and Windows run-at-login settings.

use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use clap::{Args, Subcommand, ValueEnum};
use serde::Serialize;
use w2g_core::config::load_config_doc;
use w2g_core::config_profiles::{
    ConfigError, DesktopSettings, ScheduledCleanup, SearchTrashConfig, validate_config_doc,
};
use w2g_core::datetime::local_now;
use w2g_core::shutdown::GracefulShutdown;

use super::dispatch::CliIo;
use super::foreground::{ForegroundMode, lock_foreground_app, write_job_failures};
use super::{OutputArgs, OutputFormat};
use crate::error::AppError;
use w2g_desktop::config_service::{normalize_schedule_times, validate_schedule_trigger};
use w2g_desktop::runtime::{DesktopRuntime, build_schedule_dto, with_cleanup_scope};
use w2g_platform::desktop_config::{CleanupModeSettings, edit_schedule_settings};
use w2g_platform::lock::acquire_config_lock;
use w2g_platform::signal::install_signal_handler;
use w2g_platform::startup::{is_run_at_login_enabled, set_run_at_login_with_home};

#[derive(Debug, Args)]
pub struct ScheduleArgs {
    #[command(subcommand)]
    action: ScheduleAction,
}

#[derive(Debug, Subcommand)]
enum ScheduleAction {
    /// Show saved schedule settings and estimated next runs, without starting a job.
    Show(OutputArgs),
    /// Edit only the specified schedule settings in config.toml.
    Set(ScheduleSetArgs),
    /// Run the configured scheduler in the foreground without opening Studio.
    Run(ScheduleRunArgs),
}

#[derive(Debug, Clone, Copy, ValueEnum)]
enum Toggle {
    On,
    Off,
}

impl Toggle {
    const fn enabled(self) -> bool {
        matches!(self, Self::On)
    }
}

#[derive(Debug, Clone, Copy, ValueEnum)]
enum CleanupModeArg {
    SearchAndTrash,
    ArchiveToTrash,
    Both,
}

impl CleanupModeArg {
    const fn into_mode(self) -> ScheduledCleanup {
        match self {
            Self::SearchAndTrash => ScheduledCleanup::SearchAndTrash,
            Self::ArchiveToTrash => ScheduledCleanup::ArchiveToTrash,
            Self::Both => ScheduledCleanup::Both,
        }
    }
}

#[derive(Debug, Args)]
struct ScheduleSetArgs {
    #[arg(long, value_enum)]
    sync: Option<Toggle>,
    #[arg(
        long,
        help = "Comma-separated local HH:MM sync times; an empty value clears them"
    )]
    sync_at: Option<String>,
    #[arg(long, help = "Sync interval in hours; 0 disables the interval")]
    sync_every_hours: Option<u32>,
    #[arg(long, help = "RFC3339 interval start; empty clears anchor")]
    sync_start: Option<String>,
    #[arg(long, alias = "trash", value_enum)]
    cleanup: Option<Toggle>,
    #[arg(
        long,
        alias = "trash-at",
        help = "Comma-separated local HH:MM cleanup times; an empty value clears them"
    )]
    cleanup_at: Option<String>,
    #[arg(
        long,
        alias = "trash-every-hours",
        help = "Cleanup interval in hours; 0 disables the interval"
    )]
    cleanup_every_hours: Option<u32>,
    #[arg(
        long,
        alias = "trash-start",
        help = "RFC3339 cleanup interval start; empty clears anchor"
    )]
    cleanup_start: Option<String>,
    #[arg(
        long,
        value_enum,
        help = "Set scheduled cleanup (Archive modes explicitly allow the scheduled Archive pass; Search scope is unchanged)"
    )]
    cleanup_mode: Option<CleanupModeArg>,
    #[arg(long, value_enum)]
    watch: Option<Toggle>,
    #[arg(long, help = "Live Feed Watch polling interval in minutes")]
    watch_every_minutes: Option<u32>,
    #[arg(long, value_enum, help = "Set Studio's close-to-tray behavior")]
    close_to_tray: Option<Toggle>,
    #[command(flatten)]
    output: OutputArgs,
}

#[derive(Debug, Args)]
struct ScheduleRunArgs {
    #[arg(
        long,
        help = "Permit configured sync jobs to upload; duplicate Trash requires safety.trash_displaced_duplicates"
    )]
    apply: bool,
    #[arg(
        long,
        requires = "apply",
        help = "Enable the configured cleanup schedule and queued album repairs; sync duplicate Trash requires safety.trash_displaced_duplicates"
    )]
    allow_maintenance: bool,
    #[arg(
        long,
        requires = "apply",
        help = "Start Live Feed Watch if it is enabled in config.toml"
    )]
    with_watch: bool,
    #[command(flatten)]
    output: OutputArgs,
}

impl ScheduleArgs {
    pub(super) const fn output(&self) -> &OutputArgs {
        match &self.action {
            ScheduleAction::Show(output) => output,
            ScheduleAction::Set(args) => &args.output,
            ScheduleAction::Run(args) => &args.output,
        }
    }
}

pub(super) fn schedule(
    app_home: &Path,
    config_path: &Path,
    db_path: &Path,
    args: &ScheduleArgs,
    io: &mut CliIo<'_>,
) -> Result<i32, AppError> {
    match &args.action {
        ScheduleAction::Show(_) => {
            let doc = load_config_doc(config_path)?;
            validate_config_doc(&doc)?;
            show_schedule(
                &doc.desktop,
                &doc.search_trash,
                db_path.is_file(),
                false,
                io,
            )
        }
        ScheduleAction::Set(args) => set_schedule(config_path, db_path, args, io),
        ScheduleAction::Run(args) => run_schedule(app_home, config_path, db_path, args, io),
    }
}

fn times(raw: Option<&str>, old: &[String]) -> Result<Vec<String>, ConfigError> {
    match raw {
        Some(list) => {
            normalize_schedule_times(&list.split(',').map(str::to_owned).collect::<Vec<_>>())
                .map_err(ConfigError::Validation)
        }
        None => Ok(old.to_vec()),
    }
}

fn apply_schedule_edits(
    old: &DesktopSettings,
    args: &ScheduleSetArgs,
) -> Result<DesktopSettings, ConfigError> {
    let start = |raw: Option<&str>, hours: Option<u32>, old: &Option<String>| match raw {
        Some("") => None,
        Some(raw) => Some(raw.to_owned()),
        None if hours == Some(0) => None,
        None => old.clone(),
    };
    let mut next = DesktopSettings {
        auto_sync_enabled: args.sync.map_or(old.auto_sync_enabled, Toggle::enabled),
        auto_sync_times: times(args.sync_at.as_deref(), &old.auto_sync_times)?,
        auto_sync_interval_hours: args
            .sync_every_hours
            .unwrap_or(old.auto_sync_interval_hours),
        auto_sync_interval_start: start(
            args.sync_start.as_deref(),
            args.sync_every_hours,
            &old.auto_sync_interval_start,
        ),
        auto_trash_interval_start: start(
            args.cleanup_start.as_deref(),
            args.cleanup_every_hours,
            &old.auto_trash_interval_start,
        ),
        auto_trash_enabled: args.cleanup.map_or(old.auto_trash_enabled, Toggle::enabled),
        auto_trash_times: times(args.cleanup_at.as_deref(), &old.auto_trash_times)?,
        auto_trash_interval_hours: args
            .cleanup_every_hours
            .unwrap_or(old.auto_trash_interval_hours),
        live_watch_enabled: args.watch.map_or(old.live_watch_enabled, Toggle::enabled),
        live_watch_interval_minutes: args
            .watch_every_minutes
            .unwrap_or(old.live_watch_interval_minutes),
        close_to_tray: args
            .close_to_tray
            .map_or(old.close_to_tray, Toggle::enabled),
    };
    next.auto_sync_interval_start = w2g_core::config_profiles::validate_interval_start(
        &next.auto_sync_times,
        next.auto_sync_interval_hours,
        next.auto_sync_interval_start.as_deref(),
    )?;
    next.auto_trash_interval_start = w2g_core::config_profiles::validate_interval_start(
        &next.auto_trash_times,
        next.auto_trash_interval_hours,
        next.auto_trash_interval_start.as_deref(),
    )?;
    if args.sync.is_some()
        || args.sync_at.is_some()
        || args.sync_every_hours.is_some()
        || args.sync_start.is_some()
    {
        validate_schedule_trigger(
            "Sync",
            next.auto_sync_enabled,
            &next.auto_sync_times,
            next.auto_sync_interval_hours,
        )?;
    }
    if args.cleanup.is_some()
        || args.cleanup_at.is_some()
        || args.cleanup_every_hours.is_some()
        || args.cleanup_start.is_some()
    {
        validate_schedule_trigger(
            "Scheduled Cleanup",
            next.auto_trash_enabled,
            &next.auto_trash_times,
            next.auto_trash_interval_hours,
        )?;
    }
    Ok(next)
}

fn set_schedule(
    config_path: &Path,
    db_path: &Path,
    args: &ScheduleSetArgs,
    io: &mut CliIo<'_>,
) -> Result<i32, AppError> {
    let _guard = acquire_config_lock(config_path)?;
    let (desktop, search_trash, changed) =
        edit_schedule_settings(config_path, |old, old_cleanup| {
            let next_desktop = apply_schedule_edits(old, args)?;
            let next_cleanup = args.cleanup_mode.map_or(old_cleanup, |mode| {
                CleanupModeSettings::selected(mode.into_mode())
            });
            Ok((next_desktop, next_cleanup))
        })?;
    show_schedule(&desktop, &search_trash, db_path.is_file(), changed, io)
}

fn show_schedule(
    settings: &DesktopSettings,
    search_trash: &SearchTrashConfig,
    db_exists: bool,
    changed: bool,
    io: &mut CliIo<'_>,
) -> Result<i32, AppError> {
    let local = local_now();
    let schedule = with_cleanup_scope(
        build_schedule_dto(
            settings,
            is_run_at_login_enabled(),
            None,
            None,
            local.datetime(),
            local.timestamp(),
        ),
        Some(search_trash),
        db_exists,
    );
    if let Some(format) = io.format {
        format.write(
            io.out,
            &serde_json::json!({
                "ok": true, "changed": changed, "schedule": schedule,
                "next_runs_are_estimates": true
            }),
        )?;
    } else {
        writeln!(
            io.out,
            "Sync: {} (times: {}; every {} h; next estimate: {})",
            schedule.auto_sync_enabled,
            schedule.auto_sync_times.join(", "),
            schedule.auto_sync_interval_hours,
            schedule.next_sync_at.as_deref().unwrap_or("-")
        )?;
        let scope = schedule.cleanup_scope.unwrap_or_default();
        writeln!(
            io.out,
            "Cleanup: {} (mode: {}; active search sources: {}/{}; times: {}; every {} h; next estimate: {})",
            schedule.auto_trash_enabled,
            scope.configured_mode.as_str(),
            scope.active_search_sources,
            scope.configured_search_sources,
            schedule.auto_trash_times.join(", "),
            schedule.auto_trash_interval_hours,
            schedule.next_trash_at.as_deref().unwrap_or("-")
        )?;
        if scope.configured_mode.includes_archive() && !scope.archive_allowed {
            writeln!(
                io.out,
                "Archive to Trash is blocked until an Archive mode is explicitly set."
            )?;
        }
        if scope.configured_mode.includes_search() && scope.unrestricted_search_sources > 0 {
            writeln!(
                io.out,
                "Scheduled Search: {} active sources span all tracked albums.",
                scope.unrestricted_search_sources
            )?;
        }
        writeln!(
            io.out,
            "Live Feed Watch: {} (every {} min)",
            schedule.live_watch_enabled, schedule.live_watch_interval_minutes
        )?;
        writeln!(
            io.out,
            "Close to tray: {}; Windows run at login: {}",
            schedule.close_to_tray, schedule.run_at_login
        )?;
    }
    Ok(0)
}

fn run_schedule(
    app_home: &Path,
    config_path: &Path,
    db_path: &Path,
    args: &ScheduleRunArgs,
    io: &mut CliIo<'_>,
) -> Result<i32, AppError> {
    if !args.apply {
        return Err(AppError::InvalidInput(
            "schedule run requires --apply; use schedule show for a read-only preview".to_owned(),
        ));
    }
    let doc = load_config_doc(config_path)?;
    validate_config_doc(&doc)?;
    let duplicate_trash_at_start = doc.safety.trash_displaced_duplicates;
    let _lock = lock_foreground_app(db_path, ForegroundMode::Scheduler)?;
    if db_path.is_file() {
        w2g_db::require_current_schema(db_path, "scheduler")?;
    }
    let shutdown = Arc::new(GracefulShutdown::new());
    let _signal = install_signal_handler(&shutdown);
    let runtime = DesktopRuntime::new(
        app_home.to_path_buf(),
        config_path.to_path_buf(),
        db_path.to_path_buf(),
        Arc::new(|| {}),
        Arc::new(|| {}),
    );
    let failures = runtime.subscribe_job_failures();
    let result = (|| -> Result<(), AppError> {
        runtime.start_clock_scheduler(args.allow_maintenance)?;
        if args.with_watch {
            runtime.start_live_watcher(None)?;
        }
        emit_schedule_event("started", args, duplicate_trash_at_start, io)?;
        while !shutdown.stop_event.wait_timeout(Duration::from_millis(200)) {
            write_job_failures(io, &failures)?;
        }
        Ok(())
    })();
    runtime.shutdown_blocking();
    result?;
    write_job_failures(io, &failures)?;
    emit_schedule_event("stopping", args, duplicate_trash_at_start, io)?;
    Ok(0)
}

#[derive(Serialize)]
struct ScheduleEvent<'a> {
    ok: bool,
    event: &'a str,
    allow_maintenance: bool,
    sync_may_retry_duplicate_trash_across_albums: bool,
    with_watch: bool,
}

fn emit_schedule_event(
    event: &str,
    args: &ScheduleRunArgs,
    duplicate_trash_at_start: bool,
    io: &mut CliIo<'_>,
) -> Result<(), AppError> {
    let data = ScheduleEvent {
        ok: true,
        event,
        allow_maintenance: args.allow_maintenance,
        sync_may_retry_duplicate_trash_across_albums: duplicate_trash_at_start,
        with_watch: args.with_watch,
    };
    match io.format {
        Some(OutputFormat::Json) => writeln!(io.out, "{}", serde_json::to_string(&data)?)?,
        Some(OutputFormat::Toon) => OutputFormat::Toon.write(io.out, &data)?,
        None => {
            writeln!(
                io.out,
                "Foreground scheduler: {event} (separate maintenance jobs: {}, watch: {})",
                args.allow_maintenance, args.with_watch
            )?;
            if event == "started" {
                writeln!(
                    io.out,
                    "Sync duplicate Trash at startup: {duplicate_trash_at_start} (safety.trash_displaced_duplicates)."
                )?;
            }
        }
    }
    io.out.flush()?;
    Ok(())
}

#[derive(Debug, Args)]
pub struct StartupArgs {
    #[command(subcommand)]
    action: StartupAction,
}

#[derive(Debug, Subcommand)]
enum StartupAction {
    /// Show whether Studio is registered to start at Windows login.
    Status(OutputArgs),
    /// Register Studio to start minimized at Windows login for the current user.
    Enable(OutputArgs),
    /// Remove the current user's Windows run-at-login registration.
    Disable(OutputArgs),
}

impl StartupArgs {
    pub(super) const fn output(&self) -> &OutputArgs {
        match &self.action {
            StartupAction::Status(output)
            | StartupAction::Enable(output)
            | StartupAction::Disable(output) => output,
        }
    }
}

pub(super) fn startup(
    home: &Path,
    has_path_overrides: bool,
    args: &StartupArgs,
    io: &mut CliIo<'_>,
) -> Result<i32, AppError> {
    let supported = cfg!(windows);
    let enable = match args.action {
        StartupAction::Status(_) => None,
        StartupAction::Enable(_) => Some(true),
        StartupAction::Disable(_) => Some(false),
    };
    if let Some(enable) = enable {
        if !supported {
            return Err(AppError::InvalidInput(
                "Startup registration is Windows-only; use your service manager on Linux"
                    .to_owned(),
            ));
        }
        if enable && has_path_overrides {
            return Err(AppError::InvalidInput(
                "startup enable supports --home only; put config.toml and state.sqlite3 there"
                    .to_owned(),
            ));
        }
        set_run_at_login_with_home(enable, &std::env::current_exe()?, home)?;
    }
    let enabled = is_run_at_login_enabled();
    if let Some(format) = io.format {
        format.write(
            io.out,
            &serde_json::json!({
                "ok": true, "supported": supported, "run_at_login": enabled,
            }),
        )?;
    } else if supported {
        writeln!(io.out, "Run at Windows login: {enabled}")?;
    } else {
        writeln!(io.out, "Run at login registration is Windows-only.")?;
    }
    Ok(0)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cleanup_flags_and_legacy_aliases_apply_identical_edits() {
        use crate::cli::{Cli, Commands};
        use clap::Parser;
        let parse = |flags: [&str; 4]| {
            let cli = Cli::try_parse_from([
                "weibo2gphotos",
                "schedule",
                "set",
                flags[0],
                "on",
                flags[1],
                "",
                flags[2],
                "6",
                flags[3],
                "2027-01-01T03:00:00+07:00",
            ])
            .unwrap();
            let Some(Commands::Schedule(ScheduleArgs {
                action: ScheduleAction::Set(args),
            })) = cli.command
            else {
                panic!("expected schedule set");
            };
            apply_schedule_edits(&DesktopSettings::default(), &args).unwrap()
        };
        let canonical = parse([
            "--cleanup",
            "--cleanup-at",
            "--cleanup-every-hours",
            "--cleanup-start",
        ]);
        let legacy = parse([
            "--trash",
            "--trash-at",
            "--trash-every-hours",
            "--trash-start",
        ]);
        assert_eq!(canonical, legacy);
        assert!(canonical.auto_trash_enabled);
        assert!(canonical.auto_trash_times.is_empty());
        assert_eq!(canonical.auto_trash_interval_hours, 6);
        assert_eq!(
            canonical.auto_trash_interval_start.as_deref(),
            Some("2026-12-31T20:00:00Z")
        );
    }

    #[test]
    fn zero_interval_clears_saved_anchor_but_not_a_conflicting_explicit_start() {
        use crate::cli::{Cli, Commands};
        use clap::Parser;
        let old = DesktopSettings {
            auto_sync_enabled: true,
            auto_sync_interval_hours: 6,
            auto_sync_interval_start: Some("2027-01-01T03:00:00Z".into()),
            auto_trash_enabled: true,
            auto_trash_interval_hours: 12,
            auto_trash_interval_start: Some("2027-01-02T03:00:00Z".into()),
            ..DesktopSettings::default()
        };
        let edit = |flags: &[&str]| {
            let cli = Cli::try_parse_from(
                ["weibo2gphotos", "schedule", "set"]
                    .into_iter()
                    .chain(flags.iter().copied()),
            )
            .unwrap();
            let Some(Commands::Schedule(ScheduleArgs {
                action: ScheduleAction::Set(args),
            })) = cli.command
            else {
                panic!("expected schedule set");
            };
            apply_schedule_edits(&old, &args)
        };
        let next = edit(&["--sync-every-hours", "0", "--sync-at", "08:00"]).unwrap();
        assert_eq!(next.auto_sync_interval_hours, 0);
        assert!(next.auto_sync_interval_start.is_none());
        assert_eq!(next.auto_sync_times, ["08:00"]);
        assert_eq!(
            next.auto_trash_interval_start,
            old.auto_trash_interval_start
        );
        for (hours, enable, start) in [
            ("--cleanup-every-hours", "--cleanup", "--cleanup-start"),
            ("--trash-every-hours", "--trash", "--trash-start"),
        ] {
            let next = edit(&[hours, "0", enable, "off"]).unwrap();
            assert_eq!(next.auto_trash_interval_hours, 0);
            assert!(next.auto_trash_interval_start.is_none());
            assert!(!next.auto_trash_enabled);
            assert_eq!(next.auto_sync_interval_start, old.auto_sync_interval_start);
            assert!(edit(&[hours, "0", enable, "off", start, "2027-01-01T03:00:00Z"]).is_err());
        }
        assert!(
            edit(&[
                "--sync-every-hours",
                "0",
                "--sync",
                "off",
                "--sync-start",
                "2027-01-01T03:00:00Z"
            ])
            .is_err()
        );
        assert!(
            edit(&["--sync-every-hours", "0"]).is_err(),
            "enabled schedule still needs a trigger"
        );
        let next = edit(&["--watch", "on"]).unwrap();
        assert_eq!(next.auto_sync_interval_start, old.auto_sync_interval_start);
        assert_eq!(
            next.auto_trash_interval_start,
            old.auto_trash_interval_start
        );
    }

    #[test]
    fn scheduler_start_reports_trash_policy_independently_of_maintenance() {
        let args = ScheduleRunArgs {
            apply: true,
            allow_maintenance: false,
            with_watch: false,
            output: OutputArgs::default(),
        };
        for (format, duplicate_trash) in [None, Some(OutputFormat::Json), Some(OutputFormat::Toon)]
            .into_iter()
            .flat_map(|format| [false, true].map(|enabled| (format, enabled)))
        {
            let mut out = Vec::new();
            let mut err = Vec::new();
            let mut io = CliIo {
                format,
                out: &mut out,
                err: &mut err,
            };
            emit_schedule_event("started", &args, duplicate_trash, &mut io).unwrap();
            let text = std::str::from_utf8(&out).unwrap();
            let report: serde_json::Value = match format {
                Some(OutputFormat::Json) => serde_json::from_str(text).unwrap(),
                Some(OutputFormat::Toon) => toon_format::decode_strict(text).unwrap(),
                None => {
                    assert!(text.contains("separate maintenance jobs: false"));
                    assert!(text.contains(&format!(
                        "Sync duplicate Trash at startup: {duplicate_trash}"
                    )));
                    continue;
                }
            };
            assert_eq!(report["event"], "started");
            assert_eq!(report["allow_maintenance"], false);
            assert_eq!(
                report["sync_may_retry_duplicate_trash_across_albums"],
                duplicate_trash
            );
        }
    }

    #[test]
    fn schedule_show_and_set_cleanup_mode_work_cross_platform() {
        let dir = tempfile::tempdir().unwrap();
        let config = dir.path().join("config.toml");
        let db = dir.path().join("state.sqlite3");

        let show = ScheduleArgs {
            action: ScheduleAction::Show(OutputArgs::default()),
        };
        let mut out = Vec::new();
        let mut err = Vec::new();
        let mut io = CliIo {
            format: Some(OutputFormat::Json),
            out: &mut out,
            err: &mut err,
        };
        assert_eq!(
            schedule(dir.path(), &config, &db, &show, &mut io).unwrap(),
            0
        );
        assert!(!config.exists());
        let json: serde_json::Value = serde_json::from_slice(&out).unwrap();
        assert_eq!(json["changed"], false);
        assert_eq!(
            json["schedule"]["cleanup_scope"]["configured_mode"],
            "search_and_trash"
        );
        assert!(json["schedule"]["cleanup_scope"]["allowed_mode"].is_null());

        // Applying persists scheduled_cleanup and text show reports mode and source counts.
        std::fs::write(&config, "[search_trash.keywords]\nposter = \"all\"\n").unwrap();
        let apply_args = ScheduleArgs {
            action: ScheduleAction::Set(ScheduleSetArgs {
                sync: None,
                sync_at: None,
                sync_every_hours: None,
                sync_start: None,
                cleanup: Some(Toggle::On),
                cleanup_at: None,
                cleanup_every_hours: Some(2),
                cleanup_start: None,
                cleanup_mode: Some(CleanupModeArg::Both),
                watch: None,
                watch_every_minutes: None,
                close_to_tray: None,
                output: OutputArgs::default(),
            }),
        };
        out.clear();
        let mut io = CliIo {
            format: None,
            out: &mut out,
            err: &mut err,
        };
        assert_eq!(
            schedule(dir.path(), &config, &db, &apply_args, &mut io).unwrap(),
            0
        );
        let text = String::from_utf8(out).unwrap();
        assert!(
            text.contains("Cleanup: true (mode: both; active search sources: 0/1;"),
            "{text}"
        );
        let saved = load_config_doc(&config).unwrap().search_trash;
        assert_eq!(saved.scheduled_cleanup, ScheduledCleanup::Both);
        assert!(saved.scheduled_archive_allow_all_albums);
        assert!(!saved.scheduled_search_allow_all_albums);
    }
}
