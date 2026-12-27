//! Integration tests for `checkpoints`.

use std::collections::HashSet;

use tempfile::TempDir;
use w2g_core::models::PhotoStatus;
use w2g_db::{DbError, PendingUpload, PhotoRecord, PostRecord, SyncDatabase, UploadCheckpoint};

/// `(pid, status, media_key, dedup_key, last_error)`; post ID derives from pid.
type ProgressSeed = (
    &'static str,
    PhotoStatus,
    Option<&'static str>,
    Option<&'static str>,
    Option<&'static str>,
);

fn progress_record(
    pid: &str,
    status: PhotoStatus,
    media_key: Option<&str>,
    dedup_key: Option<&str>,
    last_error: Option<&str>,
) -> PhotoRecord {
    let mut rec = PhotoRecord::new(pid, format!("post_{pid}"), status);
    rec.media_key = media_key.map(ToOwned::to_owned);
    rec.dedup_key = dedup_key.map(ToOwned::to_owned);
    rec.last_error = last_error.map(ToOwned::to_owned);
    rec
}

/// Fresh DB with `seed` committed for uid `u1` in album `Alb` (one batch).
#[expect(clippy::unwrap_used, reason = "test fixture helper")]
fn seeded_db(seed: &[ProgressSeed]) -> (TempDir, SyncDatabase) {
    let dir = TempDir::new().unwrap();
    let db = SyncDatabase::open(dir.path().join("state.sqlite3")).unwrap();
    let photos: Vec<PhotoRecord> = seed
        .iter()
        .map(|(pid, status, mk, dk, err)| progress_record(pid, *status, *mk, *dk, *err))
        .collect();
    let post_ids: Vec<String> = seed.iter().map(|(pid, ..)| format!("post_{pid}")).collect();
    let posts: Vec<PostRecord> = post_ids
        .iter()
        .map(|p| PostRecord::new(p.clone()))
        .collect();
    db.photos
        .record_batch_sync("u1", 1, &post_ids, &photos, Some("Alb"), &posts)
        .unwrap();
    (dir, db)
}

fn checkpoint<'a>(
    album_name: &'a str,
    uid: &'a str,
    pid: &'a str,
    status: PhotoStatus,
    media_key: Option<&str>,
    dedup_key: Option<&str>,
) -> UploadCheckpoint<'a> {
    UploadCheckpoint {
        album_name,
        uid,
        photo: progress_record(pid, status, media_key, dedup_key, None),
    }
}

#[expect(clippy::unwrap_used, reason = "test fixture helper")]
pub(crate) fn batches_synced(db: &SyncDatabase, uid: &str) -> i64 {
    db.discovery
        .summarize_account(uid)
        .unwrap()
        .unwrap()
        .batches_synced
}

#[test]
fn pending_upload_classifies_keys_and_only_reads_pending_rows() {
    let (_dir, db) = seeded_db(&[
        ("pid_none", PhotoStatus::Pending, None, None, None),
        ("pid_dk", PhotoStatus::Pending, None, Some("dk_only"), None),
        // A media key wins even though a later retry overwrote `last_error`.
        (
            "pid_mk",
            PhotoStatus::Pending,
            Some("mk_1"),
            Some("dk_1"),
            Some("network timeout"),
        ),
        ("pid_mkonly", PhotoStatus::Pending, Some("mk_2"), None, None),
        (
            "pid_up",
            PhotoStatus::Uploaded,
            Some("mk_3"),
            Some("dk_3"),
            None,
        ),
    ]);
    let pending = |pid: &str| db.photos.pending_upload("u1", pid).unwrap();
    assert_eq!(pending("pid_none"), None);
    assert_eq!(
        pending("pid_dk"),
        Some(PendingUpload::Reconcile {
            dedup_key: "dk_only".to_owned()
        })
    );
    assert_eq!(
        pending("pid_mk"),
        Some(PendingUpload::Attach {
            media_key: "mk_1".to_owned(),
            dedup_key: Some("dk_1".to_owned()),
        })
    );
    assert_eq!(
        pending("pid_mkonly"),
        Some(PendingUpload::Attach {
            media_key: "mk_2".to_owned(),
            dedup_key: None
        })
    );
    // Non-pending rows and missing keys are invisible to the typed reader.
    assert_eq!(pending("pid_up"), None);
    assert_eq!(pending("pid_missing"), None);
    assert_eq!(
        db.photos.pending_upload("u_missing", "pid_dk").unwrap(),
        None
    );
    // Existing dedup readers stay scoped to their statuses.
    assert!(!db.photos.has_uploaded_dedup_key("dk_only").unwrap());
    assert!(db.photos.has_uploaded_dedup_key("dk_3").unwrap());
    assert_eq!(
        db.photos.dedup_keys_for_albums(&["Alb"]).unwrap(),
        HashSet::from(["dk_3".to_owned()])
    );
}

