fn seed_cover_pick(
    dir: &Path,
    album: &str,
    album_id: &str,
    uid: &str,
    pid: &str,
    post_id: &str,
    dedup: Option<&str>,
) -> std::path::PathBuf {
    let (_, db) = temp_settings_and_db(dir, vec![]);
    db.albums.set_album_id(album, album_id).unwrap();
    let mut rec = PhotoRecord::new(pid, post_id, PhotoStatus::Uploaded);
    rec.media_key = Some("mk1".to_owned());
    rec.dedup_key = dedup.map(ToOwned::to_owned);
    db.photos
        .record_batch_sync(
            uid,
            1,
            &[post_id.to_owned()],
            &[rec],
            Some(album),
            &[PostRecord::new(post_id)],
        )
        .unwrap();
    db.albums.set_cover_pick(uid, pid).unwrap();
    let db_path = db.db_path.clone();
    drop(db);
    db_path
}

fn find_cover_pick(db_path: &Path, pid: &str) -> w2g_db::AlbumCoverRecord {
    let db = SyncDatabase::open(db_path).unwrap();
    let record = db
        .albums
        .list_covers(None)
        .unwrap()
        .into_iter()
        .find(|row| row.pid == pid)
        .expect("seeded cover pick");
    drop(db);
    record
}

fn mock_gp_client(backend: &Arc<MockFeMaintenanceBackend>) -> GPhotosClient {
    let dyn_backend: Arc<dyn RpcBackend> = Arc::<MockFeMaintenanceBackend>::clone(backend);
    GPhotosClient::with_backend("auth=mock", dyn_backend)
}

const EXACT_COVER_MAIN: &str = "Fixture Album 2026";
const EXACT_COVER_OTHER: &str = "Fixture Album";

fn seed_exact_cover_fixture(dir: &Path) -> (Arc<SyncDatabase>, ExactCoverScope) {
    let (_, db) = temp_settings_and_db(dir, vec![]);
    let main = EXACT_COVER_MAIN;
    let other = EXACT_COVER_OTHER;
    for (name, uid, id) in [
        (main, "123456", "selected-primary"),
        (other, "123457", "other-primary"),
    ] {
        db.albums
            .upsert_album_preserving_metadata(None, name, None, vec![uid.to_owned()])
            .unwrap();
        db.albums.set_album_id(name, id).unwrap();
    }
    let selected_num = db.albums.album_num_for_name(main).unwrap().unwrap();
    let chosen = ExactCoverScope::LogicalAlbum {
        name: main.to_owned(),
        album_num: selected_num,
    };
    db.albums
        .upsert_album_shard(main, 2018, 2018, "selected-shard", false)
        .unwrap();
    // This colliding display title appears after the UI selected the primary.
    db.albums
        .upsert_album_shard(other, 2026, 2026, "other-shard", false)
        .unwrap();
    for (name, uid, pid, post, year) in [
        (main, "123456", "selected-photo", "p1", 2025),
        (main, "123456", "selected-shard-photo", "p2", 2018),
        (other, "123457", "other-shard-photo", "p3", 2026),
    ] {
        let mut photo = make_uploaded_dedup_photo(pid, post, "dk1");
        photo.taken_ts =
            Some(w2g_core::datetime::display_year_start_unix_secs(year).unwrap() as f64 + 60.0);
        db.photos
            .record_batch_sync(
                uid,
                1,
                &[post.to_owned()],
                &[photo],
                Some(name),
                &[PostRecord::new(post)],
            )
            .unwrap();
        assert!(db.albums.set_cover_pick(uid, pid).unwrap().is_some());
    }
    (db, chosen)
}

fn cover_plan_ids(summary: &w2g_sync::maint::set_covers::SetCoversSummary) -> Vec<String> {
    let mut ids = summary
        .planned
        .iter()
        .map(|item| item.album_id.clone())
        .collect::<Vec<_>>();
    ids.sort_unstable();
    ids
}

