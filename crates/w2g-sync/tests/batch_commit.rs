//! Offline tests for batch commits, caption deferral/re-upload, live run progress, and commit failures.

#[cfg(test)]
mod support;

#[cfg(test)]
mod tests {
    use std::collections::{HashMap, HashSet};
    use std::sync::Arc;
    use std::sync::atomic::Ordering;
    use std::time::{Duration, Instant};

    use tempfile::TempDir;
    use w2g_core::datetime::{ArchiveTimestamp, parse_offset_datetime};
    use w2g_core::shutdown::GracefulShutdown;
    use w2g_db::records::PostRecord;
    use w2g_sync::commit::batch::{
        CommitAlbumBatchInput, CommitBatchInput, commit_album_batch, commit_batch,
    };
    use w2g_sync::discovery::feed::FeedDiscoveryConfig;
    use w2g_sync::models::{
        AlbumFilters, AlbumProfileFilters, Candidate, CandidateResult, DisplacedPhoto,
        ScreenOutcome, SyncStats,
    };
    use w2g_sync::post_batch::PostBatchWorker;
    use w2g_sync::progress::counters::{BatchProgress, RunActivity};
    use w2g_sync::scheduler::abort::RunAbort;
    use w2g_sync::scheduler::commit_group::commit_prepared_batch;
    use w2g_sync::scheduler::state::{
        AlbumRunState, PreparedBatch, SyncRunContext, SyncRunContextInit,
    };
    use w2g_sync::sync_run::{SyncDeps, run_sync_with_deps};
    use w2g_weibo::models::{ImageWallItem, Post};

    use crate::support::{
        MockFaceAnalyzer, MockMedia, MockMobileBackend, MockWeibo, make_committer,
        make_matched_result, make_patterned_jpeg, make_uploaded_record, temp_settings_and_db,
    };

    #[test]
    fn mock_upload_preserves_fractional_and_leap_second_epoch_base() {
        let dir = TempDir::new().unwrap();
        let (_settings, db) =
            temp_settings_and_db(dir.path(), vec![("Alb".to_owned(), vec!["100".to_owned()])]);
        let backend = Arc::new(MockMobileBackend::default());
        let gp = MockMobileBackend::client(Arc::clone(&backend));
        let results = [
            ("fraction", "1969-12-31T23:59:59.1234Z", 1),
            ("leap", "2016-12-31T23:59:60.123Z", 2),
        ]
        .map(|(pid, stamp, seed)| {
            let mut res = make_matched_result(
                "synth_post",
                pid,
                &format!("{pid}.jpg"),
                make_patterned_jpeg(160, 200, seed),
                None,
                90.0,
            );
            res.cand = res
                .cand
                .with_created_at(Some(parse_offset_datetime(stamp).unwrap()));
            res
        });
        let mut stats = SyncStats::default();
        let committer = make_committer(&gp, &db, None, None);
        let (uploaded, _) = commit_batch(
            &committer,
            &CommitBatchInput {
                uid: "100",
                album_name: "Alb",
                batch_num: 1,
                seen_posts: &["synth_post".to_owned()],
                results: &results,
                post_records: &[PostRecord::new("synth_post")],
                threads: 1,
                force_upload: true,
                staged: None,
                favorite_min_score: None,
            },
            &mut stats,
            &mut [],
        )
        .unwrap();
        assert_eq!(uploaded, 2);
        let mut observed = backend.committed_timestamps.lock().unwrap().clone();
        observed.sort();
        assert_eq!(
            observed,
            [
                ("fraction.jpg".to_owned(), Some(-1)),
                ("leap.jpg".to_owned(), Some(1_483_228_799)),
            ]
        );
    }

    #[test]
    fn commit_batch_force_upload_false_defers_caption_and_reupload_keeps_caption() {
        let dir = TempDir::new().unwrap();
        let (_settings, db) =
            temp_settings_and_db(dir.path(), vec![("Alb".to_owned(), vec!["100".to_owned()])]);

        let backend = Arc::new(MockMobileBackend::default());
        let gp = MockMobileBackend::client(Arc::clone(&backend));
        let worker = PostBatchWorker::start(Arc::clone(&gp), Arc::clone(&db), None);

        let img = make_patterned_jpeg(160, 200, 1);
        let c_res = make_matched_result(
            "post_dup",
            "dup_p",
            "u100-ppost_dup-i01.jpg",
            img.clone(),
            Some("Deferred remote-dedup caption".to_owned()),
            40.0,
        );

        let mut post_rec = PostRecord::new("post_dup");
        post_rec.content = Some("Deferred remote-dedup caption".to_owned());
        let mut stats = SyncStats::default();
        let committer = make_committer(&gp, &db, None, Some(&worker));
        let (uploaded, _) = commit_batch(
            &committer,
            &CommitBatchInput {
                uid: "100",
                album_name: "Alb",
                batch_num: 1,
                seen_posts: &["post_dup".to_owned()],
                results: &[c_res],
                post_records: &[post_rec],
                threads: 2,
                force_upload: false,
                staged: None,
                favorite_min_score: Some(75.0),
            },
            &mut stats,
            &mut [],
        )
        .unwrap();
        assert_eq!(uploaded, 1);
        worker.close(Duration::from_secs(5));
        assert!(worker.auth_error().is_none());
        assert_eq!(
            backend.committed_items.lock().unwrap().as_slice(),
            &[(
                "u100-ppost_dup-i01.jpg".to_owned(),
                Some("Deferred remote-dedup caption".to_owned()),
            )]
        );
        assert_eq!(backend.captioned_items.lock().unwrap().len(), 1);

        let mut displaced_post = PostRecord::new("old_post");
        displaced_post.bid = Some("OLD".to_owned());
        let displaced_rec =
            make_uploaded_record("old_p", "old_post", "SHARED_MK", "DK_OLD", None, None);
        db.photos
            .record_batch_sync(
                "200",
                1,
                &["old_post".to_owned()],
                &[displaced_rec],
                Some("Alb"),
                &[displaced_post],
            )
            .unwrap();

        let id_backend = Arc::new(MockMobileBackend::default());
        *id_backend.fixed_media_key.lock().unwrap() = Some("SHARED_MK".to_owned());
        let id_gp = MockMobileBackend::client(Arc::clone(&id_backend));

        let mut c_win = make_matched_result(
            "post_win",
            "win_p",
            "u100-ppost_win-i01.jpg",
            img,
            Some("Winner caption".to_owned()),
            92.0,
        );
        c_win.displaced = vec![DisplacedPhoto {
            uid: "200".to_owned(),
            pid: "old_p".to_owned(),
            dedup_key: "DK_OLD".to_owned(),
            media_key: "SHARED_MK".to_owned(),
        }];

        let id_committer = make_committer(&id_gp, &db, None, None);
        let (uploaded2, _) = commit_batch(
            &id_committer,
            &CommitBatchInput {
                uid: "100",
                album_name: "Alb",
                batch_num: 2,
                seen_posts: &["post_win".to_owned()],
                results: &[c_win],
                post_records: &[PostRecord::new("post_win")],
                threads: 2,
                force_upload: true,
                staged: None,
                favorite_min_score: None,
            },
            &mut stats,
            &mut [],
        )
        .unwrap();
        assert_eq!(uploaded2, 1);
        let committed_items = id_backend.committed_items.lock().unwrap();
        assert_eq!(committed_items.len(), 2);
        assert_eq!(
            committed_items[1],
            (
                "u100-ppost_win-i01.jpg".to_owned(),
                Some("Winner caption".to_owned()),
            )
        );
    }

    #[test]
    fn attach_failure_persists_committed_keys_and_next_run_attaches_without_reupload() {
        let dir = TempDir::new().unwrap();
        let (_settings, db) =
            temp_settings_and_db(dir.path(), vec![("Alb".to_owned(), vec!["100".to_owned()])]);
        // An existing album makes attach use add_media_to_album (the mock's failure point).
        db.albums.set_album_id("Alb", "alb-existing").unwrap();

        let backend = Arc::new(MockMobileBackend::default());
        backend.fail_album_attach.store(true, Ordering::SeqCst);
        let gp = MockMobileBackend::client(Arc::clone(&backend));
        let committer = make_committer(&gp, &db, None, None);
        let img = make_patterned_jpeg(160, 160, 5);
        let result = make_matched_result(
            "post_attach",
            "pid_attach",
            "u100-ppost_attach-i01.jpg",
            img,
            None,
            50.0,
        );

        let commit = |batch_num| {
            commit_batch(
                &committer,
                &CommitBatchInput {
                    uid: "100",
                    album_name: "Alb",
                    batch_num,
                    seen_posts: &["post_attach".to_owned()],
                    results: std::slice::from_ref(&result),
                    post_records: &[PostRecord::new("post_attach")],
                    threads: 1,
                    force_upload: true,
                    staged: None,
                    favorite_min_score: None,
                },
                &mut SyncStats::default(),
                &mut [],
            )
        };
        let retryable = || {
            db.read_view()
                .pending_retry_uids(3)
                .unwrap()
                .contains("100")
        };
        let err = commit(1).unwrap_err();
        assert!(!err.is_google_auth_expired());
        assert!(backend.attach_call_count.load(Ordering::SeqCst) > 1);
        assert_eq!(backend.committed_items.lock().unwrap().len(), 1);

        let pending = db.query_photo_detail("100", "pid_attach").unwrap().unwrap();
        assert_eq!(pending.item.status, "pending");
        assert_eq!(pending.item.attempts, 1);
        assert!(retryable());
        assert_eq!(pending.item.last_error.as_deref(), Some("attach-pending"));
        assert!(
            pending
                .media_key
                .as_deref()
                .is_some_and(|key| !key.is_empty())
        );

        // A transient CDN error on a later retry must not erase the remote commit.
        db.photos
            .record_photo_failure(&w2g_db::PhotoFailureParams {
                uid: "100",
                pid: "pid_attach",
                post_id: "post_attach",
                error: "network timeout",
                pic_idx: 1,
                total_pics: 1,
                ext: ".jpg",
                taken_at: None,
                taken_ts: None,
                live_video_url: None,
            })
            .unwrap();
        let failed = db.query_photo_detail("100", "pid_attach").unwrap().unwrap();
        assert_eq!(failed.item.last_error.as_deref(), Some("network timeout"));
        assert_eq!(failed.media_key, pending.media_key);

        // Retry by key even after a different diagnostic, once per run up to the watch cap.
        assert_eq!(failed.item.attempts, 2);
        for attempt in 3..=4 {
            assert!(!commit(attempt).unwrap_err().is_google_auth_expired());
            let retry = db.query_photo_detail("100", "pid_attach").unwrap().unwrap();
            assert_eq!(retry.item.attempts, attempt as i64);
            assert_eq!(retry.media_key, pending.media_key);
            assert_eq!(retry.dedup_key, pending.dedup_key);
            assert_eq!(retryable(), attempt <= 3);
        }

        // A regular sync can still complete the attach.
        backend.fail_album_attach.store(false, Ordering::SeqCst);
        let (uploaded, _) = commit(5).unwrap();
        assert_eq!(uploaded, 1);
        assert_eq!(
            backend.committed_items.lock().unwrap().len(),
            1,
            "a failed album attach must never cause a duplicate library commit"
        );
        let added = backend.added_to_album.lock().unwrap();
        assert_eq!(added.len(), 1);
        assert_eq!(added[0].1.len(), 1);
        assert_eq!(Some(&added[0].1[0]), pending.media_key.as_ref());

        let done = db.query_photo_detail("100", "pid_attach").unwrap().unwrap();
        assert_eq!(done.item.status, "uploaded");
        assert!(done.item.last_error.is_none());
    }

