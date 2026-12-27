//! Integration tests for `covers`.

use tempfile::TempDir;
use w2g_core::config_profiles::AlbumEntry;
use w2g_core::models::PhotoStatus;
use w2g_db::{
    CoverPickStatus, DbError, PhotoRecord, PostRecord, ReadOnlyDb, ReadOnlyPool, SyncDatabase,
};

use crate::support::{raw_sqlite, seed_multi_year_shard_album};

#[test]
fn test_photo_cover_target_routes_to_year_shard_and_requires_media_key() {
    let dir = TempDir::new().unwrap();
    let db_path = dir.path().join("shards_cover_target.sqlite3");
    let db = SyncDatabase::open(&db_path).unwrap();
    seed_multi_year_shard_album(&db);
    db.albums
        .upsert_album_shard("Old Artist", 2015, 2022, "gp-shard-1", false)
        .unwrap();
    let ro = ReadOnlyDb::open(&db_path).unwrap();

    // 2022 is inside the shard range, so the cover belongs to the shard album.
    assert_eq!(
        ro.resolve_photo_cover_target("u1", "pid_2022").unwrap(),
        Some(("Old Artist 2015–2022".to_owned(), "mk-2022".to_owned()))
    );
    // 2023 stays in the main album.
    assert_eq!(
        ro.resolve_photo_cover_target("u1", "pid_2023").unwrap(),
        Some(("Old Artist".to_owned(), "mk-2023".to_owned()))
    );
    // No media key and unknown photo both resolve to nothing.
    assert_eq!(
        ro.resolve_photo_cover_target("u1", "pid_2019").unwrap(),
        None
    );
    assert_eq!(
        ro.resolve_photo_cover_target("u1", "missing").unwrap(),
        None
    );
}

#[test]
fn test_cover_candidates_split_between_main_album_and_year_shard() {
    let dir = TempDir::new().unwrap();
    let db = SyncDatabase::open(dir.path().join("shards_covers.sqlite3")).unwrap();
    seed_multi_year_shard_album(&db);
    db.albums
        .upsert_album_shard("Old Artist", 2015, 2022, "gp-shard-1", false)
        .unwrap();

    let main: Vec<_> = db
        .photos
        .get_cover_candidates("Old Artist", None, None)
        .unwrap()
        .into_iter()
        .map(|c| c.pid)
        .collect();
    assert_eq!(main.len(), 2);
    assert!(main.contains(&"pid_2023".to_owned()));
    assert!(main.contains(&"pid_2024".to_owned()));
    assert!(!main.contains(&"pid_2022".to_owned()));

    let shard = db
        .photos
        .get_cover_candidates_in_years("Old Artist", 2015, 2022, None, None)
        .unwrap();
    assert_eq!(shard.len(), 1);
    assert_eq!(shard[0].pid, "pid_2022");
}