#[test]
fn exact_cover_apply_ignores_the_other_albums_colliding_shard() {
    let dir = TempDir::new().unwrap();
    let (db, chosen) = seed_exact_cover_fixture(dir.path());
    let main = EXACT_COVER_MAIN;
    let backend = Arc::new(MockFeMaintenanceBackend::default());
    let client = mock_gp_client(&backend);
    let legacy = set_covers_with_client(
        &db.db_path,
        &[main.to_owned()],
        true,
        Some(&client),
        "",
        false,
    )
    .unwrap();
    assert_eq!(
        cover_plan_ids(&legacy),
        ["other-shard", "selected-primary", "selected-shard"]
    );

    let run = |scope, dry_run| {
        set_exact_covers_with_client_and_progress(
            &db.db_path,
            scope,
            dry_run,
            Some(&client),
            "",
            false,
            None,
            true,
            None,
        )
    };
    let dry_run = run(&chosen, true).unwrap();
    assert_eq!(
        cover_plan_ids(&dry_run),
        ["selected-primary", "selected-shard"]
    );
    assert!(backend.set_covers.lock().unwrap().is_empty());
    assert_eq!(backend.collection_pages.load(Ordering::SeqCst), 0);

    let apply = run(&chosen, false).unwrap();
    assert_eq!(cover_plan_ids(&apply), cover_plan_ids(&dry_run));
    assert_eq!(apply.applied.len(), 2);
    let mut mutated = backend
        .set_covers
        .lock()
        .unwrap()
        .iter()
        .map(|(id, _, _)| id.clone())
        .collect::<Vec<_>>();
    mutated.sort_unstable();
    assert_eq!(mutated, ["selected-primary", "selected-shard"]);
    let mut read_ids = backend.cover_collection_reads.lock().unwrap().clone();
    read_ids.sort_unstable();
    read_ids.dedup();
    assert_eq!(read_ids, ["selected-primary", "selected-shard"]);
    let other_pick = find_cover_pick(&db.db_path, "other-shard-photo");
    assert_ne!(
        other_pick.status("other-shard"),
        w2g_db::CoverPickStatus::Applied
    );

    let pages_after_apply = backend.collection_pages.load(Ordering::SeqCst);
    let retry = set_exact_covers_with_client_and_progress(
        &db.db_path,
        &chosen,
        false,
        Some(&client),
        "",
        false,
        None,
        false,
        None,
    )
    .unwrap();
    assert_eq!(cover_plan_ids(&retry), cover_plan_ids(&apply));
    assert_eq!(retry.skipped.len(), 2);
    assert_eq!(retry.applied, Vec::new());
    assert_eq!(backend.set_covers.lock().unwrap().len(), 2);
    assert_eq!(
        backend.collection_pages.load(Ordering::SeqCst),
        pages_after_apply
    );
}