    #[test]
    fn identical_reupload_attach_auth_failure_persists_pending_keys() {
        use w2g_core::models::PhotoStatus;

        let dir = TempDir::new().unwrap();
        let (_settings, db) = temp_settings_and_db(
            dir.path(),
            vec![("Alb".to_owned(), vec!["100".to_owned(), "200".to_owned()])],
        );
        db.albums.set_album_id("Alb", "alb-existing").unwrap();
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
        // Initial attach is add_media call 1; the mutated re-upload attach (call 2) expires.
        backend
            .auth_expire_on_attach_from_call
            .store(2, Ordering::SeqCst);
        let gp = MockMobileBackend::client(Arc::clone(&backend));

        let img = make_patterned_jpeg(160, 200, 1);
        let mut winner = make_matched_result(
            "post_win",
            "win_p",
            "u100-ppost_win-i01.jpg",
            img,
            Some("Winner caption".to_owned()),
            92.0,
        );
        winner.displaced = vec![DisplacedPhoto {
            uid: "200".to_owned(),
            pid: "old_p".to_owned(),
            dedup_key: "DK_OLD".to_owned(),
            media_key: "SHARED_MK".to_owned(),
        }];

        let committer = make_committer(&gp, &db, None, None);
        let mut stats = SyncStats::default();
        let err = commit_batch(
            &committer,
            &CommitBatchInput {
                uid: "100",
                album_name: "Alb",
                batch_num: 1,
                seen_posts: &["post_win".to_owned()],
                results: &[winner],
                post_records: &[PostRecord::new("post_win")],
                threads: 1,
                force_upload: true,
                staged: None,
                favorite_min_score: None,
            },
            &mut stats,
            &mut [],
        )
        .unwrap_err();
        assert!(
            err.is_google_auth_expired(),
            "expected auth error, got {err}"
        );

        // The auth failure must not discard the winner record: it is persisted as pending
        // with the committed key so the next run attaches instead of re-uploading blindly.
        let pending = db
            .query_photo_detail("100", "win_p")
            .unwrap()
            .expect("winner record must be persisted despite the auth error");
        assert_eq!(pending.item.status, "pending");
        assert_eq!(pending.item.last_error.as_deref(), Some("attach-pending"));
        assert_eq!(pending.media_key.as_deref(), Some("SHARED_MK"));
        assert_eq!(pending.item.attempts, 0);
        assert_eq!(pending.item.status, PhotoStatus::Pending.as_str());
    }

    #[test]
    fn ambiguous_staged_ticket_cannot_create_a_checkpoint_or_commit_a_photo() {
        use w2g_gphotos::rpc::client::StagedUpload;
        use w2g_gphotos::rpc::protocol::{CommitItem, ScottyTicket};
        use w2g_gphotos::uploader::StagedBatch;
        use w2g_sync::error::SyncError;

        let dir = TempDir::new().unwrap();
        let (_, db) = temp_settings_and_db(
            dir.path(),
            vec![("Album".to_owned(), vec!["100".to_owned()])],
        );
        let backend = Arc::new(MockMobileBackend::default());
        let gp = MockMobileBackend::client(Arc::clone(&backend));
        let committer = make_committer(&gp, &db, None, None);
        let mut photo =
            make_matched_result("post", "candidate", "candidate.jpg", vec![1], None, 80.0);
        let hash = vec![1; 20];
        photo.sha1 = Some(hash.clone());
        let ticket = CommitItem {
            ticket: ScottyTicket::default(),
            file_name: "candidate.jpg".to_owned(),
            sha1_hash: hash,
            upload_timestamp: None,
            caption: None,
        };
        for ambiguous in [
            StagedUpload {
                staged_commits: vec![ticket.clone(), ticket.clone()],
                ..Default::default()
            },
            StagedUpload {
                staged_commits: vec![ticket.clone()],
                uploaded_items: HashMap::from([(
                    "candidate.jpg".to_owned(),
                    "existing-key".to_owned(),
                )]),
                ..Default::default()
            },
            StagedUpload {
                staged_commits: vec![CommitItem {
                    sha1_hash: vec![2; 20],
                    ..ticket
                }],
                ..Default::default()
            },
        ] {
            let staged = StagedBatch {
                staged: ambiguous,
                started_at: Instant::now(),
            };
            let err = commit_batch(
                &committer,
                &CommitBatchInput {
                    uid: "100",
                    album_name: "Album",
                    batch_num: 1,
                    seen_posts: &["post".to_owned()],
                    results: std::slice::from_ref(&photo),
                    post_records: &[PostRecord::new("post")],
                    threads: 1,
                    force_upload: true,
                    staged: Some(&staged),
                    favorite_min_score: None,
                },
                &mut SyncStats::default(),
                &mut [],
            )
            .unwrap_err();
            assert!(
                matches!(err, SyncError::InvalidInput(ref message) if message.contains("candidate.jpg")),
                "{err}"
            );
            assert!(db.query_photo_detail("100", "candidate").unwrap().is_none());
            assert!(backend.committed_items.lock().unwrap().is_empty());
            assert!(backend.added_to_album.lock().unwrap().is_empty());
        }
    }

    #[test]
    fn partial_attach_recovery_uses_only_the_fresh_staged_ticket() {
        use w2g_core::models::PhotoStatus;
        use w2g_db::records::PhotoRecord;
        use w2g_gphotos::rpc::client::StagedUpload;
        use w2g_gphotos::rpc::protocol::{CommitItem, ScottyTicket};
        use w2g_gphotos::uploader::StagedBatch;

        let dir = TempDir::new().unwrap();
        let (_settings, db) =
            temp_settings_and_db(dir.path(), vec![("Alb".to_owned(), vec!["100".to_owned()])]);

        // Only pid_a was library-committed by an earlier run whose attach failed.
        let mut rec_a = PhotoRecord::new("pid_a", "post_a", PhotoStatus::Pending);
        rec_a.filename = Some("u100-ppost_a-i01.jpg".to_owned());
        rec_a.media_key = Some("mk-a".to_owned());
        rec_a.dedup_key = Some("dk-a".to_owned());
        rec_a.last_error = Some("attach-pending".to_owned());
        db.photos
            .record_batch_sync(
                "100",
                1,
                &["post_a".to_owned()],
                &[rec_a],
                Some("Alb"),
                &[PostRecord::new("post_a")],
            )
            .unwrap();

        let backend = Arc::new(MockMobileBackend::default());
        backend.fail_hash_lookup.store(true, Ordering::SeqCst);
        backend
            .upload_results
            .lock()
            .unwrap()
            .push(Err(RpcError::Other(
                "a valid ticket must not be staged again".to_owned(),
            )));
        let gp = MockMobileBackend::client(Arc::clone(&backend));

        let mut ra = make_matched_result(
            "post_a",
            "pid_a",
            "u100-ppost_a-i01.jpg",
            make_patterned_jpeg(160, 160, 21),
            None,
            50.0,
        );
        ra.sha1 = Some(b"hash-a".to_vec());
        let mut rb = make_matched_result(
            "post_b",
            "pid_b",
            "u100-ppost_b-i01.jpg",
            make_patterned_jpeg(160, 160, 22),
            None,
            50.0,
        );
        rb.sha1 = Some(b"hash-b".to_vec());

        // Pre-staged tickets for both items would re-commit pid_a if they were used.
        let staged = StagedBatch {
            staged: StagedUpload {
                uploaded_items: HashMap::new(),
                staged_commits: vec![
                    CommitItem {
                        ticket: ScottyTicket::default(),
                        file_name: "u100-ppost_a-i01.jpg".to_owned(),
                        sha1_hash: b"hash-a".to_vec(),
                        upload_timestamp: None,
                        caption: None,
                    },
                    CommitItem {
                        ticket: ScottyTicket::default(),
                        file_name: "u100-ppost_b-i01.jpg".to_owned(),
                        sha1_hash: b"hash-b".to_vec(),
                        upload_timestamp: None,
                        caption: None,
                    },
                ],
                item_errors: HashMap::new(),
            },
            started_at: Instant::now(),
        };

        let committer = make_committer(&gp, &db, None, None);
        let mut stats = SyncStats::default();
        let (uploaded, _) = commit_batch(
            &committer,
            &CommitBatchInput {
                uid: "100",
                album_name: "Alb",
                batch_num: 2,
                seen_posts: &["post_a".to_owned(), "post_b".to_owned()],
                results: &[ra, rb],
                post_records: &[PostRecord::new("post_a"), PostRecord::new("post_b")],
                threads: 1,
                force_upload: true,
                staged: Some(&staged),
                favorite_min_score: None,
            },
            &mut stats,
            &mut [],
        )
        .unwrap();
        assert_eq!(uploaded, 2);

        assert_eq!(backend.upload_results.lock().unwrap().len(), 1);
        let mock_commits = backend.committed_items.lock().unwrap().clone();
        assert_eq!(mock_commits.len(), 1, "committed: {mock_commits:?}");
        assert_eq!(mock_commits[0].0, "u100-ppost_b-i01.jpg");

        let done_a = db.query_photo_detail("100", "pid_a").unwrap().unwrap();
        assert_eq!(done_a.item.status, "uploaded");
        assert_eq!(done_a.media_key.as_deref(), Some("mk-a"));
        assert!(done_a.item.last_error.is_none());
    }

