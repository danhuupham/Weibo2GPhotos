use std::collections::BTreeMap;
use std::time::Instant;

use w2g_core::logging::{LogFieldValue, log_warn};
use w2g_core::shutdown::StopEvent;
use w2g_db::repair_jobs::{CreatedShardShell, RepairJournal};
use w2g_db::{ReadOnlyDb, SyncDatabase};
use w2g_gphotos::rpc::client::GPhotosClient;

use super::cleanup::{RemovePrimaryCtx, remove_primary_dedups, remove_superseded_shells};
use super::exec::{
    FenceCheck, JournalSink, SplitExecCtx, check_fence, check_stop, execute_album_split_plan_inner,
    or_fenced,
};
use super::plan::{
    plan_album_split_with_reader, resolve_target_album_names, shard_layout_needs_rebalance,
    validate_threshold,
};
use super::probe::collection_members;
use super::resume::{inject_resumed_shells, prune_resumed_journal};
use super::{AlbumSplitPlan, SplitAlbumsSummary};
use crate::maint::error::MaintError;

/// Enqueue a durable repair job for `album_name`. The sync commit path only
/// enqueues; execution happens in the repair executor (Desktop worker or CLI).
pub fn enqueue_album_repair(
    db: &SyncDatabase,
    album_name: &str,
    reason: &str,
) -> Result<w2g_db::AlbumRepairJob, MaintError> {
    Ok(db.repair_jobs.enqueue(album_name, reason)?)
}

/// Whether `album_name`'s shard layout drifted (uncovered year or a shard at the
/// trigger threshold), mirroring the pre-repair check the sync path used inline.
fn album_layout_drifted(
    db: &SyncDatabase,
    album_name: &str,
    threshold: usize,
) -> Result<bool, MaintError> {
    let shards = db.albums.get_album_shards(album_name)?;
    if shards.is_empty() {
        return Ok(false);
    }
    // Never collapse a sharded album whose total no longer warrants shards.
    let by_year: BTreeMap<i32, usize> = db
        .albums
        .count_album_uploaded_years(album_name)?
        .into_iter()
        .collect();
    if by_year.values().sum::<usize>() < threshold {
        return Ok(false);
    }
    let ranges: Vec<(i32, i32)> = shards.iter().map(|s| (s.start_year, s.end_year)).collect();
    Ok(shard_layout_needs_rebalance(&ranges, &by_year, threshold))
}

/// Count items physically present in one remote collection (reconciliation source).
pub(super) fn count_collection_items(
    gp_client: &GPhotosClient,
    album_id: &str,
    stop_event: Option<&StopEvent>,
) -> Result<i64, MaintError> {
    let members = collection_members(gp_client, album_id, None, stop_event)?;
    Ok(i64::try_from(members.len()).unwrap_or(i64::MAX))
}

/// Collection ids (primary first, then shards) whose physical counts this album tracks.
fn album_collection_ids(db: &SyncDatabase, album_name: &str) -> Result<Vec<String>, MaintError> {
    let mut ids = Vec::new();
    if let Some(primary_id) = db.albums.get_album_id(album_name)?
        && !primary_id.trim().is_empty()
    {
        ids.push(primary_id);
    }
    for shard in db.albums.get_album_shards(album_name)? {
        if !shard.album_id.trim().is_empty() && !ids.contains(&shard.album_id) {
            ids.push(shard.album_id);
        }
    }
    Ok(ids)
}

/// Reconcile dirty/untracked physical counts by reading each collection once.
fn reconcile_dirty_physical_counts(
    gp_client: &GPhotosClient,
    db: &SyncDatabase,
    album_name: &str,
    stop_event: Option<&StopEvent>,
) -> Result<(), MaintError> {
    for album_id in album_collection_ids(db, album_name)? {
        let (tracked, dirty) = db.repair_jobs.physical_state(&album_id)?;
        if tracked.is_some() && !dirty {
            continue;
        }
        let actual = count_collection_items(gp_client, &album_id, stop_event)?;
        db.repair_jobs
            .set_physical_count(&album_id, actual, false)?;
    }
    Ok(())
}

