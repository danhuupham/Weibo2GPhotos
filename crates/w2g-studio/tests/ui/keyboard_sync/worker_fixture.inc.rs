struct JourneyFixture {
    // Drain the worker before closing or removing any disposable DB handle.
    worker: WorkerGuard,
    runtime: DesktopRuntime,
    db: SyncDatabase,
    home: tempfile::TempDir,
    remote: Arc<FirstProfileFixture>,
    wall_pending: std::sync::mpsc::Receiver<()>,
    peer_entry: AlbumEntry,
    peer_state: UserState,
    peer_summary: Option<AccountSummary>,
}

impl JourneyFixture {
    fn new() -> TestResult<Self> {
        Self::with_notify(Arc::new(|| {}))
    }

    fn with_notify(notify: Arc<dyn Fn() + Send + Sync>) -> TestResult<Self> {
        let home = tempfile::tempdir()?;
        let config = home.path().join("config.toml");
        let mut doc = ConfigDocument::default();
        doc.screening.mode = ScreeningMode::AllPhotos;
        doc.metadata.mode = MetadataMode::Preserve;
        doc.discovery.feed_discovery = false;
        doc.discovery.wall_page_delay = 0.0;
        doc.safety.check_remote_duplicates = true;
        save_config_doc(&config, &doc)?;

        // Deliberately INVALID cookie, not a fake valid session: if any fixture
        // seam regresses to the HTTP client, parsing fails before Visitor setup.
        // Google Photos credentials are unset, so its live constructor fails too.
        let credentials = Arc::new(MemoryCredentialStore::new());
        require(
            w2g_weibo::parse_weibo_cookie_str("Cookie:").is_err(),
            "Malformed fixture credential must fail before network setup",
        )?;
        credentials.set(CredentialKey::WeiboCookie, "Cookie:")?;
        require(
            credentials.get(CredentialKey::GpAuthData)?.is_none(),
            "Fixture Google Photos credentials must be unset",
        )?;
        let mut runtime = DesktopRuntime::with_credential_store(
            home.path().to_path_buf(),
            config,
            home.path().join("state.sqlite3"),
            credentials,
            notify,
            Arc::new(|| {}),
        );
        // A distinct saved peer is the only pre-existing library data. The
        // selected profile and its upload must be created by this journey.
        runtime.upsert_album_sync(
            AlbumDraft {
                name: PEER.to_owned(),
                uids_text: PEER_SOURCE.to_owned(),
                ..AlbumDraft::default()
            }
            .to_upsert_req()
            .map_err(|problem| problem.text())?,
        )?;
        let db = SyncDatabase::open(runtime.db_path())?;
        db.albums.set_album_id(PEER, PEER_DESTINATION)?;
        let peer_entry = db
            .albums
            .list_configured_albums()?
            .pop()
            .ok_or("missing peer profile")?;
        require_equal(&peer_entry.name, &PEER)?;
        let peer_state = db.discovery.get_user_state(PEER_SOURCE)?;
        let peer_summary = db.discovery.summarize_account(PEER_SOURCE)?;

        let (remote, wall_pending, release_wall) = FirstProfileFixture::for_keyboard_sync()?;
        let remote = Arc::new(remote);
        runtime.install_fixture_sync(FixtureSyncPorts {
            weibo: Arc::<FirstProfileFixture>::clone(&remote),
            media: Arc::<FirstProfileFixture>::clone(&remote),
            gphotos: Arc::<FirstProfileFixture>::clone(&remote),
        });
        runtime.fixture_cdn = Some(Arc::<FirstProfileFixture>::clone(&remote));
        let preview = Arc::clone(&remote);
        runtime.fixture_first_page = Some(Arc::new(move |uid| preview.first_page(uid)));
        let worker = WorkerGuard {
            runtime: runtime.clone(),
            release: Some(release_wall),
        };
        Ok(Self {
            worker,
            runtime,
            db,
            home,
            remote,
            wall_pending,
            peer_entry,
            peer_state,
            peer_summary,
        })
    }
}

fn start_held_fixture_worker(fixture: &JourneyFixture) -> TestResult<(u64, std::path::PathBuf)> {
    let draft = AlbumDraft {
        name: FIRST.to_owned(),
        uids_text: SOURCE.to_owned(),
        ..AlbumDraft::default()
    };
    fixture
        .runtime
        .create_album_sync(draft.to_upsert_req().map_err(|problem| problem.text())?)?;
    let album_num = fixture
        .db
        .albums
        .album_num_for_name(FIRST)?
        .ok_or("Missing saved fixture")?;
    fixture
        .runtime
        .bind_primary_sync(FIRST, album_num, DESTINATION)?;
    let request = scoped_sync_request(FIRST)?;
    require(
        fixture
            .runtime
            .start_album_sync(&request, &[SOURCE.to_owned()])?
            .ok,
        "The actual fixture job must start",
    )?;
    fixture.wall_pending.recv_timeout(Duration::from_secs(5))?;
    let state = fixture.runtime.app_state_sync();
    let [job] = state.active_jobs.as_slice() else {
        return Err("Expected the actual pending worker".into());
    };
    let job_id = job.id;
    let lock_path = fixture.home.path().join(".weibo2gphotos.lock");
    require(
        ProcessLock::new(lock_path.clone()).probe(),
        "Pending worker must hold the lock",
    )?;

    Ok((job_id, lock_path))
}