#[test]
fn checkpoint_batch_rejects_incomplete_identity_before_persisting_progress() {
    let dir = TempDir::new().unwrap();
    let db = SyncDatabase::open(dir.path().join("checkpoints.sqlite3")).unwrap();
    for (album, uid, pid, post) in [
        (" ", "owner", "picture", "post"),
        ("album", " ", "picture", "post"),
        ("album", "owner", " ", "post"),
        ("album", "owner", "picture", " "),
    ] {
        let mut bad = checkpoint(
            album,
            uid,
            pid,
            PhotoStatus::Pending,
            Some("uploaded"),
            None,
        );
        bad.photo.post_id = post.to_owned();
        let first = checkpoint(
            "album",
            "owner",
            "good",
            PhotoStatus::Pending,
            Some("first"),
            None,
        );
        assert!(matches!(
            db.photos.checkpoint_uploads(&[first, bad]),
            Err(DbError::InvalidInput(_))
        ));
        assert!(db.albums.album_num_for_name("album").unwrap().is_none());
        assert!(db.query_photo_detail("owner", "good").unwrap().is_none());
    }
}

#[test]
fn checkpoint_uploads_creates_stubs_without_batch_increment() {
    let dir = TempDir::new().unwrap();
    let db = SyncDatabase::open(dir.path().join("state.sqlite3")).unwrap();

    // Direct commit caller: no prior discovery/batch write for this album.
    db.photos
        .checkpoint_uploads(&[
            checkpoint(
                "AlbNew",
                "u_new",
                "pid_hash",
                PhotoStatus::Pending,
                None,
                Some("dk_hash"),
            ),
            checkpoint(
                "AlbNew",
                "u_new",
                "pid_mk",
                PhotoStatus::Pending,
                Some("mk_1"),
                Some("dk_1"),
            ),
        ])
        .unwrap();
    assert!(db.albums.album_num_for_name("AlbNew").unwrap().is_some());
    assert_eq!(batches_synced(&db, "u_new"), 0);
    assert_eq!(
        db.photos.pending_upload("u_new", "pid_hash").unwrap(),
        Some(PendingUpload::Reconcile {
            dedup_key: "dk_hash".to_owned()
        })
    );
    assert_eq!(
        db.photos.pending_upload("u_new", "pid_mk").unwrap(),
        Some(PendingUpload::Attach {
            media_key: "mk_1".to_owned(),
            dedup_key: Some("dk_1".to_owned()),
        })
    );

    // Explicit pending checkpoint replaces both keys: None/None clears them.
    db.photos
        .checkpoint_uploads(&[checkpoint(
            "AlbNew",
            "u_new",
            "pid_mk",
            PhotoStatus::Pending,
            None,
            None,
        )])
        .unwrap();
    assert_eq!(db.photos.pending_upload("u_new", "pid_mk").unwrap(), None);
    let detail = db.query_photo_detail("u_new", "pid_mk").unwrap().unwrap();
    assert_eq!(
        (
            detail.item.status.as_str(),
            detail.media_key,
            detail.dedup_key
        ),
        ("pending", None, None)
    );
    assert_eq!(batches_synced(&db, "u_new"), 0);
}

