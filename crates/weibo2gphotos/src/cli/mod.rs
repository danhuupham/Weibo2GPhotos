//! Unified Clap CLI parser and process entrypoints.

pub(crate) mod album_shards;
pub(crate) mod auth;
pub(crate) mod commands;
pub(crate) mod covers;
pub(crate) mod dispatch;
pub mod maintenance;
pub(crate) mod photo;
pub mod weibo;

use std::ffi::OsString;
use std::io::{self, Write};
use std::path::PathBuf;
use std::process::ExitCode;

use crate::services::sino_vietnamese::HanMode;
use clap::{Args, Parser, Subcommand, ValueEnum};
use w2g_core::constants::ALBUM_SPLIT_THRESHOLD;
use w2g_db::{PhotoSortOrder, ResetMode};

use self::dispatch::dispatch_with_io;

#[derive(Debug, Clone, Copy, ValueEnum)]
pub enum ResetAccountModeArg {
    Discovery,
    Wipe,
}

impl From<ResetAccountModeArg> for ResetMode {
    fn from(value: ResetAccountModeArg) -> Self {
        match value {
            ResetAccountModeArg::Discovery => Self::Discovery,
            ResetAccountModeArg::Wipe => Self::Wipe,
        }
    }
}

#[derive(Debug, Clone, Copy, ValueEnum)]
pub enum HanModeArg {
    Simplified,
    Traditional,
}

impl From<HanModeArg> for HanMode {
    fn from(value: HanModeArg) -> Self {
        match value {
            HanModeArg::Simplified => Self::Simp,
            HanModeArg::Traditional => Self::Trad,
        }
    }
}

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

    #[command(subcommand)]
    pub command: Option<Commands>,
}

#[derive(Debug, Subcommand)]
pub enum Commands {
    /// Launch the Windows Desktop Studio window and system tray app (default).
    App(AppArgs),
    /// Discover Weibo posts, screen faces, and upload originals to Google Photos.
    Sync(SyncArgs),
    /// Request the running Desktop Studio to stop its active sync job (or immediately with --force).
    Stop(StopArgs),
    /// Ask the running Desktop Studio to shut down gracefully.
    Quit(JsonFlagArgs),
    /// Show live lock status, Desktop Studio state, DB counters, recent runs, and logs.
    Status(JsonFlagArgs),
    /// Print database statistics.
    Stats(JsonFlagArgs),
    /// Run state.sqlite3 integrity and cross-table consistency checks.
    CheckDb(JsonFlagArgs),
    /// Compact state.sqlite3 in place.
    Vacuum(JsonFlagArgs),
    /// Recreate missing secondary indexes, then run REINDEX and ANALYZE on state.sqlite3.
    RebuildIndexes(JsonFlagArgs),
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
    /// Trash Google Photos items matching `[search_trash]` `keywords` or `collections`.
    SearchAndTrash(SearchTrashArgs),
    /// Archive Google Photos items matching `[search_trash]` `keywords` or `collections` for review.
    SearchAndArchive(SearchTrashArgs),
    /// Trash Google Photos items currently in Archive that are uploaded in state.sqlite3.
    ArchiveToTrash(DryRunArgs),
    /// Restore photos previously trashed by search-and-trash for one or more keywords, collections, or archive.
    RestoreTrash(RestoreTrashArgs),
    /// Manage configured albums in `state.sqlite3` atomically.
    Album(AlbumCmdArgs),
    /// Manage Google Photos and Weibo credentials in the OS keyring.
    Auth(AuthCmdArgs),
    /// List, inspect, trash, archive, unarchive, or restore individual photos (AI-Agent friendly).
    Photo(PhotoCmdArgs),
}