    #[test]
    fn commit_batch_empty_caption_marks_caption_applied() {
        let dir = TempDir::new().unwrap();
        let (_settings, db) = temp_settings_and_db(
            dir.path(),
            vec![("Alb".to_owned(), vec!["100".to_owned(), "200".to_owned()])],
        );

        let backend = Arc::new(MockMobileBackend::default());
        let gp = MockMobileBackend::client(Arc::clone(&backend));
        let worker = PostBatchWorker::start(Arc::clone(&gp), Arc::clone(&db), None);

        let img = make_patterned_jpeg(160, 200, 1);
        let c_empty = make_matched_result(
            "post_empty",
            "empty_p",
            "u100-ppost_empty-i01.jpg",
            img,
            Some(String::new()),
            40.0,
        );

        let mut stats = SyncStats::default();
        let committer = make_committer(&gp, &db, None, Some(&worker));
        let (uploaded, _) = commit_batch(
            &committer,
            &CommitBatchInput {
                uid: "100",
                album_name: "Alb",
                batch_num: 1,
                seen_posts: &["post_empty".to_owned()],
                results: &[c_empty],
                post_records: &[PostRecord::new("post_empty")],
                threads: 2,
                force_upload: false,
                staged: None,
                favorite_min_score: None,
            },
            &mut stats,
            &mut [],
        )
        .unwrap();
        assert_eq!(uploaded, 1);
        worker.close(Duration::from_secs(5));
        assert_eq!(
            *backend.captioned_items.lock().unwrap(),
            Vec::<(String, String)>::new()
        );
        assert_eq!(
            db.query_photo_detail("100", "empty_p")
                .unwrap()
                .unwrap()
                .item
                .caption_status,
            "applied"
        );
    }

    #[test]
    fn commit_batch_reupload_marks_caption_applied() {
        let dir = TempDir::new().unwrap();
        let (_settings, db) = temp_settings_and_db(
            dir.path(),
            vec![("Alb".to_owned(), vec!["100".to_owned(), "200".to_owned()])],
        );
        let displaced_rec =
            make_uploaded_record("old_p2", "old_post2", "SHARED_MK2", "DK_OLD2", None, None);
        db.photos
            .record_batch_sync(
                "200",
                1,
                &["old_post2".to_owned()],
                &[displaced_rec],
                Some("Alb"),
                &[PostRecord::new("old_post2")],
            )
            .unwrap();

        let id_backend = Arc::new(MockMobileBackend::default());
        *id_backend.fixed_media_key.lock().unwrap() = Some("SHARED_MK2".to_owned());
        let id_gp = MockMobileBackend::client(Arc::clone(&id_backend));
        let id_worker = PostBatchWorker::start(Arc::clone(&id_gp), Arc::clone(&db), None);

        let img = make_patterned_jpeg(160, 200, 1);
        let mut c_win = make_matched_result(
            "post_win2",
            "win2_p",
            "u100-ppost_win2-i01.jpg",
            img,
            Some("Replaced winner caption".to_owned()),
            40.0,
        );
        c_win.displaced = vec![DisplacedPhoto {
            uid: "200".to_owned(),
            pid: "old_p2".to_owned(),
            dedup_key: "DK_OLD2".to_owned(),
            media_key: "SHARED_MK2".to_owned(),
        }];

        let mut stats = SyncStats::default();
        let id_committer = make_committer(&id_gp, &db, None, Some(&id_worker));
        let (uploaded2, _) = commit_batch(
            &id_committer,
            &CommitBatchInput {
                uid: "100",
                album_name: "Alb",
                batch_num: 2,
                seen_posts: &["post_win2".to_owned()],
                results: &[c_win],
                post_records: &[PostRecord::new("post_win2")],
                threads: 2,
                force_upload: false,
                staged: None,
                favorite_min_score: None,
            },
            &mut stats,
            &mut [],
        )
        .unwrap();
        assert_eq!(uploaded2, 1);
        id_worker.close(Duration::from_secs(5));
        assert_eq!(
            *id_backend.captioned_items.lock().unwrap(),
            Vec::<(String, String)>::new()
        );
        assert_eq!(
            db.query_photo_detail("100", "win2_p")
                .unwrap()
                .unwrap()
                .item
                .caption_status,
            "applied"
        );
    }

    #[test]
    fn commit_prepared_batch_persists_live_sync_run_progress_before_finish() {
        let dir = TempDir::new().unwrap();
        let (settings, db) =
            temp_settings_and_db(dir.path(), vec![("Alb".to_owned(), vec!["100".to_owned()])]);
        let run_id = db.runs.start_sync_run(Some("sync")).unwrap();
        let initial = db.runs.get_recent_runs(1).unwrap();
        assert_eq!(
            (initial.len(), initial[0].run_id, initial[0].status),
            (1, run_id, None)
        );

        let backend = Arc::new(MockMobileBackend::default());
        let gp_client = MockMobileBackend::client(backend);
        let shutdown = Arc::new(GracefulShutdown::new());
        let abort = Arc::new(RunAbort::new(Arc::clone(&shutdown)));
        let post_batch = Arc::new(PostBatchWorker::start(
            Arc::clone(&gp_client),
            Arc::clone(&db),
            Some(shutdown.stop_event.clone()),
        ));
        let filters = AlbumFilters::from_settings(&settings);
        let album_num = db
            .albums
            .ensure_runtime_album_for_uids("Alb", &["100".to_owned()])
            .unwrap();
        let state = AlbumRunState {
            album_num,
            album_name: "Alb".to_owned(),
            uids: vec!["100".to_owned()],
            filters: filters.clone(),
            in_flight_batches: 1,
            in_flight_posts: HashSet::from([("100".to_owned(), "post_live".to_owned())]),
            attempted_posts: HashSet::from([("100".to_owned(), "post_live".to_owned())]),
            uploaded_count_cached: 0,
            batch_num: 1,
            stats: SyncStats::default(),
            per_uid_stats: HashMap::new(),
            active: true,
            hash_index: None,
        };
        let ctx = SyncRunContext::new(SyncRunContextInit {
            db: Arc::clone(&db),
            weibo: Arc::new(MockWeibo::default()),
            gp_client,
            media: Arc::new(MockMedia::default()),
            face_filter: Some(Arc::new(MockFaceAnalyzer::default())),
            default_filters: filters,
            profile_filters: AlbumProfileFilters::default(),
            abort,
            post_batch: Arc::clone(&post_batch),
            batch_progress: BatchProgress::new(),
            activity: RunActivity::new(),
            max_wall_pages: None,
            scoped_run: false,
            feed_discovery: FeedDiscoveryConfig::default(),
            force_upload: true,
            trash_displaced_duplicates: false,
            dry_run: false,
            pipeline_depth: 1,
            run_id: Some(run_id),
            started_at: Instant::now(),
            initial_albums: vec![state],
            initial_discovery: Vec::new(),
        });
        let img = make_patterned_jpeg(160, 160, 42);
        let mut matched = make_matched_result(
            "post_live",
            "pid_live_1",
            "u100-ppost_live-i01.jpg",
            img,
            None,
            60.0,
        );
        matched.cand = matched.cand.with_uid("100", 0);
        let rejected = CandidateResult::new(
            Candidate::new(
                "post_live",
                "pid_live_2",
                "https://wx1.sinaimg.cn/large/pid_live_2.jpg",
            )
            .with_uid("100", 0),
            ScreenOutcome::NoFace,
        );
        let batch = PreparedBatch {
            album_idx: 0,
            album_num,
            album_name: "Alb".to_owned(),
            uids: vec!["100".to_owned()],
            batch_num: 1,
            posts: vec![("100".to_owned(), "post_live".to_owned())],
            results: vec![matched, rejected],
            reservations: Vec::new(),
            stats_delta: SyncStats {
                matched: 1,
                no_face: 1,
                bytes_downloaded: 1234,
                ..SyncStats::default()
            },
            staged: None,
            hash_index: None,
            candidates_len: 2,
            permit_weight: 0,
        };

        commit_prepared_batch(&ctx, batch).unwrap();

        let live_runs = db.runs.get_recent_runs(1).unwrap();
        assert_eq!(live_runs.len(), 1);
        assert_eq!(live_runs[0].run_id, run_id);
        assert_eq!(live_runs[0].status, None);
        assert_eq!(live_runs[0].batches_synced, 1);
        assert_eq!(live_runs[0].photos_uploaded, 1);
        assert_eq!(live_runs[0].photos_matched, 1);
        assert_eq!(live_runs[0].photos_rejected, 1);
        assert_eq!(live_runs[0].photos_failed, 0);
        assert!(live_runs[0].duration_sec.is_some());

        post_batch.close(Duration::from_secs(5));
    }

    fn assert_reordered_attach_metadata(
        err: &w2g_sync::error::SyncError,
        b1: &w2g_db::queries::PhotoDetail,
        b2: &w2g_db::queries::PhotoDetail,
        first_attach: &[String],
        captions: &[(String, String)],
        added: &[(String, Vec<String>)],
    ) {
        assert!(
            matches!(
                err,
                w2g_sync::error::SyncError::GPhotos(w2g_gphotos::error::GPhotosError::Rpc(
                    RpcError::HttpStatus { status: 503, .. }
                ))
            ),
            "expected the injected attach 503, got {err:?}"
        );
        assert_eq!(first_attach.len(), 1);
        assert_eq!(
            first_attach.first().map(String::as_str),
            b2.media_key.as_deref()
        );
        assert_eq!(captions.len(), 1);
        assert_eq!(
            b1.item.caption_status, "applied",
            "batch 2 caption state: {}",
            b2.item.caption_status
        );
        assert_eq!(b1.item.status, "uploaded");
        assert_eq!(b2.item.status, "pending");
        assert_eq!(b2.item.last_error.as_deref(), Some("attach-pending"));
        assert_ne!(b2.item.caption_status, "applied");
        assert_eq!(
            captions.first().map(|entry| entry.0.as_str()),
            b1.dedup_key.as_deref()
        );
        assert!(
            captions
                .first()
                .is_some_and(|entry| entry.1.contains("Caption for batch 1"))
        );
        assert_eq!(added.len(), 1);
        assert_eq!(added[0].0, "mock-destination-Alb");
        assert_eq!(added[0].1.len(), 1);
        assert_eq!(
            added[0].1.first().map(String::as_str),
            b1.media_key.as_deref()
        );
    }