#[test]
fn cover_roster_limits_each_target_and_preserves_rank_across_uids() {
    let dir = TempDir::new().unwrap();
    let db = SyncDatabase::open(dir.path().join("cover_roster.sqlite3")).unwrap();
    seed_multi_year_shard_album(&db);
    db.albums
        .upsert_album_entry(
            Some("Old Artist"),
            AlbumEntry::new("Old Artist", vec!["u1".to_owned(), "u2".to_owned()]),
        )
        .unwrap();
    db.albums
        .upsert_album_entry(None, AlbumEntry::new("Another", vec!["u3".to_owned()]))
        .unwrap();
    db.albums
        .upsert_album_shard("Old Artist", 2015, 2022, "shard", false)
        .unwrap();
    let mut photos = Vec::new();
    for (pid, score, year) in [
        ("low", 1.0, 2026),
        ("tie-z", 2.0, 2025),
        ("tie-a", 2.0, 2025),
        ("older", 2.0, 2024),
        ("best", 3.0, 2023),
        ("blank", 4.0, 2024),
        ("pending", 5.0, 2024),
    ] {
        let mut photo = PhotoRecord::new(pid, "post", PhotoStatus::Uploaded);
        photo.taken_at = Some(format!("{year}-05-01T00:00:00+07:00"));
        photo.photo_score = score;
        photo.media_key = Some(if pid == "blank" {
            String::new()
        } else {
            format!("mk-{pid}")
        });
        if pid == "pending" {
            photo.status = PhotoStatus::Pending;
        }
        photos.push(photo);
    }
    db.photos
        .record_batch_sync(
            "u2",
            1,
            &["post"],
            &photos,
            Some("Old Artist"),
            &[PostRecord::new("post")],
        )
        .unwrap();
    db.albums.set_cover_pick("u1", "pid_2022").unwrap();
    let roster = db
        .read_view()
        .query_cover_targets(Some("Old Artist"), 2)
        .unwrap();
    assert_eq!(roster.len(), 3);
    assert_eq!(roster[0].album_name, "Another");
    assert_eq!(roster[0].candidates, Vec::new());
    let pids = |idx: usize| {
        roster[idx]
            .candidates
            .iter()
            .map(|p| p.pid.as_str())
            .collect::<Vec<_>>()
    };
    assert_eq!(pids(1), ["best", "tie-a"]);
    assert_eq!(pids(2), ["pid_2022"]);
    assert_eq!(roster[2].media_key.as_deref(), Some("mk-2022"));
    let all = db
        .photos
        .get_cover_candidates("Old Artist", Some(0), None)
        .unwrap();
    assert_eq!(&all[..2], roster[1].candidates);
    assert_eq!(all[2].pid, "tie-z");
    let since = w2g_core::datetime::display_year_start_unix_secs(2025).unwrap() as f64;
    let recent = db
        .photos
        .get_cover_candidates("Old Artist", Some(2), Some(since))
        .unwrap();
    assert_eq!(recent, all[1..3]);
}

#[expect(clippy::unwrap_used, reason = "integration test fixture helper")]
fn seed_cover_album(db: &SyncDatabase, photos: &[(&str, i32)]) {
    db.albums
        .upsert_album_entry(None, AlbumEntry::new("Cover Alb", vec!["u1".to_owned()]))
        .unwrap();
    let records: Vec<PhotoRecord> = photos
        .iter()
        .map(|(pid, year)| {
            let mut rec = PhotoRecord::new(*pid, "post_1", PhotoStatus::Uploaded);
            rec.taken_at = Some(format!("{year}-06-01T00:00:00+00:00"));
            rec.media_key = Some(format!("mk_{pid}"));
            rec.dedup_key = Some(format!("dk_{pid}"));
            rec
        })
        .collect();
    db.photos
        .record_batch_sync("u1", 1, &["post_1"], &records, Some("Cover Alb"), &[])
        .unwrap();
}