impl Commands {
    /// Return `true` when the parsed subcommand requested `--json` output.
    #[must_use]
    pub(crate) const fn wants_json(&self) -> bool {
        match self {
            Self::App(_) => false,
            Self::Sync(args) => args.json,
            Self::Stop(args) => args.json,
            Self::Quit(args)
            | Self::Status(args)
            | Self::Stats(args)
            | Self::CheckDb(args)
            | Self::Vacuum(args)
            | Self::RebuildIndexes(args) => args.json,
            Self::ResetAccount(args) => args.json,
            Self::FindUid(args) => args.json,
            Self::WeiboFollow(args) => args.json,
            Self::SinoVietnamese(args) => args.json,
            Self::SetCovers(args) => args.json,
            Self::SetSortOrder(args) => args.json,
            Self::SearchAndTrash(args) | Self::SearchAndArchive(args) => args.json,
            Self::ArchiveToTrash(args) => args.json,
            Self::RestoreTrash(args) => args.json,
            Self::Album(cmd) => match &cmd.action {
                AlbumSubcommand::List(args) => args.json,
                AlbumSubcommand::Set(args) => args.json,
                AlbumSubcommand::Remove(args) => args.json,
                AlbumSubcommand::Shards(args) => args.json,
                AlbumSubcommand::Split(args) => args.json,
                AlbumSubcommand::PruneShells(args) => args.json,
                AlbumSubcommand::RemoveItems(args) => args.json,
            },
            Self::Auth(cmd) => match &cmd.action {
                AuthSubcommand::Status(args) => args.json,
                AuthSubcommand::Set(args) => args.json,
                AuthSubcommand::Clear(args) => args.json,
            },
            Self::Photo(cmd) => match &cmd.action {
                PhotoSubcommand::List(args) => args.json,
                PhotoSubcommand::Show(args) => args.json,
                PhotoSubcommand::SetCover(args) => args.json,
                PhotoSubcommand::Trash(args) | PhotoSubcommand::Archive(args) => args.targets.json,
                PhotoSubcommand::Unarchive(args) | PhotoSubcommand::Restore(args) => args.json,
                PhotoSubcommand::Requeue(args) => args.json,
            },
        }
    }
}

#[derive(Debug, Args, Default)]
pub struct AppArgs {
    #[arg(long, help = "Start Desktop Studio minimized to the system tray")]
    pub minimized: bool,
    #[arg(long, hide = true)]
    pub gui_host: bool,
}

#[derive(Debug, Args)]
pub struct SyncArgs {
    #[arg(long, action = clap::ArgAction::Append, help = "Only sync these albums")]
    pub album: Vec<String>,
    #[arg(long, help = "Comma-separated Weibo UIDs to sync")]
    pub uids: Option<String>,
    #[arg(long, help = "Maximum image-wall pages per account (0 = unlimited)")]
    pub wall_pages: Option<i64>,
    #[arg(
        long,
        help = "Trigger sync inside the background Desktop Studio (launching minimized if needed)"
    )]
    pub background: bool,
    #[arg(long, help = "Run without uploading or mutating remote Google Photos")]
    pub dry_run: bool,
    #[arg(long, help = "Emit machine-readable JSON output")]
    pub json: bool,
}

#[derive(Debug, Args)]
pub struct StopArgs {
    #[arg(
        long,
        help = "Cut remaining post details and post-batch metadata calls short instead of letting them drain"
    )]
    pub force: bool,
    #[arg(long, help = "Emit machine-readable JSON output")]
    pub json: bool,
}

#[derive(Debug, Args, Default)]
pub struct JsonFlagArgs {
    #[arg(long, help = "Emit machine-readable JSON output")]
    pub json: bool,
}

#[derive(Debug, Args)]
pub struct ResetAccountArgs {
    #[arg(long, action = clap::ArgAction::Append, required = true, help = "Weibo UID(s) (repeatable or CSV)")]
    pub uid: Vec<String>,
    #[arg(long, value_enum, default_value_t = ResetAccountModeArg::Discovery)]
    pub mode: ResetAccountModeArg,
    #[arg(long, help = "Preview affected counts without modifying state.sqlite3")]
    pub dry_run: bool,
    #[arg(long, help = "Emit machine-readable JSON output")]
    pub json: bool,
}

