//! Integration tests for `shards`.

use std::collections::HashSet;

use tempfile::TempDir;
use w2g_core::config_profiles::AlbumEntry;
use w2g_core::models::PhotoStatus;
use w2g_db::{DbError, PhotoRecord, ReadOnlyDb, SyncDatabase, UploadCheckpoint};

use crate::support::{raw_sqlite, seed_multi_year_shard_album};

#[test]
fn test_album_shards_crud_and_primary_count() {
    let dir = TempDir::new().unwrap();
    let db = SyncDatabase::open(dir.path().join("shards_crud.sqlite3")).unwrap();
    seed_multi_year_shard_album(&db);

    assert_eq!(db.albums.count_primary_uploaded("Old Artist").unwrap(), 4);

    db.albums
        .upsert_album_shard("Old Artist", 2015, 2022, "gp-shard-1", false)
        .unwrap();
    assert!(matches!(
        db.albums
            .upsert_album_shard("Old Artist", 2020, 2023, "gp-shard-bad", false),
        Err(DbError::InvalidInput(_))
    ));
    assert!(matches!(
        db.albums
            .upsert_album_shard("Old Artist", 2025, 2024, "gp-shard-bad2", false),
        Err(DbError::InvalidInput(_))
    ));

    assert_eq!(db.albums.count_primary_uploaded("Old Artist").unwrap(), 2);

    let items = db.albums.list_album_uploaded_items("Old Artist").unwrap();
    assert_eq!(items.len(), 4);
    let years: Vec<(&str, i32)> = items.iter().map(|i| (i.pid.as_str(), i.year)).collect();
    assert!(years.contains(&("pid_2019", 2019)));
    assert!(years.contains(&("pid_2022", 2022)));
    assert!(years.contains(&("pid_2023", 2023)));
    assert!(years.contains(&("pid_2024", 2024)));
    let stored = db.query_photo_detail("u1", "pid_2024").unwrap().unwrap();
    assert_eq!(
        stored.item.taken_at.as_deref(),
        Some("2023-12-31T23:30:00+07:00")
    );
    assert_eq!(stored.item.status, "uploaded");
}

#[test]
fn cleanup_reports_other_owners_of_the_effective_destination_only() {
    let dir = TempDir::new().unwrap();
    let db = SyncDatabase::open(dir.path().join("destinations.sqlite3")).unwrap();
    seed_multi_year_shard_album(&db);
    db.albums
        .upsert_album_shard("Old Artist", 2019, 2022, "split", false)
        .unwrap();
    let view = db.read_view();
    let targets = [
        ("u1".to_owned(), "pid_2019".to_owned()),
        ("u1".to_owned(), "pid_2023".to_owned()),
    ];
    let clean = view.query_photo_cleanup_rows(&targets).unwrap();
    assert_eq!(clean.len(), targets.len());
    assert!(
        clean
            .iter()
            .all(|row| row.has_saved_destination() && row.conflicting_bindings.is_empty())
    );
    assert_eq!(
        view.conflicting_album_binding("split", Some(("Old Artist", Some(2019))))
            .unwrap(),
        None
    );

    // Retired albums can still own precisely the remote ID we are about to use.
    db.albums.set_album_id("Retired primary", "split").unwrap();
    db.albums
        .set_album_id("Retired split", "other-primary")
        .unwrap();
    db.albums
        .upsert_album_shard("Retired split", 2010, 2011, "gp-primary-0", false)
        .unwrap();
    let primary_conflict = "Retired split (shard starting in 2010)";
    assert_eq!(
        view.conflicting_album_binding("gp-primary-0", Some(("Old Artist", None)))
            .unwrap()
            .as_deref(),
        Some(primary_conflict)
    );
    let rows = view.query_photo_cleanup_rows(&targets).unwrap();
    for (target, owner) in targets.iter().zip(["Retired primary", primary_conflict]) {
        let row = rows.iter().find(|row| &row.target == target).unwrap();
        assert!(row.has_saved_destination());
        assert_eq!(row.conflicting_bindings, [owner]);
    }
}