    #[test]
    fn non_auth_commit_error_records_failed_run_and_preserves_prior_batch_metadata() {
        let dir = TempDir::new().unwrap();
        let (mut settings, db) = temp_settings_and_db(
            dir.path(),
            vec![("Alb".to_owned(), vec!["1001".to_owned()])],
        );
        settings.photos_per_batch = 1;
        settings.pipeline_depth = 1;
        settings.safety.check_remote_duplicates = true;

        let weibo = Arc::new(MockWeibo::default());
        weibo.wall_pages.lock().unwrap().insert(
            "1001".to_owned(),
            vec![(
                None,
                vec![
                    ImageWallItem {
                        post_id: "p_batch_1".to_owned(),
                        pid_hint: None,
                    },
                    ImageWallItem {
                        post_id: "p_batch_2".to_owned(),
                        pid_hint: None,
                    },
                ],
                None,
            )],
        );
        weibo.posts.lock().unwrap().insert(
            "p_batch_1".to_owned(),
            Ok(Post {
                id: "p_batch_1".to_owned(),
                text: "Caption for batch 1".to_owned(),
                created_at: Some(parse_offset_datetime("2026-04-02T10:00:00+08:00").unwrap()),
                pic_urls: vec!["https://wx1.sinaimg.cn/large/b1_pic.jpg".to_owned()],
                ..Post::default()
            }),
        );
        weibo.posts.lock().unwrap().insert(
            "p_batch_2".to_owned(),
            Ok(Post {
                id: "p_batch_2".to_owned(),
                text: "Caption for batch 2".to_owned(),
                created_at: Some(parse_offset_datetime("2026-04-01T10:00:00+08:00").unwrap()),
                pic_urls: vec!["https://wx1.sinaimg.cn/large/b2_pic.jpg".to_owned()],
                ..Post::default()
            }),
        );

        let media = Arc::new(MockMedia::default());
        let jpg1 = make_patterned_jpeg(200, 200, 11);
        let jpg2 = make_patterned_jpeg(200, 200, 77);
        media.previews.lock().unwrap().insert(
            "https://wx1.sinaimg.cn/mw1024/b1_pic.jpg".to_owned(),
            jpg1.clone(),
        );
        media.originals.lock().unwrap().insert(
            "https://wx1.sinaimg.cn/large/b1_pic.jpg".to_owned(),
            Ok(Some(jpg1)),
        );
        media.previews.lock().unwrap().insert(
            "https://wx1.sinaimg.cn/mw1024/b2_pic.jpg".to_owned(),
            jpg2.clone(),
        );
        media.originals.lock().unwrap().insert(
            "https://wx1.sinaimg.cn/large/b2_pic.jpg".to_owned(),
            Ok(Some(jpg2)),
        );

        let inner_backend = Arc::new(MockMobileBackend::default());
        // Force batch 2's Phase A attach to arrive while batch 1's commit reply is held.
        inner_backend.fail_attach_with_reordered_commit(
            "u1001-pp_batch_1-i01.jpg",
            "u1001-pp_batch_2-i01.jpg",
        );
        let gp_client = MockMobileBackend::client(Arc::clone(&inner_backend));
        let shutdown = Arc::new(GracefulShutdown::new());

        crate::support::bind_test_destinations(&settings, &db);
        let err = run_sync_with_deps(
            &settings,
            SyncDeps {
                db: Arc::clone(&db),
                weibo,
                gp_client,
                media,
                face_filter: Some(Arc::new(MockFaceAnalyzer::default())),
                shutdown: Arc::clone(&shutdown),
                report_interval_secs: None,
                batch_progress: None,
                activity: None,
            },
            None,
            false,
        )
        .unwrap_err();
        assert!(!err.is_google_auth_expired());
        assert!(!shutdown.is_stopping());

        let runs = db.runs.get_recent_runs(1).unwrap();
        assert_eq!(runs.len(), 1);
        assert_eq!(runs[0].status, Some(w2g_core::models::RunStatus::Failed));
        let b1 = db.query_photo_detail("1001", "b1_pic").unwrap().unwrap();
        let b2 = db.query_photo_detail("1001", "b2_pic").unwrap().unwrap();
        let first_attach = inner_backend
            .first_attach_before_paused_commit()
            .expect("both Phase A workers reached the barrier");
        let captions = inner_backend.captioned_items.lock().unwrap();
        let added = inner_backend.added_to_album.lock().unwrap();
        assert_reordered_attach_metadata(&err, &b1, &b2, &first_attach, &captions, &added);
        assert!(
            !db.discovery
                .get_user_state("1001")
                .unwrap()
                .full_sync_completed
        );
    }

    #[test]
    fn commit_album_batch_uploads_once_and_commits_per_uid_metadata() {
        let dir = TempDir::new().unwrap();
        let (_settings, db) = temp_settings_and_db(
            dir.path(),
            vec![("Alb".to_owned(), vec!["100".to_owned(), "200".to_owned()])],
        );
        db.albums
            .ensure_runtime_album_for_uids("Alb", &["100".to_owned(), "200".to_owned()])
            .unwrap();
        let mut p100 = PostRecord::new("post_100");
        p100.content = Some("Caption from 100".to_owned());
        let mut p200 = PostRecord::new("post_200");
        p200.content = Some("Caption from 200".to_owned());
        db.discovery
            .add_pending("100", &["post_100".to_owned()], &[], &[p100])
            .unwrap();
        db.discovery
            .add_pending("200", &["post_200".to_owned()], &[], &[p200])
            .unwrap();

        let backend = Arc::new(MockMobileBackend::default());
        let gp = MockMobileBackend::client(Arc::clone(&backend));
        let worker = PostBatchWorker::start(Arc::clone(&gp), Arc::clone(&db), None);

        let img1 = make_patterned_jpeg(160, 200, 3);
        let img2 = make_patterned_jpeg(180, 220, 7);
        let mut r1 = make_matched_result(
            "post_100",
            "pid_100",
            "u100-ppost_100-i01.jpg",
            img1,
            Some("Caption from 100".to_owned()),
            70.0,
        );
        r1.cand = r1.cand.with_uid("100", 0);
        r1.phash = Some("00000000000000ab".to_owned());

        let mut r2 = make_matched_result(
            "post_200",
            "pid_200",
            "u200-ppost_200-i01.jpg",
            img2,
            Some("Caption from 200".to_owned()),
            80.0,
        );
        r2.cand = r2.cand.with_uid("200", 1);
        r2.phash = Some("00000000000000cd".to_owned());

        let mut stats = SyncStats::default();
        let committer = make_committer(&gp, &db, None, Some(&worker));
        let seen_posts = vec![
            ("100".to_owned(), "post_100".to_owned()),
            ("200".to_owned(), "post_200".to_owned()),
        ];
        let (uploaded, batches) = commit_album_batch(
            &committer,
            &CommitAlbumBatchInput {
                album_name: "Alb",
                batch_num: 1,
                seen_posts: &seen_posts,
                results: &[r1, r2],
                threads: 2,
                force_upload: false,
                staged: None,
                favorite_min_score: None,
            },
            &mut stats,
            &mut [],
        )
        .unwrap();
        assert_eq!(uploaded, 2);
        assert_eq!(batches.len(), 2);
        worker.close(Duration::from_secs(5));

        assert_eq!(backend.created_albums.lock().unwrap().len(), 1);
        assert_eq!(backend.reordered_albums.lock().unwrap().len(), 1);
        assert!(backend.reordered_albums.lock().unwrap()[0].1);
        assert_eq!(db.albums.unsorted_albums().unwrap(), []);
        assert_eq!(backend.captioned_items.lock().unwrap().len(), 2);
        assert_eq!(
            db.query_photo_detail("100", "pid_100")
                .unwrap()
                .unwrap()
                .phash
                .as_deref(),
            Some("00000000000000ab")
        );
        assert_eq!(
            db.query_photo_detail("200", "pid_200")
                .unwrap()
                .unwrap()
                .phash
                .as_deref(),
            Some("00000000000000cd")
        );
    }

    #[test]
    fn commit_batch_sets_sort_order_only_when_creating_album() {
        let dir = TempDir::new().unwrap();
        let (_settings, db) =
            temp_settings_and_db(dir.path(), vec![("Alb".to_owned(), vec!["100".to_owned()])]);

        let backend = Arc::new(MockMobileBackend::default());
        let gp = MockMobileBackend::client(Arc::clone(&backend));
        let committer = make_committer(&gp, &db, None, None);

        let img1 = make_patterned_jpeg(160, 200, 1);
        let r1 = make_matched_result("post_1", "pid_1", "u100-ppost_1-i01.jpg", img1, None, 50.0);
        let mut stats = SyncStats::default();
        let (uploaded1, _) = commit_batch(
            &committer,
            &CommitBatchInput {
                uid: "100",
                album_name: "Alb",
                batch_num: 1,
                seen_posts: &["post_1".to_owned()],
                results: &[r1],
                post_records: &[PostRecord::new("post_1")],
                threads: 1,
                force_upload: true,
                staged: None,
                favorite_min_score: None,
            },
            &mut stats,
            &mut [],
        )
        .unwrap();
        assert_eq!(uploaded1, 1);
        assert_eq!(
            *backend.reordered_albums.lock().unwrap(),
            vec![("alb-2".to_owned(), true)]
        );
        assert_eq!(db.albums.unsorted_albums().unwrap(), []);

        let img2 = make_patterned_jpeg(160, 200, 2);
        let r2 = make_matched_result("post_2", "pid_2", "u100-ppost_2-i01.jpg", img2, None, 50.0);
        let (uploaded2, _) = commit_batch(
            &committer,
            &CommitBatchInput {
                uid: "100",
                album_name: "Alb",
                batch_num: 2,
                seen_posts: &["post_2".to_owned()],
                results: &[r2],
                post_records: &[PostRecord::new("post_2")],
                threads: 1,
                force_upload: true,
                staged: None,
                favorite_min_score: None,
            },
            &mut stats,
            &mut [],
        )
        .unwrap();
        assert_eq!(uploaded2, 1);
        assert_eq!(backend.reordered_albums.lock().unwrap().len(), 1);
    }