#[test]
fn legacy_cover_apply_blocks_shared_destinations_before_any_rpc() {
    use w2g_sync::maint::error::MaintError;

    let dir = TempDir::new().unwrap();
    let (db, _) = seed_exact_cover_fixture(dir.path());
    // Simulate a retained conflicting binding: two distinct picks, for one
    // primary and another album's year collection, target one remote album.
    db.albums
        .upsert_album_shard(EXACT_COVER_OTHER, 2026, 2026, "selected-primary", false)
        .unwrap();
    let before = db.albums.list_covers(None).unwrap();
    let primary = before
        .iter()
        .find(|pick| pick.pid == "selected-photo")
        .unwrap();
    let other = before
        .iter()
        .find(|pick| pick.pid == "other-shard-photo")
        .unwrap();
    assert_ne!(primary.album_num, other.album_num);
    assert_ne!(primary.media_key, other.media_key);
    let backend = Arc::new(MockFeMaintenanceBackend::default());
    let client = mock_gp_client(&backend);
    let run = |filters: &[String], dry_run, force| {
        set_covers_with_client_and_progress(
            &db.db_path,
            filters,
            dry_run,
            Some(&client),
            "",
            false,
            None,
            force,
            None,
        )
    };

    // All includes a disjoint valid pick as well; reject the entire requested
    // pass, not just the second conflicting cover. Legacy title filters must
    // also detect a shared destination owned outside the requested scope.
    for filters in [
        Vec::new(),
        vec![EXACT_COVER_MAIN.to_owned()],
        vec![EXACT_COVER_OTHER.to_owned()],
    ] {
        for (dry_run, force) in [(false, false), (true, false), (false, true)] {
            let result = run(&filters, dry_run, force);
            assert_eq!(
                backend.collection_pages.load(Ordering::SeqCst),
                0,
                "shared destination reached Google Photos: {result:?}"
            );
            assert!(backend.cover_collection_reads.lock().unwrap().is_empty());
            assert!(backend.set_covers.lock().unwrap().is_empty());
            assert!(
                matches!(result, Err(MaintError::Validation(message)) if message.contains("also bound") && message.contains("no covers were applied"))
            );
            assert_eq!(db.albums.list_covers(None).unwrap(), before);
            assert_eq!(
                db.albums.get_album_id(EXACT_COVER_MAIN).unwrap().as_deref(),
                Some("selected-primary")
            );
            assert_eq!(
                db.albums.get_album_shards(EXACT_COVER_OTHER).unwrap()[0].album_id,
                "selected-primary"
            );
        }
    }

    // A truly disjoint display-title filter still selects just that shard,
    // even while the unrelated binding conflict exists.
    let disjoint = w2g_core::datetime::format_album_shard_title(EXACT_COVER_MAIN, 2018, 2018);
    let selected = run(&[disjoint], false, false).unwrap();
    assert_eq!(cover_plan_ids(&selected), ["selected-shard"]);
    assert_eq!(selected.applied.len(), 1);
    assert!(!selected.has_failures());
    assert_eq!(backend.set_covers.lock().unwrap()[0].0, "selected-shard");
    assert_eq!(backend.set_covers.lock().unwrap().len(), 1);
    assert_eq!(find_cover_pick(&db.db_path, "selected-photo"), *primary);
    assert_eq!(find_cover_pick(&db.db_path, "other-shard-photo"), *other);

    // Once the ownership conflict is repaired, All works as before and
    // preserves the receipt of the already-applied disjoint cover.
    db.albums
        .upsert_album_shard(EXACT_COVER_OTHER, 2026, 2026, "other-shard", false)
        .unwrap();
    let preview = run(&[], true, false).unwrap();
    assert_eq!(
        cover_plan_ids(&preview),
        ["other-shard", "selected-primary", "selected-shard"]
    );
    let all = run(&[], false, false).unwrap();
    assert_eq!(cover_plan_ids(&all), cover_plan_ids(&preview));
    assert_eq!(all.applied.len(), 2);
    assert_eq!(all.skipped.len(), 1);
    assert_eq!(all.skipped[0].album_id, "selected-shard");
    assert!(!all.has_failures());
    let mut mutations = backend
        .set_covers
        .lock()
        .unwrap()
        .iter()
        .map(|(id, _, _)| id.clone())
        .collect::<Vec<_>>();
    mutations.sort_unstable();
    assert_eq!(
        mutations,
        ["other-shard", "selected-primary", "selected-shard"]
    );
    for (pid, dest) in [
        ("other-shard-photo", "other-shard"),
        ("selected-photo", "selected-primary"),
        ("selected-shard-photo", "selected-shard"),
    ] {
        assert_eq!(
            find_cover_pick(&db.db_path, pid).status(dest),
            w2g_db::CoverPickStatus::Applied
        );
    }
}

