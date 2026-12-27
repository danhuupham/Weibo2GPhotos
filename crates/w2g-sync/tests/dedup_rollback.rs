//! Offline tests for pHash collision arbitration, displaced retirement, and identical-item rollback.

#[cfg(test)]
mod support;

#[cfg(test)]
mod tests {
    use std::collections::{HashMap, HashSet};
    use std::sync::Arc;
    use std::sync::atomic::Ordering;
    use std::time::Duration;

    use tempfile::TempDir;
    use w2g_core::models::PhotoStatus;
    use w2g_core::shutdown::GracefulShutdown;
    use w2g_db::DISPLACED_TRASH_PENDING_PREFIX;
    use w2g_db::records::{PendingPhoto, PostRecord};
    use w2g_media::phash::compute_phash_from_bytes;
    use w2g_media::phash_index::AlbumHashIndex;
    use w2g_sync::commit::batch::{CommitBatchInput, commit_batch};
    use w2g_sync::dedup::retire::{TrashTarget, retire_displaced_items, trash_displaced_targets};
    use w2g_sync::models::{DisplacedPhoto, SyncStats};
    use w2g_sync::post_batch::PostBatchWorker;
    use w2g_sync::sync_run::{
        SyncDeps, SyncRunOptions, run_sync_with_deps, run_sync_with_deps_options,
        sync_missing_metadata,
    };

    use crate::support::{
        MockFaceAnalyzer, MockMedia, MockMobileBackend, MockWeibo, make_committer,
        make_matched_result, make_patterned_jpeg, make_uploaded_record, temp_settings_and_db,
    };

    fn scaled_duplicate_bytes() -> (Vec<u8>, Vec<u8>) {
        let pattern = image::DynamicImage::ImageRgb8(image::RgbImage::from_fn(320, 320, |x, y| {
            let bx = x / 64;
            let by = y / 64;
            let luma = (((bx * 3 + by * 5 + (bx ^ by)) % 5) * 55 + 20) as u8;
            image::Rgb([luma, luma.wrapping_add(30), 255 - luma])
        }));
        let big = crate::support::encode_resized_jpeg(&pattern, 320);
        let small = crate::support::encode_resized_jpeg(&pattern, 160);
        (big, small)
    }

    #[test]
    fn batch_dedup_uses_owner_specific_thresholds_and_keeps_only_the_winners_payload() {
        use w2g_core::config_profiles::PhashConfig;
        use w2g_media::quality::PhotoQuality;
        use w2g_sync::dedup::arbitrate_batch_matches;
        use w2g_sync::models::ScreenOutcome;
        use w2g_sync::screen::candidate::ProcessedCandidate;

        let dir = TempDir::new().unwrap();
        let (_, db) = temp_settings_and_db(dir.path(), vec![]);
        let thresholds = Arc::new(PhashConfig {
            same_uid_threshold: 1,
            cross_uid_threshold: 2,
            ..PhashConfig::default()
        });
        // A shared PID across different owners still denotes distinct photos.
        for (other_uid, other_pid, distance, is_duplicate) in [
            ("100", "other", 1, true),
            ("100", "other", 2, false),
            ("200", "same", 2, true),
            ("200", "same", 3, false),
        ] {
            let index = AlbumHashIndex::new("Alb", Arc::clone(&thresholds), true, None).unwrap();
            let make = |uid: &str, pid: &str, hash, width| {
                let mut result = make_matched_result("post", pid, "photo.jpg", vec![1], None, 0.0);
                uid.clone_into(&mut result.cand.uid);
                ProcessedCandidate {
                    result,
                    reservation: None,
                    bytes_downloaded: 1,
                    quality: Some(PhotoQuality {
                        uid: uid.to_owned(),
                        pid: pid.to_owned(),
                        width: Some(width),
                        height: Some(100),
                        ..PhotoQuality::default()
                    }),
                    phash_u64: Some(hash),
                    deferred_matches: vec![],
                }
            };
            let mut batch = [
                make("100", "same", 0, 100),
                make(other_uid, other_pid, (1_u64 << distance) - 1, 200),
            ];
            arbitrate_batch_matches(&mut batch, &index, "100", "Alb", &[], &db, None);
            let expected = if is_duplicate {
                ScreenOutcome::Duplicate
            } else {
                ScreenOutcome::Matched
            };
            assert_eq!(batch[0].result.status, expected);
            assert_eq!(batch[0].result.data.is_none(), is_duplicate);
            assert_eq!(batch[1].result.status, ScreenOutcome::Matched);
            assert!(batch[1].result.data.is_some());
        }
    }

    #[test]
    fn scoped_replacement_and_late_watch_follow_the_same_rules() {
        for (scoped, sibling_selected, late_watch) in [
            (true, false, false),
            (true, true, false),
            (true, true, true),
            (false, false, false),
            (false, true, false),
        ] {
            let dir = TempDir::new().unwrap();
            let album = "Scoped replacement";
            let mut selected = vec!["100".to_owned()];
            if sibling_selected {
                selected.push("200".to_owned());
            }
            let (mut settings, db) =
                temp_settings_and_db(dir.path(), vec![(album.to_owned(), selected)]);
            settings.scoped = scoped;
            settings.safety.trash_displaced_duplicates = true;
            settings.metadata_mode = w2g_core::config_profiles::MetadataMode::Preserve;
            db.albums
                .upsert_album_preserving_metadata(
                    None,
                    album,
                    None,
                    vec!["100".to_owned(), "200".to_owned()],
                )
                .unwrap();
            crate::support::bind_test_destinations(&settings, &db);

            let (big, small) = scaled_duplicate_bytes();
            let small_hash = compute_phash_from_bytes(&small).unwrap();
            let big_hash = compute_phash_from_bytes(&big).unwrap();
            assert!(
                w2g_media::phash_index::hamming_distance(small_hash, big_hash)
                    <= settings.phash.cross_uid_threshold
            );
            let small_record = make_uploaded_record(
                "scoped_old",
                "scoped_old_post",
                "scoped_old_media",
                "scoped_old_dedup",
                Some(small_hash),
                Some(small.len() as i64),
            );
            db.photos
                .record_batch_sync(
                    "200",
                    1,
                    &["scoped_old_post"],
                    &[small_record],
                    Some(album),
                    &[],
                )
                .unwrap();
            let new_post = "scoped_new_post";
            let pending = PendingPhoto::new("scoped_new", new_post, None, 1, 1);
            if late_watch {
                seed_late_duplicate(&db, album, new_post, pending);
            } else {
                db.discovery
                    .add_pending("100", &[new_post], &[pending], &[PostRecord::new(new_post)])
                    .unwrap();
            }
            let media = Arc::new(MockMedia::default());
            media.previews.lock().unwrap().insert(
                "https://wx1.sinaimg.cn/mw1024/scoped_new.jpg".to_owned(),
                big.clone(),
            );
            media.originals.lock().unwrap().insert(
                "https://wx1.sinaimg.cn/large/scoped_new.jpg".to_owned(),
                Ok(Some(big)),
            );
            let backend = Arc::new(MockMobileBackend::default());
            let stats = run_sync_with_deps_options(
                &settings,
                SyncDeps {
                    db: Arc::clone(&db),
                    weibo: Arc::new(MockWeibo::default()),
                    gp_client: MockMobileBackend::client(Arc::clone(&backend)),
                    media,
                    face_filter: Some(Arc::new(MockFaceAnalyzer::default())),
                    shutdown: Arc::new(GracefulShutdown::new()),
                    report_interval_secs: None,
                    batch_progress: None,
                    activity: None,
                },
                None,
                true,
                SyncRunOptions {
                    skip_discovery: true,
                    skip_startup_metadata: true,
                    ..SyncRunOptions::default()
                },
            )
            .unwrap();
            let old = db.query_photo_detail("200", "scoped_old").unwrap().unwrap();
            let trash = backend.trashed_keys.lock().unwrap();
            assert_eq!(db.photos.pending_displaced_trash_targets().unwrap(), []);
            if sibling_selected {
                assert_eq!(stats.uploaded, 1);
                assert_eq!(old.item.status, PhotoStatus::Duplicate.as_str());
                assert_eq!(trash.as_slice(), &["scoped_old_dedup"]);
            } else {
                assert_eq!(stats.uploaded, 0);
                assert_eq!(stats.duplicates, 1);
                assert_eq!(old.item.status, PhotoStatus::Uploaded.as_str());
                assert_eq!(old.media_key.as_deref(), Some("scoped_old_media"));
                assert_eq!(old.dedup_key.as_deref(), Some("scoped_old_dedup"));
                assert_eq!(*trash, Vec::<String>::new());
                assert_eq!(
                    *backend.committed_items.lock().unwrap(),
                    Vec::<(String, Option<String>)>::new()
                );
                assert_eq!(
                    *backend.added_to_album.lock().unwrap(),
                    Vec::<(String, Vec<String>)>::new()
                );
            }
        }
    }

