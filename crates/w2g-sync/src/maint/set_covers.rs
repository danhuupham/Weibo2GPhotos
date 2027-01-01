//! Headless Google Photos album cover application service (`set-covers`) via `GP_AUTH_DATA`.

use std::collections::HashSet;
use std::path::Path;
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

use w2g_core::config_profiles::parse_csv_values;
use w2g_core::datetime::format_album_shard_title;
use w2g_core::lock_mutex;
use w2g_core::logging::{LogFieldValue, log_warn};
use w2g_core::shutdown::StopEvent;
use w2g_db::{AlbumCoverRecord, AlbumShardRecord, CoverPickStatus, DbAccess, DbError, ReadOnlyDb};
use w2g_gphotos::collections::{
    DEFAULT_MAX_PAGES, confirm_album_cover_with_stop, find_album_item_by_dedup_with_stop,
    find_album_item_with_stop, set_album_cover_with_stop,
};
use w2g_gphotos::error::{RpcError, as_auth_expired_error, is_auth_failure};
use w2g_gphotos::rpc::client::GPhotosClient;

use crate::maint::error::MaintError;

/// Studio scope expressed as a logical database identity, not a display-title filter.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ExactCoverScope {
    /// The currently configured profile and its own stored cover targets.
    LogicalAlbum { name: String, album_num: u32 },
    /// One primary or shard slot, using its current pick when the job opens.
    Collection {
        name: String,
        album_num: u32,
        start_year: i32,
    },
    /// Automatic apply of the exact committed Loupe pick to the destination opened with it.
    Pinned {
        name: String,
        title: String,
        album_id: String,
        pick: Box<AlbumCoverRecord>,
    },
}

impl ExactCoverScope {
    #[must_use]
    pub fn name(&self) -> &str {
        match self {
            Self::LogicalAlbum { name, .. }
            | Self::Collection { name, .. }
            | Self::Pinned { name, .. } => name,
        }
    }
}

