//! Unified Clap CLI parser and process entrypoints.

mod agent_skills;
mod album_binding;
pub(crate) mod album_shards;
mod args;
pub(crate) mod auth;
pub(crate) mod commands;
mod config;
pub(crate) mod covers;
pub(crate) mod dispatch;
pub(crate) mod foreground;
mod headless;
mod inference;
pub mod maintenance;
pub(crate) mod photo;
mod schedule;
pub mod weibo;

use std::ffi::OsString;
use std::io::{self, Write};
use std::path::PathBuf;
use std::process::ExitCode;

use clap::{Args, Parser, Subcommand};

pub use self::args::{
    AlbumCmdArgs, AlbumListArgs, AlbumPruneShellsArgs, AlbumRemoveArgs, AlbumRemoveItemsArgs,
    AlbumRepairShardsArgs, AlbumSetArgs, AlbumShardsArgs, AlbumSplitArgs, AlbumSubcommand, AppArgs,
    AuthClearArgs, AuthClearTargetArg, AuthCmdArgs, AuthGoogleLoginArgs, AuthSetArgs,
    AuthSubcommand, AuthTargetArg, DryRunArgs, FindUidArgs, HanModeArg, OutputArgs, OutputFormat,
    PhotoCmdArgs, PhotoListArgs, PhotoNoteActionArgs, PhotoPreviewArgs, PhotoRequeueArgs,
    PhotoSetCoverArgs, PhotoShowArgs, PhotoSortOrderArg, PhotoSubcommand, PhotoTargetArgs,
    ResetAccountArgs, ResetAccountModeArg, RestoreTrashArgs, SearchTrashArgs, SetCoversArgs,
    SetSortOrderArgs, SinoVietnameseArgs, StopArgs, SyncArgs, WeiboFollowArgs,
};
use self::dispatch::dispatch_with_io;

/// Top-level `Weibo2GPhotos` Desktop Studio and CLI.
#[derive(Debug, Parser)]
#[command(
    name = "weibo2gphotos",
    version,
    about = "Weibo2GPhotos: Desktop Studio, YuNet face screening, Live Photo muxing, and Google Photos sync"
)]
pub struct Cli {
    #[arg(
        long,
        global = true,
        help = "Application home directory (overrides W2G_HOME)"
    )]
    pub home: Option<PathBuf>,

    #[arg(long, global = true, help = "Path to config.toml")]
    pub config: Option<PathBuf>,

    #[arg(long, global = true, help = "Path to state.sqlite3 database")]
    pub db: Option<PathBuf>,

    #[arg(long, help = "Launch Desktop Studio minimized to the system tray")]
    pub minimized: bool,

    /// Print the license and attribution notices embedded in the Windows executable.
    #[cfg(windows)]
    #[arg(long, exclusive = true)]
    pub licenses: bool,

    #[command(subcommand)]
    pub command: Option<Commands>,
}

#[derive(Debug, Args)]
pub struct WorkflowArgs {
    /// Absolute agent workspace directory (default: agent in the app home).
    pub directory: Option<PathBuf>,
    #[command(flatten)]
    pub output: OutputArgs,
}

#[derive(Debug, Subcommand)]
pub enum WorkflowCommand {
    /// Create a private agent workspace with AGENTS.md, preserving any existing file.
    Setup(WorkflowArgs),
    /// Print the latest private AGENTS.md (or the legacy saved note).
    Show(WorkflowArgs),
}