    fn seed_late_duplicate(
        db: &w2g_db::SyncDatabase,
        album: &str,
        post_id: &str,
        late: PendingPhoto,
    ) {
        let now = 1_800_000_000;
        let mut seen = PostRecord::new(post_id);
        seen.posted_ts = Some(1_799_999_990.0);
        let first = PendingPhoto::new("watch_initial", post_id, None, 1, 1);
        assert_eq!(
            db.discovery
                .add_watch_discovery("100", &seen, &[first], now)
                .unwrap(),
            Some(1)
        );
        db.photos
            .record_batch_sync(
                "100",
                1,
                &[post_id],
                &[w2g_db::records::PhotoRecord::new(
                    "watch_initial",
                    post_id,
                    PhotoStatus::NoFace,
                )],
                Some(album),
                &[],
            )
            .unwrap();
        let due = now + 30 * 60;
        let tickets = db
            .read_view()
            .due_watch_rechecks(&HashSet::from(["100".to_owned()]), due, 3)
            .unwrap();
        assert_eq!(tickets.len(), 1);
        let claimed = db
            .discovery
            .claim_watch_recheck(&tickets[0], due)
            .unwrap()
            .unwrap();
        assert_eq!(
            db.discovery
                .commit_watch_recheck(&claimed, &[late], due, None)
                .unwrap(),
            1
        );
    }

    #[test]
    fn commit_batch_handles_identical_media_key_reupload_and_post_batch_trash() {
        let dir = TempDir::new().unwrap();
        let (_settings, db) =
            temp_settings_and_db(dir.path(), vec![("Alb".to_owned(), vec!["100".to_owned()])]);

        let backend = Arc::new(MockMobileBackend::default());
        *backend.fixed_media_key.lock().unwrap() = Some("shared_mk".to_owned());
        let gp = MockMobileBackend::client(Arc::clone(&backend));

        let img = make_patterned_jpeg(240, 240, 9);
        let phash_u64 = compute_phash_from_bytes(&img).unwrap();
        let old_rec = make_uploaded_record(
            "old_p",
            "old_post",
            "shared_mk",
            "dk_old",
            Some(phash_u64),
            Some(500),
        );
        db.photos
            .record_batch_sync(
                "200",
                1,
                &["old_post".to_owned()],
                &[old_rec],
                Some("Alb"),
                &[PostRecord::new("old_post")],
            )
            .unwrap();

        *backend.fixed_media_key.lock().unwrap() = None;
        let index = AlbumHashIndex::with_defaults("Alb");
        let res_phash = index.reserve("new_p", Some(phash_u64), Some("100"));
        let post_batch = PostBatchWorker::start(Arc::clone(&gp), Arc::clone(&db), None);

        let mut c_res = make_matched_result(
            "new_post",
            "new_p",
            "u100-pnew_post-i01.jpg",
            img,
            Some("Stage 2 native caption".to_owned()),
            90.0,
        );
        c_res.phash = Some(format!("{phash_u64:016x}"));
        c_res.displaced = vec![DisplacedPhoto {
            uid: "200".to_owned(),
            pid: "old_p".to_owned(),
            dedup_key: "dk_old".to_owned(),
            media_key: "shared_mk".to_owned(),
        }];

        let mut stats = SyncStats::default();
        let committer = make_committer(&gp, &db, Some(&index), Some(&post_batch));
        let mut reservations = [res_phash];
        let (uploaded, _) = commit_batch(
            &committer,
            &CommitBatchInput {
                uid: "100",
                album_name: "Alb",
                batch_num: 1,
                seen_posts: &["new_post".to_owned()],
                results: &[c_res],
                post_records: &[PostRecord::new("new_post")],
                threads: 2,
                force_upload: true,
                staged: None,
                favorite_min_score: Some(75.0),
            },
            &mut stats,
            &mut reservations,
        )
        .unwrap();
        assert_eq!(uploaded, 1);

        post_batch.close(Duration::from_secs(5));
        assert!(post_batch.auth_error().is_none());
        assert_eq!(backend.trashed_keys.lock().unwrap().as_slice(), &["dk_old"]);
        assert_eq!(
            backend.committed_items.lock().unwrap().as_slice(),
            &[(
                "u100-pnew_post-i01.jpg".to_owned(),
                Some("Stage 2 native caption".to_owned()),
            )]
        );
        assert_eq!(
            *backend.captioned_items.lock().unwrap(),
            Vec::<(String, String)>::new()
        );
        assert_eq!(backend.favorited_keys.lock().unwrap().len(), 1);
        let cap_status = db
            .query_photo_detail("100", "new_p")
            .unwrap()
            .unwrap()
            .item
            .caption_status;
        assert_eq!(cap_status, "applied");
    }