#[derive(Debug, Args)]
pub struct FindUidArgs {
    pub queries: Vec<String>,
    #[arg(long, help = "Filter to Blue-V organization accounts")]
    pub org: bool,
    #[arg(long, action = clap::ArgAction::Append, help = "Look up specific UID(s)")]
    pub uid: Vec<String>,
    #[arg(long, default_value_t = w2g_weibo::find_uid::DEFAULT_FIND_UID_LIMIT)]
    pub limit: usize,
    #[arg(
        long,
        action = clap::ArgAction::Append,
        help = "Search a profile's own posts for keyword(s) (requires --uid); repeatable, comma-separated"
    )]
    pub search_posts: Vec<String>,
    #[arg(
        long,
        help = "Max own posts scanned per UID for --search-posts (default 200, max 1000)"
    )]
    pub post_limit: Option<usize>,
    #[arg(long, help = "Emit machine-readable JSON output")]
    pub json: bool,
}

#[derive(Debug, Args)]
pub struct WeiboFollowArgs {
    #[arg(long, action = clap::ArgAction::Append)]
    pub uid: Vec<String>,
    #[arg(long, action = clap::ArgAction::Append)]
    pub album: Vec<String>,
    #[arg(long)]
    pub follow: bool,
    #[arg(long)]
    pub limit: Option<usize>,
    #[arg(long, help = "Emit machine-readable JSON output")]
    pub json: bool,
}

#[derive(Debug, Args)]
pub struct SinoVietnameseArgs {
    pub text: String,
    #[arg(long)]
    pub reverse: bool,
    #[arg(long, value_enum, default_value_t = HanModeArg::Traditional)]
    pub han_mode: HanModeArg,
    #[arg(long, help = "Emit machine-readable JSON output")]
    pub json: bool,
}

#[derive(Debug, Args)]
pub struct SetCoversArgs {
    #[arg(long, action = clap::ArgAction::Append)]
    pub album: Vec<String>,
    #[arg(long)]
    pub dry_run: bool,
    #[arg(long, help = "Re-apply covers even when already applied")]
    pub force: bool,
    #[arg(long, help = "Emit machine-readable JSON output")]
    pub json: bool,
}

#[derive(Debug, Args)]
pub struct SetSortOrderArgs {
    #[arg(long, action = clap::ArgAction::Append)]
    pub album: Vec<String>,
    #[arg(long)]
    pub dry_run: bool,
    #[arg(long, help = "Emit machine-readable JSON output")]
    pub json: bool,
}

#[derive(Debug, Args)]
pub struct DryRunArgs {
    #[arg(long)]
    pub dry_run: bool,
    #[arg(long, help = "Emit machine-readable JSON output")]
    pub json: bool,
}

#[derive(Debug, Args, Default)]
pub struct SearchTrashArgs {
    #[arg(
        long,
        action = clap::ArgAction::Append,
        help = "Only match uploaded photos in these albums (repeatable or CSV)"
    )]
    pub album: Vec<String>,
    #[arg(
        long,
        action = clap::ArgAction::Append,
        help = "Skip uploaded photos in these albums (repeatable or CSV)"
    )]
    pub exclude_album: Vec<String>,
    #[arg(long)]
    pub dry_run: bool,
    #[arg(long, help = "Emit machine-readable JSON output")]
    pub json: bool,
}

#[derive(Debug, Args)]
pub struct RestoreTrashArgs {
    #[arg(
        long,
        required = true,
        action = clap::ArgAction::Append,
        help = "Search keyword or collection label to restore (repeatable)"
    )]
    pub keyword: Vec<String>,
    #[arg(long)]
    pub dry_run: bool,
    #[arg(long, help = "Emit machine-readable JSON output")]
    pub json: bool,
}

#[derive(Debug, Args)]
pub struct AlbumCmdArgs {
    #[command(subcommand)]
    pub action: AlbumSubcommand,
}

#[derive(Debug, Subcommand)]
pub enum AlbumSubcommand {
    /// List configured albums in `state.sqlite3`, optionally filtered.
    List(AlbumListArgs),
    /// Add, update, or rename a configured album entry in `state.sqlite3`.
    Set(AlbumSetArgs),
    /// Remove a configured album entry from `state.sqlite3`.
    Remove(AlbumRemoveArgs),
    /// Inspect uploaded photo counts, per-year distribution, and overflow shards.
    Shards(AlbumShardsArgs),
    /// Split or rebalance oversized albums into year-range archive shards (`<Name> <Start>–<End>`).
    Split(AlbumSplitArgs),
    /// List or delete superseded Google Photos albums that `state.sqlite3` no longer references.
    PruneShells(AlbumPruneShellsArgs),
    /// Remove specific photos from a Google Photos album (the photos stay in the library).
    RemoveItems(AlbumRemoveItemsArgs),
}