#[test]
fn album_cover_pick_roundtrip_filter_and_cas() {
    let dir = TempDir::new().unwrap();
    let db_path = dir.path().join("album_covers_roundtrip.sqlite3");
    let db = SyncDatabase::open(&db_path).unwrap();
    seed_cover_album(&db, &[("p_old", 2020), ("p_new", 2024)]);
    db.albums.set_album_id("Cover Alb", "gp-primary").unwrap();
    let album_num = db.albums.album_num_for_name("Cover Alb").unwrap().unwrap();

    let primary_pick = db.albums.set_cover_pick("u1", "p_new").unwrap().unwrap();
    assert_eq!(
        (
            primary_pick.album_num,
            primary_pick.start_year,
            primary_pick.media_key.as_str(),
            primary_pick.dedup_key.as_deref(),
            primary_pick.status("gp-primary"),
        ),
        (
            album_num,
            i32::MIN,
            "mk_p_new",
            Some("dk_p_new"),
            CoverPickStatus::Pending,
        )
    );
    assert_eq!(
        db.albums.get_cover(album_num, i32::MIN).unwrap(),
        Some(primary_pick.clone())
    );

    // A new shard gives `p_old` a shard target.
    db.albums
        .upsert_album_shard("Cover Alb", 2019, 2021, "gp-shard", false)
        .unwrap();
    let shard_pick = db.albums.set_cover_pick("u1", "p_old").unwrap().unwrap();
    assert_eq!(shard_pick.start_year, 2019);
    assert_eq!(db.albums.list_covers(Some(album_num)).unwrap().len(), 2);
    assert_eq!(db.albums.list_covers(None).unwrap().len(), 2);
    assert_eq!(
        db.albums.list_covers(Some(album_num + 1)).unwrap(),
        Vec::new()
    );

    // Applied CAS: the first write wins, a stale snapshot is discarded.
    assert!(
        db.albums
            .mark_cover_applied(&primary_pick, "gp-primary", "cover-1")
            .unwrap()
    );
    assert_eq!(
        db.albums
            .get_cover(album_num, i32::MIN)
            .unwrap()
            .unwrap()
            .status("gp-primary"),
        CoverPickStatus::Applied
    );
    assert!(
        !db.albums
            .mark_cover_applied(&primary_pick, "gp-primary", "cover-2")
            .unwrap()
    );

    // Failure state is recorded, and a later apply clears it.
    assert!(
        db.albums
            .mark_cover_failed(&shard_pick, "rpc timeout")
            .unwrap()
    );
    assert_eq!(
        db.albums
            .get_cover(album_num, 2019)
            .unwrap()
            .unwrap()
            .status("gp-shard"),
        CoverPickStatus::Failed
    );
    assert!(
        db.albums
            .mark_cover_applied(&shard_pick, "gp-shard", "cover-s1")
            .unwrap()
    );
    assert_eq!(
        db.albums
            .get_cover(album_num, 2019)
            .unwrap()
            .unwrap()
            .status("gp-shard"),
        CoverPickStatus::Applied
    );
    // A failure carrying a stale snapshot must not overwrite the applied row.
    assert!(
        !db.albums
            .mark_cover_failed(&shard_pick, "late failure")
            .unwrap()
    );
    let mut missing = shard_pick;
    missing.start_year = 1999;
    assert!(!db.albums.mark_cover_failed(&missing, "missing").unwrap());

    // Read-only surfaces mirror the writable ones.
    let ro = ReadOnlyDb::open(&db_path).unwrap();
    assert_eq!(ro.query_album_covers(None).unwrap().len(), 2);
    assert!(ro.query_album_cover(album_num, i32::MIN).unwrap().is_some());
    assert!(ro.query_album_cover(album_num, 2019).unwrap().is_some());
    assert!(ro.query_album_cover(album_num, 2018).unwrap().is_none());
    assert_eq!(
        ReadOnlyPool::new(&db_path)
            .query_album_covers(Some(album_num))
            .unwrap()
            .len(),
        2
    );
    drop(ro);

    assert!(db.albums.remove_cover(album_num, i32::MIN).unwrap());
    assert!(!db.albums.remove_cover(album_num, i32::MIN).unwrap());
}

#[test]
fn missing_album_covers_table_rejected_by_gate() {
    let dir = TempDir::new().unwrap();
    let db_path = dir.path().join("pre_album_covers.sqlite3");
    let db = SyncDatabase::open(&db_path).unwrap();
    seed_cover_album(&db, &[("p1", 2024)]);
    db.albums.set_album_id("Cover Alb", "gp-primary").unwrap();
    let album_num = db.albums.album_num_for_name("Cover Alb").unwrap().unwrap();
    let _pick = db.albums.set_cover_pick("u1", "p1").unwrap().unwrap();
    db.close();

    // The covers table is part of the required schema: dropping it fails the gate.
    let raw = raw_sqlite(&db_path);
    raw.execute_batch("DROP TABLE album_covers;").unwrap();
    drop(raw);

    assert!(matches!(
        ReadOnlyDb::open(&db_path),
        Err(DbError::SchemaVersion(msg)) if msg.contains("album_covers")
    ));
    assert!(matches!(
        SyncDatabase::open(&db_path),
        Err(DbError::SchemaVersion(msg)) if msg.contains("album_covers")
    ));
    let _ = album_num;
}

