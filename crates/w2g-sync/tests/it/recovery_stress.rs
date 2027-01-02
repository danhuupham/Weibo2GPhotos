//! Fault campaign through the production commit path. All effects land in two
//! disposable SQLite files: application state and an independently durable fake provider.

mod ledger;
mod receipts;
use crate::support;

use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::Arc;
use std::time::{Duration, Instant};

use ledger::{ALBUM, Ledger, Mode, StageOrder, http, offline};
use rusqlite::Connection;
use tempfile::TempDir;
use w2g_core::shutdown::StopEvent;
use w2g_db::SyncDatabase;
use w2g_db::records::{PendingPhoto, PostRecord};
use w2g_gphotos::dedup::{calculate_sha1_hash, sha1_bytes_to_dedup_key};
use w2g_gphotos::error::RpcError;
use w2g_gphotos::rpc::client::GPhotosClient;
use w2g_sync::commit::batch::{CommitBatchInput, commit_batch};
use w2g_sync::models::{CandidateResult, SyncStats};

const OWNER: &str = "1001";
const PEER: &str = "2002";
const FIRST: u64 = 0x51_7a_29;
const CHILD_CUT: &str = "W2G_RECOVERY_TEST_CUT";
const FRESH_SEED: &str = "W2G_RECOVERY_SEED";

fn exit_worker_without_cleanup() -> ! {
    // Simulate process loss without running Rust destructors.
    std::process::exit(71);
}

// Capture diagnostics in the disposable fixture rather than a small blocking
// pipe. Bound the child lifetime even when invoked outside cargo-nextest.
fn expect_worker_exit(root: &Path, test: &str, variable: &str, point: &str) {
    let log = root.join("synthetic-worker.log");
    let output = std::fs::File::create(&log).unwrap();
    let mut child = Command::new(std::env::current_exe().unwrap())
        .args([
            "--exact",
            &format!("recovery_stress::{test}"),
            "--nocapture",
        ])
        .env(variable, point)
        .current_dir(root)
        .stdout(Stdio::from(output.try_clone().unwrap()))
        .stderr(Stdio::from(output))
        .spawn()
        .unwrap();
    let start = Instant::now();
    let status = loop {
        if let Some(status) = child.try_wait().unwrap() {
            break status;
        }
        if start.elapsed() >= Duration::from_secs(15) {
            let _ = child.kill();
            child.wait().unwrap();
            panic!(
                "worker timed out at {point}: {}",
                std::fs::read_to_string(&log).unwrap()
            );
        }
        std::thread::sleep(Duration::from_millis(10));
    };
    assert_eq!(
        status.code(),
        Some(71),
        "cut {point}: {}",
        std::fs::read_to_string(&log).unwrap()
    );
}

fn path(root: &Path) -> PathBuf {
    root.join("synthetic-library.db")
}

// Album locks are process-wide. Keep each fixture's name unique and stable across restarts.
fn local_album(root: &Path) -> &str {
    root.file_name().unwrap().to_str().unwrap()
}

fn remote(root: &Path, mode: Mode) -> Arc<Ledger> {
    Arc::new(Ledger::open(&root.join("synthetic-remote.db"), mode))
}
fn candidate(seed: u64) -> CandidateResult {
    let pid = format!("p{seed}");
    support::make_matched_result(
        &format!("post-{seed}"),
        &pid,
        &format!("selected-{seed}.jpg"),
        seed.to_le_bytes().to_vec(),
        None,
        99.0,
    )
}

fn fixture(root: &Path, items: &[CandidateResult]) {
    let db = SyncDatabase::open(path(root)).unwrap();
    db.albums.set_album_id(local_album(root), ALBUM).unwrap();
    let mut pending = Vec::new();
    let mut posts = Vec::new();
    for item in items {
        let cand = &item.cand;
        pending.push(PendingPhoto::new(&cand.pid, &cand.post_id, None, 1, 1));
        posts.push(cand.post_id.clone());
    }
    db.discovery
        .add_pending(OWNER, &posts, &pending, &[])
        .unwrap();
    // Same logical/photo ID at a different owner must not be consumed.
    db.discovery
        .add_pending(PEER, &posts[..1], &pending[..1], &[])
        .unwrap();
}

// Driver submits only currently pending candidates; the inputs are already
// screened synthetic payloads, not real discovery, network, or Studio UI.
fn run(
    root: &Path,
    items: &[CandidateResult],
    ledger: Arc<Ledger>,
    stop: Option<&StopEvent>,
) -> Result<usize, w2g_sync::error::SyncError> {
    run_workers(root, items, ledger, stop, 2)
}