#[derive(Debug, Args)]
pub struct AlbumListArgs {
    #[arg(
        long,
        value_name = "TEXT",
        help = "Only show albums whose name, Han name, or UID contains this text (case-insensitive)"
    )]
    pub filter: Option<String>,
    #[arg(
        long,
        value_name = "N",
        help = "Show at most N albums; JSON still reports the full matched total"
    )]
    pub limit: Option<usize>,
    #[arg(long, help = "Emit machine-readable JSON output")]
    pub json: bool,
}

#[derive(Debug, Args)]
pub struct AlbumShardsArgs {
    #[arg(
        long,
        action = clap::ArgAction::Append,
        help = "Filter to specific album(s) (repeatable or CSV)"
    )]
    pub album: Vec<String>,
    #[arg(
        long,
        help = "Only show albums with at least this many total uploaded photos"
    )]
    pub min_uploaded: Option<usize>,
    #[arg(long, help = "Include per-year uploaded photo breakdown")]
    pub by_year: bool,
    #[arg(long, help = "Emit machine-readable JSON output")]
    pub json: bool,
}

#[derive(Debug, Args)]
pub struct AlbumSplitArgs {
    #[arg(
        long,
        action = clap::ArgAction::Append,
        help = "Only evaluate specific album(s) (repeatable or CSV)"
    )]
    pub album: Vec<String>,
    #[arg(
        long,
        default_value_t = ALBUM_SPLIT_THRESHOLD,
        help = "Primary album item threshold before archiving older years"
    )]
    pub threshold: usize,
    #[arg(
        long,
        help = "Rebalance all years from scratch (including existing shards)"
    )]
    pub rebalance: bool,
    #[arg(
        long,
        help = "Recreate shards on eligible splits, ignoring verified kept shards and keeping the primary; unchanged layouts need --rebalance (escape hatch)"
    )]
    pub rebuild: bool,
    #[arg(
        long,
        help = "Preview planned shards without mutating Google Photos or state.sqlite3"
    )]
    pub dry_run: bool,
    #[arg(long, help = "Emit machine-readable JSON output")]
    pub json: bool,
}

#[derive(Debug, Args)]
pub struct AlbumPruneShellsArgs {
    #[arg(
        long,
        action = clap::ArgAction::Append,
        help = "Only prune these album(s) (repeatable or CSV)"
    )]
    pub album: Vec<String>,
    #[arg(
        long,
        help = "Delete the stale Google Photos albums (default: preview only)"
    )]
    pub apply: bool,
    #[arg(long, help = "Emit machine-readable JSON output")]
    pub json: bool,
}

#[derive(Debug, Args)]
pub struct AlbumSetArgs {
    #[arg(long, required = true, help = "Album name (e.g. Sino-Vietnamese name)")]
    pub name: String,
    #[arg(long, help = "Optional Chinese Han name")]
    pub han: Option<String>,
    #[arg(
        long,
        required = true,
        action = clap::ArgAction::Append,
        help = "Weibo UID(s) (comma-separated or repeatable)"
    )]
    pub uids: Vec<String>,
    #[arg(long, help = "Existing album name to rename from")]
    pub rename_from: Option<String>,
    #[arg(long, help = "Emit machine-readable JSON output")]
    pub json: bool,
}

#[derive(Debug, Args)]
pub struct AlbumRemoveItemsArgs {
    /// Album name whose items are removed.
    #[arg(long, required = true, help = "Album name whose items are removed")]
    pub album: String,
    #[arg(
        long = "dedup-key",
        required = true,
        action = clap::ArgAction::Append,
        help = "Photo dedup key(s) to remove from the album (repeatable or CSV)"
    )]
    pub dedup_key: Vec<String>,
    #[arg(
        long,
        help = "Actually remove the items from the Google Photos album (default: preview only)"
    )]
    pub apply: bool,
    #[arg(long, help = "Emit machine-readable JSON output")]
    pub json: bool,
}