#[test]
fn album_cover_remap_keeps_moves_deletes_and_resolves_collisions() {
    use w2g_db::AlbumShardRecord;

    let dir = TempDir::new().unwrap();
    let db_path = dir.path().join("album_covers_remap.sqlite3");
    let db = SyncDatabase::open(&db_path).unwrap();
    seed_cover_album(&db, &[("p_2019", 2019), ("p_2023", 2023), ("p_2024", 2024)]);
    db.albums.set_album_id("Cover Alb", "gp-primary-1").unwrap();
    db.albums
        .upsert_album_shard("Cover Alb", 2015, 2022, "gp-shard-1", false)
        .unwrap();
    let album_num = db.albums.album_num_for_name("Cover Alb").unwrap().unwrap();

    let shard_pick = db.albums.set_cover_pick("u1", "p_2019").unwrap().unwrap();
    let primary_pick = db.albums.set_cover_pick("u1", "p_2024").unwrap().unwrap();
    assert_eq!(shard_pick.start_year, 2015);
    assert_eq!(primary_pick.start_year, i32::MIN);
    assert!(
        db.albums
            .mark_cover_applied(&shard_pick, "gp-shard-1", "cover-s1")
            .unwrap()
    );
    assert!(
        db.albums
            .mark_cover_applied(&primary_pick, "gp-primary-1", "cover-p1")
            .unwrap()
    );

    let shard = |start_year, end_year, album_id: &str| AlbumShardRecord {
        start_year,
        end_year,
        album_id: album_id.to_owned(),
        sort_synced: false,
    };

    // Same targets and ids: everything is kept, applied state survives.
    let stats = db
        .albums
        .replace_album_shards_and_primary(
            "Cover Alb",
            "gp-primary-1",
            false,
            &[shard(2015, 2022, "gp-shard-1")],
        )
        .unwrap();
    assert_eq!((stats.kept, stats.moved, stats.deleted), (2, 0, 0));
    assert_eq!(stats.collisions, Vec::new());
    assert!(
        db.albums
            .get_cover(album_num, 2015)
            .unwrap()
            .unwrap()
            .applied_cover_id
            .is_some()
    );

    // Same targets, new remote ids: picks stay, applied state is cleared.
    let stats = db
        .albums
        .replace_album_shards_and_primary(
            "Cover Alb",
            "gp-primary-2",
            false,
            &[shard(2015, 2022, "gp-shard-2")],
        )
        .unwrap();
    assert_eq!((stats.kept, stats.moved, stats.deleted), (2, 0, 0));
    assert_eq!(
        db.albums
            .get_cover(album_num, 2015)
            .unwrap()
            .unwrap()
            .applied_cover_id,
        None
    );
    assert_eq!(
        db.albums
            .get_cover(album_num, i32::MIN)
            .unwrap()
            .unwrap()
            .applied_album_id,
        None
    );

    // A cover whose photo row vanished is deleted by the remap.
    db.close();
    let raw = raw_sqlite(&db_path);
    raw.execute("DELETE FROM photos WHERE uid = 'u1' AND pid = 'p_2024'", [])
        .unwrap();
    drop(raw);
    let db = SyncDatabase::open(&db_path).unwrap();
    let stats = db
        .albums
        .replace_album_shards_and_primary(
            "Cover Alb",
            "gp-primary-2",
            false,
            &[shard(2015, 2022, "gp-shard-2")],
        )
        .unwrap();
    assert_eq!((stats.kept, stats.moved, stats.deleted), (1, 0, 1));

    // Move + collision: `p_2023` was picked in the primary, then the shard widened over it.
    let p_2023_pick = db.albums.set_cover_pick("u1", "p_2023").unwrap().unwrap();
    assert_eq!(p_2023_pick.start_year, i32::MIN);
    let stats = db
        .albums
        .replace_album_shards_and_primary(
            "Cover Alb",
            "gp-primary-2",
            false,
            &[shard(2015, 2023, "gp-shard-2")],
        )
        .unwrap();
    assert_eq!((stats.kept, stats.moved, stats.deleted), (0, 1, 1));
    assert_eq!(
        stats.collisions,
        vec![(
            "u1:p_2023".to_owned(),
            "u1:p_2019".to_owned(),
            "Cover Alb 2015–2023".to_owned()
        )]
    );
    let rows = db.albums.list_covers(Some(album_num)).unwrap();
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].pid, "p_2023");
    assert_eq!(rows[0].start_year, 2015);
}

