//! Offline quality arbitration must preserve uploaded photos pending key backfill.

use tempfile::TempDir;
use w2g_core::models::PhotoStatus;
use w2g_db::SyncDatabase;
use w2g_db::records::{PhotoRecord, PostRecord};
use w2g_media::phash_index::AlbumHashIndex;
use w2g_media::quality::PhotoQuality;
use w2g_sync::dedup::{AlbumCollisionCtx, CollisionProbe, resolve_displaced_photos};
use w2g_sync::models::{Candidate, DisplacedPhoto};

#[test]
fn displacement_requires_both_saved_library_keys() {
    let album = "Synthetic collision";
    let uid = "100";
    let hash = 0x0123_4567_89ab_cdef;
    let album_uids = [uid.to_owned()];
    let candidate = Candidate::new("new-post", "new-photo", "").with_uid(uid, 0);
    let quality = PhotoQuality {
        uid: uid.to_owned(),
        pid: candidate.pid.clone(),
        width: Some(200),
        height: Some(200),
        final_bytes: Some(400),
        ..PhotoQuality::default()
    };

    for (media, dedup) in [
        (Some("old-media"), Some("old-dedup")),
        (None, Some("old-dedup")),
        (Some("old-media"), None),
    ] {
        let dir = TempDir::new().unwrap();
        let db = SyncDatabase::open(dir.path().join("synthetic.sqlite3")).unwrap();
        let mut old = PhotoRecord::new("old-photo", "old-post", PhotoStatus::Uploaded);
        old.phash = Some(hash);
        old.width = Some(100);
        old.height = Some(100);
        old.final_bytes = Some(100);
        old.media_key = media.map(ToOwned::to_owned);
        old.dedup_key = dedup.map(ToOwned::to_owned);
        db.photos
            .record_batch_sync(
                uid,
                1,
                &["old-post"],
                &[old],
                Some(album),
                &[PostRecord::new("old-post")],
            )
            .unwrap();

        let before = db
            .albums
            .find_uploaded_photos_by_phashes(album, &[hash])
            .unwrap();
        assert_eq!(before.len(), 1);
        assert_eq!(before[0].media_key, media.unwrap_or_default());
        assert_eq!(before[0].dedup_key.as_deref(), dedup);

        let index = AlbumHashIndex::with_defaults(album);
        index.register("old-photo", hash, Some(uid));
        let decision = resolve_displaced_photos(
            &CollisionProbe {
                cand: &candidate,
                cand_uid: uid,
                phash_int: hash,
                cand_quality: &quality,
                matched_hashes: &[hash],
            },
            &AlbumCollisionCtx {
                db: &db,
                album_name: album,
                scoped_run: false,
                album_uids: &album_uids,
                hash_index: &index,
                batch_qualities: None,
                batch_in_flight: None,
                stop_flag: None,
            },
        );

        if let (Some(media), Some(dedup)) = (media, dedup) {
            assert!(decision.accepted);
            assert!(!decision.missing_dedup_key);
            assert!(!decision.reservation.as_ref().unwrap().duplicate);
            assert_eq!(index.get_hash("new-photo", Some(uid)), Some(hash));
            assert_eq!(
                decision.displaced,
                vec![DisplacedPhoto {
                    uid: uid.to_owned(),
                    pid: "old-photo".to_owned(),
                    media_key: media.to_owned(),
                    dedup_key: dedup.to_owned(),
                }]
            );
        } else {
            assert!(
                !decision.accepted,
                "accepted with media={media:?}, dedup={dedup:?}"
            );
            assert!(decision.missing_dedup_key);
            assert!(decision.reservation.is_none());
            assert_eq!(decision.displaced, Vec::new());
            assert_eq!(index.get_hash("new-photo", Some(uid)), None);
        }
        assert_eq!(decision.displaced_batch_keys, Vec::new());
        assert_eq!(index.get_hash("old-photo", Some(uid)), Some(hash));
        assert_eq!(
            db.albums
                .find_uploaded_photos_by_phashes(album, &[hash])
                .unwrap(),
            before
        );
        drop(decision);
        assert_eq!(index.len(), 1);
    }
}