#[derive(Clone, Copy)]
enum CoverScope<'a> {
    Legacy(&'a [String]),
    Exact(&'a ExactCoverScope),
}

type CoverResolution = (Vec<ResolvedCover>, Vec<String>, bool);

/// One resolved album cover update planned from `album_covers` and `state.sqlite3`.
#[derive(Debug, Clone, PartialEq)]
pub struct CoverPlanItem {
    /// Google Photos title of the target: album name or year-shard title.
    pub album_name: String,
    pub album_id: String,
    pub logical_album: String,
    pub primary: bool,
    pub media_key: String,
    pub pid: String,
    pub filename: String,
    pub taken_at: String,
    pub photo_score: f64,
    pub dedup_key: Option<String>,
}

/// Structured outcome returned by [`set_covers_with_stop_and_progress`] and [`set_covers_with_client`].
#[derive(Debug, Clone, Default, PartialEq)]
pub struct SetCoversSummary {
    /// All resolved picks selected for this run (pending + skipped).
    pub planned: Vec<CoverPlanItem>,
    /// Picks applied to Google Photos during this run.
    pub applied: Vec<CoverPlanItem>,
    /// Picks already applied in a previous run and skipped without any RPC.
    pub skipped: Vec<CoverPlanItem>,
    pub unresolved: Vec<String>,
    pub failed: Vec<String>,
    pub no_matching_albums: bool,
}

impl SetCoversSummary {
    /// Return `true` when any selected album was missing, unresolved, or failed to apply.
    #[must_use]
    pub fn has_failures(&self) -> bool {
        self.no_matching_albums || !self.unresolved.is_empty() || !self.failed.is_empty()
    }
}

struct AlbumTargets {
    album_num: u32,
    name: String,
    primary_album_id: String,
    shards: Vec<AlbumShardRecord>,
}

struct ResolvedCover {
    record: AlbumCoverRecord,
    title: String,
    logical_album: String,
    album_id: String,
    primary: bool,
}

type CoverPlan = Vec<(AlbumCoverRecord, CoverPlanItem)>;
type CoverPreparation = (CoverPlan, Vec<String>, bool);

fn load_album_targets(db: &ReadOnlyDb) -> Result<Vec<AlbumTargets>, DbError> {
    let mut targets = Vec::new();
    for row in db.query_albums()? {
        let name = row.album_name;
        let Some(album_num) = db.album_num_for_name(&name)? else {
            continue;
        };
        targets.push(AlbumTargets {
            album_num,
            primary_album_id: db.get_album_id(&name)?.unwrap_or_default(),
            shards: db.get_album_shards(&name)?,
            name,
        });
    }
    Ok(targets)
}

fn resolve_target(targets: &[AlbumTargets], record: &AlbumCoverRecord) -> Option<ResolvedCover> {
    let album = targets.iter().find(|a| a.album_num == record.album_num)?;
    let (title, album_id, primary) = if record.start_year == i32::MIN {
        (album.name.clone(), album.primary_album_id.clone(), true)
    } else {
        let shard = album
            .shards
            .iter()
            .find(|s| s.start_year == record.start_year)?;
        (
            format_album_shard_title(&album.name, shard.start_year, shard.end_year),
            shard.album_id.clone(),
            false,
        )
    };
    if album_id.trim().is_empty() {
        return None;
    }
    Some(ResolvedCover {
        record: record.clone(),
        title,
        logical_album: album.name.clone(),
        album_id,
        primary,
    })
}

fn resolve_legacy_picks(
    db: &ReadOnlyDb,
    album_filters: &[String],
) -> Result<CoverResolution, DbError> {
    let targets = load_album_targets(db)?;
    let wanted: Option<HashSet<String>> =
        (!album_filters.is_empty()).then(|| parse_csv_values(album_filters).into_iter().collect());
    let mut resolved = Vec::new();
    let mut unresolved = Vec::new();
    for record in db.query_album_covers(None)? {
        let Some(cover) = resolve_target(&targets, &record) else {
            unresolved.push(format!(
                "Unresolved album target for pick {}:{} (album #{}, start year {}).",
                record.uid, record.pid, record.album_num, record.start_year
            ));
            continue;
        };
        if let Some(wanted) = &wanted
            && !wanted.contains(&cover.title)
            && !wanted.contains(&cover.logical_album)
        {
            continue;
        }
        resolved.push(cover);
    }
    let no_matching = wanted.is_some() && resolved.is_empty();
    Ok((resolved, unresolved, no_matching))
}

fn resolve_exact_picks(
    db: &ReadOnlyDb,
    name: &str,
    album_num: u32,
    selected_year: Option<i32>,
) -> Result<CoverResolution, MaintError> {
    if db.album_num_for_name(name)? != Some(album_num)
        || (selected_year.is_none()
            && !db
                .list_configured_albums()?
                .iter()
                .any(|album| album.name == name))
    {
        return Err(MaintError::Validation(format!(
            "Local album “{name}” changed or is no longer configured."
        )));
    }
    let targets = [AlbumTargets {
        album_num,
        name: name.to_owned(),
        primary_album_id: db.get_album_id(name)?.unwrap_or_default(),
        shards: db.get_album_shards(name)?,
    }];
    let mut resolved = Vec::new();
    for record in db.query_album_covers(Some(album_num))? {
        if selected_year.is_some_and(|year| year != record.start_year) {
            continue;
        }
        let cover = resolve_target(&targets, &record).ok_or_else(|| {
            MaintError::Validation(format!(
                "A selected cover for “{name}” has no saved Google Photos destination."
            ))
        })?;
        resolved.push(cover);
    }
    let no_matching = resolved.is_empty();
    Ok((resolved, Vec::new(), no_matching))
}

fn prepare_pinned_cover(
    db: &ReadOnlyDb,
    name: &str,
    title: &str,
    album_id: &str,
    pick: &AlbumCoverRecord,
) -> Result<CoverPreparation, MaintError> {
    let Some(dedup_key) = pick
        .dedup_key
        .as_deref()
        .map(str::trim)
        .filter(|key| !key.is_empty())
    else {
        return Err(MaintError::Validation(
            "The selected photo has no saved Google Photos match key. No cover update was sent."
                .to_owned(),
        ));
    };
    let Some(detail) = db.pinned_cover_detail(name, pick, album_id)? else {
        return Err(MaintError::Validation(
            "The cover pick or Google Photos destination changed or is shared. No cover update was sent."
                .to_owned(),
        ));
    };
    let item = CoverPlanItem {
        album_name: title.to_owned(),
        album_id: album_id.to_owned(),
        logical_album: name.to_owned(),
        primary: pick.start_year == i32::MIN,
        media_key: pick.media_key.clone(),
        pid: pick.pid.clone(),
        filename: detail.item.filename.unwrap_or_default(),
        taken_at: detail.item.taken_at.unwrap_or_default(),
        photo_score: detail.item.photo_score,
        dedup_key: Some(dedup_key.to_owned()),
    };
    Ok((vec![(pick.clone(), item)], Vec::new(), false))
}

fn prepare_cover_plan(
    db: &ReadOnlyDb,
    scope: CoverScope<'_>,
) -> Result<CoverPreparation, MaintError> {
    let (resolved, mut unresolved, no_matching) = match scope {
        CoverScope::Legacy(filters) => resolve_legacy_picks(db, filters)?,
        CoverScope::Exact(ExactCoverScope::LogicalAlbum { name, album_num }) => {
            resolve_exact_picks(db, name, *album_num, None)?
        }
        CoverScope::Exact(ExactCoverScope::Collection {
            name,
            album_num,
            start_year,
        }) => resolve_exact_picks(db, name, *album_num, Some(*start_year))?,
        CoverScope::Exact(ExactCoverScope::Pinned {
            name,
            title,
            album_id,
            pick,
        }) => return prepare_pinned_cover(db, name, title, album_id, pick),
    };
    // Every selected destination must belong exclusively to its saved slot.
    // Resolve the entire requested scope before any worker or RPC starts;
    // a legacy title filter still excludes unrelated picks.
    for cover in &resolved {
        let year = (!cover.primary).then_some(cover.record.start_year);
        let name = cover.logical_album.as_str();
        if let Some(owner) = db.conflicting_album_binding(&cover.album_id, Some((name, year)))? {
            return Err(MaintError::Validation(format!(
                "A saved destination for “{name}” is also bound to {owner:?}; no covers were applied."
            )));
        }
    }
    let (plan, plan_unresolved) = build_cover_plan(&resolved, db)?;
    unresolved.extend(plan_unresolved);
    Ok((plan, unresolved, no_matching))
}

fn build_cover_plan(
    resolved: &[ResolvedCover],
    db: &ReadOnlyDb,
) -> Result<(CoverPlan, Vec<String>), DbError> {
    let mut plan = Vec::new();
    let mut unresolved = Vec::new();
    for cover in resolved {
        let row = db.find_uploaded_by_media_key(&cover.logical_album, &cover.record.media_key)?;
        let Some(row) = row.into_iter().next() else {
            unresolved.push(format!(
                "Unresolved cover for '{}': media_key {} not found in uploaded photos.",
                cover.title, cover.record.media_key
            ));
            continue;
        };
        // Without a dedup key the album scan can never match (the DB media key
        // is not an album item id), so fail here instead of paging the album.
        let dedup_key = cover
            .record
            .dedup_key
            .clone()
            .or_else(|| row.dedup_key.clone())
            .map(|key| key.trim().to_owned())
            .filter(|key| !key.is_empty());
        let Some(dedup_key) = dedup_key else {
            unresolved.push(format!(
                "Unresolved cover for '{}': no dedup_key for media_key {}.",
                cover.title, cover.record.media_key
            ));
            continue;
        };
        let item = CoverPlanItem {
            album_name: cover.title.clone(),
            album_id: cover.album_id.clone(),
            logical_album: cover.logical_album.clone(),
            primary: cover.primary,
            media_key: cover.record.media_key.clone(),
            pid: cover.record.pid.clone(),
            filename: row.filename.unwrap_or_default(),
            taken_at: row.taken_at.unwrap_or_default(),
            photo_score: row.photo_score,
            dedup_key: Some(dedup_key),
        };
        plan.push((cover.record.clone(), item));
    }
    Ok((plan, unresolved))
}

/// Progress sink invoked after each pending cover finishes: `(done, total, album title)`.
pub type CoverProgress<'a> = &'a (dyn Fn(usize, usize, &str) + Send + Sync + 'a);

#[derive(Clone, Copy)]
struct RunOpts<'a> {
    sleep_enabled: bool,
    stop_event: Option<&'a StopEvent>,
    force: bool,
    progress: Option<CoverProgress<'a>>,
}

/// Apply chosen covers from `state.sqlite3` to Google Photos albums using `GP_AUTH_DATA`;
/// stops between albums when `stop_event` is set, can force re-apply already-applied
/// picks, and reports per-cover progress through `progress`.
pub fn set_covers_with_stop_and_progress(
    gp_auth_data: &str,
    db_path: &Path,
    album_filters: &[String],
    dry_run: bool,
    stop_event: Option<&StopEvent>,
    force: bool,
    progress: Option<CoverProgress<'_>>,
) -> Result<SetCoversSummary, MaintError> {
    set_covers_with_client_and_stop(
        db_path,
        CoverScope::Legacy(album_filters),
        dry_run,
        None,
        gp_auth_data,
        RunOpts {
            sleep_enabled: true,
            stop_event,
            force,
            progress,
        },
    )
}

fn apply_one_album_cover(
    client_ref: &GPhotosClient,
    item: &CoverPlanItem,
    sleep_enabled: bool,
    stop_event: Option<&StopEvent>,
    pinned: bool,
) -> Result<Option<String>, RpcError> {
    let (found_item, current_cover) = if pinned {
        let Some(dedup_key) = item.dedup_key.as_deref().filter(|key| !key.is_empty()) else {
            return Ok(None);
        };
        let (candidate, current) = find_album_item_by_dedup_with_stop(
            client_ref,
            &item.album_id,
            dedup_key,
            DEFAULT_MAX_PAGES,
            stop_event,
        )?;
        (
            candidate.filter(|photo| photo.dedup_key == dedup_key),
            current,
        )
    } else {
        find_album_item_with_stop(
            client_ref,
            &item.album_id,
            item.dedup_key.as_deref(),
            &item.media_key,
            DEFAULT_MAX_PAGES,
            stop_event,
        )?
    };
    let Some(album_photo) = found_item else {
        log_warn(
            "maintenance.set_covers",
            Some("cover_item_missing"),
            &[
                ("album", LogFieldValue::from(item.album_name.as_str())),
                ("album_id", LogFieldValue::from(item.album_id.as_str())),
            ],
            &format!(
                "Could not find chosen cover '{}' inside album '{}'.",
                item.filename, item.album_name
            ),
        );
        return Ok(None);
    };
    if current_cover.as_deref() == Some(album_photo.photo_id.as_str()) {
        return Ok(Some(album_photo.photo_id));
    }
    if !set_album_cover_with_stop(
        client_ref,
        &item.album_id,
        &album_photo,
        sleep_enabled,
        stop_event,
    )? {
        return Ok(None);
    }
    if confirm_album_cover_with_stop(
        client_ref,
        &item.album_id,
        &album_photo.photo_id,
        sleep_enabled,
        stop_event,
    )? {
        Ok(Some(album_photo.photo_id))
    } else {
        Ok(None)
    }
}

/// Apply chosen covers using an optional injected [`GPhotosClient`] (for tests).
pub fn set_covers_with_client(
    db_path: &Path,
    album_filters: &[String],
    dry_run: bool,
    gp_client: Option<&GPhotosClient>,
    gp_auth_data: &str,
    sleep_enabled: bool,
) -> Result<SetCoversSummary, MaintError> {
    set_covers_with_client_and_progress(
        db_path,
        album_filters,
        dry_run,
        gp_client,
        gp_auth_data,
        sleep_enabled,
        None,
        false,
        None,
    )
}

/// [`set_covers_with_client`] variant with stop, force, and progress control (for tests).
pub fn set_covers_with_client_and_progress(
    db_path: &Path,
    album_filters: &[String],
    dry_run: bool,
    gp_client: Option<&GPhotosClient>,
    gp_auth_data: &str,
    sleep_enabled: bool,
    stop_event: Option<&StopEvent>,
    force: bool,
    progress: Option<CoverProgress<'_>>,
) -> Result<SetCoversSummary, MaintError> {
    set_covers_with_client_and_stop(
        db_path,
        CoverScope::Legacy(album_filters),
        dry_run,
        gp_client,
        gp_auth_data,
        RunOpts {
            sleep_enabled,
            stop_event,
            force,
            progress,
        },
    )
}

/// Preview or apply only the selected Studio album/slot. An injected client
/// supports offline workflow tests; neither mode uses legacy display-title matching.
pub fn set_exact_covers_with_client_and_progress(
    db_path: &Path,
    scope: &ExactCoverScope,
    dry_run: bool,
    gp_client: Option<&GPhotosClient>,
    gp_auth_data: &str,
    sleep_enabled: bool,
    stop_event: Option<&StopEvent>,
    force: bool,
    progress: Option<CoverProgress<'_>>,
) -> Result<SetCoversSummary, MaintError> {
    set_covers_with_client_and_stop(
        db_path,
        CoverScope::Exact(scope),
        dry_run,
        gp_client,
        gp_auth_data,
        RunOpts {
            sleep_enabled,
            stop_event,
            force,
            progress,
        },
    )
}

fn record_failure(
    writer: &w2g_db::SyncDatabase,
    record: &AlbumCoverRecord,
    pinned_album_id: Option<&str>,
    error: &str,
) -> Result<(), MaintError> {
    let _ = match pinned_album_id {
        Some(album_id) => writer
            .albums
            .finish_pinned_cover(record, album_id, Err(error))?,
        None => writer.albums.mark_cover_failed(record, error)?,
    };
    Ok(())
}

/// Number of albums applied concurrently; cover mutations share a per-user
/// backend lock, so stay well below the caption workers.
const COVER_WORKERS: usize = 4;

fn is_already_applied(record: &AlbumCoverRecord, item: &CoverPlanItem) -> bool {
    record.status(&item.album_id) == CoverPickStatus::Applied && record.last_error.is_none()
}

/// Split a resolved plan into (all planned, pending RPC work, already-applied skips).
fn partition_plan(
    plan: CoverPlan,
    force: bool,
) -> (
    Vec<CoverPlanItem>,
    Vec<(AlbumCoverRecord, CoverPlanItem)>,
    Vec<CoverPlanItem>,
) {
    let mut planned = Vec::with_capacity(plan.len());
    let mut pending = Vec::new();
    let mut skipped = Vec::new();
    for (record, item) in plan {
        planned.push(item.clone());
        if !force && is_already_applied(&record, &item) {
            skipped.push(item);
        } else {
            pending.push((record, item));
        }
    }
    (planned, pending, skipped)
}

enum CoverOutcome {
    Applied(String),
    NotApplied,
    Failed(String),
}

struct IndexedOutcome {
    index: usize,
    record: AlbumCoverRecord,
    item: CoverPlanItem,
    outcome: CoverOutcome,
}

fn note_abort(slot: &Mutex<Option<RpcError>>, flag: &AtomicBool, err: RpcError) {
    flag.store(true, Ordering::SeqCst);
    let mut guard = lock_mutex(slot);
    if guard.is_none() {
        *guard = Some(err);
    }
}

/// Apply every pending cover on a small worker pool, buffering outcomes for the
/// caller-thread CAS flush. Returns outcomes in plan order plus the first
/// abort/auth error, if any worker hit one.
fn run_cover_workers(
    client_ref: &GPhotosClient,
    pending: Vec<(AlbumCoverRecord, CoverPlanItem)>,
    sleep_enabled: bool,
    stop_event: Option<&StopEvent>,
    progress: Option<CoverProgress<'_>>,
    pinned: bool,
) -> (Vec<IndexedOutcome>, Option<RpcError>) {
    let total = pending.len();
    let indexed: Vec<(usize, AlbumCoverRecord, CoverPlanItem)> = pending
        .into_iter()
        .enumerate()
        .map(|(index, (record, item))| (index, record, item))
        .collect();
    let workers = COVER_WORKERS.min(total.max(1));
    let mut chunks: Vec<Vec<(usize, AlbumCoverRecord, CoverPlanItem)>> =
        (0..workers).map(|_| Vec::new()).collect();
    for (position, item) in indexed.into_iter().enumerate() {
        chunks[position % workers].push(item);
    }
    chunks.retain(|chunk| !chunk.is_empty());
    let outcomes: Mutex<Vec<IndexedOutcome>> = Mutex::new(Vec::new());
    let abort_slot: Mutex<Option<RpcError>> = Mutex::new(None);
    let abort_flag = AtomicBool::new(false);
    let done = AtomicUsize::new(0);
    std::thread::scope(|scope| {
        for chunk in chunks {
            scope.spawn(|| {
                for (index, record, item) in chunk {
                    if abort_flag.load(Ordering::SeqCst)
                        || stop_event.is_some_and(StopEvent::is_set)
                    {
                        break;
                    }
                    let outcome = match apply_one_album_cover(
                        client_ref,
                        &item,
                        sleep_enabled,
                        stop_event,
                        pinned,
                    ) {
                        Ok(Some(cover_id)) => CoverOutcome::Applied(cover_id),
                        Ok(None) => CoverOutcome::NotApplied,
                        Err(err)
                            if matches!(err, RpcError::Aborted(_)) || is_auth_failure(&err) =>
                        {
                            note_abort(&abort_slot, &abort_flag, err);
                            break;
                        }
                        Err(err) => CoverOutcome::Failed(err.to_string()),
                    };
                    let finished = done.fetch_add(1, Ordering::SeqCst) + 1;
                    if let Some(report) = progress {
                        report(finished, total, &item.album_name);
                    }
                    lock_mutex(&outcomes).push(IndexedOutcome {
                        index,
                        record,
                        item,
                        outcome,
                    });
                }
            });
        }
    });
    let mut drained = {
        let mut guard = lock_mutex(&outcomes);
        std::mem::take(&mut *guard)
    };
    drained.sort_by_key(|outcome| outcome.index);
    let abort = lock_mutex(&abort_slot).take();
    (drained, abort)
}

fn flush_cover_outcome(
    writer: &w2g_db::SyncDatabase,
    outcome: IndexedOutcome,
    pinned: bool,
    applied: &mut Vec<CoverPlanItem>,
    failed: &mut Vec<String>,
) -> Result<(), MaintError> {
    let IndexedOutcome {
        record,
        item,
        outcome,
        ..
    } = outcome;
    let pinned_album_id = pinned.then_some(item.album_id.as_str());
    match outcome {
        CoverOutcome::Applied(cover_id) => {
            // A discarded CAS means the pick changed or was remapped while the RPC ran:
            // never stamp the new row or report the old pick as applied.
            let stamped = match pinned_album_id {
                Some(album_id) => {
                    writer
                        .albums
                        .finish_pinned_cover(&record, album_id, Ok(&cover_id))?
                }
                None => writer
                    .albums
                    .mark_cover_applied(&record, &item.album_id, &cover_id)?,
            };
            if stamped {
                applied.push(item);
            } else {
                failed.push(item.album_name);
            }
        }
        CoverOutcome::NotApplied => {
            record_failure(
                writer,
                &record,
                pinned_album_id,
                "the Google Photos cover was not accepted",
            )?;
            failed.push(item.album_name);
        }
        CoverOutcome::Failed(message) => {
            log_warn(
                "maintenance.set_covers",
                Some("cover_rpc_failed"),
                &[
                    ("album", LogFieldValue::from(item.album_name.as_str())),
                    ("error", LogFieldValue::from(message.as_str())),
                ],
                &format!("Failed to apply cover for '{}': {message}", item.album_name),
            );
            record_failure(writer, &record, pinned_album_id, &message)?;
            failed.push(item.album_name);
        }
    }
    Ok(())
}

fn cover_abort_error(err: RpcError) -> MaintError {
    if is_auth_failure(&err) {
        return MaintError::from(as_auth_expired_error(err));
    }
    match err {
        RpcError::Aborted(message) => MaintError::Interrupted(message),
        other => MaintError::from(other),
    }
}

fn set_covers_with_client_and_stop(
    db_path: &Path,
    scope: CoverScope<'_>,
    dry_run: bool,
    gp_client: Option<&GPhotosClient>,
    gp_auth_data: &str,
    opts: RunOpts<'_>,
) -> Result<SetCoversSummary, MaintError> {
    let pinned = matches!(scope, CoverScope::Exact(ExactCoverScope::Pinned { .. }));
    if dry_run {
        let db = DbAccess::open_existing(db_path, true)?;
        let (plan, unresolved, no_matching) = prepare_cover_plan(db.reader(), scope)?;
        if no_matching {
            return Ok(SetCoversSummary {
                no_matching_albums: true,
                ..SetCoversSummary::default()
            });
        }
        let (planned, _pending, skipped) = partition_plan(plan, opts.force || pinned);
        return Ok(SetCoversSummary {
            planned,
            applied: Vec::new(),
            skipped,
            unresolved,
            failed: Vec::new(),
            no_matching_albums: false,
        });
    }

    let db = DbAccess::open_existing(db_path, false)?;
    let (plan, unresolved, no_matching) = prepare_cover_plan(db.reader(), scope)?;
    if no_matching {
        return Ok(SetCoversSummary {
            no_matching_albums: true,
            ..SetCoversSummary::default()
        });
    }
    let (planned, pending, skipped) = partition_plan(plan, opts.force || pinned);
    if pending.is_empty() {
        return Ok(SetCoversSummary {
            planned,
            applied: Vec::new(),
            skipped,
            unresolved,
            failed: Vec::new(),
            no_matching_albums: false,
        });
    }

    let Some(writer) = db.writer() else {
        return Err(MaintError::Other(
            "read-write database access is unavailable.".to_owned(),
        ));
    };
    let owned_client;
    let client_ref = if let Some(c) = gp_client {
        c
    } else {
        owned_client = GPhotosClient::new(gp_auth_data, "", "", None)?;
        &owned_client
    };

    if opts.stop_event.is_some_and(StopEvent::is_set) {
        return Err(MaintError::StoppedBeforeApply("Cover update"));
    }
    let pending_total = pending.len();
    let (outcomes, abort) = run_cover_workers(
        client_ref,
        pending,
        opts.sleep_enabled,
        opts.stop_event,
        opts.progress,
        pinned,
    );
    let processed = outcomes.len();
    let mut applied = Vec::new();
    let mut failed = Vec::new();
    let mut db_error: Option<MaintError> = None;
    for outcome in outcomes {
        if let Err(err) = flush_cover_outcome(writer, outcome, pinned, &mut applied, &mut failed)
            && db_error.is_none()
        {
            db_error = Some(err);
        }
    }
    if let Some(err) = db_error {
        return Err(err.incomplete_apply("Cover update", applied.len()));
    }
    let stopped = processed < pending_total && opts.stop_event.is_some_and(StopEvent::is_set);
    let error = abort.map(cover_abort_error).or_else(|| {
        stopped.then(|| MaintError::Interrupted("Album cover application cancelled.".to_owned()))
    });
    if let Some(err) = error {
        return Err(if processed == 0 {
            err
        } else {
            err.incomplete_apply("Cover update", applied.len())
        });
    }

    Ok(SetCoversSummary {
        planned,
        applied,
        skipped,
        unresolved,
        failed,
        no_matching_albums: false,
    })
}
