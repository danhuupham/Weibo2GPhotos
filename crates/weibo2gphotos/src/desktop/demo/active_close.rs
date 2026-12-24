//! Offline native window lifecycle fixture for an actual local VACUUM worker.

use std::error::Error;
use std::fs;
use std::path::Path;
use std::sync::Arc;
use std::thread;
use std::time::{Duration, Instant};

use w2g_core::config_profiles::AlbumEntry;
use w2g_core::credentials::MemoryCredentialStore;
use w2g_db::SyncDatabase;

use crate::desktop::{
    runtime::DesktopRuntime,
    types::{JobKind, JobPhase, JobStartReq},
};
use crate::platform::lock::ProcessLock;

const TITLE: &str = "Weibo2GPhotos Studio - Offline active VACUUM fixture";
const CONFIG: &str = "[desktop]\nclose_to_tray = false\nauto_sync_enabled = false\nauto_trash_enabled = false\nlive_watch_enabled = false\n";

fn wait_for<T>(
    description: &str,
    timeout: Duration,
    mut probe: impl FnMut() -> Option<T>,
) -> Result<T, String> {
    let deadline = Instant::now() + timeout;
    while Instant::now() < deadline {
        if let Some(value) = probe() {
            return Ok(value);
        }
        thread::sleep(Duration::from_millis(10));
    }
    Err(format!("Timed out waiting for {description}"))
}

fn vacuum_in_phase(runtime: &DesktopRuntime, phase: JobPhase) -> Option<u64> {
    runtime
        .app_state_sync()
        .maintenance_job
        .filter(|job| {
            job.kind == JobKind::Vacuum
                && job.progress.phase == phase
                && job.stop_requested == (phase == JobPhase::Stopping)
        })
        .map(|job| job.id)
}

// Fixture handshake only: a private test driver holds a SQLite writer without
// changing data. Dispatch the real runtime job, then observe its true phases.
fn run_worker(runtime: &DesktopRuntime, home: &Path) -> Result<u64, String> {
    wait_for(
        "the fixture writer transaction",
        Duration::from_secs(60),
        || home.join("writer-held").is_file().then_some(()),
    )?;
    let response = runtime
        .start_job_sync(JobStartReq::Vacuum)
        .map_err(|err| err.message)?;
    if !response.ok {
        return Err("Could not start the actual Vacuum job".to_owned());
    }
    let id = wait_for("active Vacuum", Duration::from_secs(5), || {
        vacuum_in_phase(runtime, JobPhase::Vacuum)
    })?;
    if !ProcessLock::new(home.join(".weibo2gphotos.lock")).probe() {
        return Err("Vacuum did not hold its run lock".to_owned());
    }
    fs::write(home.join("vacuum-active"), id.to_string()).map_err(|err| err.to_string())?;
    wait_for(
        "shutdown marking the same Vacuum stopping",
        Duration::from_secs(15),
        || vacuum_in_phase(runtime, JobPhase::Stopping).filter(|stopping| *stopping == id),
    )?;
    fs::write(home.join("vacuum-stopping"), id.to_string()).map_err(|err| err.to_string())?;
    Ok(id)
}

/// Launch a developer-only native lifecycle harness in a new disposable home.
/// The UI and close guard are the real Studio; this does not install IPC, tray,
/// a scheduler or a native credential store and never starts a network job.
pub fn run_active_vacuum_close_fixture() -> Result<(), Box<dyn Error>> {
    if std::env::var_os("GP_AUTH_DATA").is_some() || std::env::var_os("WEIBO_COOKIE").is_some() {
        return Err("Use the offline fixture launcher without inherited credentials".into());
    }
    let home = tempfile::Builder::new()
        .prefix("w2g-active-close-")
        .tempdir()?;
    let config_path = home.path().join("config.toml");
    let db_path = home.path().join("state.sqlite3");
    fs::write(&config_path, CONFIG)?;
    let db = SyncDatabase::open(&db_path)?;
    db.albums.upsert_album_entry(
        None,
        AlbumEntry::new("Synthetic active close", vec!["10001".to_owned()]),
    )?;
    db.discovery.set_user_screen_name("10001", "Fixture")?;
    let albums_before = db.albums.list_configured_albums()?;
    let stats_before = db.get_stats()?;
    db.close();

    let runtime = DesktopRuntime::with_credential_store(
        home.path().to_owned(),
        config_path.clone(),
        db_path.clone(),
        Arc::new(MemoryCredentialStore::new()),
        Arc::new(|| {}),
        Arc::new(|| {}),
    );
    let worker_runtime = runtime.clone();
    let worker_home = home.path().to_owned();
    let observer = thread::spawn(move || run_worker(&worker_runtime, &worker_home));

    // The same native GPUI window/close guard as the Studio demo. After the
    // window-manager Close returns from the event loop, drain the actual job.
    let opened = super::open_named(runtime.clone(), TITLE.to_owned(), (960., 560.));
    runtime.shutdown_blocking();
    fs::write(home.path().join("shutdown-returned"), b"")?;
    let Ok(finished) = observer.join() else {
        return Err("Vacuum observer panicked".into());
    };
    let id = finished?;
    opened?;
    let state = runtime.app_state_sync();
    if state.maintenance_job.is_some() {
        return Err("Actual Vacuum was still active after shutdown returned".into());
    }
    let Some(outcome) = state.last_outcome else {
        return Err("Actual Vacuum outcome was missing after shutdown".into());
    };
    if outcome.id != id || outcome.kind != JobKind::Vacuum {
        return Err("A different job outcome replaced the actual Vacuum".into());
    }
    if !outcome.ok {
        return Err(format!(
            "Actual Vacuum failed after writer release: {}",
            outcome.summary
        )
        .into());
    }
    if ProcessLock::new(home.path().join(".weibo2gphotos.lock")).probe() {
        return Err("Actual Vacuum run lock was still held after shutdown".into());
    }
    let db = SyncDatabase::open_existing(&db_path)
        .map_err(|error| format!("Reopen disposable database after Vacuum: {error:?}"))?;
    let history = db
        .job_runs
        .recent(10)
        .map_err(|error| format!("Read Vacuum history after shutdown: {error:?}"))?;
    if !matches!(history.as_slice(), [run] if run.kind == "vacuum" && run.ok) {
        return Err("Expected exactly one successful Vacuum history record".into());
    }
    if !db
        .check_integrity()
        .map_err(|error| format!("Check disposable database integrity after Vacuum: {error:?}"))?
    {
        return Err("Disposable database integrity failed after Vacuum".into());
    }
    if !db
        .check_consistency()
        .map_err(|error| format!("Check disposable database consistency after Vacuum: {error:?}"))?
        .is_empty()
    {
        return Err("Disposable database consistency failed after Vacuum".into());
    }
    if db
        .albums
        .list_configured_albums()
        .map_err(|error| format!("Read synthetic albums after Vacuum: {error:?}"))?
        != albums_before
        || db
            .get_stats()
            .map_err(|error| format!("Read synthetic statistics after Vacuum: {error:?}"))?
            != stats_before
        || db
            .discovery
            .get_user_state("10001")
            .map_err(|error| format!("Read synthetic account after Vacuum: {error:?}"))?
            .screen_name
            != "Fixture"
    {
        return Err("Vacuum close changed the disposable database's synthetic data".into());
    }
    if fs::read_to_string(&config_path)? != CONFIG {
        return Err("Vacuum close changed the disposable configuration".into());
    }
    db.close();
    drop(runtime);
    home.close()
        .map_err(|error| format!("Could not remove the disposable fixture home: {error}"))?;
    Ok(())
}