#[test]
fn album_cover_remap_moves_a_shard_pick_to_an_empty_primary() {
    let dir = TempDir::new().unwrap();
    let db = SyncDatabase::open(dir.path().join("album_covers_empty_id.sqlite3")).unwrap();
    seed_cover_album(&db, &[("p1", 2019)]);
    db.albums.set_album_id("Cover Alb", "gp-primary").unwrap();
    db.albums
        .upsert_album_shard("Cover Alb", 2015, 2022, "gp-shard", false)
        .unwrap();
    let album_num = db.albums.album_num_for_name("Cover Alb").unwrap().unwrap();
    let pick = db.albums.set_cover_pick("u1", "p1").unwrap().unwrap();
    assert_eq!(pick.start_year, 2015);
    assert!(
        db.albums
            .mark_cover_applied(&pick, "gp-shard", "cover-1")
            .unwrap()
    );

    // Shard target -> primary with no remote album id: the row moves to the primary key.
    let stats = db
        .albums
        .replace_album_shards_and_primary("Cover Alb", "", false, &[])
        .unwrap();
    assert_eq!((stats.kept, stats.moved, stats.deleted), (0, 1, 0));
    assert_eq!(db.albums.get_cover(album_num, 2015).unwrap(), None);
    let row = db.albums.get_cover(album_num, i32::MIN).unwrap().unwrap();
    assert_eq!(row.pid, "p1");
    assert_eq!(row.applied_cover_id, None);
    assert_eq!(row.applied_album_id, None);
    assert_eq!(row.applied_at, None);

    // A recorded failure is cleared when the empty target is remapped again.
    let empty_pick = db.albums.set_cover_pick("u1", "p1").unwrap().unwrap();
    assert!(
        db.albums
            .mark_cover_failed(&empty_pick, "rpc failed")
            .unwrap()
    );
    assert!(
        db.albums
            .get_cover(album_num, i32::MIN)
            .unwrap()
            .unwrap()
            .last_error
            .is_some()
    );
    let stats = db
        .albums
        .replace_album_shards_and_primary("Cover Alb", "", false, &[])
        .unwrap();
    assert_eq!((stats.kept, stats.moved, stats.deleted), (1, 0, 0));
    assert_eq!(
        db.albums
            .get_cover(album_num, i32::MIN)
            .unwrap()
            .unwrap()
            .last_error,
        None
    );
}

#[test]
fn stale_cover_pick_is_deleted_when_its_photo_is_replaced() {
    let dir = TempDir::new().unwrap();
    let db = SyncDatabase::open(dir.path().join("album_covers_stale.sqlite3")).unwrap();
    seed_cover_album(&db, &[("p1", 2024)]);
    db.albums.set_album_id("Cover Alb", "gp-primary").unwrap();
    let _pick = db.albums.set_cover_pick("u1", "p1").unwrap().unwrap();
    assert_eq!(db.albums.list_covers(None).unwrap().len(), 1);

    assert!(db.photos.mark_replaced("u1", "p1", "better copy").unwrap());
    assert_eq!(db.albums.list_covers(None).unwrap(), Vec::new());
}

#[test]
fn consistency_flags_cover_targets_sharing_an_album_id() {
    let dir = TempDir::new().unwrap();
    let db = SyncDatabase::open(dir.path().join("album_covers_consistency.sqlite3")).unwrap();
    seed_cover_album(&db, &[("p_2016", 2016), ("p_2021", 2021)]);
    db.albums.set_album_id("Cover Alb", "gp-primary").unwrap();
    db.albums
        .upsert_album_shard("Cover Alb", 2015, 2018, "gp-dup", false)
        .unwrap();
    db.albums
        .upsert_album_shard("Cover Alb", 2020, 2022, "gp-dup", false)
        .unwrap();
    let first = db.albums.set_cover_pick("u1", "p_2016").unwrap().unwrap();
    let second = db.albums.set_cover_pick("u1", "p_2021").unwrap().unwrap();
    assert_eq!(first.start_year, 2015);
    assert_eq!(second.start_year, 2020);

    assert_eq!(
        db.check_consistency().unwrap(),
        vec!["1 cover target(s) share an album id"]
    );
}