    #[test]
    fn commit_batch_routes_to_existing_year_shard_and_primary() {
        use w2g_core::datetime::display_year_start_unix_secs;

        let dir = TempDir::new().unwrap();
        let (_settings, db) =
            temp_settings_and_db(dir.path(), vec![("Alb".to_owned(), vec!["100".to_owned()])]);
        db.albums.set_album_id("Alb", "primary-alb-id").unwrap();
        db.albums
            .upsert_album_shard("Alb", 2015, 2022, "shard-2015-2022-id", true)
            .unwrap();

        let backend = Arc::new(MockMobileBackend::default());
        let gp = MockMobileBackend::client(Arc::clone(&backend));
        let committer = make_committer(&gp, &db, None, None);

        let img_old = make_patterned_jpeg(160, 200, 11);
        let mut r_old = make_matched_result(
            "post_old",
            "pid_old",
            "u100-ppost_old-i01.jpg",
            img_old,
            None,
            50.0,
        );
        r_old.cand.created_at =
            ArchiveTimestamp::from_unix_seconds(display_year_start_unix_secs(2019).unwrap() + 100);

        let img_new = make_patterned_jpeg(160, 200, 12);
        let mut r_new = make_matched_result(
            "post_new",
            "pid_new",
            "u100-ppost_new-i01.jpg",
            img_new,
            None,
            50.0,
        );
        r_new.cand.created_at =
            ArchiveTimestamp::from_unix_seconds(display_year_start_unix_secs(2025).unwrap() + 100);

        let mut stats = SyncStats::default();
        let (uploaded, _) = commit_batch(
            &committer,
            &CommitBatchInput {
                uid: "100",
                album_name: "Alb",
                batch_num: 1,
                seen_posts: &["post_old".to_owned(), "post_new".to_owned()],
                results: &[r_old, r_new],
                post_records: &[PostRecord::new("post_old"), PostRecord::new("post_new")],
                threads: 1,
                force_upload: true,
                staged: None,
                favorite_min_score: None,
            },
            &mut stats,
            &mut [],
        )
        .unwrap();
        assert_eq!(uploaded, 2);

        let added = backend.added_to_album.lock().unwrap().clone();
        assert_eq!(added.len(), 2);
        assert_eq!(added[0].0, "shard-2015-2022-id");
        assert_eq!(added[0].1.len(), 1);
        assert_eq!(added[1].0, "primary-alb-id");
        assert_eq!(added[1].1.len(), 1);
    }

    #[test]
    fn reposts_across_batches_move_once_and_recover_without_reupload() {
        use w2g_core::datetime::display_year_start_unix_secs;
        use w2g_gphotos::uploader::UploadItem;

        let dir = TempDir::new().unwrap();
        let (_, db) = temp_settings_and_db(
            dir.path(),
            vec![
                ("One".into(), vec!["u1".into(), "u2".into()]),
                ("Two".into(), vec!["u3".into()]),
            ],
        );
        let backend = Arc::new(MockMobileBackend::default());
        let key = UploadItem::new("a", b"shared".to_vec(), None, None, None).dedup_key();
        *backend.fixed_media_key.lock().unwrap() = Some(key.clone());
        for (album, primary, old, new) in
            [("One", "main", "old", "new"), ("Two", "other", "a", "b")]
        {
            db.albums.set_album_id(album, primary).unwrap();
            for (year, id) in [(2019, old), (2021, new)] {
                db.albums
                    .upsert_album_shard(album, year, year, id, true)
                    .unwrap();
            }
            for id in [primary, old, new] {
                backend
                    .album_members
                    .lock()
                    .unwrap()
                    .insert(id.into(), HashSet::new());
            }
        }
        let commit = |album, uid, pid: &str, year| {
            let mut r = make_matched_result(
                pid,
                pid,
                &format!("{pid}.jpg"),
                b"shared".to_vec(),
                None,
                50.0,
            );
            r.cand.created_at =
                ArchiveTimestamp::from_unix_seconds(display_year_start_unix_secs(year).unwrap());
            let gp = MockMobileBackend::client(Arc::clone(&backend));
            commit_batch(
                &make_committer(&gp, &db, None, None),
                &CommitBatchInput {
                    uid,
                    album_name: album,
                    batch_num: 1,
                    seen_posts: &[pid.into()],
                    results: &[r],
                    post_records: &[PostRecord::new(pid)],
                    threads: 1,
                    force_upload: true,
                    staged: None,
                    favorite_min_score: None,
                },
                &mut SyncStats::default(),
                &mut [],
            )
        };
        let locations = || {
            let mut ids: Vec<_> = backend
                .album_members
                .lock()
                .unwrap()
                .iter()
                .filter(|(_, members)| members.contains(&key))
                .map(|(id, _)| id.clone())
                .collect();
            ids.sort();
            ids
        };
        commit("One", "u1", "p1", 2019).unwrap();
        commit("Two", "u3", "p2", 2021).unwrap();
        assert_eq!(locations(), ["b", "old"]);
        assert!(backend.checked_album_ids.lock().unwrap().is_empty());
        // A successful RPC with no visible add must leave the old membership intact.
        backend.ignore_add.store(true, Ordering::SeqCst);
        assert!(commit("One", "u2", "p3", 2021).is_err());
        assert_eq!(locations(), ["b", "old"]);
        assert!(backend.removed_items.lock().unwrap().is_empty());
        let gp = MockMobileBackend::client(Arc::clone(&backend));
        let preview = w2g_sync::maint::album_split::repair_shard_membership(
            &gp,
            &db.db_path,
            "One",
            false,
            None,
        )
        .unwrap();
        assert_eq!((preview.additions, preview.removals), (1, 1));
        backend.ignore_add.store(false, Ordering::SeqCst);
        backend.ignore_remove.store(true, Ordering::SeqCst);
        assert!(commit("One", "u2", "p3", 2021).is_err());
        assert_eq!(locations(), ["b", "new", "old"]);
        assert!(db.photos.pending_upload("u2", "p3").unwrap().is_some());
        assert_eq!(
            db.albums.count_album_uploaded_years("One").unwrap(),
            HashMap::from([(2021, 1)])
        );
        backend.ignore_remove.store(false, Ordering::SeqCst);
        commit("One", "u2", "p3", 2021).unwrap();
        assert_eq!(locations(), ["b", "new"]);
        assert_eq!(backend.committed_items.lock().unwrap().len(), 3);
        assert_eq!(backend.added_to_album.lock().unwrap().len(), 4);
        assert_eq!(
            db.repair_jobs.physical_state("old").unwrap(),
            (Some(0), false)
        );
        assert_eq!(
            db.repair_jobs.physical_state("new").unwrap(),
            (Some(1), false)
        );
        commit("One", "u1", "p4", 2024).unwrap();
        commit("One", "u1", "p5", 2019).unwrap();
        commit("Two", "u3", "p6", 2019).unwrap();
        assert_eq!(locations(), ["b", "main"]);
        assert_eq!(backend.added_to_album.lock().unwrap().len(), 5);
        assert!(backend.trashed_keys.lock().unwrap().is_empty());
        assert_eq!(db.discovery.count_pending_photos(None).unwrap(), 0);
    }