// Select the next synthetic input from the real durable state. An invalid
// queue status is a test-fixture assertion, not an intentionally injectable
// engine error: callers that expect engine failure must not accept it.
fn pending_candidates(root: &Path, items: &[CandidateResult]) -> Vec<CandidateResult> {
    let dbread =
        Connection::open_with_flags(path(root), rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY)
            .unwrap();
    let mut lookup = dbread
        .prepare("SELECT status FROM photos WHERE uid=?1 AND pid=?2")
        .unwrap();
    items
        .iter()
        .filter(|r| {
            let status: String = lookup
                .query_row((OWNER, &r.cand.pid), |row| row.get(0))
                .unwrap();
            assert!(
                matches!(status.as_str(), "pending" | "uploaded"),
                "unexpected status {status} for {}",
                r.cand.pid
            );
            status == "pending"
        })
        .cloned()
        .collect()
}

fn run_workers(
    root: &Path,
    items: &[CandidateResult],
    ledger: Arc<Ledger>,
    stop: Option<&StopEvent>,
    threads: usize,
) -> Result<usize, w2g_sync::error::SyncError> {
    let db = SyncDatabase::open_existing(path(root)).unwrap();
    let pending = pending_candidates(root, items);
    if pending.is_empty() {
        return Ok(0);
    }
    let client = GPhotosClient::with_backend("synthetic", ledger).with_retry_sleeps(false);
    let mut committer = support::make_committer(&client, &db, None, None);
    committer.curate_metadata = false;
    committer.trash_displaced_duplicates = false;
    committer.stop_event = stop;
    let posts: Vec<_> = pending.iter().map(|r| r.cand.post_id.clone()).collect();
    let records: Vec<_> = posts.iter().map(PostRecord::new).collect();
    let (count, _) = commit_batch(
        &committer,
        &CommitBatchInput {
            uid: OWNER,
            album_name: local_album(root),
            batch_num: 1,
            seen_posts: &posts,
            results: &pending,
            post_records: &records,
            threads,
            staged: None,
            favorite_min_score: None,
        },
        &mut SyncStats::default(),
        &mut [],
    )?;
    Ok(count)
}

fn settled(root: &Path, items: &[CandidateResult]) {
    let ledger = remote(root, Mode::Online);
    let db = SyncDatabase::open_existing(path(root)).unwrap();
    let peer = db
        .query_photo_detail(PEER, &items[0].cand.pid)
        .unwrap()
        .unwrap();
    assert_eq!(peer.item.status, "pending");
    assert_eq!(peer.item.attempts, 0);
    assert!(peer.media_key.is_none() && peer.dedup_key.is_none());
    let conn = Connection::open_with_flags(path(root), rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY)
        .unwrap();
    assert_eq!(
        conn.query_row::<String, _, _>("PRAGMA integrity_check", [], |r| r.get(0))
            .unwrap(),
        "ok"
    );
    assert!(
        !conn
            .prepare("PRAGMA foreign_key_check")
            .unwrap()
            .exists([])
            .unwrap()
    );
    assert_eq!(db.discovery.count_pending_photos(Some(OWNER)).unwrap(), 0);
    for r in items {
        let stored = db.query_photo_detail(OWNER, &r.cand.pid).unwrap().unwrap();
        let (hash, _) = calculate_sha1_hash(r.data.as_ref().unwrap());
        assert_eq!(stored.item.status, "uploaded");
        assert_eq!(stored.item.album_name.as_deref(), Some(local_album(root)));
        assert_eq!(stored.item.filename, r.filename);
        assert_eq!(stored.dedup_key, Some(sha1_bytes_to_dedup_key(&hash)));
        ledger.verify(
            r.filename.as_deref().unwrap(),
            stored.media_key.as_deref().unwrap(),
            &hash,
        );
    }
    let (objects, members, _) = ledger.counts();
    assert_eq!((objects, members), (items.len(), items.len()));
}

#[test]
fn gateway_failure_after_remote_commit_does_not_duplicate_upload() {
    for err in [http(502), http(500), http(503), http(504), offline()] {
        let dir = TempDir::new().unwrap();
        let root = dir.path();
        let items = [candidate(FIRST)];
        fixture(root, &items);
        let provider = remote(root, Mode::CommitReplyLost(err.clone()));
        run(root, &items, Arc::clone(&provider), None).unwrap();
        assert_eq!(
            provider.counts(),
            (1, 1, 1),
            "accepted upstream write followed by {err}"
        );
        settled(root, &items);
    }
}