    #[test]
    fn replacement_retires_only_photos_distinct_from_both_confirmed_keys() {
        use w2g_gphotos::dedup::{calculate_sha1_hash, sha1_bytes_to_dedup_key};
        use w2g_media::exif_mutate::mutate_image_for_fresh_upload;

        let dir = TempDir::new().unwrap();
        let (_, db) = temp_settings_and_db(
            dir.path(),
            vec![("Alb".into(), vec!["100".into(), "200".into()])],
        );
        db.albums.set_album_id("Alb", "destination").unwrap();
        let img = make_patterned_jpeg(160, 200, 4);
        let new_key = sha1_bytes_to_dedup_key(
            &calculate_sha1_hash(&mutate_image_for_fresh_upload(&img).unwrap()).0,
        );
        let mut winner = make_matched_result("post", "winner", "winner.jpg", img, None, 95.0);
        for (pid, media, key) in [
            ("media-alias", "shared-media", "old-key"),
            ("dedup-alias", "other-media", new_key.as_str()),
            ("distinct", "obsolete-media", "obsolete-key"),
        ] {
            let old = make_uploaded_record(pid, pid, media, key, None, None);
            db.photos
                .record_batch_sync(
                    "200",
                    1,
                    &[pid],
                    &[old],
                    Some("Alb"),
                    &[PostRecord::new(pid)],
                )
                .unwrap();
            winner.displaced.push(DisplacedPhoto {
                uid: "200".into(),
                pid: pid.into(),
                media_key: media.into(),
                dedup_key: key.into(),
            });
        }
        let backend = Arc::new(MockMobileBackend::default());
        *backend.fixed_media_key.lock().unwrap() = Some("shared-media".into());
        let gp = MockMobileBackend::client(Arc::clone(&backend));
        let committer = make_committer(&gp, &db, None, None);
        commit_batch(
            &committer,
            &CommitBatchInput {
                uid: "100",
                album_name: "Alb",
                batch_num: 1,
                seen_posts: &["post".into()],
                results: &[winner],
                post_records: &[PostRecord::new("post")],
                threads: 1,
                force_upload: true,
                staged: None,
                favorite_min_score: None,
            },
            &mut SyncStats::default(),
            &mut [],
        )
        .unwrap();

        assert_eq!(backend.committed_items.lock().unwrap().len(), 2);
        let saved = db.query_photo_detail("100", "winner").unwrap().unwrap();
        assert_eq!(saved.item.status, "uploaded");
        assert_eq!(saved.media_key.as_deref(), Some("shared-media"));
        assert_eq!(saved.dedup_key.as_deref(), Some(new_key.as_str()));
        for (pid, expected) in [
            ("media-alias", "uploaded"),
            ("dedup-alias", "uploaded"),
            ("distinct", "duplicate"),
        ] {
            assert_eq!(
                db.query_photo_detail("200", pid)
                    .unwrap()
                    .unwrap()
                    .item
                    .status,
                expected,
                "{pid}"
            );
        }
        assert_eq!(
            backend.trashed_keys.lock().unwrap().as_slice(),
            ["obsolete-key"]
        );
        assert_eq!(
            db.photos.pending_displaced_trash_targets().unwrap(),
            Vec::new()
        );
    }

    #[test]
    fn replace_identical_items_rollback_keeps_winner_pending_on_reupload_failure() {
        let dir = TempDir::new().unwrap();
        let (_settings, db) = temp_settings_and_db(
            dir.path(),
            vec![("Alb".to_owned(), vec!["100".to_owned(), "200".to_owned()])],
        );

        let displaced_rec =
            make_uploaded_record("old_p", "old_post", "SHARED_MK", "DK_OLD", None, None);
        db.photos
            .record_batch_sync(
                "200",
                1,
                &["old_post".to_owned()],
                &[displaced_rec],
                Some("Alb"),
                &[PostRecord::new("old_post")],
            )
            .unwrap();

        let inner_backend = Arc::new(MockMobileBackend::default());
        *inner_backend.fixed_media_key.lock().unwrap() = Some("SHARED_MK".to_owned());
        inner_backend
            .fail_commit_from_call
            .store(2, Ordering::SeqCst);
        let gp = MockMobileBackend::client(Arc::clone(&inner_backend));

        let img = make_patterned_jpeg(160, 200, 1);
        let mut c_win = make_matched_result(
            "post_win",
            "win_p",
            "u100-ppost_win-i01.jpg",
            img,
            None,
            40.0,
        );
        c_win.displaced = vec![DisplacedPhoto {
            uid: "200".to_owned(),
            pid: "old_p".to_owned(),
            dedup_key: "DK_OLD".to_owned(),
            media_key: "SHARED_MK".to_owned(),
        }];

        let mut stats = SyncStats::default();
        let committer = make_committer(&gp, &db, None, None);
        let (uploaded, _) = commit_batch(
            &committer,
            &CommitBatchInput {
                uid: "100",
                album_name: "Alb",
                batch_num: 1,
                seen_posts: &["post_win".to_owned()],
                results: &[c_win],
                post_records: &[PostRecord::new("post_win")],
                threads: 2,
                force_upload: false,
                staged: None,
                favorite_min_score: None,
            },
            &mut stats,
            &mut [],
        )
        .unwrap();

        assert_eq!(uploaded, 0);
        assert_eq!(stats.failed, 1);

        let win_status = db
            .query_photo_detail("100", "win_p")
            .unwrap()
            .unwrap()
            .item
            .status;
        assert_eq!(win_status, "pending");

        let old_status = db
            .query_photo_detail("200", "old_p")
            .unwrap()
            .unwrap()
            .item
            .status;
        assert_eq!(old_status, "uploaded");
        assert_eq!(
            *inner_backend.trashed_keys.lock().unwrap(),
            Vec::<String>::new()
        );
    }

    #[test]
    fn replace_identical_items_attach_failure_does_not_overcount_uploaded() {
        let dir = TempDir::new().unwrap();
        let (_settings, db) = temp_settings_and_db(
            dir.path(),
            vec![("Alb".to_owned(), vec!["100".to_owned(), "200".to_owned()])],
        );
        db.albums.set_album_id("Alb", "alb_existing").unwrap();

        let displaced_rec =
            make_uploaded_record("old_p", "old_post", "SHARED_MK", "DK_OLD", None, None);
        db.photos
            .record_batch_sync(
                "200",
                1,
                &["old_post".to_owned()],
                &[displaced_rec],
                Some("Alb"),
                &[PostRecord::new("old_post")],
            )
            .unwrap();

        let backend = Arc::new(MockMobileBackend::default());
        *backend.fixed_media_key.lock().unwrap() = Some("SHARED_MK".to_owned());
        // The winner's attach succeeds; the identical re-upload attach expires.
        backend
            .auth_expire_on_attach_from_call
            .store(2, Ordering::SeqCst);
        let gp = MockMobileBackend::client(Arc::clone(&backend));

        let img = make_patterned_jpeg(160, 200, 1);
        let mut c_win = make_matched_result(
            "post_win",
            "win_p",
            "u100-ppost_win-i01.jpg",
            img,
            None,
            40.0,
        );
        c_win.displaced = vec![DisplacedPhoto {
            uid: "200".to_owned(),
            pid: "old_p".to_owned(),
            dedup_key: "DK_OLD".to_owned(),
            media_key: "SHARED_MK".to_owned(),
        }];

        let mut stats = SyncStats::default();
        let committer = make_committer(&gp, &db, None, None);
        let result = commit_batch(
            &committer,
            &CommitBatchInput {
                uid: "100",
                album_name: "Alb",
                batch_num: 1,
                seen_posts: &["post_win".to_owned()],
                results: &[c_win],
                post_records: &[PostRecord::new("post_win")],
                threads: 1,
                force_upload: false,
                staged: None,
                favorite_min_score: None,
            },
            &mut stats,
            &mut [],
        );

        assert!(result.is_err(), "attach auth expiry must be surfaced");
        assert_eq!(
            stats.uploaded, 0,
            "attach-pending rollback must decrement the uploaded counter"
        );
        let win_status = db
            .query_photo_detail("100", "win_p")
            .unwrap()
            .unwrap()
            .item
            .status;
        assert_eq!(win_status, "pending");
    }