#[test]
fn exact_cover_collection_blocks_stale_unbound_and_shared_slots() {
    let dir = TempDir::new().unwrap();
    let (db, _) = seed_exact_cover_fixture(dir.path());
    let main = EXACT_COVER_MAIN;
    let other = EXACT_COVER_OTHER;
    let selected_num = db.albums.album_num_for_name(main).unwrap().unwrap();
    let backend = Arc::new(MockFeMaintenanceBackend::default());
    let client = mock_gp_client(&backend);
    let run = |scope, dry_run| {
        set_exact_covers_with_client_and_progress(
            &db.db_path,
            scope,
            dry_run,
            Some(&client),
            "",
            false,
            None,
            true,
            None,
        )
    };
    let slot = ExactCoverScope::Collection {
        name: main.to_owned(),
        album_num: selected_num,
        start_year: 2018,
    };
    assert_eq!(
        cover_plan_ids(&run(&slot, true).unwrap()),
        ["selected-shard"]
    );
    assert_eq!(
        cover_plan_ids(&run(&slot, false).unwrap()),
        ["selected-shard"]
    );
    assert_eq!(backend.set_covers.lock().unwrap()[0].0, "selected-shard");
    assert_eq!(backend.set_covers.lock().unwrap().len(), 1);
    assert!(
        backend
            .cover_collection_reads
            .lock()
            .unwrap()
            .iter()
            .all(|id| id == "selected-shard")
    );

    backend.set_covers.lock().unwrap().clear();
    let pages = backend.collection_pages.load(Ordering::SeqCst);
    let stale = ExactCoverScope::LogicalAlbum {
        name: main.to_owned(),
        album_num: db.albums.album_num_for_name(other).unwrap().unwrap(),
    };
    assert!(run(&stale, false).is_err());
    // Old state can contain a shared ID even when display titles differ.
    db.albums
        .upsert_album_shard(other, 2026, 2026, "selected-shard", false)
        .unwrap();
    assert!(run(&slot, false).is_err());
    assert!(run(&slot, true).is_err());
    db.albums.set_album_id(main, "").unwrap();
    let unbound = ExactCoverScope::Collection {
        name: main.to_owned(),
        album_num: selected_num,
        start_year: i32::MIN,
    };
    assert!(run(&unbound, false).is_err());
    assert!(backend.set_covers.lock().unwrap().is_empty());
    assert_eq!(backend.collection_pages.load(Ordering::SeqCst), pages);
}

fn pin_primary_cover(db: &SyncDatabase) -> ExactCoverScope {
    let (_, slot) = ReadOnlyPool::with_actor(&db.db_path, "test-loupe-cover")
        .query_photo_detail_with_cover_slot("123456", "selected-photo")
        .unwrap()
        .unwrap();
    let slot = slot.unwrap();
    assert_eq!(slot.album_id, "selected-primary");
    let (target, _) = PickerState::new(db.db_path.clone())
        .pick_cover_target_if_current_blocking("123456", "selected-photo", slot.key)
        .unwrap();
    ExactCoverScope::Pinned {
        name: target.logical_album,
        title: target.title,
        album_id: slot.album_id,
        pick: Box::new(target.record),
    }
}

fn run_cover_apply(
    db: &SyncDatabase,
    scope: &ExactCoverScope,
    backend: &Arc<MockFeMaintenanceBackend>,
) -> Result<w2g_sync::maint::set_covers::SetCoversSummary, w2g_sync::maint::error::MaintError> {
    let client = mock_gp_client(backend);
    set_exact_covers_with_client_and_progress(
        &db.db_path,
        scope,
        false,
        Some(&client),
        "",
        false,
        None,
        false,
        None,
    )
}