#[test]
fn primary_threshold_recounts_aliases_after_a_same_total_backfill() {
    let dir = TempDir::new().unwrap();
    let path = dir.path().join("backfill.sqlite3");
    let db = SyncDatabase::open(&path).unwrap();
    seed_multi_year_shard_album(&db);
    let other = SyncDatabase::open_existing(&path).unwrap();
    let album = "Old Artist";
    for reader in [&db, &other] {
        assert!(reader.albums.primary_at_threshold(album, 4).unwrap());
    }

    // The 2019 and 2022 posts turn out to reference the same library photo.
    assert_eq!(
        db.albums
            .backfill_uploaded_media_keys(&[("u1".into(), "pid_2019".into(), "mk-2022".into())])
            .unwrap(),
        1
    );
    assert_eq!(db.albums.album_uploaded_count(album).unwrap(), 4);
    assert_eq!(db.albums.count_primary_uploaded(album).unwrap(), 3);
    for reader in [&db, &other] {
        assert!(!reader.albums.primary_at_threshold(album, 4).unwrap());
        assert!(reader.albums.primary_at_threshold(album, 2).unwrap());
        let years = reader.albums.count_album_uploaded_years(album).unwrap();
        assert!(!years.contains_key(&2019));
        assert_eq!(years.get(&2022), Some(&1));
    }
}

#[test]
fn album_filters_and_backlog_include_every_owner_of_a_shared_media_key() {
    let dir = TempDir::new().unwrap();
    let db = SyncDatabase::open(dir.path().join("album-owners.sqlite3")).unwrap();
    for (uid, album, pid, media, key) in [
        ("u1", "Selected", "plain", "media-plain", Some("plain")),
        ("u1", "Selected", "shared", "media-shared", Some("shared")),
        ("u2", "Excluded", "alias", "media-shared", None),
        (
            "u2",
            "Excluded",
            "outside",
            "media-outside",
            Some("outside"),
        ),
        (
            "u3",
            "Unrelated",
            "unrelated",
            "media-unrelated",
            Some("unrelated"),
        ),
    ] {
        let mut photo = PhotoRecord::new(pid, pid, PhotoStatus::Uploaded);
        photo.media_key = Some(media.into());
        photo.dedup_key = key.map(str::to_owned);
        db.photos
            .record_batch_sync(uid, 1, &[pid], &[photo], Some(album), &[])
            .unwrap();
    }

    // Backlog has only the shared key: the media-only alias is an owner, too.
    assert_eq!(
        db.photos
            .dedup_key_owner_albums(&HashSet::from(["shared", "missing"]))
            .unwrap(),
        HashSet::from(["Selected".to_owned(), "Excluded".to_owned()])
    );

    // Even explicit inclusion cannot override an excluded owner. An unrelated
    // album and a nonexistent key cannot become eligible merely by not being excluded.
    let keys = HashSet::from(["plain", "shared", "outside", "unrelated", "missing"]);
    let included = ["Selected".to_owned(), "Excluded".to_owned()];
    let excluded = ["Excluded".to_owned()];
    assert_eq!(
        db.photos
            .dedup_keys_owned_by_albums(&keys, Some(&included), &excluded)
            .unwrap(),
        HashSet::from(["plain".to_owned()])
    );
}

#[test]
fn attachment_history_resolves_keys_only_for_confirmed_posts_in_this_album() {
    let dir = TempDir::new().unwrap();
    let db = SyncDatabase::open(dir.path().join("reposts.sqlite3")).unwrap();
    seed_multi_year_shard_album(&db);
    let album = "Old Artist";
    assert_eq!(
        db.albums
            .count_album_uploaded_years(album)
            .unwrap()
            .get(&2022),
        Some(&1)
    );
    let pending = |pid: &str, media: Option<&str>| {
        let mut photo = PhotoRecord::new(pid, "later", PhotoStatus::Pending);
        photo.taken_at = Some("2024-12-31T23:30:00+07:00".into());
        photo.media_key = media.map(str::to_owned);
        photo.dedup_key = Some("shared".into());
        UploadCheckpoint {
            album_name: album,
            uid: "u1",
            photo,
        }
    };
    db.photos
        .checkpoint_uploads(&[
            pending("known", Some("mk-2022")),
            pending("other-key", Some("alias")),
            pending("hash-only", None),
        ])
        .unwrap();
    let history = db
        .albums
        .attachment_history(album, &[], &["shared"])
        .unwrap();
    assert_eq!(history.len(), 3);
    assert_eq!(
        db.albums
            .attachment_history(album, &["alias".into()], &[])
            .unwrap()
            .len(),
        3
    );
    assert!(
        history
            .iter()
            .all(|p| p.dedup_key.as_deref() == Some("shared"))
    );
    assert_eq!(history.iter().filter(|p| p.year == 2025).count(), 2);
    assert_eq!(
        db.albums.list_album_committed_items(album).unwrap().len(),
        6
    );
    assert_eq!(db.albums.list_album_uploaded_items(album).unwrap().len(), 4);
    let years = db.albums.count_album_uploaded_years(album).unwrap();
    assert_eq!(years.get(&2025), Some(&1));
    assert!(!years.contains_key(&2022));
    let mut conflict = pending("conflict", Some("alias"));
    conflict.photo.dedup_key = Some("unrelated".into());
    db.photos.checkpoint_uploads(&[conflict]).unwrap();
    assert!(matches!(
        db.albums.attachment_history(album, &["alias".into()], &[]),
        Err(DbError::InvalidInput(_))
    ));
}