    #[test]
    fn lost_reply_on_mutated_replacement_reconciles_without_third_commit() {
        use w2g_gphotos::dedup::{calculate_sha1_hash, sha1_bytes_to_dedup_key};
        use w2g_media::exif_mutate::mutate_image_for_fresh_upload;

        let dir = TempDir::new().unwrap();
        let (_settings, db) = temp_settings_and_db(
            dir.path(),
            vec![("Alb".to_owned(), vec!["100".to_owned(), "200".to_owned()])],
        );
        db.albums.set_album_id("Alb", "alb_existing").unwrap();
        let displaced_rec =
            make_uploaded_record("old_p", "old_post", "SHARED_MK", "DK_OLD", None, None);
        db.photos
            .record_batch_sync(
                "200",
                1,
                &["old_post".to_owned()],
                &[displaced_rec],
                Some("Alb"),
                &[PostRecord::new("old_post")],
            )
            .unwrap();

        let backend = Arc::new(MockMobileBackend::default());
        *backend.fixed_media_key.lock().unwrap() = Some("SHARED_MK".to_owned());
        // Winner commit returns the shared key; the mutated replacement commit
        // lands remotely under a fresh key but its reply is lost (auth error).
        backend.unfixed_from_commit_call.store(2, Ordering::SeqCst);
        backend
            .lose_commit_reply_from_call
            .store(2, Ordering::SeqCst);
        let gp = MockMobileBackend::client(Arc::clone(&backend));

        let img = make_patterned_jpeg(160, 200, 1);
        let mutated_dk = sha1_bytes_to_dedup_key(
            &calculate_sha1_hash(&mutate_image_for_fresh_upload(&img).unwrap()).0,
        );
        let mut c_win = make_matched_result(
            "post_win",
            "win_p",
            "u100-ppost_win-i01.jpg",
            img,
            None,
            40.0,
        );
        c_win.displaced = vec![DisplacedPhoto {
            uid: "200".to_owned(),
            pid: "old_p".to_owned(),
            dedup_key: "DK_OLD".to_owned(),
            media_key: "SHARED_MK".to_owned(),
        }];

        let committer = make_committer(&gp, &db, None, None);
        let input = CommitBatchInput {
            uid: "100",
            album_name: "Alb",
            batch_num: 1,
            seen_posts: &["post_win".to_owned()],
            results: &[c_win],
            post_records: &[PostRecord::new("post_win")],
            threads: 1,
            force_upload: false,
            staged: None,
            favorite_min_score: None,
        };

        // Run 1: lost reply on the mutated replacement commit.
        let mut stats = SyncStats::default();
        let result = commit_batch(&committer, &input, &mut stats, &mut []);
        assert!(
            matches!(&result, Err(err) if err.is_google_auth_expired()),
            "lost reply must surface as auth expiry, got {result:?}"
        );
        assert_eq!(stats.uploaded, 0);
        assert_eq!(backend.committed_items.lock().unwrap().len(), 2);
        let win = db.query_photo_detail("100", "win_p").unwrap().unwrap();
        assert_eq!(win.item.status, "pending");
        assert_eq!(win.media_key, None);
        assert_eq!(win.dedup_key.as_deref(), Some(mutated_dk.as_str()));
        assert_eq!(
            db.photos.pending_upload("100", "win_p").unwrap(),
            Some(w2g_db::PendingUpload::Reconcile {
                dedup_key: mutated_dk.clone()
            })
        );
        assert_eq!(
            db.query_photo_detail("200", "old_p")
                .unwrap()
                .unwrap()
                .item
                .status,
            "uploaded"
        );

        // Run 2: the reply is no longer lost; the stored mutated hash reconciles
        // to the already-committed fresh key instead of committing a third time.
        backend
            .lose_commit_reply_from_call
            .store(0, Ordering::SeqCst);
        let (uploaded, _) =
            commit_batch(&committer, &input, &mut SyncStats::default(), &mut []).unwrap();
        assert_eq!(uploaded, 1);
        assert_eq!(
            backend.committed_items.lock().unwrap().len(),
            2,
            "retry must reconcile the mutated hash, not commit a third time"
        );
        let win = db.query_photo_detail("100", "win_p").unwrap().unwrap();
        assert_eq!(win.item.status, "uploaded");
        assert!(win.media_key.is_some_and(|k| k != "SHARED_MK"));
        assert_eq!(win.dedup_key.as_deref(), Some(mutated_dk.as_str()));
        assert_eq!(
            db.query_photo_detail("200", "old_p")
                .unwrap()
                .unwrap()
                .item
                .status,
            "duplicate"
        );
        assert_eq!(backend.trashed_keys.lock().unwrap().as_slice(), &["DK_OLD"]);
    }

    #[test]
    fn commit_batch_retires_displaced_photo_before_waking_same_uid_waiters() {
        let dir = TempDir::new().unwrap();
        let (_settings, db) =
            temp_settings_and_db(dir.path(), vec![("Alb".to_owned(), vec!["100".to_owned()])]);

        let img = make_patterned_jpeg(240, 240, 21);
        let phash = compute_phash_from_bytes(&img).unwrap();
        let phash_hex = format!("{phash:016x}");

        let old_rec = make_uploaded_record(
            "pid_old",
            "post_old",
            "MK_OLD",
            "DK_OLD",
            Some(phash),
            Some(1000),
        );
        db.photos
            .record_batch_sync(
                "100",
                1,
                &["post_old".to_owned()],
                &[old_rec],
                Some("Alb"),
                &[PostRecord::new("post_old")],
            )
            .unwrap();

        let index = AlbumHashIndex::with_defaults("Alb");
        index.register("pid_old", phash, Some("100"));

        let replaceable = HashSet::from([(Some("100".to_owned()), "pid_old".to_owned())]);
        let res_win = index.claim("pid_win", phash, Some("100"), Some(&replaceable));
        assert!(!res_win.duplicate);

        let index_wait = index.clone();
        let db_wait = Arc::clone(&db);
        let waiter = std::thread::spawn(move || {
            let settled =
                index_wait.wait_until_settled(&[phash], None, Duration::from_secs(5), |_| false);
            assert!(settled);
            let old_hash = index_wait.get_hash("pid_old", Some("100"));
            let win_hash = index_wait.get_hash("pid_win", Some("100"));
            let old_status = db_wait
                .query_photo_detail("100", "pid_old")
                .unwrap()
                .unwrap()
                .item
                .status;
            (old_hash, win_hash, old_status)
        });

        std::thread::sleep(Duration::from_millis(20));

        let backend = Arc::new(MockMobileBackend::default());
        let gp = MockMobileBackend::client(backend);
        let mut c_win = make_matched_result(
            "post_win",
            "pid_win",
            "u100-ppost_win-i01.jpg",
            img,
            None,
            90.0,
        );
        c_win.phash = Some(phash_hex);
        c_win.displaced = vec![DisplacedPhoto {
            uid: "100".to_owned(),
            pid: "pid_old".to_owned(),
            dedup_key: "DK_OLD".to_owned(),
            media_key: "MK_OLD".to_owned(),
        }];

        let mut stats = SyncStats::default();
        let mut reservations = vec![res_win];
        let committer = make_committer(&gp, &db, Some(&index), None);
        let (uploaded, _) = commit_batch(
            &committer,
            &CommitBatchInput {
                uid: "100",
                album_name: "Alb",
                batch_num: 2,
                seen_posts: &["post_win".to_owned()],
                results: &[c_win],
                post_records: &[PostRecord::new("post_win")],
                threads: 1,
                force_upload: true,
                staged: None,
                favorite_min_score: None,
            },
            &mut stats,
            &mut reservations,
        )
        .unwrap();
        assert_eq!(uploaded, 1);

        let (old_hash, win_hash, old_status) = waiter.join().unwrap();
        assert_eq!(old_hash, None);
        assert_eq!(win_hash, Some(phash));
        assert_eq!(old_status, "duplicate");
    }