#[test]
fn invisible_accepted_commit_remains_pending_until_hash_lookup_observes_it() {
    let dir = TempDir::new().unwrap();
    let root = dir.path();
    let items = [candidate(FIRST)];
    fixture(root, &items);
    let remote_hidden = remote(root, Mode::CommitInvisible);
    assert_eq!(
        run(root, &items, Arc::clone(&remote_hidden), None).unwrap(),
        0
    );
    assert_eq!(
        remote_hidden.counts(),
        (1, 0, 1),
        "ambiguous response must not force-retry immediately"
    );
    let db = SyncDatabase::open_existing(path(root)).unwrap();
    let row = db
        .query_photo_detail(OWNER, &items[0].cand.pid)
        .unwrap()
        .unwrap();
    assert_eq!(row.item.status, "pending");
    assert!(row.dedup_key.is_some() && row.media_key.is_none());
    drop(db);
    assert_eq!(
        run(root, &items, remote(root, Mode::Online), None).unwrap(),
        1
    );
    assert_eq!(remote_hidden.counts(), (1, 1, 1));
    settled(root, &items);
}

// Each rejection is an independent durable fixture with the same commit
// path and invariants. Separate test names give each scenario its own verdict
// and identify the exact rejection if the Windows runner is under I/O pressure.
fn assert_transient_stage_error_retries_without_duplicate_commit(err: RpcError) {
    let dir = TempDir::new().unwrap();
    let root = dir.path();
    let items = [candidate(FIRST)];
    fixture(root, &items);
    let provider = remote(root, Mode::StageError(err.clone()));
    run(root, &items, Arc::clone(&provider), None).unwrap();
    assert_eq!(provider.counts(), (1, 1, 2), "stage rejection: {err}");
    settled(root, &items);
}

#[test]
fn transient_stage_errors_retry_without_duplicate_commit_timeout() {
    assert_transient_stage_error_retries_without_duplicate_commit(offline());
}

#[test]
fn transient_stage_errors_retry_without_duplicate_commit_429() {
    assert_transient_stage_error_retries_without_duplicate_commit(http(429));
}

#[test]
fn transient_stage_errors_retry_without_duplicate_commit_500() {
    assert_transient_stage_error_retries_without_duplicate_commit(http(500));
}

#[test]
fn transient_stage_errors_retry_without_duplicate_commit_502() {
    assert_transient_stage_error_retries_without_duplicate_commit(http(502));
}

#[test]
fn transient_stage_errors_retry_without_duplicate_commit_503() {
    assert_transient_stage_error_retries_without_duplicate_commit(http(503));
}

#[test]
fn reversed_stage_completions_preserve_item_identity() {
    let dir = TempDir::new().unwrap();
    let root = dir.path();
    let items = [candidate(FIRST), candidate(FIRST + 1)];
    fixture(root, &items);
    let order = Arc::new(StageOrder::new(FIRST));
    let provider = remote(root, Mode::ReverseStagePair(Arc::clone(&order)));
    assert_eq!(run(root, &items, provider, None).unwrap(), 2);
    assert_eq!(order.observed(), [FIRST + 1, FIRST]);
    settled(root, &items);
}