#[test]
fn stale_pinned_cover_never_sends_an_rpc_for_replaced_pick_or_binding() {
    enum StaleCover {
        Pick,
        Binding,
        SharedBinding,
    }
    for case in [
        StaleCover::Pick,
        StaleCover::Binding,
        StaleCover::SharedBinding,
    ] {
        let dir = TempDir::new().unwrap();
        let (db, _) = seed_exact_cover_fixture(dir.path());
        let scope = pin_primary_cover(&db);
        match case {
            StaleCover::Binding => db
                .albums
                .set_album_id(EXACT_COVER_MAIN, "replacement-primary")
                .unwrap(),
            StaleCover::SharedBinding => db
                .albums
                .set_album_id(EXACT_COVER_OTHER, "selected-primary")
                .unwrap(),
            StaleCover::Pick => {
                let photo = make_uploaded_dedup_photo("new-primary-photo", "p4", "new-key");
                db.photos
                    .record_batch_sync(
                        "123456",
                        1,
                        &["p4"],
                        &[photo],
                        Some(EXACT_COVER_MAIN),
                        &[PostRecord::new("p4")],
                    )
                    .unwrap();
                let new_pick = db
                    .albums
                    .set_cover_pick("123456", "new-primary-photo")
                    .unwrap()
                    .unwrap();
                assert_eq!(new_pick.start_year, i32::MIN);
            }
        }
        let before = db.albums.list_covers(None).unwrap();
        let backend = Arc::new(MockFeMaintenanceBackend::default());
        let error = run_cover_apply(&db, &scope, &backend).unwrap_err();
        assert!(error.to_string().contains("No cover update was sent"));
        assert_eq!(backend.collection_pages.load(Ordering::SeqCst), 0);
        assert!(backend.set_covers.lock().unwrap().is_empty());
        assert_eq!(db.albums.list_covers(None).unwrap(), before);
    }
}

fn scripted_cover_page(photo_id: &str, key: &str, next: Option<&str>) -> Value {
    let mut info = vec![Value::Null; 41];
    info[40] = json!("other-cover");
    json!([
        null,
        [[photo_id, ["https://lh3/cover"], "100", key]],
        next,
        info
    ])
}

#[test]
fn pinned_cover_rejects_wrong_dedup_with_matching_id_but_manual_keeps_fallback() {
    let dir = TempDir::new().unwrap();
    let (db, _) = seed_exact_cover_fixture(dir.path());
    let scope = pin_primary_cover(&db);
    let backend = Arc::new(MockFeMaintenanceBackend::default());
    let misleading = scripted_cover_page("mk-selected-photo", "dk-other", None);
    backend
        .scripted_cover_pages
        .lock()
        .unwrap()
        .push_back(misleading.clone());
    let summary = run_cover_apply(&db, &scope, &backend).unwrap();
    assert!(summary.has_failures());
    assert_eq!(summary.applied.len(), 0);
    assert_eq!(backend.collection_pages.load(Ordering::SeqCst), 1);
    assert!(backend.set_covers.lock().unwrap().is_empty());

    // Explicit Apply still supports the old fallback to the collection photo ID.
    backend
        .scripted_cover_pages
        .lock()
        .unwrap()
        .push_back(misleading);
    let manual = ExactCoverScope::Collection {
        name: EXACT_COVER_MAIN.to_owned(),
        album_num: db
            .albums
            .album_num_for_name(EXACT_COVER_MAIN)
            .unwrap()
            .unwrap(),
        start_year: i32::MIN,
    };
    assert_eq!(
        run_cover_apply(&db, &manual, &backend)
            .unwrap()
            .applied
            .len(),
        1
    );
    let calls = backend.set_covers.lock().unwrap();
    assert_eq!(calls.len(), 1);
    assert_eq!(calls[0].1, "mk-selected-photo");
    assert_eq!(calls[0].2, "dk-other");
}

#[test]
fn pinned_cover_looks_past_a_wrong_dedup_id_to_a_later_approved_match() {
    let dir = TempDir::new().unwrap();
    let (db, _) = seed_exact_cover_fixture(dir.path());
    let scope = pin_primary_cover(&db);
    let backend = Arc::new(MockFeMaintenanceBackend::default());
    backend.scripted_cover_pages.lock().unwrap().extend([
        scripted_cover_page("mk-selected-photo", "dk-other", Some("page-two")),
        scripted_cover_page("approved-on-next-page", "dk1", None),
    ]);
    let summary = run_cover_apply(&db, &scope, &backend).unwrap();
    assert_eq!(summary.applied.len(), 1);
    assert!(backend.collection_pages.load(Ordering::SeqCst) >= 2);
    let calls = backend.set_covers.lock().unwrap();
    assert_eq!(calls.len(), 1);
    assert_eq!(calls[0].0, "selected-primary");
    assert_eq!(calls[0].1, "approved-on-next-page");
    assert_eq!(calls[0].2, "dk1");
}