/// Whether any tracked physical count disagrees with the logical (DB year) count.
fn physical_mismatch(db: &SyncDatabase, album_name: &str) -> Result<bool, MaintError> {
    let years = db.albums.count_album_uploaded_years(album_name)?;
    let mut expected: Vec<(String, i64)> = Vec::new();
    if let Some(primary_id) = db
        .albums
        .get_album_id(album_name)?
        .filter(|id| !id.trim().is_empty())
    {
        let logical =
            i64::try_from(db.albums.count_primary_uploaded(album_name)?).unwrap_or(i64::MAX);
        expected.push((primary_id, logical));
    }
    for shard in db.albums.get_album_shards(album_name)? {
        let logical: usize = years
            .iter()
            .filter(|(year, _)| **year >= shard.start_year && **year <= shard.end_year)
            .map(|(_, count)| *count)
            .sum();
        expected.push((shard.album_id, i64::try_from(logical).unwrap_or(i64::MAX)));
    }
    for (album_id, logical) in expected {
        let (tracked, dirty) = db.repair_jobs.physical_state(&album_id)?;
        if dirty || tracked != Some(logical) {
            return Ok(true);
        }
    }
    Ok(false)
}

/// Enqueue repairs for albums whose layout drifted (or whose primary is full).
/// Called once at the end of a sync run; execution happens in the repair executor.
pub fn enqueue_drifted_album_repairs(
    db: &SyncDatabase,
    threshold: usize,
    stop_event: Option<&StopEvent>,
) -> Result<Vec<String>, MaintError> {
    let names = db.photos.list_albums_with_uploaded_photos()?;
    enqueue_selected_album_repairs(db, names.iter().map(String::as_str), threshold, stop_event)
}

/// Ordinary sync may enqueue local repair jobs only for the run's selected albums.
pub(crate) fn enqueue_selected_album_repairs<'a>(
    db: &SyncDatabase,
    names: impl Iterator<Item = &'a str>,
    threshold: usize,
    stop_event: Option<&StopEvent>,
) -> Result<Vec<String>, MaintError> {
    let mut enqueued = Vec::new();
    for name in names {
        if stop_event.is_some_and(StopEvent::is_set) {
            break;
        }
        let drifted = album_layout_drifted(db, name, threshold)?;
        let primary_full = db.albums.primary_at_threshold(name, threshold)?;
        if drifted || primary_full {
            let reason = if drifted {
                "layout_drift"
            } else {
                "primary_full"
            };
            db.repair_jobs.enqueue(name, reason)?;
            enqueued.push(name.to_owned());
        }
    }
    Ok(enqueued)
}

/// Outcome summary of one [`run_pending_repairs`] drain.
#[derive(Debug, Default)]
pub struct AlbumRepairSummary {
    /// A requested stop prevented another claim attempt.
    pub stopped: bool,
    pub processed: usize,
    pub completed: usize,
    pub plans: Vec<AlbumSplitPlan>,
    pub failed: Vec<(String, String)>,
}

enum RepairOutcome {
    Done(AlbumSplitPlan),
    NoOp,
    Failed(String),
}

/// Parameters shared by the repair executor entry points.
#[derive(Debug)]
pub struct RepairRunCtx<'a> {
    pub gp_client: &'a GPhotosClient,
    pub db: &'a SyncDatabase,
    pub owner: &'a str,
    pub stop_event: Option<&'a StopEvent>,
    pub threshold: usize,
    pub force_rebalance: bool,
    pub force_rebuild: bool,
}

/// Process one claimed repair job: resume post-swap cleanup from the journal when
/// present, otherwise replan under the album lock and execute incrementally.
pub(super) fn lock_album_for_repair<'a>(
    album_lock: &'a std::sync::Arc<std::sync::Mutex<()>>,
    album_name: &str,
    stop_event: Option<&StopEvent>,
) -> Result<std::sync::MutexGuard<'a, ()>, MaintError> {
    let lock_started = Instant::now();
    let lock_result = GPhotosClient::lock_album_stop_aware(album_lock, stop_event);
    let lock_wait_ms = lock_started.elapsed().as_millis() as i64;
    if lock_wait_ms > 1_000 {
        log_warn(
            "album_split.repair",
            Some("album_lock_wait"),
            &[
                ("album", LogFieldValue::Str(album_name.to_owned())),
                ("wait_ms", LogFieldValue::Int(lock_wait_ms)),
            ],
            &format!("Waited {lock_wait_ms}ms for album lock of '{album_name}'."),
        );
    }
    match lock_result {
        Some(guard) => Ok(guard),
        None => Err(MaintError::Interrupted(
            "Album repair aborted while waiting for the album lock.".to_owned(),
        )),
    }
}

