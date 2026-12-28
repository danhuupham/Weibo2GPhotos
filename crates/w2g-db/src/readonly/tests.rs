use super::*;
use std::sync::Barrier;

#[test]
fn readonly_pool_shares_reads_concurrently_and_invalidates_on_removal() {
    let dir = tempfile::TempDir::new().unwrap();
    let db_path = dir.path().join("shared_ro.sqlite3");
    let db = SyncDatabase::open(&db_path).unwrap();
    db.albums.set_album_id("Alb1", "ga-1").unwrap();
    db.close();

    let pool = ReadOnlyPool::new(&db_path);
    assert_eq!(pool.query_albums().unwrap().len(), 1);

    let barrier = Arc::new(Barrier::new(4));
    let threads: Vec<_> = (0..4)
        .map(|_| {
            let p = pool.clone();
            let b = Arc::clone(&barrier);
            std::thread::spawn(move || {
                p.with_read(|conn| {
                    b.wait();
                    queries::rollups::query_albums(conn)
                })
            })
        })
        .collect();
    for thread in threads {
        let albums = thread.join().unwrap().unwrap();
        assert_eq!(albums.len(), 1);
        assert_eq!(albums[0].album_name, "Alb1");
    }

    pool.invalidate_handle().unwrap();
    fs::remove_file(&db_path).unwrap();
    assert!(matches!(pool.query_albums(), Err(DbError::NotFound(_))));

    let fresh = SyncDatabase::open(&db_path).unwrap();
    fresh.albums.set_album_id("Alb2", "ga-2").unwrap();
    fresh.close();
    let reopened = pool.query_albums().unwrap();
    assert_eq!(reopened.len(), 1);
    assert_eq!(reopened[0].album_name, "Alb2");
}

#[test]
fn db_access_and_read_view_share_live_state_without_reopening() {
    let dir = tempfile::TempDir::new().unwrap();
    let db_path = dir.path().join("access.sqlite3");

    assert!(matches!(
        DbAccess::open_existing(&db_path, true),
        Err(DbError::NotFound(_))
    ));
    assert!(matches!(
        DbAccess::open_existing(&db_path, false),
        Err(DbError::NotFound(_))
    ));

    let db = SyncDatabase::open(&db_path).unwrap();
    db.albums.set_album_id("ViewAlb", "ga-1").unwrap();
    assert_eq!(
        db.read_view().get_album_id("ViewAlb").unwrap().as_deref(),
        Some("ga-1")
    );
    db.close();

    let ro = DbAccess::open_existing(&db_path, true).unwrap();
    assert!(ro.writer().is_none());
    assert_eq!(
        ro.reader().get_album_id("ViewAlb").unwrap().as_deref(),
        Some("ga-1")
    );
    drop(ro);

    let rw = DbAccess::open_existing(&db_path, false).unwrap();
    rw.writer()
        .unwrap()
        .albums
        .set_album_id("ViewAlb", "ga-2")
        .unwrap();
    assert_eq!(
        rw.reader().get_album_id("ViewAlb").unwrap().as_deref(),
        Some("ga-2")
    );
}

#[test]
fn has_google_photos_account_state_tracks_bindings_shards_and_photos() {
    let dir = tempfile::TempDir::new().unwrap();
    let db_path = dir.path().join("account_state.sqlite3");

    // Fresh DB with only an unbound local album profile has no Google Photos account state.
    let db = SyncDatabase::open(&db_path).unwrap();
    db.albums
        .create_album_entry(&AlbumEntry {
            name: "Unbound".to_owned(),
            han: None,
            uids: vec!["1000000001".to_owned()],
            overrides: w2g_core::config_profiles::AlbumOverrides::default(),
        })
        .unwrap();
    assert!(!db.read_view().has_google_photos_account_state().unwrap());

    // Binding a Google Photos album ID marks account-specific state present.
    db.albums.set_album_id("Unbound", "ga-bound-1").unwrap();
    assert!(db.read_view().has_google_photos_account_state().unwrap());
    db.close();

    // A queued pending photo also marks account-specific state present.
    let db2_path = dir.path().join("pending_state.sqlite3");
    let db2 = SyncDatabase::open(&db2_path).unwrap();
    db2.discovery
        .add_pending(
            "1000000001",
            &["post_1"],
            &[crate::records::PendingPhoto::new(
                "pid_1", "post_1", None, 1, 1,
            )],
            &[],
        )
        .unwrap();
    assert!(db2.read_view().has_google_photos_account_state().unwrap());
    db2.close();

    // An album shard destination also marks account-specific state present.
    let db3_path = dir.path().join("shard_state.sqlite3");
    let db3 = SyncDatabase::open(&db3_path).unwrap();
    db3.albums
        .create_album_entry(&AlbumEntry {
            name: "Sharded".to_owned(),
            han: None,
            uids: vec!["1000000002".to_owned()],
            overrides: w2g_core::config_profiles::AlbumOverrides::default(),
        })
        .unwrap();
    db3.albums
        .upsert_album_shard("Sharded", 2024, 2024, "ga-shard-2024", false)
        .unwrap();
    assert!(db3.read_view().has_google_photos_account_state().unwrap());
    db3.close();

    // A failed album repair job still holds retryable journal state until completed.
    let db4_path = dir.path().join("repair_state.sqlite3");
    let db4 = SyncDatabase::open(&db4_path).unwrap();
    db4.albums
        .create_album_entry(&AlbumEntry {
            name: "Repairing".to_owned(),
            han: None,
            uids: vec!["1000000001".to_owned()],
            overrides: w2g_core::config_profiles::AlbumOverrides::default(),
        })
        .unwrap();
    let job = db4.repair_jobs.enqueue("Repairing", "split").unwrap();
    assert!(db4.read_view().has_google_photos_account_state().unwrap());
    let claimed = db4
        .repair_jobs
        .claim(job.job_id, job.generation, "worker-1")
        .unwrap()
        .unwrap();
    assert!(
        db4.repair_jobs
            .fail(claimed.job_id, "worker-1", claimed.generation, "transient")
            .unwrap()
    );
    assert!(db4.read_view().has_google_photos_account_state().unwrap());
    let re_enqueued = db4.repair_jobs.enqueue("Repairing", "split").unwrap();
    let reclaimed = db4
        .repair_jobs
        .claim(re_enqueued.job_id, re_enqueued.generation, "worker-2")
        .unwrap()
        .unwrap();
    assert!(
        db4.repair_jobs
            .complete(reclaimed.job_id, "worker-2", reclaimed.generation)
            .unwrap()
    );
    assert!(!db4.read_view().has_google_photos_account_state().unwrap());
    db4.close();
}