    #[test]
    fn displaced_trash_failure_persists_pending_note_and_retries_on_startup() {
        let dir = TempDir::new().unwrap();
        let (mut settings, db) = temp_settings_and_db(
            dir.path(),
            vec![("Alb".to_owned(), vec!["100".to_owned(), "200".to_owned()])],
        );
        settings.safety.trash_displaced_duplicates = true;

        let old_rec =
            make_uploaded_record("old_p", "old_post", "MK_OLD", "dk_old", Some(42), Some(500));
        db.photos
            .record_batch_sync(
                "200",
                1,
                &["old_post".to_owned()],
                &[old_rec],
                Some("Alb"),
                &[PostRecord::new("old_post")],
            )
            .unwrap();

        let backend = Arc::new(MockMobileBackend::default());
        *backend.trash_error.lock().unwrap() = Some("HTTP 500".to_owned());
        let gp = MockMobileBackend::client(Arc::clone(&backend));
        let post_batch = PostBatchWorker::start(Arc::clone(&gp), Arc::clone(&db), None);

        let img = make_patterned_jpeg(240, 240, 11);
        let mut c_win = make_matched_result(
            "new_post",
            "new_p",
            "u100-pnew_post-i01.jpg",
            img,
            None,
            80.0,
        );
        c_win.displaced = vec![DisplacedPhoto {
            uid: "200".to_owned(),
            pid: "old_p".to_owned(),
            dedup_key: "dk_old".to_owned(),
            media_key: "MK_OLD".to_owned(),
        }];

        let mut stats = SyncStats::default();
        let committer = make_committer(&gp, &db, None, Some(&post_batch));
        let (uploaded, _) = commit_batch(
            &committer,
            &CommitBatchInput {
                uid: "100",
                album_name: "Alb",
                batch_num: 1,
                seen_posts: &["new_post".to_owned()],
                results: &[c_win],
                post_records: &[PostRecord::new("new_post")],
                threads: 1,
                force_upload: true,
                staged: None,
                favorite_min_score: None,
            },
            &mut stats,
            &mut [],
        )
        .unwrap();
        assert_eq!(uploaded, 1);

        post_batch.close(Duration::from_secs(5));
        assert_eq!(*backend.trashed_keys.lock().unwrap(), Vec::<String>::new());

        let old_detail = db.query_photo_detail("200", "old_p").unwrap().unwrap().item;
        assert_eq!(old_detail.status, "duplicate");
        assert!(
            old_detail
                .last_error
                .as_deref()
                .is_some_and(|n| n.starts_with(DISPLACED_TRASH_PENDING_PREFIX))
        );
        assert_eq!(
            db.photos.pending_displaced_trash_targets().unwrap(),
            vec![("200".to_owned(), "old_p".to_owned(), "dk_old".to_owned())]
        );

        *backend.trash_error.lock().unwrap() = None;
        let backlog = sync_missing_metadata(&settings, &db, &gp, None, 10, true)
            .unwrap()
            .expect("displaced trash backlog should be queued");
        assert_eq!(backlog.displaced_trash.len(), 1);
        assert_eq!(backlog.displaced_trash[0].dedup_key, "dk_old");

        let retry_worker = PostBatchWorker::start_with_options(
            Arc::clone(&gp),
            Arc::clone(&db),
            None,
            None,
            1,
            Some(backlog),
        );
        retry_worker.close(Duration::from_secs(5));
        assert!(retry_worker.auth_error().is_none());
        assert_eq!(backend.trashed_keys.lock().unwrap().as_slice(), &["dk_old"]);

        let settled_detail = db.query_photo_detail("200", "old_p").unwrap().unwrap().item;
        assert_eq!(settled_detail.status, "duplicate");
        assert_eq!(
            settled_detail.last_error.as_deref(),
            Some("Replaced by higher-quality duplicate in Alb")
        );
        assert_eq!(
            db.photos.pending_displaced_trash_targets().unwrap(),
            Vec::<(String, String, String)>::new()
        );
    }

    #[test]
    fn displaced_photo_keeps_a_pending_record_without_remote_trash_consent() {
        let dir = TempDir::new().unwrap();
        let (settings, db) = temp_settings_and_db(dir.path(), vec![]);
        db.photos
            .record_batch_sync(
                "100",
                1,
                &["post"],
                &[make_uploaded_record(
                    "old", "post", "mk_old", "dk_old", None, None,
                )],
                Some("Alb"),
                &[PostRecord::new("post")],
            )
            .unwrap();
        let backend = Arc::new(MockMobileBackend::default());
        let gp = MockMobileBackend::client(Arc::clone(&backend));
        let worker = PostBatchWorker::start(Arc::clone(&gp), Arc::clone(&db), None);
        retire_displaced_items(
            &gp,
            &db,
            &[DisplacedPhoto {
                uid: "100".to_owned(),
                pid: "old".to_owned(),
                dedup_key: "dk_old".to_owned(),
                media_key: "mk_old".to_owned(),
            }],
            "Alb",
            None,
            Some(&worker),
            None,
            false,
        )
        .unwrap();
        worker.close(Duration::from_secs(5));
        assert_eq!(*backend.trashed_keys.lock().unwrap(), Vec::<String>::new());
        assert_eq!(
            db.query_photo_detail("100", "old")
                .unwrap()
                .unwrap()
                .item
                .status,
            "duplicate"
        );
        assert!(
            sync_missing_metadata(&settings, &db, &gp, None, 10, true)
                .unwrap()
                .is_none()
        );
        assert_eq!(
            db.photos.pending_displaced_trash_targets().unwrap().len(),
            1
        );
    }

