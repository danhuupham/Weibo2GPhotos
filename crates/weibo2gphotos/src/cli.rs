//! Unified Clap CLI parser and process entrypoints.

mod album_binding;
pub(crate) mod album_shards;
pub(crate) mod auth;
pub(crate) mod commands;
pub(crate) mod covers;
pub(crate) mod dispatch;
pub(crate) mod foreground;
mod headless;
pub mod maintenance;
pub(crate) mod photo;
mod schedule;
pub mod weibo;

use std::ffi::OsString;
use std::io::{self, Write};
use std::path::PathBuf;
use std::process::ExitCode;

use clap::{Args, Parser, Subcommand, ValueEnum};
use w2g_core::constants::ALBUM_SPLIT_THRESHOLD;
use w2g_db::{PhotoSortOrder, ResetMode};
use w2g_desktop::services::sino_vietnamese::HanMode;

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
    /// Launch Desktop Studio (Windows, or a Linux build with gpui-studio).
    #[cfg_attr(windows, doc = " This is the default command on Windows.")]
    App(AppArgs),
    /// Discover Weibo posts, screen photos, and upload to Google Photos.
    ///
    /// Moving displaced duplicates to Trash requires `safety.trash_displaced_duplicates`.
    Sync(SyncArgs),
    /// Request Desktop Studio to stop its active job. Stop foreground services via their terminal or service manager.
    Stop(StopArgs),
    /// Ask the running Desktop Studio to shut down gracefully.
    Quit(OutputArgs),
    /// Check the live feed or run a foreground watcher without Studio.
    Watch(headless::WatchArgs),
    /// Inspect, configure, or run the built-in sync schedules.
    Schedule(schedule::ScheduleArgs),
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
    /// Inspect Google Photos and Weibo credentials (set and clear on Windows).
    Auth(AuthCmdArgs),
    /// List, inspect, trash, archive, unarchive, or restore individual photos (AI-Agent friendly).
    Photo(PhotoCmdArgs),
}

impl Commands {
    const fn output_format(&self) -> Option<OutputFormat> {
        match self {
            Self::App(_) => return None,
            Self::Sync(args) => &args.output,
            Self::Stop(args) => &args.output,
            Self::Watch(args) => args.output(),
            Self::Schedule(args) => args.output(),
            Self::Startup(args) => args.output(),
            Self::Dashboard(args) => &args.output,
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
    #[arg(
        long,
        conflicts_with = "background",
        help = "Inspect local scope, destinations and permissions without starting sync, reading credentials or contacting providers"
    )]
    pub plan: bool,
    #[arg(
        long,
        help = "Run without remote writes; discovery may still update the local queue"
    )]
    pub dry_run: bool,
    #[command(flatten)]
    pub output: OutputArgs,
}

#[derive(Debug, Args)]
pub struct StopArgs {
    #[arg(
        long,
        help = "Cut remaining post details and post-batch metadata calls short instead of letting them drain"
    )]
    pub force: bool,
    #[command(flatten)]
    pub output: OutputArgs,
}

#[derive(Debug, Args, Default)]
#[group(multiple = false)]
pub struct OutputArgs {
    #[arg(long, help = "Emit machine-readable JSON output")]
    json: bool,
    #[arg(long, help = "Emit compact TOON output for AI agents")]
    toon: bool,
}

impl OutputArgs {
    const fn format(&self) -> Option<OutputFormat> {
        if self.toon {
            Some(OutputFormat::Toon)
        } else if self.json {
            Some(OutputFormat::Json)
        } else {
            None
        }
    }
}

/// Structured CLI encodings share the same serializable reports.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OutputFormat {
    Json,
    Toon,
}

impl OutputFormat {
    fn write(
        self,
        out: &mut dyn Write,
        report: &impl serde::Serialize,
    ) -> Result<(), crate::error::AppError> {
        let text = match self {
            Self::Json => serde_json::to_string_pretty(report)?,
            Self::Toon => toon_format::encode_default(report)?,
        };
        writeln!(out, "{text}")?;
        Ok(())
    }
}