    #[test]
    fn commit_batch_persists_real_scotty_and_stage2_errors() {
        use w2g_gphotos::error::RpcError;
        use w2g_gphotos::rpc::protocol::ScottyTicket;

        let dir = TempDir::new().unwrap();
        let (_settings, db) =
            temp_settings_and_db(dir.path(), vec![("Alb".to_owned(), vec!["100".to_owned()])]);

        let backend = Arc::new(MockMobileBackend::default());
        // Attempt 1 (threads=1):
        //   p_ok: Ok
        //   p_timeout: Err(Transport timeout)
        //   p_reject: Ok (rejected at Stage 2)
        // Attempt 2 (retry):
        //   p_timeout: Err(Transport timeout)
        //   p_reject: Ok (rejected at Stage 2 again)
        let timeout_err = RpcError::Transport {
            message: "request timed out after 120s: operation timed out".to_owned(),
            is_timeout: true,
            url: Some(
                "https://photos.googleapis.com/data/upload/uploadmedia/interactive".to_owned(),
            ),
        };
        *backend.upload_results.lock().unwrap() = vec![
            Ok(ScottyTicket::default()),
            Err(timeout_err.clone()),
            Ok(ScottyTicket::default()),
            Err(timeout_err),
            Ok(ScottyTicket::default()),
        ];
        backend
            .reject_filenames
            .lock()
            .unwrap()
            .insert("u100-ppost_1-i03.jpg".to_owned());

        let gp = MockMobileBackend::client(Arc::clone(&backend));
        let committer = make_committer(&gp, &db, None, None);

        let img = make_patterned_jpeg(160, 200, 3);
        let r_ok = make_matched_result(
            "post_1",
            "pid_ok",
            "u100-ppost_1-i01.jpg",
            img.clone(),
            None,
            50.0,
        );
        let r_timeout = make_matched_result(
            "post_1",
            "pid_timeout",
            "u100-ppost_1-i02.jpg",
            img.clone(),
            None,
            50.0,
        );
        let r_reject = make_matched_result(
            "post_1",
            "pid_reject",
            "u100-ppost_1-i03.jpg",
            img,
            None,
            50.0,
        );

        let mut stats = SyncStats::default();
        let (uploaded, _) = commit_batch(
            &committer,
            &CommitBatchInput {
                uid: "100",
                album_name: "Alb",
                batch_num: 1,
                seen_posts: &["post_1".to_owned()],
                results: &[r_ok, r_timeout, r_reject],
                post_records: &[PostRecord::new("post_1")],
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

        let rec_timeout = db
            .query_photo_detail("100", "pid_timeout")
            .unwrap()
            .unwrap()
            .item;
        let timeout_msg = rec_timeout.last_error.as_deref().unwrap_or("");
        assert!(
            timeout_msg.contains("request timed out after 120s"),
            "expected timeout cause in last_error, got: {timeout_msg:?}"
        );
        assert_ne!(timeout_msg, "Google Photos upload did not return media_key");

        let rec_reject = db
            .query_photo_detail("100", "pid_reject")
            .unwrap()
            .unwrap()
            .item;
        assert_eq!(
            rec_reject.last_error.as_deref(),
            Some("File upload rejected by api")
        );
    }

    #[test]
    fn already_trashed_dedup_key_settles_attach_pending_as_trashed_without_rpc() {
        for changed_bytes in [false, true] {
            settle_trashed_pending(changed_bytes);
        }
    }

    fn settle_trashed_pending(changed_bytes: bool) {
        use w2g_core::models::PhotoStatus;
        use w2g_db::records::PhotoRecord;
        use w2g_gphotos::dedup::{calculate_sha1_hash, sha1_bytes_to_dedup_key};

        let dir = TempDir::new().unwrap();
        let (_settings, db) = temp_settings_and_db(
            dir.path(),
            vec![
                ("Roh Yu-na".to_owned(), vec!["100".to_owned()]),
                ("Yu Ha-ram".to_owned(), vec!["200".to_owned()]),
            ],
        );

        let img = make_patterned_jpeg(160, 160, 41);
        let (sha1, _) = calculate_sha1_hash(&img);
        let dedup_key = sha1_bytes_to_dedup_key(&sha1);

        let mut trashed_rec = PhotoRecord::new("pid_roh", "post_roh", PhotoStatus::Trashed);
        trashed_rec.media_key = Some("mk-dead".to_owned());
        trashed_rec.dedup_key = Some(dedup_key.clone());
        trashed_rec.last_error = Some("search:group".to_owned());
        db.photos
            .record_batch_sync(
                "100",
                1,
                &["post_roh".to_owned()],
                &[trashed_rec],
                Some("Roh Yu-na"),
                &[PostRecord::new("post_roh")],
            )
            .unwrap();

        let mut pending_rec = PhotoRecord::new("pid_yu", "post_yu", PhotoStatus::Pending);
        pending_rec.filename = Some("u200-ppost_yu-i01.jpg".to_owned());
        pending_rec.media_key = Some("mk-dead".to_owned());
        pending_rec.dedup_key = Some(dedup_key.clone());
        pending_rec.last_error = Some("attach-pending".to_owned());
        db.photos
            .record_batch_sync(
                "200",
                1,
                &["post_yu".to_owned()],
                &[pending_rec],
                Some("Yu Ha-ram"),
                &[PostRecord::new("post_yu")],
            )
            .unwrap();
        db.albums.set_album_id("Yu Ha-ram", "alb-yu").unwrap();

        let backend = Arc::new(MockMobileBackend::default());
        backend.fail_album_attach_404.store(true, Ordering::SeqCst);
        let gp = MockMobileBackend::client(Arc::clone(&backend));

        let current = if changed_bytes {
            make_patterned_jpeg(160, 160, 42)
        } else {
            img
        };
        let sha1 = calculate_sha1_hash(&current).0;
        let mut cand = make_matched_result(
            "post_yu",
            "pid_yu",
            "u200-ppost_yu-i01.jpg",
            current,
            None,
            57.0,
        );
        cand.sha1 = Some(sha1);

        let committer = make_committer(&gp, &db, None, None);
        let mut stats = SyncStats::default();
        let (uploaded, _) = commit_batch(
            &committer,
            &CommitBatchInput {
                uid: "200",
                album_name: "Yu Ha-ram",
                batch_num: 1,
                seen_posts: &["post_yu".to_owned()],
                results: &[cand],
                post_records: &[PostRecord::new("post_yu")],
                threads: 1,
                force_upload: false,
                staged: None,
                favorite_min_score: None,
            },
            &mut stats,
            &mut [],
        )
        .unwrap();

        assert_eq!(uploaded, 0);
        assert_eq!(stats.failed, 0);
        assert!(backend.added_to_album.lock().unwrap().is_empty());
        assert!(backend.committed_items.lock().unwrap().is_empty());

        let detail = db.query_photo_detail("200", "pid_yu").unwrap().unwrap();
        assert_eq!(detail.item.status, "trashed");
        assert_eq!(detail.item.last_error.as_deref(), Some("search:group"));
        assert_eq!(detail.dedup_key.as_deref(), Some(dedup_key.as_str()));
        assert_eq!(detail.post_status.as_deref(), Some("done"));
    }

    #[test]
    fn single_attach_pending_404_recovers_via_force_reupload() {
        use w2g_core::models::PhotoStatus;
        use w2g_db::records::PhotoRecord;
        use w2g_gphotos::dedup::{calculate_sha1_hash, sha1_bytes_to_dedup_key};

        let dir = TempDir::new().unwrap();
        let (_settings, db) =
            temp_settings_and_db(dir.path(), vec![("Alb".to_owned(), vec!["100".to_owned()])]);

        let img = make_patterned_jpeg(160, 160, 42);
        let (sha1, _) = calculate_sha1_hash(&img);
        let dedup_key = sha1_bytes_to_dedup_key(&sha1);

        let mut rec = PhotoRecord::new("pid_1", "post_1", PhotoStatus::Pending);
        rec.filename = Some("u100-ppost_1-i01.jpg".to_owned());
        rec.media_key = Some("mk-dead".to_owned());
        rec.dedup_key = Some(dedup_key);
        rec.last_error = Some("attach-pending".to_owned());
        db.photos
            .record_batch_sync(
                "100",
                1,
                &["post_1".to_owned()],
                &[rec],
                Some("Alb"),
                &[PostRecord::new("post_1")],
            )
            .unwrap();
        db.albums.set_album_id("Alb", "alb-1").unwrap();

        let backend = Arc::new(MockMobileBackend::default());
        backend
            .fail_attach_404_keys
            .lock()
            .unwrap()
            .insert("mk-dead".to_owned());
        let gp = MockMobileBackend::client(Arc::clone(&backend));

        let mut cand =
            make_matched_result("post_1", "pid_1", "u100-ppost_1-i01.jpg", img, None, 60.0);
        cand.sha1 = Some(sha1);

        let committer = make_committer(&gp, &db, None, None);
        let mut stats = SyncStats::default();
        let (uploaded, _) = commit_batch(
            &committer,
            &CommitBatchInput {
                uid: "100",
                album_name: "Alb",
                batch_num: 1,
                seen_posts: &["post_1".to_owned()],
                results: &[cand],
                post_records: &[PostRecord::new("post_1")],
                threads: 1,
                force_upload: false,
                staged: None,
                favorite_min_score: None,
            },
            &mut stats,
            &mut [],
        )
        .unwrap();

        assert_eq!(uploaded, 1);
        assert_eq!(stats.failed, 0);
        let detail = db.query_photo_detail("100", "pid_1").unwrap().unwrap();
        assert_eq!(detail.item.status, "uploaded");
        assert_eq!(detail.item.last_error, None);
        assert_ne!(detail.media_key.as_deref(), Some("mk-dead"));
        assert_eq!(detail.item.attempts, 0);
        assert_eq!(detail.post_status.as_deref(), Some("done"));
    }

    #[test]
    fn multi_attach_pending_404_isolates_dead_key_without_reuploading_survivors() {
        for with_fresh in [false, true] {
            isolate_dead_key(with_fresh);
        }
    }

    fn isolate_dead_key(with_fresh: bool) {
        use w2g_core::models::PhotoStatus;
        use w2g_db::records::PhotoRecord;
        use w2g_gphotos::dedup::{calculate_sha1_hash, sha1_bytes_to_dedup_key};

        let dir = TempDir::new().unwrap();
        let (_settings, db) =
            temp_settings_and_db(dir.path(), vec![("Alb".to_owned(), vec!["100".to_owned()])]);
        db.albums.set_album_id("Alb", "alb-1").unwrap();

        let mut records = Vec::new();
        let mut posts = Vec::new();
        let mut cands = Vec::new();
        for (i, (pid, mk)) in [
            ("pid_1", "mk-live-1"),
            ("pid_2", "mk-dead"),
            ("pid_3", "mk-live-3"),
        ]
        .iter()
        .enumerate()
        {
            let post_id = format!("post_{}", i + 1);
            let filename = format!("u100-p{post_id}-i01.jpg");
            let img = make_patterned_jpeg(160, 160, (61 + i) as u8);
            let (sha1, _) = calculate_sha1_hash(&img);
            let mut rec = PhotoRecord::new(*pid, &post_id, PhotoStatus::Pending);
            rec.filename = Some(filename.clone());
            rec.media_key = Some((*mk).to_owned());
            rec.dedup_key = Some(sha1_bytes_to_dedup_key(&sha1));
            rec.last_error = Some("attach-pending".to_owned());
            records.push(rec);
            posts.push(PostRecord::new(&post_id));
            let mut cand = make_matched_result(&post_id, pid, &filename, img, None, 60.0);
            cand.sha1 = Some(sha1);
            cands.push(cand);
        }
        let backend = Arc::new(MockMobileBackend::default());
        if with_fresh {
            for id in ["fresh", "rejected"] {
                posts.push(PostRecord::new(id));
                cands.push(make_matched_result(
                    id,
                    id,
                    id,
                    make_patterned_jpeg(160, 160, id.len() as u8),
                    None,
                    60.0,
                ));
            }
            backend
                .reject_filenames
                .lock()
                .unwrap()
                .insert("rejected".to_owned());
        }
        let post_ids: Vec<String> = posts.iter().map(|p| p.post_id.clone()).collect();
        db.photos
            .record_batch_sync("100", 1, &post_ids, &records, Some("Alb"), &posts)
            .unwrap();
        backend
            .fail_attach_404_keys
            .lock()
            .unwrap()
            .insert("mk-dead".to_owned());
        let gp = MockMobileBackend::client(Arc::clone(&backend));

        let committer = make_committer(&gp, &db, None, None);
        let mut stats = SyncStats::default();
        let (uploaded, _) = commit_batch(
            &committer,
            &CommitBatchInput {
                uid: "100",
                album_name: "Alb",
                batch_num: 1,
                seen_posts: &post_ids,
                results: &cands,
                post_records: &posts,
                threads: 1,
                force_upload: false,
                staged: None,
                favorite_min_score: None,
            },
            &mut stats,
            &mut [],
        )
        .unwrap();

        assert_eq!(uploaded, 3 + usize::from(with_fresh));
        assert_eq!(stats.failed, u64::from(with_fresh));
        let committed_rows = backend.committed_items.lock().unwrap().clone();
        let filenames: Vec<_> = committed_rows
            .iter()
            .map(|(name, _)| name.as_str())
            .collect();
        if with_fresh {
            assert_eq!(filenames, ["fresh", "u100-ppost_2-i01.jpg"]);
            assert!(matches!(
                db.photos.pending_upload("100", "rejected").unwrap(),
                Some(w2g_db::PendingUpload::Reconcile { .. })
            ));
        } else {
            assert_eq!(filenames, ["u100-ppost_2-i01.jpg"]);
        }
        let added = backend.added_to_album.lock().unwrap().clone();
        assert_eq!(added.len(), uploaded, "added: {added:?}");
        assert!(added.iter().all(|(_, keys)| keys.len() == 1));
        assert!(
            added
                .iter()
                .flat_map(|(_, keys)| keys)
                .all(|k| k != "mk-dead")
        );

        let detail1 = db.query_photo_detail("100", "pid_1").unwrap().unwrap();
        assert_eq!(detail1.item.status, "uploaded");
        assert_eq!(detail1.media_key.as_deref(), Some("mk-live-1"));
        let detail2 = db.query_photo_detail("100", "pid_2").unwrap().unwrap();
        assert_eq!(detail2.item.status, "uploaded");
        assert_eq!(detail2.item.last_error, None);
        assert_ne!(detail2.media_key.as_deref(), Some("mk-dead"));
        let detail3 = db.query_photo_detail("100", "pid_3").unwrap().unwrap();
        assert_eq!(detail3.item.status, "uploaded");
        assert_eq!(detail3.media_key.as_deref(), Some("mk-live-3"));
    }

    #[test]
    fn single_attach_pending_404_clears_tag_when_reupload_still_404s() {
        use w2g_core::models::PhotoStatus;
        use w2g_db::records::PhotoRecord;
        use w2g_gphotos::dedup::{calculate_sha1_hash, sha1_bytes_to_dedup_key};

        let dir = TempDir::new().unwrap();
        let (_settings, db) =
            temp_settings_and_db(dir.path(), vec![("Alb".to_owned(), vec!["100".to_owned()])]);

        let img = make_patterned_jpeg(160, 160, 43);
        let (sha1, _) = calculate_sha1_hash(&img);
        let dedup_key = sha1_bytes_to_dedup_key(&sha1);

        let mut rec = PhotoRecord::new("pid_1", "post_1", PhotoStatus::Pending);
        rec.filename = Some("u100-ppost_1-i01.jpg".to_owned());
        rec.media_key = Some("mk-dead".to_owned());
        rec.dedup_key = Some(dedup_key);
        rec.last_error = Some("attach-pending".to_owned());
        db.photos
            .record_batch_sync(
                "100",
                1,
                &["post_1".to_owned()],
                &[rec],
                Some("Alb"),
                &[PostRecord::new("post_1")],
            )
            .unwrap();
        db.albums.set_album_id("Alb", "alb-1").unwrap();

        let backend = Arc::new(MockMobileBackend::default());
        backend.fail_album_attach_404.store(true, Ordering::SeqCst);
        let gp = MockMobileBackend::client(Arc::clone(&backend));

        let mut cand =
            make_matched_result("post_1", "pid_1", "u100-ppost_1-i01.jpg", img, None, 60.0);
        cand.sha1 = Some(sha1);

        let committer = make_committer(&gp, &db, None, None);
        let mut stats = SyncStats::default();
        let (uploaded, _) = commit_batch(
            &committer,
            &CommitBatchInput {
                uid: "100",
                album_name: "Alb",
                batch_num: 1,
                seen_posts: &["post_1".to_owned()],
                results: &[cand],
                post_records: &[PostRecord::new("post_1")],
                threads: 1,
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
        let detail = db.query_photo_detail("100", "pid_1").unwrap().unwrap();
        assert_eq!(detail.item.status, "pending");
        assert_eq!(detail.item.attempts, 1);
        assert_ne!(detail.item.last_error.as_deref(), Some("attach-pending"));
        assert_eq!(detail.media_key, None);
        assert_eq!(detail.dedup_key, None);
        assert!(
            detail
                .item
                .last_error
                .as_deref()
                .unwrap_or("")
                .contains("HTTP 404"),
            "expected HTTP 404 failure note, got: {:?}",
            detail.item.last_error
        );
    }

    #[test]
    fn screen_candidate_short_circuits_already_trashed_dedup_key() {
        use w2g_core::models::PhotoStatus;
        use w2g_db::records::PhotoRecord;
        use w2g_gphotos::dedup::{calculate_sha1_hash, sha1_bytes_to_dedup_key};
        use w2g_media::exif_mutate::pin_jpeg_exif_time;
        use w2g_sync::models::{Candidate, ScreenOutcome};
        use w2g_sync::screen::candidate::{ScreeningContext, process_candidate};

        let dir = TempDir::new().unwrap();
        let (_settings, db) = temp_settings_and_db(
            dir.path(),
            vec![
                ("Roh Yu-na".to_owned(), vec!["100".to_owned()]),
                ("Yu Ha-ram".to_owned(), vec!["200".to_owned()]),
            ],
        );

        let img = make_patterned_jpeg(320, 320, 44);
        let pinned = pin_jpeg_exif_time(&img);
        let (sha1, _) = calculate_sha1_hash(&pinned);
        let dedup_key = sha1_bytes_to_dedup_key(&sha1);

        let mut trashed_rec = PhotoRecord::new("pid_roh", "post_roh", PhotoStatus::Trashed);
        trashed_rec.dedup_key = Some(dedup_key);
        trashed_rec.last_error = Some("search:group".to_owned());
        db.photos
            .record_batch_sync(
                "100",
                1,
                &["post_roh".to_owned()],
                &[trashed_rec],
                Some("Roh Yu-na"),
                &[PostRecord::new("post_roh")],
            )
            .unwrap();

        let media = MockMedia::default();
        let large_url = "https://wx1.sinaimg.cn/large/pid_yu.jpg";
        let preview_url = "https://wx1.sinaimg.cn/mw1024/pid_yu.jpg";
        media
            .originals
            .lock()
            .unwrap()
            .insert(large_url.to_owned(), Ok(Some(img.clone())));
        media
            .previews
            .lock()
            .unwrap()
            .insert(preview_url.to_owned(), img);

        let face = MockFaceAnalyzer::default();
        let (ratio, gif) = crate::support::default_screen_filters();
        let album_uids = vec!["200".to_owned()];
        let ctx = ScreeningContext {
            uid: "200",
            uid_rank: 0,
            album_num: db.albums.album_num_for_name("Yu Ha-ram").unwrap(),
            album_name: "Yu Ha-ram",
            scoped_run: false,
            album_uids: &album_uids,
            db: &db,
            media: &media,
            face_filter: Some(&face),
            face_policy: w2g_media::face_filter::FacePolicy::default(),
            metadata_mode: w2g_core::config_profiles::MetadataMode::default(),
            aspect_ratio_filter: &ratio,
            gif_filter: &gif,
            hash_index: None,
            stop_event: None,
            cpu_limiter: None,
            defer_collision_arbitration: false,
        };

        let mut cand = Candidate::new("post_yu", "pid_yu", large_url).with_preview_url(preview_url);
        cand.uid = "200".to_owned();
        let out = process_candidate(cand, &ctx);

        assert_eq!(out.result.status, ScreenOutcome::Trashed);
        assert_eq!(out.result.error.as_deref(), Some("search:group"));
        assert!(out.result.data.is_none());
        assert_eq!(out.result.sha1.as_deref(), Some(sha1.as_slice()));
        assert!(out.reservation.is_none());
    }

    // ---- Split single-batch path (Phase A worker RPC + settler finish) ----

    use w2g_gphotos::error::RpcError;
    use w2g_gphotos::rpc::backend::RpcBackend;
    use w2g_gphotos::rpc::client::GPhotosClient;
    use w2g_gphotos::rpc::protocol::{CommitItem, LibraryPage, ScottyTicket, UploadQuality};
    use w2g_sync::scheduler::commit_group::commit_prepared_group;
    use w2g_sync::scheduler::state::PreparedGroup;

    struct CommitTriggerRpc {
        inner: Arc<MockMobileBackend>,
        shutdown: Arc<GracefulShutdown>,
        force: bool,
    }

    impl CommitTriggerRpc {
        fn fire(&self) {
            if self.force {
                self.shutdown.force_event.set();
            } else {
                self.shutdown.request_stop("test graceful stop");
            }
        }
    }

    impl RpcBackend for CommitTriggerRpc {
        fn find_remote_media_by_hash(&self, sha1_hash: &[u8]) -> Result<Option<String>, RpcError> {
            self.inner.find_remote_media_by_hash(sha1_hash)
        }

        fn upload_file(
            &self,
            data: &[u8],
            sha_hash_b64: &str,
            file_size: usize,
        ) -> Result<ScottyTicket, RpcError> {
            self.inner.upload_file(data, sha_hash_b64, file_size)
        }

        fn commit_upload(
            &self,
            item: &CommitItem,
            quality: UploadQuality,
        ) -> Result<String, RpcError> {
            let res = self.inner.commit_upload(item, quality);
            if res.is_ok() {
                self.fire();
            }
            res
        }

        fn commit_uploads(
            &self,
            items: &[CommitItem],
            quality: UploadQuality,
        ) -> Result<Vec<Option<String>>, RpcError> {
            let res = self.inner.commit_uploads(items, quality);
            if res.is_ok() {
                self.fire();
            }
            res
        }

        fn create_album(
            &self,
            album_name: &str,
            media_keys: &[String],
        ) -> Result<String, RpcError> {
            self.inner.create_album(album_name, media_keys)
        }

        fn add_media_to_album(
            &self,
            album_media_key: &str,
            media_keys: &[String],
        ) -> Result<(), RpcError> {
            self.inner.add_media_to_album(album_media_key, media_keys)
        }

        fn get_library_state(&self, sync_token: &str) -> Result<LibraryPage, RpcError> {
            self.inner.get_library_state(sync_token)
        }

        fn get_library_page_init(&self, resume_token: &str) -> Result<LibraryPage, RpcError> {
            self.inner.get_library_page_init(resume_token)
        }

        fn set_item_caption(&self, dedup_key: &str, caption: &str) -> Result<(), RpcError> {
            self.inner.set_item_caption(dedup_key, caption)
        }

        fn set_favorite(&self, dedup_key: &str, is_favorite: bool) -> Result<(), RpcError> {
            self.inner.set_favorite(dedup_key, is_favorite)
        }

        fn set_favorites(&self, dedup_keys: &[String], is_favorite: bool) -> Result<(), RpcError> {
            self.inner.set_favorites(dedup_keys, is_favorite)
        }

        fn move_remote_media_to_trash(&self, dedup_keys: &[String]) -> Result<(), RpcError> {
            self.inner.move_remote_media_to_trash(dedup_keys)
        }
    }

    fn make_split_ctx(
        dir: &std::path::Path,
        gp_client: Arc<GPhotosClient>,
        shutdown: &Arc<GracefulShutdown>,
        album: &str,
    ) -> (
        SyncRunContext,
        Arc<w2g_db::core::SyncDatabase>,
        Arc<PostBatchWorker>,
        u32,
    ) {
        let (settings, db) =
            temp_settings_and_db(dir, vec![(album.to_owned(), vec!["100".to_owned()])]);
        let run_id = db.runs.start_sync_run(Some("sync")).unwrap();
        let filters = AlbumFilters::from_settings(&settings);
        let album_num = db
            .albums
            .ensure_runtime_album_for_uids(album, &["100".to_owned()])
            .unwrap();
        let state = AlbumRunState {
            album_num,
            album_name: album.to_owned(),
            uids: vec!["100".to_owned()],
            filters: filters.clone(),
            in_flight_batches: 1,
            in_flight_posts: HashSet::from([("100".to_owned(), "post_split".to_owned())]),
            attempted_posts: HashSet::from([("100".to_owned(), "post_split".to_owned())]),
            uploaded_count_cached: 0,
            batch_num: 1,
            stats: SyncStats::default(),
            per_uid_stats: HashMap::new(),
            active: true,
            hash_index: None,
        };
        let post_batch = Arc::new(PostBatchWorker::start(
            Arc::clone(&gp_client),
            Arc::clone(&db),
            Some(shutdown.stop_event.clone()),
        ));
        let ctx = SyncRunContext::new(SyncRunContextInit {
            db: Arc::clone(&db),
            weibo: Arc::new(MockWeibo::default()),
            gp_client,
            media: Arc::new(MockMedia::default()),
            face_filter: Some(Arc::new(MockFaceAnalyzer::default())),
            default_filters: filters,
            profile_filters: AlbumProfileFilters::default(),
            abort: Arc::new(RunAbort::new(Arc::clone(shutdown))),
            post_batch: Arc::clone(&post_batch),
            batch_progress: BatchProgress::new(),
            activity: RunActivity::new(),
            max_wall_pages: None,
            scoped_run: false,
            feed_discovery: FeedDiscoveryConfig::default(),
            force_upload: true,
            trash_displaced_duplicates: false,
            dry_run: false,
            pipeline_depth: 1,
            run_id: Some(run_id),
            started_at: Instant::now(),
            initial_albums: vec![state],
            initial_discovery: Vec::new(),
        });
        (ctx, db, post_batch, album_num)
    }

    fn split_test_batch(
        album_num: u32,
        pid: &str,
        post: &str,
        filename: &str,
        album: &str,
    ) -> PreparedBatch {
        let mut matched = make_matched_result(
            post,
            pid,
            filename,
            make_patterned_jpeg(160, 160, 7),
            None,
            60.0,
        );
        matched.cand = matched.cand.with_uid("100", 0);
        PreparedBatch {
            album_idx: 0,
            album_num,
            album_name: album.to_owned(),
            uids: vec!["100".to_owned()],
            batch_num: 1,
            posts: vec![("100".to_owned(), post.to_owned())],
            results: vec![matched],
            reservations: Vec::new(),
            stats_delta: SyncStats {
                matched: 1,
                bytes_downloaded: 1234,
                ..SyncStats::default()
            },
            staged: None,
            hash_index: None,
            candidates_len: 1,
            permit_weight: 0,
        }
    }

    fn trigger_client(
        backend: Arc<MockMobileBackend>,
        shutdown: &Arc<GracefulShutdown>,
        force: bool,
    ) -> Arc<GPhotosClient> {
        let rpc: Arc<dyn RpcBackend> = Arc::new(CommitTriggerRpc {
            inner: backend,
            shutdown: Arc::clone(shutdown),
            force,
        });
        Arc::new(GPhotosClient::with_backend("auth=mock", rpc).with_retry_sleeps(false))
    }

    #[test]
    fn split_single_batch_commits_and_persists_uploaded() {
        let dir = TempDir::new().unwrap();
        let backend = Arc::new(MockMobileBackend::default());
        let gp = MockMobileBackend::client(Arc::clone(&backend));
        let shutdown = Arc::new(GracefulShutdown::new());
        let (ctx, db, post_batch, album_num) =
            make_split_ctx(dir.path(), gp, &shutdown, "AlbHappy");
        let batch = split_test_batch(
            album_num,
            "pid_split",
            "post_split",
            "u100-ppost_split-i01.jpg",
            "AlbHappy",
        );
        commit_prepared_group(&ctx, PreparedGroup::single(batch)).unwrap();
        assert_eq!(backend.committed_items.lock().unwrap().len(), 1);
        let done = db.query_photo_detail("100", "pid_split").unwrap().unwrap();
        assert_eq!(done.item.status, "uploaded");
        post_batch.close(Duration::from_secs(5));
    }

    #[test]
    fn split_single_batch_force_stop_persists_attach_pending_keys() {
        let dir = TempDir::new().unwrap();
        let backend = Arc::new(MockMobileBackend::default());
        let shutdown = Arc::new(GracefulShutdown::new());
        let gp = trigger_client(Arc::clone(&backend), &shutdown, true);
        let (ctx, db, post_batch, album_num) =
            make_split_ctx(dir.path(), gp, &shutdown, "AlbForce");
        let batch = split_test_batch(
            album_num,
            "pid_force",
            "post_split",
            "u100-ppost_split-i01.jpg",
            "AlbForce",
        );
        commit_prepared_group(&ctx, PreparedGroup::single(batch)).unwrap();
        assert_eq!(backend.committed_items.lock().unwrap().len(), 1);
        let saved = db.query_photo_detail("100", "pid_force").unwrap().unwrap();
        assert_eq!(saved.item.status, "pending");
        assert_eq!(saved.item.attempts, 0);
        assert!(
            saved.media_key.is_some(),
            "committed key must survive force stop: {saved:?}"
        );
        assert!(saved.item.last_error.is_some());
        post_batch.close(Duration::from_secs(5));
    }

    #[test]
    fn split_single_batch_graceful_stop_settles_uploaded() {
        let dir = TempDir::new().unwrap();
        let backend = Arc::new(MockMobileBackend::default());
        let shutdown = Arc::new(GracefulShutdown::new());
        let gp = trigger_client(Arc::clone(&backend), &shutdown, false);
        let (ctx, db, post_batch, album_num) =
            make_split_ctx(dir.path(), gp, &shutdown, "AlbGrace");
        let batch = split_test_batch(
            album_num,
            "pid_grace",
            "post_split",
            "u100-ppost_split-i01.jpg",
            "AlbGrace",
        );
        commit_prepared_group(&ctx, PreparedGroup::single(batch)).unwrap();
        assert_eq!(backend.committed_items.lock().unwrap().len(), 1);
        let done = db.query_photo_detail("100", "pid_grace").unwrap().unwrap();
        assert_eq!(done.item.status, "uploaded");
        post_batch.close(Duration::from_secs(5));
    }

    #[test]
    fn split_single_batch_reuses_staged_tickets_without_reupload() {
        use w2g_gphotos::rpc::client::StagedUpload;
        use w2g_gphotos::uploader::StagedBatch;

        let dir = TempDir::new().unwrap();
        let backend = Arc::new(MockMobileBackend::default());
        backend
            .upload_results
            .lock()
            .unwrap()
            .push(Err(RpcError::Other(
                "must not re-upload staged item".to_owned(),
            )));
        let gp = MockMobileBackend::client(Arc::clone(&backend));
        let shutdown = Arc::new(GracefulShutdown::new());
        let (ctx, db, post_batch, album_num) =
            make_split_ctx(dir.path(), gp, &shutdown, "AlbStaged");
        let mut batch = split_test_batch(
            album_num,
            "pid_staged",
            "post_split",
            "u100-ppost_split-i01.jpg",
            "AlbStaged",
        );
        batch.results[0].sha1 = Some(b"hash-staged".to_vec());
        batch.staged = Some(StagedBatch {
            staged: StagedUpload {
                uploaded_items: HashMap::new(),
                staged_commits: vec![CommitItem {
                    ticket: ScottyTicket::default(),
                    file_name: "u100-ppost_split-i01.jpg".to_owned(),
                    sha1_hash: b"hash-staged".to_vec(),
                    upload_timestamp: None,
                    caption: None,
                }],
                item_errors: HashMap::new(),
            },
            started_at: Instant::now(),
        });
        commit_prepared_group(&ctx, PreparedGroup::single(batch)).unwrap();
        assert_eq!(backend.committed_items.lock().unwrap().len(), 1);
        assert_eq!(backend.upload_results.lock().unwrap().len(), 1);
        let done = db.query_photo_detail("100", "pid_staged").unwrap().unwrap();
        assert_eq!(done.item.status, "uploaded");
        post_batch.close(Duration::from_secs(5));
    }

    #[test]
    fn split_single_batch_rpc_failure_finalizes_failed() {
        use w2g_core::models::PhotoStatus;
        use w2g_db::records::PhotoRecord;
        use w2g_gphotos::dedup::sha1_bytes_to_dedup_key;

        let dir = TempDir::new().unwrap();
        let backend = Arc::new(MockMobileBackend::default());
        backend
            .auth_expire_on_attach_from_call
            .store(1, Ordering::SeqCst);
        let gp = MockMobileBackend::client(Arc::clone(&backend));
        let shutdown = Arc::new(GracefulShutdown::new());
        let (ctx, db, post_batch, album_num) = make_split_ctx(dir.path(), gp, &shutdown, "AlbFail");
        // Seed an attach-pending row so the worker takes the recovered-attach
        // branch, whose attach failure propagates as Err (per-item upload
        // errors are swallowed into UploadResult instead).
        let mut seed = PhotoRecord::new("pid_rpcfail", "post_split", PhotoStatus::Pending);
        seed.media_key = Some("mk-existing".to_owned());
        seed.dedup_key = Some(sha1_bytes_to_dedup_key(b"hash-rpcfail"));
        seed.last_error = Some(w2g_core::constants::ATTACH_PENDING_ERROR.to_owned());
        db.photos
            .record_batch_sync(
                "100",
                i64::from(album_num),
                &["post_split".to_owned()],
                &[seed],
                Some("AlbFail"),
                &[PostRecord::new("post_split")],
            )
            .unwrap();
        let mut batch = split_test_batch(
            album_num,
            "pid_rpcfail",
            "post_split",
            "u100-ppost_split-i01.jpg",
            "AlbFail",
        );
        batch.results[0].sha1 = Some(b"hash-rpcfail".to_vec());
        db.albums.set_album_id("AlbFail", "existing-alb").unwrap();
        let res = commit_prepared_group(&ctx, PreparedGroup::single(batch));
        assert!(res.is_err(), "worker RPC failure must surface: {res:?}");
        let saved = db
            .query_photo_detail("100", "pid_rpcfail")
            .unwrap()
            .unwrap();
        assert_eq!(saved.item.status, "pending");
        assert_eq!(saved.media_key.as_deref(), Some("mk-existing"));
        let (in_flight_batches, posts_empty) = ctx.with_album_states(|albums| {
            (
                albums[0].in_flight_batches,
                albums[0].in_flight_posts.is_empty(),
            )
        });
        assert_eq!(in_flight_batches, 0);
        assert!(posts_empty);
        post_batch.close(Duration::from_secs(5));
    }
}