/// Reject ambiguous legacy bindings before an album repair sends any write.
pub(crate) fn check_repair_bindings(db: &ReadOnlyDb, album: &str) -> Result<(), MaintError> {
    let primary = db.get_album_id(album)?.into_iter().map(|id| (None, id));
    let shards = db
        .get_album_shards(album)?
        .into_iter()
        .map(|shard| (Some(shard.start_year), shard.album_id));
    for (start, id) in primary.chain(shards) {
        if let Some(owner) = db.conflicting_album_binding(&id, Some((album, start)))? {
            return Err(MaintError::Validation(format!(
                "Cannot repair {album:?}: Google Photos album ID {id:?} is also bound to {owner:?}. Rebind one destination before retrying."
            )));
        }
    }
    Ok(())
}

/// Finish journal-proven cleanup only while the stored album IDs still agree.
fn resume_post_swap_cleanup(
    ctx: &RepairRunCtx<'_>,
    album_name: &str,
    journal: &mut RepairJournal,
    fence: FenceCheck<'_>,
    on_journal: JournalSink<'_>,
) -> Result<(), MaintError> {
    let db = ctx.db;
    let gp_client = ctx.gp_client;
    let stop_event = ctx.stop_event;
    remove_primary_dedups(&mut RemovePrimaryCtx {
        gp_client,
        db,
        album_name,
        stop_event,
        fence,
        journal,
        on_journal,
    })?;
    if !journal.superseded_shells.is_empty() && !journal.superseded_shells_verified {
        log_warn(
            "maintenance.album_split",
            Some("unverified_cleanup_retained"),
            &[("album", LogFieldValue::from(album_name))],
            "Skipped old repair cleanup whose album ownership could not be verified.",
        );
    }
    if journal.superseded_shells_verified && !journal.superseded_shells.is_empty() {
        check_fence(fence)?;
        let shells = std::mem::take(&mut journal.superseded_shells);
        remove_superseded_shells(gp_client, db, album_name, shells, stop_event, fence)?;
    }
    Ok(())
}