#[derive(Debug, Args)]
pub struct ResetAccountArgs {
    #[arg(long, action = clap::ArgAction::Append, required = true, help = "Weibo UID(s) (repeatable or CSV)")]
    pub uid: Vec<String>,
    #[arg(long, value_enum, default_value_t = ResetAccountModeArg::Discovery)]
    pub mode: ResetAccountModeArg,
    #[arg(long, help = "Preview affected counts without modifying state.sqlite3")]
    pub dry_run: bool,
    #[command(flatten)]
    pub output: OutputArgs,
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
    #[command(flatten)]
    pub output: OutputArgs,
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
    #[command(flatten)]
    pub output: OutputArgs,
}

#[derive(Debug, Args)]
pub struct SinoVietnameseArgs {
    pub text: String,
    #[arg(long)]
    pub reverse: bool,
    #[arg(long, value_enum, default_value_t = HanModeArg::Traditional)]
    pub han_mode: HanModeArg,
    #[command(flatten)]
    pub output: OutputArgs,
}

#[derive(Debug, Args)]
pub struct SetCoversArgs {
    #[arg(long, action = clap::ArgAction::Append)]
    pub album: Vec<String>,
    #[arg(long)]
    pub dry_run: bool,
    #[arg(long, help = "Re-apply covers even when already applied")]
    pub force: bool,
    #[command(flatten)]
    pub output: OutputArgs,
}

#[derive(Debug, Args)]
pub struct SetSortOrderArgs {
    #[arg(long, action = clap::ArgAction::Append)]
    pub album: Vec<String>,
    #[arg(long)]
    pub dry_run: bool,
    #[command(flatten)]
    pub output: OutputArgs,
}

#[derive(Debug, Args)]
pub struct DryRunArgs {
    #[arg(long)]
    pub dry_run: bool,
    #[command(flatten)]
    pub output: OutputArgs,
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
    #[command(flatten)]
    pub output: OutputArgs,
}

#[derive(Debug, Args)]
pub struct RestoreTrashArgs {
    #[arg(
        long,
        required = true,
        action = clap::ArgAction::Append,
        help = "Exact search keyword or collection label to restore (repeatable; search: or collection: selects the source type)"
    )]
    pub keyword: Vec<String>,
    #[arg(long)]
    pub dry_run: bool,
    #[command(flatten)]
    pub output: OutputArgs,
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
    /// List ranked uploaded photos that can be picked as album covers.
    CoverCandidates(headless::CoverCandidatesArgs),
    /// Add, update, or rename a configured album entry in `state.sqlite3`.
    Set(AlbumSetArgs),
    /// Preview or explicitly bind a Google Photos destination by ID.
    Bind(album_binding::AlbumBindArgs),
    /// Remove a configured album entry from `state.sqlite3`.
    Remove(AlbumRemoveArgs),
    /// Inspect uploaded photo counts, per-year distribution, and overflow shards.
    Shards(AlbumShardsArgs),
    /// Check and repair photo membership in existing year shards without replacing albums.
    RepairShards(AlbumRepairShardsArgs),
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
        help = "Match album titles, Han names, or UIDs, ignoring case and Vietnamese diacritics"
    )]
    pub filter: Option<String>,
    #[arg(
        long,
        value_name = "N",
        help = "Show at most N albums (JSON and TOON include the full matched total)"
    )]
    pub limit: Option<usize>,
    #[command(flatten)]
    pub output: OutputArgs,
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
    #[command(flatten)]
    pub output: OutputArgs,
}

#[derive(Debug, Args)]
pub struct AlbumRepairShardsArgs {
    /// Exact name of one local album with saved year shards.
    #[arg(long)]
    pub album: String,
    /// Add missing memberships and detach misplaced photos after verification.
    #[arg(long)]
    pub apply: bool,
    #[command(flatten)]
    pub output: OutputArgs,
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
    #[command(flatten)]
    pub output: OutputArgs,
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
    #[command(flatten)]
    pub output: OutputArgs,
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
    #[command(flatten)]
    pub output: OutputArgs,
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
    #[command(flatten)]
    pub output: OutputArgs,
}