#[test]
fn checkpoint_uploads_settles_trashed_and_rejects_nonsensical_states() {
    let (_dir, db) = seeded_db(&[
        ("pid_t", PhotoStatus::Pending, None, None, None),
        (
            "pid_up",
            PhotoStatus::Uploaded,
            Some("mk_up"),
            Some("dk_up"),
            None,
        ),
    ]);
    let status = |pid: &str| {
        db.query_photo_detail("u1", pid)
            .unwrap()
            .unwrap()
            .item
            .status
    };

    let mut trashed = checkpoint(
        "Alb",
        "u1",
        "pid_t",
        PhotoStatus::Trashed,
        Some("mk_t"),
        Some("dk_t"),
    );
    trashed.photo.last_error = Some("search:group".to_owned());
    db.photos
        .checkpoint_uploads(std::slice::from_ref(&trashed))
        .unwrap();
    let settled = db.query_photo_detail("u1", "pid_t").unwrap().unwrap();
    assert_eq!(settled.item.status, "trashed");
    assert_eq!(settled.post_status.as_deref(), Some("done"));
    assert_eq!(batches_synced(&db, "u1"), 1);
    // Re-checkpointing the same trashed row is idempotent.
    db.photos.checkpoint_uploads(&[trashed]).unwrap();

    // Rejections: undoing stored trashed/uploaded, wrong input status,
    // trashed without a media key, and an empty pid.
    for row in [
        checkpoint(
            "Alb",
            "u1",
            "pid_t",
            PhotoStatus::Pending,
            Some("mk_x"),
            Some("dk_x"),
        ),
        checkpoint(
            "Alb",
            "u1",
            "pid_up",
            PhotoStatus::Pending,
            Some("mk_x"),
            Some("dk_x"),
        ),
        checkpoint(
            "Alb",
            "u1",
            "pid_bad",
            PhotoStatus::Uploaded,
            Some("mk_b"),
            Some("dk_b"),
        ),
        checkpoint(
            "Alb",
            "u1",
            "pid_bad",
            PhotoStatus::Trashed,
            None,
            Some("dk_b"),
        ),
        checkpoint("Alb", "u1", "", PhotoStatus::Pending, None, None),
    ] {
        let rejected = db.photos.checkpoint_uploads(std::slice::from_ref(&row));
        assert!(matches!(rejected, Err(DbError::InvalidInput(_))));
    }
    assert_eq!(status("pid_t"), "trashed");
    assert_eq!(status("pid_up"), "uploaded");
    assert!(db.query_photo_detail("u1", "pid_bad").unwrap().is_none());

    // Atomicity at the SQL layer: a valid new album/photo stub followed by a
    // well-formed pending checkpoint against the stored uploaded row (in its
    // existing album) rolls back the whole transaction.
    let rejected = db.photos.checkpoint_uploads(&[
        checkpoint(
            "AlbAtomic",
            "u1",
            "pid_ok",
            PhotoStatus::Pending,
            Some("mk_ok"),
            None,
        ),
        checkpoint(
            "Alb",
            "u1",
            "pid_up",
            PhotoStatus::Pending,
            Some("mk_x"),
            Some("dk_x"),
        ),
    ]);
    assert!(matches!(rejected, Err(DbError::InvalidInput(_))));
    assert!(db.query_photo_detail("u1", "pid_ok").unwrap().is_none());
    assert!(db.albums.album_num_for_name("AlbAtomic").unwrap().is_none());
    assert_eq!(status("pid_up"), "uploaded");
}

#[test]
fn explicit_pending_rollback_in_batch_sync_clears_upload_keys() {
    let (_dir, db) = seeded_db(&[(
        "pid_r",
        PhotoStatus::Pending,
        Some("mk_old"),
        Some("dk_old"),
        None,
    )]);
    let rollback = progress_record(
        "pid_r",
        PhotoStatus::Pending,
        None,
        None,
        Some("re-upload failed"),
    );
    db.photos
        .record_batch_sync("u1", 2, &["post_pid_r"], &[rollback], Some("Alb"), &[])
        .unwrap();
    let detail = db.query_photo_detail("u1", "pid_r").unwrap().unwrap();
    assert_eq!(
        (
            detail.item.status.as_str(),
            detail.media_key,
            detail.dedup_key
        ),
        ("pending", None, None)
    );
    assert_eq!(db.photos.pending_upload("u1", "pid_r").unwrap(), None);
}

#[test]
fn requeue_clears_stale_upload_progress() {
    let (_dir, db) = seeded_db(&[(
        "pid_f",
        PhotoStatus::Failed,
        Some("mk_old"),
        Some("dk_old"),
        None,
    )]);
    let summary = db
        .photos
        .requeue_photos_by_status(PhotoStatus::Failed, None, Some("u1"), false)
        .unwrap();
    assert_eq!(summary.requeued, 1);
    let detail = db.query_photo_detail("u1", "pid_f").unwrap().unwrap();
    assert_eq!(
        (
            detail.item.status.as_str(),
            detail.media_key,
            detail.dedup_key
        ),
        ("pending", None, None)
    );
    assert_eq!(db.photos.pending_upload("u1", "pid_f").unwrap(), None);
}