fn process_one_repair(
    ctx: &RepairRunCtx<'_>,
    job: &w2g_db::AlbumRepairJob,
) -> Result<RepairOutcome, MaintError> {
    let gp_client = ctx.gp_client;
    let db = ctx.db;
    let owner = ctx.owner;
    let stop_event = ctx.stop_event;
    let threshold = ctx.threshold;
    let force_rebuild = ctx.force_rebuild;
    // The job row carries the name at enqueue time; resolve the current name so a
    // rename since enqueue cannot strand the repair on the old logical album.
    let album_name = db
        .albums
        .album_name_for_num(job.album_num)?
        .unwrap_or_else(|| job.album_name.clone());
    // Only the swap and primary cleanup serialize with attaches for this album.
    let jobs = &db.repair_jobs;
    let fence = || Ok(jobs.check_fence(job.job_id, owner, job.generation)?);
    let complete = || or_fenced(jobs.complete(job.job_id, owner, job.generation)?);
    // Release the lease on failure and keep the journal available for a retry.
    let fail = |err: MaintError| {
        let message = err.to_string();
        let failed = jobs.fail(job.job_id, owner, job.generation, &message);
        if err.is_google_auth_expired() || matches!(err, MaintError::Interrupted(_)) {
            Err(err)
        } else {
            or_fenced(failed?)?;
            Ok(RepairOutcome::Failed(message))
        }
    };
    if let Err(err) = check_repair_bindings(&db.read_view(), &album_name) {
        return fail(err);
    }
    let on_journal = |journal: &RepairJournal| {
        or_fenced(jobs.set_journal(job.job_id, owner, job.generation, journal)?)
    };
    let mut journal = job.parsed_journal();

    if journal.swap_done {
        if let Err(err) =
            resume_post_swap_cleanup(ctx, &album_name, &mut journal, &fence, &on_journal)
        {
            return fail(err);
        }
        complete()?;
        return Ok(RepairOutcome::NoOp);
    }
    // A previous attempt died before the swap: verify its journaled shard
    // shells for reuse (see prune_resumed_journal) instead of deleting them.
    let resumed_shells: Vec<CreatedShardShell> =
        if !journal.created_shells.is_empty() || !journal.created_shard_shells.is_empty() {
            prune_resumed_journal(
                gp_client,
                db,
                &album_name,
                &mut journal,
                &fence,
                &on_journal,
                stop_event,
            )?
        } else {
            Vec::new()
        };

    reconcile_dirty_physical_counts(gp_client, db, &album_name, stop_event)?;
    let drifted = album_layout_drifted(db, &album_name, threshold)?;
    let mut plan = plan_album_split_with_reader(
        &db.read_view(),
        &album_name,
        threshold,
        drifted || ctx.force_rebalance,
        force_rebuild,
        &BTreeMap::new(),
    )?;
    if plan.is_none() && (force_rebuild || physical_mismatch(db, &album_name)?) {
        // Internal force also clears reuse candidates and may plan an
        // empty layout; the empty-layout guard keys on actual `force_rebuild`.
        plan = plan_album_split_with_reader(
            &db.read_view(),
            &album_name,
            threshold,
            true,
            true,
            &BTreeMap::new(),
        )?;
    }
    let Some(mut plan) = plan else {
        complete()?;
        return Ok(RepairOutcome::NoOp);
    };
    // Reused shells from the aborted attempt join previous_shards so the
    // executor's probe + verified-kept logic treats them like any other
    // existing shard, including the check against its actual members.
    inject_resumed_shells(&mut plan, &resumed_shells, &album_name);
    if plan.new_shards.is_empty() && !force_rebuild {
        complete()?;
        return Ok(RepairOutcome::NoOp);
    }

    let exec_ctx = SplitExecCtx {
        gp_client,
        db,
        job,
        stop_event,
        fence: &fence,
        on_journal: &on_journal,
        force_rebuild,
    };
    match execute_album_split_plan_inner(plan, &exec_ctx, &mut journal) {
        Ok(done) => {
            complete()?;
            Ok(RepairOutcome::Done(done))
        }
        Err(err) => fail(err),
    }
}

/// Claim and process due repair jobs oldest-first, up to `max_jobs` claims.
/// A stop between claims is recorded in the summary. Fatal errors in an active repair
/// propagate; per-album failures are recorded and skipped.
pub fn run_pending_repairs(
    gp_client: &GPhotosClient,
    db: &SyncDatabase,
    owner: &str,
    stop_event: Option<&StopEvent>,
    max_jobs: usize,
    threshold: usize,
) -> Result<AlbumRepairSummary, MaintError> {
    let mut summary = AlbumRepairSummary::default();
    for _ in 0..max_jobs.max(1) {
        if stop_event.is_some_and(StopEvent::is_set) {
            summary.stopped = true;
            break;
        }
        let Some(job) = db.repair_jobs.list_due(1)?.into_iter().next() else {
            break;
        };
        let Some(claimed) = db.repair_jobs.claim(job.job_id, job.generation, owner)? else {
            continue;
        };
        summary.processed += 1;
        let run_ctx = RepairRunCtx {
            gp_client,
            db,
            owner,
            stop_event,
            threshold,
            force_rebalance: false,
            force_rebuild: false,
        };
        match process_one_repair(&run_ctx, &claimed)? {
            RepairOutcome::Done(plan) => {
                summary.completed += 1;
                summary.plans.push(plan);
            }
            RepairOutcome::NoOp => summary.completed += 1,
            RepairOutcome::Failed(message) => {
                summary.failed.push((claimed.album_name.clone(), message));
            }
        }
    }
    Ok(summary)
}

/// Enqueue and immediately process one album's repair (CLI `album split` path).
pub fn repair_album_now(
    ctx: &RepairRunCtx<'_>,
    album_name: &str,
    reason: &str,
) -> Result<Option<AlbumSplitPlan>, MaintError> {
    let job = ctx.db.repair_jobs.enqueue(album_name, reason)?;
    let Some(claimed) = ctx
        .db
        .repair_jobs
        .claim(job.job_id, job.generation, ctx.owner)?
    else {
        return Err(MaintError::Other(format!(
            "album repair for '{album_name}' is already running under another owner"
        )));
    };
    Ok(match process_one_repair(ctx, &claimed)? {
        RepairOutcome::Done(plan) => Some(plan),
        RepairOutcome::NoOp => None,
        RepairOutcome::Failed(message) => {
            return Err(MaintError::Other(format!("album repair failed: {message}")));
        }
    })
}