#[derive(Debug, Subcommand)]
pub enum Commands {
    /// Read or export the public, version-matched operational Agent Skills.
    Skills(agent_skills::SkillsArgs),
    /// Set up or read a private agent workspace.
    #[command(subcommand)]
    Workflow(WorkflowCommand),
    /// Launch Desktop Studio (Windows, or a Linux build with gpui-studio).
    #[cfg_attr(windows, doc = " This is the default command on Windows.")]
    App(AppArgs),
    /// Discover Weibo posts, screen photos, and upload to Google Photos.
    ///
    /// Live sync moves eligible replaced duplicates to Trash after the winning upload, within verified selected destinations.
    Sync(SyncArgs),
    /// Request Desktop Studio to stop its active job. Stop foreground services via their terminal or service manager.
    Stop(StopArgs),
    /// Ask the running Desktop Studio to shut down gracefully.
    Quit(OutputArgs),
    /// Check the live feed or run a foreground watcher without Studio.
    Watch(headless::WatchArgs),
    /// Inspect, configure, or run the built-in sync schedules.
    Schedule(schedule::ScheduleArgs),
    /// Inspect or edit local config.toml without starting a job.
    Config(config::ConfigArgs),
    /// Diagnose local face inference without opening a library or connecting to an account.
    Inference(inference::InferenceArgs),
    /// Inspect or manage Windows run-at-login registration.
    Startup(schedule::StartupArgs),
    /// Read dashboard totals and upload activity without opening Studio.
    Dashboard(headless::DashboardArgs),
    /// Read grouped retry and failure details without opening Studio.
    Issues(OutputArgs),
    /// Show live lock status, Desktop Studio state, DB counters, recent runs, and logs.
    Status(OutputArgs),
    /// Print database statistics.
    Stats(OutputArgs),
    /// Run state.sqlite3 integrity and cross-table consistency checks.
    CheckDb(OutputArgs),
    /// Compact state.sqlite3 in place.
    Vacuum(OutputArgs),
    /// Recreate missing secondary indexes, then run REINDEX and ANALYZE on state.sqlite3.
    RebuildIndexes(OutputArgs),
    /// Reset discovery state or wipe local history for one or more UIDs.
    ResetAccount(ResetAccountArgs),
    /// Search Weibo accounts by name/pinyin or look up UIDs directly.
    FindUid(FindUidArgs),
    /// Check or follow configured Weibo album UIDs.
    WeiboFollow(WeiboFollowArgs),
    /// Look up Sino-Vietnamese readings for Chinese text (or reverse Han lookup).
    SinoVietnamese(SinoVietnameseArgs),
    /// Apply chosen covers from `state.sqlite3` to Google Photos albums.
    SetCovers(SetCoversArgs),
    /// Set Google Photos albums to 'Newest first' sort order.
    SetSortOrder(SetSortOrderArgs),
    /// Trash all Google Photos matches for configured keywords and collections. Without album filters this includes untracked and restored items.
    SearchAndTrash(SearchTrashArgs),
    /// Archive tracked uploads matching configured keywords or collections for review.
    SearchAndArchive(SearchTrashArgs),
    /// Trash Google Photos items currently in Archive that are uploaded in state.sqlite3.
    ArchiveToTrash(DryRunArgs),
    /// Restore locally recorded Trash items by keyword, collection, or archive.
    RestoreTrash(RestoreTrashArgs),
    /// Manage configured albums in `state.sqlite3` atomically.
    Album(AlbumCmdArgs),
    /// Inspect Google Photos and Weibo credentials (set and clear on Windows).
    Auth(AuthCmdArgs),
    /// List, inspect, trash, archive, unarchive, or restore individual photos (AI-Agent friendly).
    Photo(PhotoCmdArgs),
}