#[test]
fn test_album_shards_replace_rename_and_backfill() {
    use w2g_db::AlbumShardRecord;

    let dir = TempDir::new().unwrap();
    let db_path = dir.path().join("shards_replace.sqlite3");
    let db = SyncDatabase::open(&db_path).unwrap();
    seed_multi_year_shard_album(&db);

    let backfilled = db
        .albums
        .backfill_uploaded_media_keys(&[
            (
                "u1".to_owned(),
                "pid_2019".to_owned(),
                "mk-2019-recovered".to_owned(),
            ),
            (
                "u1".to_owned(),
                "pid_2022".to_owned(),
                "mk-should-not-overwrite".to_owned(),
            ),
        ])
        .unwrap();
    assert_eq!(backfilled, 1);

    let album_num = db.albums.album_num_for_name("Old Artist").unwrap().unwrap();
    let pick = db.albums.set_cover_pick("u1", "pid_2024").unwrap().unwrap();
    assert_eq!(pick.start_year, i32::MIN);
    assert!(
        db.albums
            .mark_cover_applied(&pick, "gp-primary-0", "cover-1")
            .unwrap()
    );
    db.albums
        .replace_album_shards_and_primary(
            "Old Artist",
            "gp-primary-1",
            true,
            &[AlbumShardRecord {
                start_year: 2015,
                end_year: 2022,
                album_id: "gp-shard-1".to_owned(),
                sort_synced: false,
            }],
        )
        .unwrap();
    let remapped = db.albums.get_cover(album_num, i32::MIN).unwrap().unwrap();
    assert_eq!(remapped.pid, "pid_2024");
    assert_eq!(remapped.applied_cover_id, None);
    assert_eq!(remapped.applied_album_id, None);
    assert_eq!(
        db.albums.unsorted_album_shards().unwrap(),
        vec![("Old Artist".to_owned(), 2015, 2022, "gp-shard-1".to_owned())]
    );
    db.albums
        .mark_album_shard_sorted("Old Artist", 2015)
        .unwrap();
    assert_eq!(db.albums.unsorted_album_shards().unwrap(), Vec::new());

    db.albums
        .upsert_album_preserving_metadata(
            Some("Old Artist"),
            "New Artist",
            None,
            vec!["u1".to_owned()],
        )
        .unwrap();
    let ro = ReadOnlyDb::open(&db_path).unwrap();
    assert_eq!(
        ro.get_album_shards("New Artist").unwrap(),
        vec![AlbumShardRecord {
            start_year: 2015,
            end_year: 2022,
            album_id: "gp-shard-1".to_owned(),
            sort_synced: true,
        }]
    );
    assert_eq!(ro.count_primary_uploaded("New Artist").unwrap(), 2);
    assert_eq!(
        ro.get_album_id("New Artist").unwrap().as_deref(),
        Some("gp-primary-1")
    );
    assert!(db.check_integrity().unwrap());
    assert_eq!(db.check_consistency().unwrap(), Vec::<String>::new());
}