/// Plan and optionally execute year-sharded album splits across matching albums.
pub fn split_albums_pass(
    gp_auth_data: &str,
    db_path: &std::path::Path,
    album_filters: &[String],
    threshold: usize,
    rebalance: bool,
    rebuild: bool,
    dry_run: bool,
    stop_event: Option<&StopEvent>,
) -> Result<SplitAlbumsSummary, MaintError> {
    split_albums_pass_with_client(
        db_path,
        album_filters,
        threshold,
        rebalance,
        rebuild,
        dry_run,
        None,
        gp_auth_data,
        true,
        stop_event,
    )
}

/// Plan and optionally execute year-sharded album splits using an optional injected [`GPhotosClient`].
#[expect(
    clippy::fn_params_excessive_bools,
    reason = "maintenance pass entry point with injectable client and flags"
)]
pub fn split_albums_pass_with_client(
    db_path: &std::path::Path,
    album_filters: &[String],
    threshold: usize,
    rebalance: bool,
    rebuild: bool,
    dry_run: bool,
    gp_client: Option<&GPhotosClient>,
    gp_auth_data: &str,
    sleep_enabled: bool,
    stop_event: Option<&StopEvent>,
) -> Result<SplitAlbumsSummary, MaintError> {
    validate_threshold(threshold)?;
    // One selection path for preview and live: both honor `rebuild`.
    let select_plans = |ro: &ReadOnlyDb| -> Result<(usize, Vec<AlbumSplitPlan>), MaintError> {
        let (names, _) = resolve_target_album_names(ro, album_filters)?;
        let mut plans = Vec::new();
        for name in &names {
            if let Some(plan) = plan_album_split_with_reader(
                ro,
                name,
                threshold,
                rebalance,
                rebuild,
                &BTreeMap::new(),
            )? {
                plans.push(plan);
            }
        }
        Ok((names.len(), plans))
    };
    if dry_run {
        let ro = ReadOnlyDb::open(db_path)?;
        let (evaluated_albums, plans) = select_plans(&ro)?;
        let planned_count = plans.len();
        return Ok(SplitAlbumsSummary {
            threshold,
            rebalance,
            dry_run: true,
            evaluated_albums,
            planned_count,
            split_count: 0,
            plans,
            failed: Vec::new(),
        });
    }

    let db = SyncDatabase::open_existing(db_path)?;
    let (evaluated_albums, pending_plans) = select_plans(&db.read_view())?;
    let planned_count = pending_plans.len();
    if pending_plans.is_empty() && !rebuild && !rebalance {
        return Ok(SplitAlbumsSummary {
            threshold,
            rebalance,
            dry_run: false,
            evaluated_albums,
            planned_count: 0,
            split_count: 0,
            plans: Vec::new(),
            failed: Vec::new(),
        });
    }

    let owned_client;
    let client_ref = if let Some(c) = gp_client {
        c
    } else {
        owned_client =
            GPhotosClient::new(gp_auth_data, "", "", None)?.with_retry_sleeps(sleep_enabled);
        &owned_client
    };

    let mut done_plans = Vec::new();
    let mut failed = Vec::new();
    for plan in pending_plans {
        check_stop(stop_event)?;
        let name = plan.album_name;
        match repair_album_now(
            &RepairRunCtx {
                gp_client: client_ref,
                db: &db,
                owner: "cli-album-split",
                stop_event,
                threshold,
                force_rebalance: rebalance,
                force_rebuild: rebuild,
            },
            &name,
            "cli_split",
        ) {
            Ok(Some(done)) => done_plans.push(done),
            Ok(None) => {}
            Err(err)
                if err.is_google_auth_expired() || matches!(err, MaintError::Interrupted(_)) =>
            {
                return Err(err);
            }
            Err(err) => {
                failed.push((name, err.to_string()));
            }
        }
    }

    let split_count = done_plans.len();
    Ok(SplitAlbumsSummary {
        threshold,
        rebalance,
        dry_run: false,
        evaluated_albums,
        planned_count,
        split_count,
        plans: done_plans,
        failed,
    })
}