    #[test]
    fn scoped_sync_leaves_outside_and_shared_startup_work_for_full_sync() {
        let dir = TempDir::new().unwrap();
        let (mut settings, db) = temp_settings_and_db(
            dir.path(),
            vec![("Selected album".to_owned(), vec!["100".to_owned()])],
        );
        settings.scoped = true;
        settings.safety.trash_displaced_duplicates = true;
        settings.favorites.min_score = 65.0;
        let insert = |uid, album, pid, key| {
            let mut post = PostRecord::new(pid);
            post.content = Some("Synthetic caption".to_owned());
            db.photos
                .record_batch_sync(
                    uid,
                    1,
                    &[pid],
                    &[make_uploaded_record(pid, pid, key, key, None, None)],
                    Some(album),
                    &[post],
                )
                .unwrap();
        };
        insert("100", "Selected album", "selected_old", "dk_selected_old");
        insert(
            "100",
            "Selected album",
            "selected_caption",
            "dk_selected_cap",
        );
        insert(
            "101",
            "Selected album",
            "same_album_other_uid",
            "dk_sibling",
        );
        insert("200", "Other album", "other_old", "dk_other_old");
        insert("200", "Other album", "other_caption", "dk_other_cap");
        insert("100", "Selected album", "selected_shared", "dk_shared");
        insert("200", "Other album", "other_shared", "dk_shared");
        let pending =
            format!("{DISPLACED_TRASH_PENDING_PREFIX}Replaced by higher-quality duplicate");
        assert_eq!(
            db.photos
                .mark_replaced_batch(
                    &[
                        ("100", "selected_old"),
                        ("200", "other_old"),
                        ("100", "selected_shared"),
                        ("200", "other_shared"),
                    ],
                    &pending,
                )
                .unwrap(),
            4
        );

        let backend = Arc::new(MockMobileBackend::default());
        let run = |settings: &w2g_core::config::Settings| {
            crate::support::bind_test_destinations(settings, &db);
            let stats = run_sync_with_deps(
                settings,
                SyncDeps {
                    db: Arc::clone(&db),
                    weibo: Arc::new(MockWeibo::default()),
                    gp_client: MockMobileBackend::client(Arc::clone(&backend)),
                    media: Arc::new(MockMedia::default()),
                    face_filter: Some(Arc::new(MockFaceAnalyzer::default())),
                    shutdown: Arc::new(GracefulShutdown::new()),
                    report_interval_secs: None,
                    batch_progress: None,
                    activity: None,
                },
                None,
                false,
            )
            .unwrap();
            assert_eq!(stats.uploaded, 0);
        };

        run(&settings);
        assert_eq!(
            backend.trashed_keys.lock().unwrap().as_slice(),
            &["dk_selected_old"]
        );
        assert_eq!(
            db.photos.pending_displaced_trash_targets().unwrap().len(),
            3
        );
        assert_eq!(
            backend.captioned_items.lock().unwrap().as_slice(),
            &[("dk_selected_cap".to_owned(), "Synthetic caption".to_owned())]
        );
        assert_eq!(
            backend.favorited_keys.lock().unwrap().as_slice(),
            &[("dk_selected_cap".to_owned(), true)]
        );

        settings.scoped = false;
        settings.albums = vec![
            (
                "Selected album".to_owned(),
                vec!["100".to_owned(), "101".to_owned()],
            ),
            ("Other album".to_owned(), vec!["200".to_owned()]),
        ];
        run(&settings);
        let trashed = backend.trashed_keys.lock().unwrap();
        let keys: HashSet<&str> = trashed.iter().map(String::as_str).collect();
        assert_eq!(
            keys,
            HashSet::from(["dk_selected_old", "dk_other_old", "dk_shared"])
        );
        assert_eq!(
            db.photos.pending_displaced_trash_targets().unwrap(),
            Vec::<(String, String, String)>::new()
        );
        let captioned = backend.captioned_items.lock().unwrap();
        let keys: HashSet<&str> = captioned.iter().map(|(key, _)| key.as_str()).collect();
        assert_eq!(
            keys,
            HashSet::from(["dk_selected_cap", "dk_sibling", "dk_other_cap"])
        );
    }

    #[test]
    fn startup_scope_requires_actual_album_ownership_and_checks_media_aliases() {
        let dir = TempDir::new().unwrap();
        let (_, db) = temp_settings_and_db(dir.path(), vec![]);
        for (uid, album, pid, media, key) in [
            (
                "100",
                "Selected album",
                "plain",
                "mk_plain",
                Some("dk_plain"),
            ),
            (
                "100",
                "Selected album",
                "shared",
                "mk_shared",
                Some("dk_shared"),
            ),
            ("200", "Other album", "alias", "mk_shared", None),
        ] {
            let mut photo = make_uploaded_record(pid, pid, media, "", None, None);
            photo.dedup_key = key.map(str::to_owned);
            db.photos
                .record_batch_sync(
                    uid,
                    1,
                    &[pid],
                    &[photo],
                    Some(album),
                    &[PostRecord::new(pid)],
                )
                .unwrap();
        }
        let keys = HashSet::from(["dk_plain", "dk_shared", "unknown"]);
        assert_eq!(
            db.photos
                .dedup_keys_owned_by_scope(&keys, &HashMap::from([("100", "Selected album")]))
                .unwrap(),
            HashSet::from(["dk_plain".to_owned()])
        );
        assert_eq!(
            db.photos
                .dedup_keys_owned_by_scope(&keys, &HashMap::from([("100", "Wrong album")]))
                .unwrap(),
            HashSet::new()
        );
    }