#[test]
fn sqlite_rollbacks_preserve_checkpoint_and_reconcile_before_retry() {
    for (predicate, before, has_key) in [
        (
            "NEW.status='pending' AND NEW.media_key IS NULL AND NEW.dedup_key IS NOT NULL",
            (0, 0, 0),
            false,
        ),
        (
            "NEW.status='pending' AND NEW.media_key IS NOT NULL",
            (2, 0, 2),
            false,
        ),
        ("NEW.status='uploaded'", (2, 2, 2), true),
    ] {
        let dir = TempDir::new().unwrap();
        let root = dir.path();
        let items = [candidate(FIRST), candidate(FIRST + 1)];
        fixture(root, &items);
        let db = Connection::open(path(root)).unwrap();
        // Abort the second photo, proving the earlier row in the transaction rolled back too.
        db.execute_batch(&format!("CREATE TRIGGER synthetic_cut BEFORE INSERT ON photos
            WHEN NEW.pid='p{}' AND {predicate} BEGIN SELECT RAISE(ABORT,'synthetic transaction failure'); END", FIRST+1)).unwrap();
        let provider = remote(root, Mode::Online);
        let err = run(root, &items, Arc::clone(&provider), None).unwrap_err();
        assert!(
            err.to_string().contains("synthetic transaction failure"),
            "{err}"
        );
        assert_eq!(provider.counts(), before);
        for item in &items {
            let row = SyncDatabase::open_existing(path(root))
                .unwrap()
                .query_photo_detail(OWNER, &item.cand.pid)
                .unwrap()
                .unwrap();
            assert_eq!(row.item.status, "pending");
            assert_eq!(row.media_key.is_some(), has_key);
            assert_eq!(row.dedup_key.is_some(), before.0 > 0);
        }
        db.execute_batch("DROP TRIGGER synthetic_cut").unwrap();
        drop(db);
        if before == (2, 0, 2) {
            for _ in 0..2 {
                let res = run(root, &items, remote(root, Mode::LookupOffline), None);
                assert!(res.is_err());
                assert_eq!(provider.counts(), before);
            }
        }
        run(root, &items, provider, None).unwrap();
        settled(root, &items);
    }
}

#[test]
fn sqlite_writer_contention_after_upload_preserves_the_intent() {
    let dir = TempDir::new().unwrap();
    let root = dir.path();
    let items = [candidate(FIRST)];
    fixture(root, &items);
    let reader = Connection::open(path(root)).unwrap();
    reader.busy_timeout(Duration::ZERO).unwrap();
    let (locked, entered) = std::sync::mpsc::sync_channel(1);
    let provider = remote(
        root,
        Mode::HoldWriterAfterCommit {
            state: path(root),
            locked,
        },
    );
    std::thread::scope(|scope| {
        let worker = scope.spawn(|| run(root, &items, Arc::clone(&provider), None));
        entered
            .recv_timeout(Duration::from_secs(10))
            .expect("remote commit reaches competing writer");
        // Real SQLite BUSY, not a mocked DB error. The application writer cannot
        // checkpoint or attach while this transaction owns the write lock.
        let busy = reader.execute_batch("BEGIN IMMEDIATE").unwrap_err();
        assert_eq!(
            busy.sqlite_error_code(),
            Some(rusqlite::ErrorCode::DatabaseBusy)
        );
        let row: (String, bool, bool) = reader
            .query_row(
                "SELECT status, dedup_key IS NOT NULL, media_key IS NULL FROM photos
             WHERE uid=?1 AND pid=?2",
                (OWNER, &items[0].cand.pid),
                |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
            )
            .unwrap();
        assert_eq!(row, ("pending".to_owned(), true, true));
        assert_eq!(provider.counts(), (1, 0, 1));
        provider.release_writer();
        assert_eq!(worker.join().unwrap().unwrap(), 1);
    });
    settled(root, &items);
}

#[test]
fn stop_during_an_inflight_conflict_does_not_retry_staged_tickets() {
    let home = TempDir::new().unwrap();
    let root = home.path();
    let items = [candidate(FIRST)];
    fixture(root, &items);
    let stop = StopEvent::new();
    let provider = remote(root, Mode::StopDuringConflict(stop.clone()));
    assert_eq!(
        run(root, &items, Arc::clone(&provider), Some(&stop)).unwrap(),
        0
    );
    assert!(stop.is_set());
    assert_eq!(provider.counts(), (0, 0, 1));
    let db = Connection::open(root.join("synthetic-remote.db")).unwrap();
    assert_eq!(
        db.query_row::<i64, _, _>(
            "SELECT count(*) FROM events WHERE kind='conflict'",
            [],
            |r| r.get(0)
        )
        .unwrap(),
        1
    );
    drop(db);
    let stored = SyncDatabase::open_existing(path(root))
        .unwrap()
        .query_photo_detail(OWNER, &items[0].cand.pid)
        .unwrap()
        .unwrap();
    assert_eq!(stored.item.status, "pending");
    assert!(stored.media_key.is_none());
    assert_eq!(
        run(root, &items, remote(root, Mode::Online), None).unwrap(),
        1
    );
    settled(root, &items);
}

#[test]
fn graceful_stop_settles_an_acknowledged_library_commit_without_restage() {
    let home = TempDir::new().unwrap();
    let root = home.path();
    let items = [candidate(FIRST)];
    fixture(root, &items);
    let stop = StopEvent::new();
    let provider = remote(root, Mode::StopAfterCommit(stop.clone()));
    assert_eq!(
        run(root, &items, Arc::clone(&provider), Some(&stop)).unwrap(),
        1
    );
    assert!(stop.is_set());
    assert_eq!(provider.counts(), (1, 1, 1));
    assert_eq!(run(root, &items, provider, None).unwrap(), 0);
    settled(root, &items);
}

#[test]
fn graceful_stop_with_busy_album_resumes_attachment_without_restage() {
    let home = TempDir::new().unwrap();
    let root = home.path();
    let items = [candidate(FIRST)];
    fixture(root, &items);
    let stop = StopEvent::new();
    let provider = remote(root, Mode::StopAfterCommit(stop.clone()));
    let lock = GPhotosClient::with_backend("synthetic", Arc::<Ledger>::clone(&provider))
        .album_lock(local_album(root));
    let guard = lock.lock().unwrap();
    let result = run(root, &items, Arc::clone(&provider), Some(&stop));
    drop(guard);
    assert!(stop.is_set());
    assert!(result.is_err());
    assert_eq!(provider.counts(), (1, 0, 1));
    let row = SyncDatabase::open_existing(path(root))
        .unwrap()
        .query_photo_detail(OWNER, &items[0].cand.pid)
        .unwrap()
        .unwrap();
    assert_eq!(row.item.status, "pending");
    assert_eq!(row.media_key.as_deref(), Some("item-1"));
    assert_eq!(run(root, &items, Arc::clone(&provider), None).unwrap(), 1);
    assert_eq!(provider.counts(), (1, 1, 1));
    settled(root, &items);
}

#[test]
fn failed_attachments_keep_the_original_key_across_restarts() {
    let home = TempDir::new().unwrap();
    let root = home.path();
    let items = [candidate(FIRST)];
    fixture(root, &items);
    for _ in 0..2 {
        let provider = remote(root, Mode::AttachOffline);
        assert!(run(root, &items, Arc::clone(&provider), None).is_err());
        assert_eq!(provider.counts(), (1, 0, 1));
        let row = SyncDatabase::open_existing(path(root))
            .unwrap()
            .query_photo_detail(OWNER, &items[0].cand.pid)
            .unwrap()
            .unwrap();
        assert_eq!(row.item.status, "pending");
        assert_eq!(row.media_key.as_deref(), Some("item-1"));
    }
    assert_eq!(
        run(root, &items, remote(root, Mode::Online), None).unwrap(),
        1
    );
    settled(root, &items);
}

#[test]
fn attach_404_never_forces_an_upload_without_a_confirmed_hash_miss() {
    for lookup_offline in [false, true] {
        let home = TempDir::new().unwrap();
        let root = home.path();
        let items = [candidate(FIRST)];
        fixture(root, &items);
        let offline_provider = remote(root, Mode::AttachOffline);
        assert!(run(root, &items, Arc::clone(&offline_provider), None).is_err());
        assert_eq!(offline_provider.counts(), (1, 0, 1));
        let row = || {
            SyncDatabase::open_existing(path(root))
                .unwrap()
                .query_photo_detail(OWNER, &items[0].cand.pid)
                .unwrap()
                .unwrap()
        };
        let before = row();
        assert_eq!(before.media_key.as_deref(), Some("item-1"));
        // Today's candidate may differ from the bytes that were actually committed.
        let mut changed = items.clone();
        changed[0].data = Some(Arc::from(b"synthetic updated source bytes".as_slice()));
        let unavailable = remote(root, Mode::AttachNotFound { lookup_offline });
        let deferred = run(root, &changed, Arc::clone(&unavailable), None);
        assert_eq!(
            unavailable.counts(),
            (1, 0, 1),
            "attach 404, lookup_offline={lookup_offline}"
        );
        assert!(deferred.is_err() || deferred.is_ok_and(|count| count == 0));
        let retained = row();
        assert_eq!(retained.item.status, "pending");
        assert_eq!(retained.media_key, before.media_key);
        assert_eq!(retained.dedup_key, before.dedup_key);
        run(root, &items, remote(root, Mode::Online), None).unwrap();
        settled(root, &items);
    }
}

#[test]
fn cancellation_between_commit_chunks_keeps_only_acknowledged_keys() {
    use w2g_gphotos::rpc::client::COMMIT_BATCH_SIZE;
    let home = TempDir::new().unwrap();
    let root = home.path();
    let items: Vec<_> = (0..=COMMIT_BATCH_SIZE)
        .map(|i| candidate(FIRST + i as u64))
        .collect();
    fixture(root, &items);
    let stop = StopEvent::new();
    let provider = remote(root, Mode::StopAfterCommit(stop.clone()));
    let result = run(root, &items, Arc::clone(&provider), Some(&stop)).unwrap();
    assert!(stop.is_set());
    assert_eq!(
        provider.counts().0,
        COMMIT_BATCH_SIZE,
        "do not issue a fresh commit after Stop"
    );
    assert_eq!(provider.counts().1, COMMIT_BATCH_SIZE);
    assert_eq!(result, COMMIT_BATCH_SIZE);
    let db = SyncDatabase::open_existing(path(root)).unwrap();
    for (idx, item) in items.iter().enumerate() {
        let row = db
            .query_photo_detail(OWNER, &item.cand.pid)
            .unwrap()
            .unwrap();
        assert_eq!(
            row.item.status,
            if idx < COMMIT_BATCH_SIZE {
                "uploaded"
            } else {
                "pending"
            }
        );
        assert!(row.dedup_key.is_some(), "every staged item has an intent");
        assert_eq!(row.media_key.is_some(), idx < COMMIT_BATCH_SIZE);
    }
    drop(db);
    run(root, &items, remote(root, Mode::Online), None).unwrap();
    settled(root, &items);
}

#[test]
fn cancellation_during_binary_split_does_not_dispatch_remaining_leaves() {
    let home = TempDir::new().unwrap();
    let root = home.path();
    let items: Vec<_> = (0..4).map(|i| candidate(FIRST + i)).collect();
    fixture(root, &items);
    let stop = StopEvent::new();
    let provider = remote(root, Mode::SplitThenStop(stop.clone()));
    let result = run_workers(root, &items, Arc::clone(&provider), Some(&stop), 1);
    assert!(stop.is_set());
    assert_eq!(provider.counts(), (1, 1, 4));
    assert_eq!(result.unwrap(), 1);
    let db = SyncDatabase::open_existing(path(root)).unwrap();
    let mut keys = 0;
    for item in &items {
        let row = db
            .query_photo_detail(OWNER, &item.cand.pid)
            .unwrap()
            .unwrap();
        assert_eq!(
            row.item.status,
            if row.media_key.is_some() {
                "uploaded"
            } else {
                "pending"
            }
        );
        assert!(row.dedup_key.is_some());
        keys += usize::from(row.media_key.is_some());
    }
    assert_eq!(keys, 1);
    run(root, &items, remote(root, Mode::Online), None).unwrap();
    settled(root, &items);
}

#[test]
fn one_unavailable_checkpoint_does_not_starve_an_attachable_sibling() {
    for blocked_idx in [0, 1] {
        for lookup_failure in [None, Some(offline())] {
            let home = TempDir::new().unwrap();
            let root = home.path();
            let items = [candidate(FIRST), candidate(FIRST + 1)];
            fixture(root, &items);
            let db = SyncDatabase::open_existing(path(root)).unwrap();
            let row = |idx: usize| {
                db.query_photo_detail(OWNER, &items[idx].cand.pid)
                    .unwrap()
                    .unwrap()
            };
            assert!(run(root, &items, remote(root, Mode::AttachOffline), None).is_err());
            let blocked_before = row(blocked_idx);
            let healthy_idx = 1 - blocked_idx;
            let healthy_before = row(healthy_idx);
            let provider = remote(
                root,
                Mode::MixedAttachNotFound {
                    blocked: blocked_before.media_key.clone().unwrap(),
                    lookup_failure,
                },
            );
            let result = run(root, &items, Arc::clone(&provider), None);
            assert_eq!(
                row(healthy_idx).item.status,
                "uploaded",
                "healthy sibling should settle independently, blocked index {blocked_idx}; run result: {result:?}"
            );
            assert_eq!(result.unwrap(), 1);
            assert_eq!(provider.counts(), (2, 1, 2));
            assert_eq!(row(healthy_idx).media_key, healthy_before.media_key);
            let kept = row(blocked_idx);
            assert_eq!(kept.item.status, "pending");
            assert!(
                kept.item
                    .last_error
                    .as_deref()
                    .unwrap()
                    .contains("HTTP 404")
            );
            assert_eq!(kept.media_key, blocked_before.media_key);
            assert_eq!(kept.dedup_key, blocked_before.dedup_key);
            assert_eq!(
                run(root, &items, remote(root, Mode::Online), None).unwrap(),
                1
            );
            settled(root, &items);
        }
    }
}

#[test]
fn credential_refusal_during_key_reconciliation_stops_later_work() {
    let home = TempDir::new().unwrap();
    let root = home.path();
    let items = [candidate(FIRST), candidate(FIRST + 1)];
    fixture(root, &items);
    assert!(run(root, &items, remote(root, Mode::AttachOffline), None).is_err());
    let db = SyncDatabase::open_existing(path(root)).unwrap();
    let blocked = db
        .query_photo_detail(OWNER, &items[0].cand.pid)
        .unwrap()
        .unwrap()
        .media_key
        .unwrap();
    let provider = remote(
        root,
        Mode::MixedAttachNotFound {
            blocked,
            lookup_failure: Some(w2g_gphotos::error::RpcError::GoogleAuthExpired {
                message: "synthetic credential refusal".into(),
                status_code: Some(401),
            }),
        },
    );
    let err = run(root, &items, Arc::clone(&provider), None).unwrap_err();
    assert!(err.is_google_auth_expired(), "{err}");
    assert_eq!(provider.counts(), (2, 0, 2));
    for item in &items {
        let stored = db
            .query_photo_detail(OWNER, &item.cand.pid)
            .unwrap()
            .unwrap();
        assert_eq!(stored.item.status, "pending");
        assert!(stored.media_key.is_some() && stored.dedup_key.is_some());
    }
    assert_eq!(
        run(root, &items, remote(root, Mode::Online), None).unwrap(),
        2
    );
    settled(root, &items);
}

#[test]
fn exact_hash_redirects_a_stale_media_key_without_reuploading() {
    let home = TempDir::new().unwrap();
    let root = home.path();
    let items = [candidate(FIRST)];
    fixture(root, &items);
    let pending = remote(root, Mode::AttachOffline);
    assert!(run(root, &items, Arc::clone(&pending), None).is_err());
    pending.change_only_object_id();
    let blocked = remote(
        root,
        Mode::AttachNotFound {
            lookup_offline: false,
        },
    );
    let guard = Connection::open(path(root)).unwrap();
    guard.execute_batch("CREATE TRIGGER synthetic_redirect BEFORE INSERT ON photos WHEN NEW.media_key='item-2' BEGIN SELECT RAISE(ABORT,'synthetic key redirect rollback'); END").unwrap();
    let failed = run(root, &items, Arc::clone(&blocked), None).unwrap_err();
    assert!(
        failed
            .to_string()
            .contains("synthetic key redirect rollback"),
        "{failed}"
    );
    let db = SyncDatabase::open_existing(path(root)).unwrap();
    assert_eq!(
        db.query_photo_detail(OWNER, &items[0].cand.pid)
            .unwrap()
            .unwrap()
            .media_key
            .as_deref(),
        Some("item-1")
    );
    guard
        .execute_batch("DROP TRIGGER synthetic_redirect")
        .unwrap();
    assert_eq!(run(root, &items, Arc::clone(&blocked), None).unwrap(), 0);
    assert_eq!(blocked.counts(), (1, 0, 1));
    let row = db
        .query_photo_detail(OWNER, &items[0].cand.pid)
        .unwrap()
        .unwrap();
    assert_eq!(row.item.status, "pending");
    assert_eq!(row.media_key.as_deref(), Some("item-2"));
    run(root, &items, remote(root, Mode::Online), None).unwrap();
    settled(root, &items);
}

#[test]
fn abrupt_worker_exit_resumes_from_durable_state() {
    let points = [
        "before-start",
        "staging",
        "before-commit",
        "after-commit",
        "before-attach",
        "after-attach",
        "settled",
    ];
    let items = [candidate(FIRST)];
    if let Ok(cut) = std::env::var(CHILD_CUT) {
        let dir = std::env::current_dir().unwrap();
        assert!(points.contains(&cut.as_str()) && dir.join("synthetic-worker-marker").is_file());
        if cut == "before-start" {
            exit_worker_without_cleanup();
        }
        run(&dir, &items, remote(&dir, Mode::ExitAt(cut.clone())), None).unwrap();
        assert_eq!(cut, "settled");
        exit_worker_without_cleanup();
    }
    let child = |root: &Path, point: &str| {
        expect_worker_exit(
            root,
            "abrupt_worker_exit_resumes_from_durable_state",
            CHILD_CUT,
            point,
        );
    };
    for point in points {
        let dir = TempDir::new().unwrap();
        let root = dir.path();
        fixture(root, &items);
        std::fs::write(root.join("synthetic-worker-marker"), b"offline test only").unwrap();
        child(root, point);
        let provider = remote(root, Mode::Online);
        let counts = provider.counts();
        let row = SyncDatabase::open_existing(path(root))
            .unwrap()
            .query_photo_detail(OWNER, &items[0].cand.pid)
            .unwrap()
            .unwrap();
        assert_eq!(row.item.status == "uploaded", point == "settled");
        assert_eq!(row.dedup_key.is_some(), point != "before-start");
        assert_eq!(
            row.media_key.is_some(),
            matches!(point, "before-attach" | "after-attach" | "settled")
        );
        assert_eq!(
            counts.0,
            usize::from(matches!(
                point,
                "after-commit" | "before-attach" | "after-attach" | "settled"
            ))
        );
        assert_eq!(
            counts.1,
            usize::from(matches!(point, "after-attach" | "settled"))
        );
        run(root, &items, provider, None).unwrap();
        settled(root, &items);
    }
    // Repeated process deaths, not just repeated reopened connections: each
    // succeeding child inherits the two durable SQLite ledgers, nothing else.
    let home = TempDir::new().unwrap();
    let root = home.path();
    fixture(root, &items);
    std::fs::write(root.join("synthetic-worker-marker"), b"offline test only").unwrap();
    for point in [
        "before-commit",
        "after-commit",
        "before-attach",
        "after-attach",
        "settled",
    ] {
        child(root, point);
    }
    settled(root, &items);
}

// Keep the four permanent seed histories independent so each has the same
// nextest deadline as every other regression. Only this entry expands for an
// explicitly requested campaign or selects an exact replay seed.
#[test]
fn seeded_partial_batches_recover_without_losing_or_duplicating_items() {
    if let Ok(input) = std::env::var(FRESH_SEED) {
        drive_partial_batch(input.parse().expect("numeric replay seed"));
        return;
    }
    let batches = std::env::var("W2G_RECOVERY_BATCHES")
        .map_or(1, |s| s.parse::<u64>().expect("numeric batch count"));
    assert!(
        (1..=4096).contains(&batches),
        "batch count must be 1 to 4096"
    );
    for seed in FIRST..FIRST + batches {
        drive_partial_batch(seed);
    }
}

#[test]
fn seeded_partial_batch_5339690() {
    drive_partial_batch(FIRST + 1);
}

#[test]
fn seeded_partial_batch_5339691() {
    drive_partial_batch(FIRST + 2);
}

#[test]
fn seeded_partial_batch_5339692() {
    drive_partial_batch(FIRST + 3);
}

fn drive_partial_batch(seed: u64) {
    eprintln!("replay with W2G_RECOVERY_SEED={seed}");
    let dir = TempDir::new().unwrap();
    let root = dir.path();
    let items: Vec<_> = (0..32)
        .map(|i| candidate(seed.wrapping_mul(32).wrapping_add(i)))
        .collect();
    fixture(root, &items);
    let mut prior = 0;
    for epoch in 0..2 {
        let provider = remote(root, Mode::PartialReplyLost { seed, epoch });
        let uploaded = run(root, &items, Arc::clone(&provider), None)
            .unwrap_or_else(|e| panic!("seed={seed} epoch={epoch}: {e}"));
        let (objects, members, _) = provider.counts();
        assert_eq!(members, prior + uploaded, "seed={seed} epoch={epoch}");
        assert_eq!(objects, members, "seed={seed} epoch={epoch}");
        let db = SyncDatabase::open_existing(path(root)).unwrap();
        assert_eq!(
            usize::try_from(db.discovery.count_pending_photos(Some(OWNER)).unwrap()).unwrap(),
            items.len() - objects,
            "seed={seed} epoch={epoch}"
        );
        for (control, expected) in [(&items[0], "uploaded"), (&items[1], "pending")] {
            let stored = db
                .query_photo_detail(OWNER, &control.cand.pid)
                .unwrap()
                .unwrap();
            assert_eq!(stored.item.status, expected, "seed={seed} epoch={epoch}");
        }
        prior = members;
    }
    assert!(
        prior > 0 && prior < items.len(),
        "seed={seed}: partial loss not exercised"
    );
    run(root, &items, remote(root, Mode::Online), None)
        .unwrap_or_else(|e| panic!("recovery seed={seed}: {e}"));
    settled(root, &items);
}