#[derive(Debug, Args)]
pub struct AlbumRemoveArgs {
    #[arg(long, required = true, help = "Exact album name to remove")]
    pub name: String,
    #[arg(long, help = "Emit machine-readable JSON output")]
    pub json: bool,
}

#[derive(Debug, Clone, Copy, ValueEnum)]
pub enum PhotoSortOrderArg {
    Newest,
    Oldest,
    Uploads,
    Score,
}

impl From<PhotoSortOrderArg> for PhotoSortOrder {
    fn from(value: PhotoSortOrderArg) -> Self {
        match value {
            PhotoSortOrderArg::Newest => Self::Newest,
            PhotoSortOrderArg::Oldest => Self::Oldest,
            PhotoSortOrderArg::Uploads => Self::Uploads,
            PhotoSortOrderArg::Score => Self::Score,
        }
    }
}

#[derive(Debug, Args)]
pub struct PhotoCmdArgs {
    #[command(subcommand)]
    pub action: PhotoSubcommand,
}

#[derive(Debug, Subcommand)]
pub enum PhotoSubcommand {
    /// List or filter photos stored in `state.sqlite3` (read-only).
    List(PhotoListArgs),
    /// Show full stored metadata and Weibo URL for one photo (read-only).
    Show(PhotoShowArgs),
    /// Set one uploaded photo as its album's cover in `state.sqlite3`.
    SetCover(PhotoSetCoverArgs),
    /// Move selected uploaded photos to Google Photos Trash and mark them `trashed`.
    Trash(PhotoNoteActionArgs),
    /// Move selected uploaded photos to Google Photos Archive (`archive:<note>`).
    Archive(PhotoNoteActionArgs),
    /// Remove selected uploaded photos from Google Photos Archive and clear `archive:*` notes.
    Unarchive(PhotoTargetArgs),
    /// Restore selected `trashed` photos from Google Photos Bin back to `uploaded`.
    Restore(PhotoTargetArgs),
    /// Reset rejected/failed photos of a given status back to pending for re-screening.
    Requeue(PhotoRequeueArgs),
}

#[derive(Debug, Args)]
pub struct PhotoListArgs {
    #[arg(long, help = "Filter by album name")]
    pub album: Option<String>,
    #[arg(long, help = "Filter by Weibo account UID")]
    pub uid: Option<String>,
    #[arg(
        long,
        help = "Filter by photo status (e.g. uploaded, pending, trashed, failed)"
    )]
    pub status: Option<String>,
    #[arg(long, help = "Filter to photos belonging to a single Weibo post ID")]
    pub post_id: Option<String>,
    #[arg(long, help = "Search photo note text (same as note:<term>)")]
    pub q: Option<String>,
    #[arg(long, value_enum, default_value_t = PhotoSortOrderArg::Newest, help = "Sort order")]
    pub order: PhotoSortOrderArg,
    #[arg(long, default_value_t = 1, help = "1-based page number")]
    pub page: i64,
    #[arg(
        long,
        visible_alias = "limit",
        default_value_t = 20,
        help = "Items per page (1..=200)"
    )]
    pub per_page: i64,
    #[arg(long, help = "Emit machine-readable JSON output")]
    pub json: bool,
}

#[derive(Debug, Args)]
pub struct PhotoShowArgs {
    #[arg(long, required = true, help = "Weibo photo PID")]
    pub pid: String,
    #[arg(
        long,
        help = "Weibo account UID (needed only if PID exists under multiple UIDs)"
    )]
    pub uid: Option<String>,
    #[arg(long, help = "Emit machine-readable JSON output")]
    pub json: bool,
}

#[derive(Debug, Args)]
pub struct PhotoSetCoverArgs {
    #[arg(long, required = true, help = "Weibo photo PID")]
    pub pid: String,
    #[arg(
        long,
        help = "Weibo account UID (needed only if PID exists under multiple UIDs)"
    )]
    pub uid: Option<String>,
    #[arg(
        long,
        help = "Preview the resolved album and media key without writing the pick"
    )]
    pub dry_run: bool,
    #[arg(long, help = "Emit machine-readable JSON output")]
    pub json: bool,
}