#[test]
fn count_primary_uploaded_excludes_only_shard_covered_years() {
    let dir = TempDir::new().unwrap();
    let db = SyncDatabase::open(dir.path().join("shard_gaps.sqlite3")).unwrap();
    db.albums
        .upsert_album_entry(None, AlbumEntry::new("A", vec!["u1".to_owned()]))
        .unwrap();
    let year_ts =
        |year: i32| w2g_core::datetime::display_year_start_unix_secs(year).unwrap() as f64 + 10.0;
    let photo = |pid: &str, year: i32| {
        let mut rec = PhotoRecord::new(pid, "post_1", PhotoStatus::Uploaded);
        rec.taken_ts = Some(year_ts(year));
        rec
    };
    // `taken_at` is resolved into `taken_ts`, so these rows use the normal rev keys: 2021 is
    // inside a shard, 2019 in the gap, and 2022 the inclusive end year of the second shard.
    let photo_at = |pid: &str, taken_at: &str| {
        let mut rec = PhotoRecord::new(pid, "post_1", PhotoStatus::Uploaded);
        rec.taken_at = Some(taken_at.to_owned());
        rec
    };
    db.photos
        .record_batch_sync(
            "u1",
            1,
            &["post_1"],
            &[
                photo("p2014", 2014),
                photo("p2019", 2019),
                photo("p2020", 2020),
                photo("p2023", 2023),
                photo_at("p_at_inside", "2021-06-01T12:00:00+00:00"),
                photo_at("p_at_gap", "2019-06-01T12:00:00+00:00"),
                photo_at("p_at_end", "2022-06-01T12:00:00+00:00"),
            ],
            Some("A"),
            &[],
        )
        .unwrap();
    db.albums
        .upsert_album_shard("A", 2015, 2018, "shard-a", false)
        .unwrap();
    db.albums
        .upsert_album_shard("A", 2020, 2022, "shard-b", false)
        .unwrap();

    // 2014 is older than the first shard, 2019 sits in the gap, 2023 is newer than the last one;
    // only 2020 is covered by a shard interval. The `taken_at` rows: 2021 is inside a shard,
    // 2019 in the gap, and 2022 is the inclusive end year of the second shard.
    assert_eq!(db.albums.count_primary_uploaded("A").unwrap(), 4);
}

#[test]
fn count_primary_uploaded_handles_u64_max_rows() {
    let dir = TempDir::new().unwrap();
    let db_path = dir.path().join("shard_max_rev.sqlite3");
    let db = SyncDatabase::open(&db_path).unwrap();
    db.albums
        .upsert_album_entry(None, AlbumEntry::new("A", vec!["u1".to_owned()]))
        .unwrap();
    // Absent `taken_ts` plus an unusable `taken_at` leave the index key at `u64::MAX`; the year
    // then falls back to `discovered_at` (today).
    let mut rec = PhotoRecord::new("pid_max", "post_1", PhotoStatus::Uploaded);
    rec.taken_at = Some("not-a-timestamp".to_owned());
    db.photos
        .record_batch_sync("u1", 1, &["post_1"], &[rec], Some("A"), &[])
        .unwrap();

    db.albums
        .upsert_album_shard("A", 2000, 2099, "shard-wide", false)
        .unwrap();
    // `discovered_at` (now) is covered by the wide shard, so the `u64::MAX` row is not primary.
    assert_eq!(db.albums.count_primary_uploaded("A").unwrap(), 0);

    db.albums
        .replace_album_shards_and_primary(
            "A",
            "gp-primary",
            false,
            &[w2g_db::AlbumShardRecord {
                start_year: 2000,
                end_year: 2001,
                album_id: "shard-narrow".to_owned(),
                sort_synced: false,
            }],
        )
        .unwrap();
    // `discovered_at` (now) is outside the narrow shard: the `u64::MAX` row counts as primary.
    assert_eq!(db.albums.count_primary_uploaded("A").unwrap(), 1);
    db.close();

    // A photo row deleted behind the scenes is not counted as primary.
    let raw = raw_sqlite(&db_path);
    raw.execute(
        "DELETE FROM photos WHERE uid = 'u1' AND pid = 'pid_max'",
        [],
    )
    .unwrap();
    drop(raw);

    let db = SyncDatabase::open(&db_path).unwrap();
    assert_eq!(db.albums.count_primary_uploaded("A").unwrap(), 0);
}