fn seed_pinned_metadata_collision(db: &SyncDatabase) {
    db.albums
        .upsert_album_preserving_metadata(
            None,
            EXACT_COVER_MAIN,
            None,
            vec!["123450".to_owned(), "123456".to_owned()],
        )
        .unwrap();
    for (uid, pid, filename, score, key) in [
        (
            "123450",
            "000-colliding-photo",
            "wrong.jpg",
            3.0,
            "dk-other",
        ),
        ("123450", "selected-photo", "wrong-uid.jpg", 2.0, "dk-other"),
        ("123456", "selected-photo", "approved.jpg", 8.0, "dk1"),
    ] {
        let mut photo = make_uploaded_dedup_photo(pid, "p4", key);
        photo.filename = Some(filename.to_owned());
        photo.media_key = Some("mk-selected-photo".to_owned());
        photo.photo_score = score;
        photo.taken_ts =
            Some(w2g_core::datetime::display_year_start_unix_secs(2025).unwrap() as f64 + 60.0);
        db.photos
            .record_batch_sync(
                uid,
                1,
                &["p4"],
                &[photo],
                Some(EXACT_COVER_MAIN),
                &[PostRecord::new("p4")],
            )
            .unwrap();
    }
}

#[test]
fn pinned_cover_applies_only_the_approved_photo_and_physical_destination() {
    let dir = TempDir::new().unwrap();
    let (db, _) = seed_exact_cover_fixture(dir.path());
    seed_pinned_metadata_collision(&db);
    let scope = pin_primary_cover(&db);
    let backend = Arc::new(MockFeMaintenanceBackend::default());
    let summary = run_cover_apply(&db, &scope, &backend).unwrap();
    assert_eq!(summary.applied.len(), 1);
    assert_eq!(summary.applied[0].pid, "selected-photo");
    assert_eq!(summary.applied[0].filename, "approved.jpg");
    assert!((summary.applied[0].photo_score - 8.0).abs() < f64::EPSILON);
    assert_eq!(
        *backend.set_covers.lock().unwrap(),
        [(
            "selected-primary".to_owned(),
            "mk1".to_owned(),
            "dk1".to_owned()
        )]
    );
    let pick = find_cover_pick(&db.db_path, "selected-photo");
    assert_eq!(pick.applied_cover_id.as_deref(), Some("mk1"));
    assert_eq!(pick.applied_album_id.as_deref(), Some("selected-primary"));
}

#[test]
fn pinned_cover_does_not_stamp_a_late_rebinding_after_the_approved_rpc() {
    for failure in [
        None,
        Some(CoverTestFailure::RpcError),
        Some(CoverTestFailure::NotAccepted),
    ] {
        let dir = TempDir::new().unwrap();
        let (db, _) = seed_exact_cover_fixture(dir.path());
        let scope = pin_primary_cover(&db);
        let backend = Arc::new(MockFeMaintenanceBackend {
            cover_test_failure: failure,
            ..Default::default()
        });
        *backend.rebind_after_cover_rpc.lock().unwrap() = Some(Arc::clone(&db));
        let summary = run_cover_apply(&db, &scope, &backend).unwrap();
        assert!(summary.has_failures());
        assert_eq!(summary.applied.len(), 0);
        assert!(backend.rebind_after_cover_rpc.lock().unwrap().is_none());
        let calls = backend.set_covers.lock().unwrap();
        if failure.is_none() {
            assert_eq!(calls.len(), 1);
            assert_eq!(calls[0].0, "selected-primary");
        } else {
            assert!(calls.is_empty());
        }
        assert_eq!(
            db.albums.get_album_id(EXACT_COVER_MAIN).unwrap().as_deref(),
            Some("replacement-primary")
        );
        let pick = find_cover_pick(&db.db_path, "selected-photo");
        assert!(pick.applied_album_id.is_none());
        assert!(pick.applied_cover_id.is_none());
        assert!(pick.last_error.is_none());
    }
}