#[derive(Debug, Args)]
pub struct AlbumRemoveArgs {
    #[arg(long, required = true, help = "Exact album name to remove")]
    pub name: String,
    #[command(flatten)]
    pub output: OutputArgs,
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
    /// Download one image preview to a new local file without modifying library state.
    Preview(PhotoPreviewArgs),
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
    #[command(flatten)]
    pub output: OutputArgs,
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
    #[command(flatten)]
    pub output: OutputArgs,
}

#[derive(Debug, Args)]
pub struct PhotoPreviewArgs {
    #[command(flatten)]
    pub photo: PhotoShowArgs,
    #[arg(
        long,
        help = "New local file to write; an existing file is never overwritten"
    )]
    pub file: PathBuf,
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
    #[command(flatten)]
    pub output: OutputArgs,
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
    #[command(flatten)]
    pub output: OutputArgs,
}

#[derive(Debug, Args)]
pub struct PhotoNoteActionArgs {
    #[command(flatten)]
    pub targets: PhotoTargetArgs,
    #[arg(
        long,
        help = "Optional audit note recorded in state.sqlite3 (defaults to the manual action label)"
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
    #[command(flatten)]
    pub output: OutputArgs,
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
    /// Show local credential readiness, source, and whether the backend is writable.
    Status(OutputArgs),
    #[cfg_attr(
        target_os = "linux",
        doc = "Unavailable on Linux: update the read-only mounted credential file at its source."
    )]
    #[cfg_attr(
        not(target_os = "linux"),
        doc = "Read a credential from stdin, normalize essential fields/cookies, and save to the OS keyring."
    )]
    Set(AuthSetArgs),
    #[cfg_attr(
        target_os = "linux",
        doc = "Unavailable on Linux: remove the read-only mounted credential file at its source."
    )]
    #[cfg_attr(
        not(target_os = "linux"),
        doc = "Remove stored credentials from the OS keyring."
    )]
    Clear(AuthClearArgs),
    #[cfg_attr(
        target_os = "linux",
        doc = "Unavailable on Linux: update the read-only mounted credential file at its source."
    )]
    #[cfg_attr(
        not(target_os = "linux"),
        doc = "Sign in to Weibo by scanning a QR code with the Weibo mobile app and save to the OS keyring."
    )]
    QrLogin(OutputArgs),
    #[cfg_attr(
        target_os = "linux",
        doc = "Verify a Google Embedded Setup `oauth_token` with `--dry-run`; saving is unavailable on Linux because mounted credential files are read-only."
    )]
    #[cfg_attr(
        not(target_os = "linux"),
        doc = "Exchange a Google Embedded Setup `oauth_token` cookie from stdin, verify Google Photos access, and save to the OS keyring."
    )]
    GoogleLogin(AuthGoogleLoginArgs),
}

#[derive(Debug, Args)]
pub struct AuthGoogleLoginArgs {
    #[arg(
        long,
        value_name = "EMAIL",
        help = "Require the verified Google account email to match before saving"
    )]
    pub expect_email: Option<String>,
    #[arg(
        long,
        help = "Exchange and verify the oauth_token without saving to the OS keyring"
    )]
    pub dry_run: bool,
    #[command(flatten)]
    pub output: OutputArgs,
}

#[derive(Debug, Args)]
pub struct AuthSetArgs {
    #[arg(value_enum, help = "Credential to store (gp-auth or weibo-cookie)")]
    pub target: AuthTargetArg,
    #[command(flatten)]
    pub output: OutputArgs,
}

#[derive(Debug, Args)]
pub struct AuthClearArgs {
    #[arg(
        value_enum,
        help = "Credential to remove (gp-auth, weibo-cookie, or all)"
    )]
    pub target: AuthClearTargetArg,
    #[command(flatten)]
    pub output: OutputArgs,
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