    #[test]
    fn commit_checks_selected_owners_before_mutated_upload_retirement_and_metadata() {
        let dir = TempDir::new().unwrap();
        let (_, db) = temp_settings_and_db(dir.path(), vec![]);
        let album = "Shared";
        let index = AlbumHashIndex::with_defaults(album);
        for (uid, pid, media, key, hash) in [
            ("100", "solo", "solo-media", "solo-key", 1),
            ("100", "alias-old", "alias-media", "alias-key", 2),
            ("200", "alias-peer", "alias-media", "peer-alias-key", 3),
            (
                "200",
                "identical-peer",
                "winning-media",
                "peer-winner-key",
                4,
            ),
            ("200", "peer", "peer-media", "peer-key", 5),
        ] {
            let record = make_uploaded_record(pid, pid, media, key, Some(hash), None);
            db.photos
                .record_batch_sync(uid, 1, &[pid], &[record], Some(album), &[])
                .unwrap();
            index.register(pid, hash, Some(uid));
        }

        db.albums.set_album_id(album, "bound-id").unwrap();
        let backend = Arc::new(MockMobileBackend::default());
        *backend.fixed_media_key.lock().unwrap() = Some("winning-media".to_owned());
        let gp = MockMobileBackend::client(Arc::clone(&backend));
        let _guard = gp.begin_album_bindings().unwrap();
        gp.ensure_album_destination(album, None, "bound-id", None)
            .unwrap();
        let selected = ["100".to_owned()];
        let mut committer = make_committer(&gp, &db, Some(&index), None);
        committer.selected_album_uids = Some(&selected);
        // Simulate the batch arriving at commit with stale displacement candidates.
        let mut winner = make_matched_result(
            "new",
            "winner",
            "winner.jpg",
            make_patterned_jpeg(64, 64, 8),
            None,
            95.0,
        );
        winner.displaced = [
            ("100", "solo", "solo-media", "solo-key"),
            ("100", "alias-old", "alias-media", "alias-key"),
            ("200", "identical-peer", "winning-media", "peer-winner-key"),
            ("200", "peer", "peer-media", "peer-key"),
        ]
        .map(|(uid, pid, media, key)| DisplacedPhoto {
            uid: uid.to_owned(),
            pid: pid.to_owned(),
            media_key: media.to_owned(),
            dedup_key: key.to_owned(),
        })
        .into();
        let mut post = PostRecord::new("new");
        post.content = Some("Synthetic winner caption".to_owned());
        let (uploaded, _) = commit_batch(
            &committer,
            &CommitBatchInput {
                uid: "100",
                album_name: album,
                batch_num: 2,
                seen_posts: &["new".to_owned()],
                results: &[winner],
                post_records: &[post],
                threads: 1,
                force_upload: true,
                staged: None,
                favorite_min_score: Some(1.0),
            },
            &mut SyncStats::default(),
            &mut [],
        )
        .unwrap();
        assert_eq!(uploaded, 1);
        // A foreign identical winner is not a reason to upload a second, mutated copy.
        assert_eq!(backend.committed_items.lock().unwrap().len(), 1);
        assert_eq!(
            backend.trashed_keys.lock().unwrap().as_slice(),
            &["solo-key"]
        );
        assert!(backend.captioned_items.lock().unwrap().is_empty());
        assert!(backend.favorited_keys.lock().unwrap().is_empty());
        let new = db.query_photo_detail("100", "winner").unwrap().unwrap();
        assert_eq!(new.item.status, "uploaded");
        assert_eq!(new.media_key.as_deref(), Some("winning-media"));
        for (pid, hash) in [("alias-peer", 3), ("identical-peer", 4), ("peer", 5)] {
            assert_eq!(
                db.query_photo_detail("200", pid)
                    .unwrap()
                    .unwrap()
                    .item
                    .status,
                "uploaded"
            );
            assert_eq!(index.get_hash(pid, Some("200")), Some(hash));
        }
        assert_eq!(index.get_hash("solo", Some("100")), None);
        assert_eq!(
            db.photos.pending_displaced_trash_targets().unwrap(),
            vec![(
                "100".to_owned(),
                "alias-old".to_owned(),
                "alias-key".to_owned()
            )]
        );
    }

    #[test]
    fn live_retirement_keeps_other_album_alias_pending_but_trashes_the_unshared_item() {
        let dir = TempDir::new().unwrap();
        let (_, db) = temp_settings_and_db(dir.path(), vec![]);
        for (uid, album, pid, media, key) in [
            ("100", "Selected", "old", "shared-media", "selected-key"),
            ("200", "Outside", "alias", "shared-media", "outside-key"),
            ("100", "Selected", "solo", "solo-media", "solo-key"),
        ] {
            let photo = make_uploaded_record(pid, pid, media, key, None, None);
            db.photos
                .record_batch_sync(
                    uid,
                    1,
                    &[pid],
                    &[photo],
                    Some(album),
                    &[PostRecord::new(pid)],
                )
                .unwrap();
        }
        let pending = format!("{DISPLACED_TRASH_PENDING_PREFIX}Outside replacement");
        db.photos
            .mark_replaced_batch(&[("200", "alias")], &pending)
            .unwrap();
        let backend = Arc::new(MockMobileBackend::default());
        let gp = MockMobileBackend::client(Arc::clone(&backend));
        let _guard = gp.begin_album_bindings().unwrap();
        gp.ensure_album_destination("Selected", None, "selected-id", None)
            .unwrap();
        let displaced = [
            ("old", "selected-key", "shared-media"),
            ("solo", "solo-key", "solo-media"),
        ]
        .map(|(pid, key, media)| DisplacedPhoto {
            uid: "100".to_owned(),
            pid: pid.to_owned(),
            dedup_key: key.to_owned(),
            media_key: media.to_owned(),
        });

        retire_displaced_items(&gp, &db, &displaced, "Selected", None, None, None, true).unwrap();
        assert_eq!(
            backend.trashed_keys.lock().unwrap().as_slice(),
            &["solo-key"]
        );
        let pending: HashSet<_> = db
            .photos
            .pending_displaced_trash_targets()
            .unwrap()
            .into_iter()
            .map(|(_, _, key)| key)
            .collect();
        assert_eq!(
            pending,
            HashSet::from(["selected-key".to_owned(), "outside-key".to_owned()])
        );
    }

    #[test]
    fn displaced_trash_keeps_uploaded_dedup_and_media_aliases() {
        for key in [Some("dk_shared"), Some("other-dedup"), None] {
            assert_uploaded_alias_prevents_trash(key);
        }
    }

    fn assert_uploaded_alias_prevents_trash(active_key: Option<&str>) {
        let dir = TempDir::new().unwrap();
        let (_settings, db) = temp_settings_and_db(
            dir.path(),
            vec![("Alb".to_owned(), vec!["100".to_owned(), "200".to_owned()])],
        );

        let old_rec =
            make_uploaded_record("old_p", "old_post", "MK_SHARED", "dk_shared", None, None);
        db.photos
            .record_batch_sync(
                "200",
                1,
                &["old_post".to_owned()],
                &[old_rec],
                Some("Alb"),
                &[PostRecord::new("old_post")],
            )
            .unwrap();
        let mut active_rec =
            make_uploaded_record("active_p", "active_post", "MK_SHARED", "", None, None);
        active_rec.dedup_key = active_key.map(str::to_owned);
        db.photos
            .record_batch_sync(
                "100",
                1,
                &["active_post".to_owned()],
                &[active_rec],
                Some("Alb"),
                &[PostRecord::new("active_post")],
            )
            .unwrap();

        let pending_note =
            format!("{DISPLACED_TRASH_PENDING_PREFIX}Replaced by higher-quality duplicate in Alb");
        assert_eq!(
            db.photos
                .mark_replaced_batch(&[("200", "old_p")], &pending_note)
                .unwrap(),
            1
        );

        let backend = Arc::new(MockMobileBackend::default());
        let gp = MockMobileBackend::client(Arc::clone(&backend));
        let trashed = trash_displaced_targets(
            &gp,
            &db,
            &[TrashTarget {
                uid: "200".to_owned(),
                pid: "old_p".to_owned(),
                dedup_key: "dk_shared".to_owned(),
            }],
            "displaced in Alb",
            "Displaced in Alb",
            None,
        )
        .unwrap();

        assert_eq!(trashed, 0);
        assert_eq!(*backend.trashed_keys.lock().unwrap(), Vec::<String>::new());
        assert_eq!(
            db.photos.pending_displaced_trash_targets().unwrap(),
            Vec::<(String, String, String)>::new()
        );
        let old_detail = db.query_photo_detail("200", "old_p").unwrap().unwrap().item;
        assert_eq!(old_detail.status, "duplicate");
        assert_eq!(
            old_detail.last_error.as_deref(),
            Some("Replaced by higher-quality duplicate in Alb")
        );
    }

    struct SequencedCommitBackend {
        inner: Arc<MockMobileBackend>,
        seq: Arc<std::sync::atomic::AtomicUsize>,
        state: std::sync::Mutex<(usize, usize)>,
        cv: std::sync::Condvar,
    }