#[derive(Debug, Args)]
pub struct PhotoTargetArgs {
    #[arg(long, action = clap::ArgAction::Append, help = "Weibo photo PID (repeatable or CSV)")]
    pub pid: Vec<String>,
    #[arg(long, action = clap::ArgAction::Append, help = "Explicit UID:PID target (repeatable or CSV)")]
    pub target: Vec<String>,
    #[arg(long, action = clap::ArgAction::Append, help = "Target all photos in Weibo post ID(s) (repeatable or CSV)")]
    pub post_id: Vec<String>,
    #[arg(long, help = "Optional UID scope/disambiguator for --pid or --post-id")]
    pub uid: Option<String>,
    #[arg(long, help = "Read PID or UID:PID targets one per line from stdin")]
    pub stdin: bool,
    #[arg(
        long,
        help = "Preview eligibility without mutating Google Photos or state.sqlite3"
    )]
    pub dry_run: bool,
    #[arg(long, help = "Emit machine-readable JSON output")]
    pub json: bool,
}

#[derive(Debug, Args)]
pub struct PhotoNoteActionArgs {
    #[command(flatten)]
    pub targets: PhotoTargetArgs,
    #[arg(
        long,
        help = "Optional audit note recorded in state.sqlite3 (default: manual / archive:manual)"
    )]
    pub note: Option<String>,
}

#[derive(Debug, Args)]
pub struct PhotoRequeueArgs {
    #[arg(
        long,
        required = true,
        help = "Rejected or failed photo status to requeue (e.g. no_face, multi_face, invalid_ratio, gif, duplicate, failed)"
    )]
    pub status: String,
    #[arg(long, help = "Restrict requeue to photos in this album")]
    pub album: Option<String>,
    #[arg(long, help = "Restrict requeue to photos from this Weibo UID")]
    pub uid: Option<String>,
    #[arg(
        long,
        help = "Preview matched photo/account counts without mutating state.sqlite3"
    )]
    pub dry_run: bool,
    #[arg(long, help = "Emit machine-readable JSON output")]
    pub json: bool,
}

#[derive(Debug, Clone, Copy, ValueEnum)]
pub enum AuthTargetArg {
    /// Google Photos mobile auth payload (`GP_AUTH_DATA`).
    GpAuth,
    /// Optional personal Weibo session cookies (`WEIBO_COOKIE`).
    WeiboCookie,
}

#[derive(Debug, Clone, Copy, ValueEnum)]
pub enum AuthClearTargetArg {
    /// Google Photos mobile auth payload (`GP_AUTH_DATA`).
    GpAuth,
    /// Optional personal Weibo session cookies (`WEIBO_COOKIE`).
    WeiboCookie,
    /// Both `GP_AUTH_DATA` and `WEIBO_COOKIE`.
    All,
}

#[derive(Debug, Args)]
pub struct AuthCmdArgs {
    #[command(subcommand)]
    pub action: AuthSubcommand,
}

#[derive(Debug, Subcommand)]
pub enum AuthSubcommand {
    /// Show local credential readiness and source (OS keyring vs process environment).
    Status(JsonFlagArgs),
    /// Read a credential from stdin, normalize essential fields/cookies, and save to the OS keyring.
    Set(AuthSetArgs),
    /// Remove stored credentials from the OS keyring.
    Clear(AuthClearArgs),
}

#[derive(Debug, Args)]
pub struct AuthSetArgs {
    #[arg(value_enum, help = "Credential to store (gp-auth or weibo-cookie)")]
    pub target: AuthTargetArg,
    #[arg(long, help = "Emit machine-readable JSON output")]
    pub json: bool,
}

#[derive(Debug, Args)]
pub struct AuthClearArgs {
    #[arg(
        value_enum,
        help = "Credential to remove (gp-auth, weibo-cookie, or all)"
    )]
    pub target: AuthClearTargetArg,
    #[arg(long, help = "Emit machine-readable JSON output")]
    pub json: bool,
}

/// Parse an explicit argv slice and dispatch it with injectable stdout/stderr streams (used by tests).
pub fn run_with_args_io<I, T>(args: I, out: &mut dyn Write, err: &mut dyn Write) -> i32
where
    I: IntoIterator<Item = T>,
    T: Into<OsString> + Clone,
{
    match Cli::try_parse_from(args) {
        Ok(cli) => dispatch_with_io(&cli, out, err),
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