fn assert_interrupted_fixture_worker(
    runtime: &DesktopRuntime,
    db: &SyncDatabase,
    remote: &FirstProfileFixture,
    lock_path: std::path::PathBuf,
    job_id: u64,
) -> TestResult {
    require(
        !ProcessLock::new(lock_path).probe(),
        "Guard must drain and release the run lock",
    )?;
    let state = runtime.app_state_sync();
    require(
        state.active_jobs.is_empty(),
        "Guard must finish the pending job",
    )?;
    let last = state.last_outcome.ok_or("Missing drained worker outcome")?;
    require_equal(&last.id, &job_id)?;
    require_equal(&last.outcome_kind(), &JobOutcomeKind::Interrupted)?;
    let runs = db.runs.get_recent_runs(2)?;
    require_equal(&runs.len(), &1)?;
    require_equal(&runs[0].status, &Some(RunStatus::Interrupted))?;
    require(
        runs[0].completed_at.is_some(),
        "Drained run must be settled",
    )?;
    require_equal(&runs[0].photos_uploaded, &0)?;
    require(
        db.query_photo_detail(SOURCE, SYNC_PHOTO)?.is_none(),
        "Guard abort must not upload a photo",
    )?;
    // Only the explicit binding verification occurred. The interrupted
    // wall read never advanced to the upload-time destination check.
    remote.assert_reads(&[DESTINATION]);
    remote.assert_sync_calls(&["user", "wall"])?;
    Ok(())
}

#[test]
fn fixture_worker_guard_disconnects_pending_wall_before_drain() -> TestResult {
    let fixture = JourneyFixture::new()?;
    let (job_id, lock_path) = start_held_fixture_worker(&fixture)?;
    // The actual RAII cleanup sends no release message and drains before
    // the disposable database can be removed.
    drop(fixture.worker);
    assert_interrupted_fixture_worker(
        &fixture.runtime,
        &fixture.db,
        &fixture.remote,
        lock_path,
        job_id,
    )
}

fn wait_for_fixture_settlement(runtime: &DesktopRuntime, job_id: u64) -> TestResult {
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        let state = runtime.app_state_sync();
        if state.active_jobs.is_empty()
            && state
                .last_outcome
                .as_ref()
                .is_some_and(|outcome| outcome.id == job_id)
        {
            return Ok(());
        }
        require(
            Instant::now() < deadline,
            "Worker must settle while cleanup is paused",
        )?;
        std::thread::sleep(Duration::from_millis(10));
    }
}

#[test]
fn fixture_cleanup_publishes_stop_before_wall_disconnect() -> TestResult {
    let mut fixture = JourneyFixture::new()?;
    let (job_id, lock_path) = start_held_fixture_worker(&fixture)?;
    let release = fixture
        .worker
        .release
        .take()
        .ok_or("Missing release sender")?;
    let mut settled = Err("Disconnect callback did not run".into());
    // Permit the actual worker to finish during a deliberate scheduling
    // pause immediately after the sender is disconnected. A stop signal
    // published only after this callback is too late for run finalization.
    fixture.runtime.drain_fixture_workers(|| {
        drop(release);
        settled = wait_for_fixture_settlement(&fixture.runtime, job_id);
    });
    settled?;
    assert_interrupted_fixture_worker(
        &fixture.runtime,
        &fixture.db,
        &fixture.remote,
        lock_path,
        job_id,
    )
}

#[test]
fn fixture_wall_gate_disconnects_before_request() -> TestResult {
    use w2g_sync::ports::WeiboClientOps;

    let (fixture, pending, release) = FirstProfileFixture::for_keyboard_sync()?;
    drop(release);
    let (finished, result) = std::sync::mpsc::channel();
    let worker = std::thread::spawn(move || {
        let aborted = fixture
            .get_image_wall(SOURCE, None)
            .is_err_and(|error| error.is_aborted());
        finished.send((aborted, fixture.assert_sync_calls(&["wall"])))
    });
    pending.recv_timeout(Duration::from_secs(5))?;
    let (aborted, calls) = result.recv_timeout(Duration::from_secs(5))?;
    worker.join().map_err(|payload| {
        let detail = payload
            .downcast_ref::<String>()
            .map(String::as_str)
            .or_else(|| payload.downcast_ref::<&str>().copied())
            .unwrap_or("non-string panic payload");
        format!("Fixture wall worker panicked: {detail}")
    })??;
    require(aborted, "Disconnected gate must return a cancellation")?;
    calls?;
    Ok(())
}