    impl w2g_gphotos::rpc::client::RpcBackend for SequencedCommitBackend {
        fn find_remote_media_by_hash(
            &self,
            sha1_hash: &[u8],
        ) -> Result<Option<String>, w2g_gphotos::error::RpcError> {
            self.inner.find_remote_media_by_hash(sha1_hash)
        }

        fn upload_file(
            &self,
            data: &[u8],
            sha_hash_b64: &str,
            file_size: usize,
        ) -> Result<w2g_gphotos::rpc::protocol::ScottyTicket, w2g_gphotos::error::RpcError>
        {
            if self.seq.load(Ordering::SeqCst) >= 1 {
                let mut guard = self.state.lock().unwrap();
                guard.0 += 1;
                guard.1 = guard.1.max(guard.0);
                self.cv.notify_all();
                let (mut guard, _) = self
                    .cv
                    .wait_timeout_while(guard, Duration::from_secs(2), |s| s.1 < 3)
                    .unwrap();
                guard.0 -= 1;
            }
            self.inner.upload_file(data, sha_hash_b64, file_size)
        }

        fn commit_upload(
            &self,
            item: &w2g_gphotos::rpc::protocol::CommitItem,
            quality: w2g_gphotos::rpc::protocol::UploadQuality,
        ) -> Result<String, w2g_gphotos::error::RpcError> {
            self.inner.commit_upload(item, quality)
        }

        fn commit_uploads(
            &self,
            items: &[w2g_gphotos::rpc::protocol::CommitItem],
            _quality: w2g_gphotos::rpc::protocol::UploadQuality,
        ) -> Result<Vec<Option<String>>, w2g_gphotos::error::RpcError> {
            let call = self.seq.fetch_add(1, Ordering::SeqCst);
            if call == 0 {
                Ok(items.iter().map(|_| Some("SHARED_MK".to_owned())).collect())
            } else {
                Ok(items
                    .iter()
                    .enumerate()
                    .map(|(i, _)| Some(format!("FRESH_MK_{i}")))
                    .collect())
            }
        }

        fn create_album(
            &self,
            album_name: &str,
            media_keys: &[String],
        ) -> Result<String, w2g_gphotos::error::RpcError> {
            self.inner.create_album(album_name, media_keys)
        }

        fn add_media_to_album(
            &self,
            album_media_key: &str,
            media_keys: &[String],
        ) -> Result<(), w2g_gphotos::error::RpcError> {
            self.inner.add_media_to_album(album_media_key, media_keys)
        }

        fn get_library_state(
            &self,
            sync_token: &str,
        ) -> Result<w2g_gphotos::rpc::protocol::LibraryPage, w2g_gphotos::error::RpcError> {
            self.inner.get_library_state(sync_token)
        }

        fn get_library_page_init(
            &self,
            resume_token: &str,
        ) -> Result<w2g_gphotos::rpc::protocol::LibraryPage, w2g_gphotos::error::RpcError> {
            self.inner.get_library_page_init(resume_token)
        }

        fn set_item_caption(
            &self,
            dedup_key: &str,
            caption: &str,
        ) -> Result<(), w2g_gphotos::error::RpcError> {
            self.inner.set_item_caption(dedup_key, caption)
        }

        fn set_favorite(
            &self,
            dedup_key: &str,
            is_favorite: bool,
        ) -> Result<(), w2g_gphotos::error::RpcError> {
            self.inner.set_favorite(dedup_key, is_favorite)
        }

        fn set_favorites(
            &self,
            dedup_keys: &[String],
            is_favorite: bool,
        ) -> Result<(), w2g_gphotos::error::RpcError> {
            self.inner.set_favorites(dedup_keys, is_favorite)
        }

        fn move_remote_media_to_trash(
            &self,
            dedup_keys: &[String],
        ) -> Result<(), w2g_gphotos::error::RpcError> {
            self.inner.move_remote_media_to_trash(dedup_keys)
        }
    }

    #[test]
    fn replace_identical_items_uses_configured_threads_for_reupload() {
        use std::sync::atomic::AtomicUsize;
        use std::sync::{Condvar, Mutex};

        let dir = TempDir::new().unwrap();
        let (_settings, db) = temp_settings_and_db(
            dir.path(),
            vec![("Alb".to_owned(), vec!["100".to_owned(), "200".to_owned()])],
        );
        db.albums.set_album_id("Alb", "alb_existing").unwrap();

        let mut old_recs = Vec::new();
        let mut old_posts = Vec::new();
        for i in 0..3 {
            let pid = format!("old_p_{i}");
            let post_id = format!("old_post_{i}");
            old_recs.push(make_uploaded_record(
                &pid,
                &post_id,
                "SHARED_MK",
                &format!("DK_OLD_{i}"),
                None,
                None,
            ));
            old_posts.push(PostRecord::new(&post_id));
        }
        let old_post_ids: Vec<String> = (0..3).map(|i| format!("old_post_{i}")).collect();
        db.photos
            .record_batch_sync("200", 1, &old_post_ids, &old_recs, Some("Alb"), &old_posts)
            .unwrap();

        let inner = Arc::new(MockMobileBackend::default());
        let upload_seq = Arc::new(AtomicUsize::new(0));

        let backend = Arc::new(SequencedCommitBackend {
            inner: Arc::clone(&inner),
            seq: upload_seq,
            state: Mutex::new((0, 0)),
            cv: Condvar::new(),
        });
        let gp = Arc::new(
            w2g_gphotos::rpc::client::GPhotosClient::with_backend(
                "auth=mock",
                Arc::<SequencedCommitBackend>::clone(&backend),
            )
            .with_retry_sleeps(false),
        );

        let mut results = Vec::new();
        let mut seen_posts = Vec::new();
        let mut post_records = Vec::new();
        for i in 0_u8..3 {
            let img = make_patterned_jpeg(160, 200, i + 1);
            let post_id = format!("post_win_{i}");
            let mut c = make_matched_result(
                &post_id,
                &format!("win_p_{i}"),
                &format!("u100-p{post_id}-i01.jpg"),
                img,
                None,
                50.0,
            );
            c.displaced = vec![DisplacedPhoto {
                uid: "200".to_owned(),
                pid: format!("old_p_{i}"),
                dedup_key: format!("DK_OLD_{i}"),
                media_key: "SHARED_MK".to_owned(),
            }];
            results.push(c);
            seen_posts.push(post_id.clone());
            post_records.push(PostRecord::new(&post_id));
        }

        let mut stats = SyncStats::default();
        let committer = make_committer(&gp, &db, None, None);
        let (uploaded, _) = commit_batch(
            &committer,
            &CommitBatchInput {
                uid: "100",
                album_name: "Alb",
                batch_num: 1,
                seen_posts: &seen_posts,
                results: &results,
                post_records: &post_records,
                threads: 4,
                force_upload: true,
                staged: None,
                favorite_min_score: None,
            },
            &mut stats,
            &mut [],
        )
        .unwrap();

        assert_eq!(uploaded, 3);
        let max_reupload_concurrency = backend.state.lock().unwrap().1;
        assert!(
            max_reupload_concurrency >= 3,
            "expected re-upload to run with >= 3 threads, got {max_reupload_concurrency}"
        );
    }
}