impl Commands {
    const fn output_format(&self) -> Option<OutputFormat> {
        match self {
            Self::App(_) => return None,
            Self::Skills(args) => return args.output_format(),
            Self::Sync(args) => &args.output,
            Self::Stop(args) => &args.output,
            Self::Watch(args) => args.output(),
            Self::Schedule(args) => args.output(),
            Self::Config(args) => args.output(),
            Self::Inference(args) => args.output(),
            Self::Startup(args) => args.output(),
            Self::Dashboard(args) => &args.output,
            Self::Workflow(WorkflowCommand::Show(args) | WorkflowCommand::Setup(args)) => {
                &args.output
            }
            Self::Quit(args)
            | Self::Status(args)
            | Self::Stats(args)
            | Self::Issues(args)
            | Self::CheckDb(args)
            | Self::Vacuum(args)
            | Self::RebuildIndexes(args) => args,
            Self::ResetAccount(args) => &args.output,
            Self::FindUid(args) => &args.output,
            Self::WeiboFollow(args) => &args.output,
            Self::SinoVietnamese(args) => &args.output,
            Self::SetCovers(args) => &args.output,
            Self::SetSortOrder(args) => &args.output,
            Self::SearchAndTrash(args) | Self::SearchAndArchive(args) => &args.output,
            Self::ArchiveToTrash(args) => &args.output,
            Self::RestoreTrash(args) => &args.output,
            Self::Album(cmd) => match &cmd.action {
                AlbumSubcommand::List(args) => &args.output,
                AlbumSubcommand::CoverCandidates(args) => &args.output,
                AlbumSubcommand::Set(args) => &args.output,
                AlbumSubcommand::Bind(args) => &args.output,
                AlbumSubcommand::Remove(args) => &args.output,
                AlbumSubcommand::Shards(args) => &args.output,
                AlbumSubcommand::RepairShards(args) => &args.output,
                AlbumSubcommand::Split(args) => &args.output,
                AlbumSubcommand::PruneShells(args) => &args.output,
                AlbumSubcommand::RemoveItems(args) => &args.output,
            },
            Self::Auth(cmd) => match &cmd.action {
                AuthSubcommand::Status(args) | AuthSubcommand::QrLogin(args) => args,
                AuthSubcommand::Set(args) => &args.output,
                AuthSubcommand::Clear(args) => &args.output,
                AuthSubcommand::GoogleLogin(args) => &args.output,
            },
            Self::Photo(cmd) => match &cmd.action {
                PhotoSubcommand::List(args) => &args.output,
                PhotoSubcommand::Show(args) => &args.output,
                PhotoSubcommand::Preview(args) => &args.photo.output,
                PhotoSubcommand::SetCover(args) => &args.output,
                PhotoSubcommand::Trash(args) | PhotoSubcommand::Archive(args) => {
                    &args.targets.output
                }
                PhotoSubcommand::Unarchive(args) | PhotoSubcommand::Restore(args) => &args.output,
                PhotoSubcommand::Requeue(args) => &args.output,
            },
        }
        .format()
    }
}

/// Parse an explicit argv slice and dispatch it with injectable stdout/stderr streams (used by tests).
pub fn run_with_args_io<I, T>(args: I, out: &mut dyn Write, err: &mut dyn Write) -> i32
where
    I: IntoIterator<Item = T>,
    T: Into<OsString> + Clone,
{
    run_with_args_io_and_sync(args, out, err, w2g_sync::sync_run::run_sync)
}

fn run_with_args_io_and_sync(
    args: impl IntoIterator<Item = impl Into<OsString> + Clone>,
    out: &mut dyn Write,
    err: &mut dyn Write,
    run_sync: dispatch::SyncRunner,
) -> i32 {
    match Cli::try_parse_from(args) {
        Ok(cli) => dispatch_with_io(&cli, out, err, run_sync),
        Err(parse_err) => {
            let code = parse_err.exit_code();
            if parse_err.use_stderr() {
                let _ = write!(err, "{parse_err}");
            } else {
                let _ = write!(out, "{parse_err}");
            }
            code
        }
    }
}

/// Parse an explicit argv slice (used by tests) and dispatch it to process stdio.
pub fn run_with_args<I, T>(args: I) -> i32
where
    I: IntoIterator<Item = T>,
    T: Into<OsString> + Clone,
{
    // Keep stdout/stderr unlocked across command dispatch so background threads
    // (progress reporter, Ctrl+C handler, logger) never contend with main on stdio locks.
    let mut stdout = io::stdout();
    let mut stderr = io::stderr();
    run_with_args_io(args, &mut stdout, &mut stderr)
}

/// Process CLI entrypoint called from `main` with pre-collected OS args.
pub fn cli_entrypoint_with_args(raw_args: Vec<OsString>) -> ExitCode {
    let code = run_with_args(raw_args);
    let clamped = u8::try_from(code.clamp(0, 255)).unwrap_or(1);
    ExitCode::from(clamped)
}
