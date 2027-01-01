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
        settings.metadata_mode = w2g_core::config_profiles::MetadataMode::Original;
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
        // Startup retries are disabled for this exact drain. A pre-existing
        // displaced receipt must stay pending, unlike a new winning replacement.
        db.photos
            .record_batch_sync(
                "100",
                1,
                &["prior_receipt"],
                &[make_uploaded_record(
                    "prior_receipt",
                    "prior_receipt",
                    "prior_media",
                    "prior_key",
                    None,
                    None,
                )],
                Some(album),
                &[],
            )
            .unwrap();
        let note = format!("{DISPLACED_TRASH_PENDING_PREFIX}Prior replacement");
        db.photos
            .mark_replaced_batch(&[("100", "prior_receipt")], &note)
            .unwrap();
        let previous = db.photos.pending_displaced_trash_targets().unwrap();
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
            SyncRunOptions {
                skip_discovery: true,
                skip_startup_metadata: true,
                ..SyncRunOptions::default()
            },
        )
        .unwrap();
        let old = db.query_photo_detail("200", "scoped_old").unwrap().unwrap();
        let trash = backend.trashed_keys.lock().unwrap();
        assert_eq!(
            db.photos.pending_displaced_trash_targets().unwrap(),
            previous
        );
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

fn seed_late_duplicate(db: &w2g_db::SyncDatabase, album: &str, post_id: &str, late: PendingPhoto) {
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
