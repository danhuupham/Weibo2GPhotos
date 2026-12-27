use std::fs::{self, OpenOptions};
use std::sync::Arc;
use std::thread;
use std::time::{Duration, Instant};

use base64::Engine;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use tempfile::tempdir;

use super::collection_codec::{decode_collection_proto_bytes, percent_decode_collection_token};
use super::walker::consume_budget;
use super::{RpcBudget, extract_collection_filter_from_url};
use crate::proto::ProtoWriter;

#[test]
fn collection_token_percent_decode_preserves_plus_without_corrupting_to_space() {
    assert_eq!(percent_decode_collection_token("abc+def%3D"), "abc+def=");
    assert_eq!(percent_decode_collection_token("abc%2Bdef"), "abc+def");

    // In base64url decode, '+' (byte 43) must be reported as invalid byte 43, not space (32).
    let err = decode_collection_proto_bytes("https://photos.google.com/documents/abc+def")
        .unwrap_err()
        .to_string();
    assert!(
        err.contains("43"),
        "expected invalid byte 43 ('+'), got: {err}"
    );
    assert!(
        !err.contains("32"),
        "token '+' was corrupted into space (byte 32): {err}"
    );

    // Percent-encoded base64url padding (%3D) and URL-safe chars (%2D / %5F) decode cleanly.
    let mut w = ProtoWriter::new();
    w.write_str(1, "Receipts").unwrap();
    w.write_message(4, |m| m.write_bytes(1, &[0xFB, 0xFF, 0xFE]))
        .unwrap();
    let b64 = URL_SAFE_NO_PAD.encode(w.into_bytes());
    assert!(b64.contains('-') || b64.contains('_'));
    let pct_encoded = b64.replace('-', "%2D").replace('_', "%5F");
    let url = format!("https://photos.google.com/documents/{pct_encoded}%3D%3D");
    let filter = extract_collection_filter_from_url(&url).unwrap();
    assert_eq!(filter, [0x0A, 0x03, 0xFB, 0xFF, 0xFE]);
}

#[test]
fn budget_file_lock_recovers_stale_lockfile_immediately_and_waits_for_active_lock() {
    let dir = tempdir().unwrap();
    let budget_path = dir.path().join(".search_rpc_budget.json");
    let lock_path = budget_path.with_extension("lock");

    // Leftover unheld `.lock` file from a crashed process must not stall for 5s.
    fs::write(&lock_path, b"").unwrap();
    let start = Instant::now();
    let clock: Arc<dyn Fn() -> f64 + Send + Sync> = Arc::new(|| 2_000.0);
    let mut budget = RpcBudget::new(
        5,
        2700.0,
        Some(budget_path.clone()),
        Some(Arc::clone(&clock)),
    );
    assert!(budget.try_consume());
    assert!(
        start.elapsed() < Duration::from_secs(1),
        "leftover unheld lockfile caused unexpected delay: {:?}",
        start.elapsed()
    );
    let probe = OpenOptions::new()
        .read(true)
        .write(true)
        .open(&lock_path)
        .unwrap();
    probe
        .try_lock()
        .expect("OS budget lock must be released after try_consume");
    let _ = probe.unlock();
    drop(probe);
    let saved = fs::read_to_string(&budget_path).unwrap();
    assert_eq!(saved, "[2000.0]");

    // Active OS lock held by another handle blocks until unlocked, then succeeds cleanly.
    let held = OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(&lock_path)
        .unwrap();
    held.try_lock().unwrap();
    let releaser = thread::spawn(move || {
        thread::sleep(Duration::from_millis(20));
        let _ = held.unlock();
        drop(held);
    });
    assert!(budget.try_consume());
    releaser.join().unwrap();
    assert_eq!(budget.used(), 2);
    let probe2 = OpenOptions::new()
        .read(true)
        .write(true)
        .open(&lock_path)
        .unwrap();
    probe2
        .try_lock()
        .expect("OS budget lock must be released after contended try_consume");
    let _ = probe2.unlock();
    drop(probe2);

    // Non-existent parent directory is never created by `RpcBudget::save`.
    let missing_dir = dir.path().join("does-not-exist");
    let missing_path = missing_dir.join(".search_rpc_budget.json");
    let mut uncreated = RpcBudget::new(5, 2700.0, Some(missing_path), Some(clock));
    assert!(uncreated.try_consume());
    assert!(!missing_dir.exists());
}

#[test]
fn budget_try_consume_fails_closed_when_lock_cannot_be_acquired() {
    let dir = tempdir().unwrap();
    // NUL bytes make the lock path un-openable on both Windows and Unix, so no cross-process
    // lock can be held and the budget must refuse to spend a slot.
    let state_path = dir.path().join("w2g\0bad.json");
    let clock: Arc<dyn Fn() -> f64 + Send + Sync> = Arc::new(|| 1_000.0);
    let mut budget = RpcBudget::new(5, 2700.0, Some(state_path), Some(clock));
    assert!(!budget.try_consume());
    assert!(budget.lock_failed);
    assert_eq!(budget.used(), 0);
}

#[test]
fn budget_lock_failure_is_reported_distinctly_from_limit_exhaustion() {
    let dir = tempdir().unwrap();
    let state_path = dir.path().join("w2g\0budget.json");
    let clock: Arc<dyn Fn() -> f64 + Send + Sync> = Arc::new(|| 1_000.0);
    let mut budget = RpcBudget::new(5, 2700.0, Some(state_path), Some(clock));

    let err = consume_budget(&mut Some(&mut budget), 0).unwrap_err();
    let message = err.to_string();
    assert!(
        message.contains("cross-process budget lock"),
        "unexpected message: {message}"
    );
    assert!(
        !message.contains("exhausted"),
        "lock failure must not be reported as quota exhaustion: {message}"
    );
    assert!(budget.lock_failed);
}

#[test]
fn budget_try_consume_reserving_enforces_floor_under_file_lock_without_marking_exhausted() {
    let dir = tempdir().unwrap();
    let state_path = dir.path().join(".search_rpc_budget.json");
    let clock: Arc<dyn Fn() -> f64 + Send + Sync> = Arc::new(|| 5_000.0);
    let mut budget_a = RpcBudget::new(
        5,
        2700.0,
        Some(state_path.clone()),
        Some(Arc::clone(&clock)),
    );
    let mut budget_b = RpcBudget::new(5, 2700.0, Some(state_path), Some(clock));

    // With 5 slots and reserve=4, only 1 spare slot can be consumed; retries or peers
    // seeing the same file must stop at the floor without marking the overall budget exhausted.
    assert!(budget_a.try_consume_reserving(4));
    assert_eq!(budget_a.used(), 1);
    assert_eq!(budget_a.remaining(), 4);
    assert!(!budget_a.exhausted);

    assert!(!budget_a.try_consume_reserving(4));
    assert!(!budget_a.exhausted);
    assert!(!budget_b.try_consume_reserving(4));
    assert!(!budget_b.exhausted);
    assert_eq!(budget_b.remaining(), 4);

    // Required consumers (`reserve = 0`) can still spend all 4 reserved slots.
    for _ in 0..4 {
        assert!(budget_b.try_consume());
    }
    assert_eq!(budget_b.remaining(), 0);
    assert!(!budget_b.try_consume());
    assert!(budget_b.exhausted);
}
