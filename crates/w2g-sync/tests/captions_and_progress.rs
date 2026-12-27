//! Offline tests for caption formatting, metadata backlog repair, progress reporting, CPU limiter, and pHash config validation.

#[cfg(test)]
mod support;

#[cfg(test)]
mod tests {
    use std::collections::HashMap;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::time::Duration;

    use tempfile::TempDir;
    use w2g_core::datetime::local_now;
    use w2g_core::models::{CaptionStatus, PhotoStatus};
    use w2g_db::records::{PhotoRecord, PostRecord};
    use w2g_gphotos::metadata::tasks::MetadataEntry;
    use w2g_sync::commit::caption_format::{
        DEFAULT_CAPTION_MAX_LENGTH, apply_captions_for_photos, build_caption, format_posted_at,
        make_caption_entry, sync_missing_captions, weibo_post_url,
    };
    use w2g_sync::commit::metadata::{
        BatchMetadataInput, DbMetadataStore, PostMeta, apply_batch_metadata,
    };
    use w2g_sync::cpu::{
        CpuLimiter, default_cpu_permits, lower_current_thread_priority, resolve_cpu_permits,
    };
    use w2g_sync::models::SyncStats;
    use w2g_sync::progress::counters::{BatchProgress, RunActivity};
    use w2g_sync::progress::report::ProgressReporter;
    use w2g_sync::progress::snapshot::{BatchSnapshot, format_duration};
    use w2g_sync::sync_run::sync_missing_metadata;

    use crate::support::{MockRpcBackend, temp_settings_and_db};
    #[test]
    fn build_caption_preserves_footer_and_weibo_timestamps() {
        assert_eq!(format_posted_at(Some("")), None);
        assert_eq!(
            format_posted_at(Some("unknown")).as_deref(),
            Some("unknown")
        );
        assert_eq!(
            format_posted_at(Some("2026-04-12T10:30:00+08:00")).as_deref(),
            Some("2026-04-12 10:30")
        );
        assert_eq!(
            format_posted_at(Some("2026-04-12T02:30:00Z")).as_deref(),
            Some("2026-04-12 10:30")
        );
        assert_eq!(
            format_posted_at(Some("2026-04-12 02:30:00")).as_deref(),
            Some("2026-04-12 10:30")
        );
        assert_eq!(
            weibo_post_url(Some("123456"), Some("AbCdEf")).as_deref(),
            Some("https://weibo.com/123456/AbCdEf")
        );

        let full = build_caption(
            Some("Hello Weibo"),
            Some("2026-04-12 10:30"),
            Some("iPhone 16 Pro"),
            Some("https://weibo.com/123456/AbCdEf"),
            DEFAULT_CAPTION_MAX_LENGTH,
        );
        assert_eq!(
            full,
            "Hello Weibo\n\n—\niPhone 16 Pro · 2026-04-12 10:30\nhttps://weibo.com/123456/AbCdEf"
        );

        let long_body = "a".repeat(2000);
        let truncated = build_caption(
            Some(&long_body),
            Some("2026-04-12 10:30"),
            Some("Weibo"),
            Some("https://weibo.com/1/X"),
            100,
        );
        assert!(truncated.chars().count() <= 100);
        assert!(truncated.ends_with("https://weibo.com/1/X"));
        assert!(truncated.contains('…'));

        assert_eq!(build_caption(None, None, None, None, 1000), "");
    }

    #[test]
    fn queued_captions_keep_the_owner_of_each_post() {
        let dir = TempDir::new().unwrap();
        let (_, db) = temp_settings_and_db(dir.path(), vec![]);
        for (uid, content) in [("100", "first caption"), ("200", "second caption")] {
            let mut post = PostRecord::new("shared");
            post.content = Some(content.to_owned());
            db.discovery
                .add_pending(uid, &["shared"], &[], &[post])
                .unwrap();
        }
        let first = ("100".to_owned(), "shared".to_owned());
        let second = ("200".to_owned(), "shared".to_owned());
        let missing = ("100".to_owned(), "absent".to_owned());
        let captions = w2g_sync::scheduler::queue::build_album_captions(
            &db,
            &[second.clone(), first.clone(), missing, first.clone()],
        )
        .unwrap();
        assert_eq!(
            captions,
            HashMap::from([
                (first, "first caption".to_owned()),
                (second, "second caption".to_owned()),
            ])
        );
    }

    #[test]
    fn caption_repair_and_batch_metadata_apply_and_skip_empty() {
        let dir = TempDir::new().unwrap();
        let (_settings, db) =
            temp_settings_and_db(dir.path(), vec![("Alb".to_owned(), vec!["u1".to_owned()])]);

        let mut post_full = PostRecord::new("p1");
        post_full.content = Some("Nice portrait".to_owned());
        post_full.bid = Some("BID1".to_owned());
        let post_empty = PostRecord::new("p2");

        let mut photo1 = PhotoRecord::new("pid1", "p1", PhotoStatus::Uploaded);
        photo1.media_key = Some("mk1".to_owned());
        photo1.dedup_key = Some("dk1".to_owned());
        photo1.photo_score = 90.0;
        let mut photo2 = PhotoRecord::new("pid2", "p2", PhotoStatus::Uploaded);
        photo2.media_key = Some("mk2".to_owned());
        photo2.dedup_key = Some("dk2".to_owned());
        photo2.photo_score = 50.0;

        db.photos
            .record_batch_sync(
                "u1",
                1,
                &["p1".to_owned(), "p2".to_owned()],
                &[photo1, photo2],
                Some("Alb"),
                &[post_full, post_empty],
            )
            .unwrap();

        let backend = Arc::new(MockRpcBackend::default());
        let gp = MockRpcBackend::client(Arc::clone(&backend));
        let store = DbMetadataStore(&db);

        let applied = sync_missing_captions(&gp, &store, 0, None, 2).unwrap();
        assert_eq!(applied, 1);
        assert_eq!(backend.captioned_items.lock().unwrap().len(), 1);
        assert_eq!(db.metadata.count_photos_needing_caption().unwrap(), 0);

        // Direct apply_captions_for_photos and apply_batch_metadata paths.
        let entries = vec![make_caption_entry(
            "u1",
            "pid1",
            "dk1",
            Some("Direct caption"),
            Some("2026-04-12T10:30:00+08:00"),
            Some("iPhone"),
            Some("BID1"),
        )];
        let direct_applied = apply_captions_for_photos(&gp, &store, &entries, None, 2).unwrap();
        assert_eq!(direct_applied, 1);

        let mut post_meta = HashMap::new();
        post_meta.insert(
            "p1".to_owned(),
            PostMeta {
                content: Some("Batch caption".to_owned()),
                posted_at: None,
                source: None,
                bid: Some("BID1".to_owned()),
            },
        );
        let (caps, favs) = apply_batch_metadata(
            &gp,
            &store,
            BatchMetadataInput {
                uid: "u1",
                photos: &[MetadataEntry {
                    pid: "pid1".to_owned(),
                    post_id: "p1".to_owned(),
                    dedup_key: "dk1".to_owned(),
                    photo_score: 90.0,
                    caption_applied: false,
                }],
                post_meta: &post_meta,
                favorite_min_score: Some(80.0),
                stop_event: None,
                workers: 2,
            },
        )
        .unwrap();
        assert_eq!((caps, favs), (1, 1));
        assert!(
            backend
                .captioned_items
                .lock()
                .unwrap()
                .iter()
                .any(|(key, caption)| key == "dk1" && caption.starts_with("Batch caption"))
        );
        assert_eq!(
            backend.favorited_keys.lock().unwrap().as_slice(),
            &[("dk1".into(), true)]
        );
    }

    #[test]
    fn caption_retry_updates_only_the_owner_whose_request_failed() {
        let dir = TempDir::new().unwrap();
        let (_, db) = temp_settings_and_db(dir.path(), vec![]);
        for (uid, key) in [("100", "retry-key"), ("200", "applied-key")] {
            let mut post = PostRecord::new("post");
            post.content = Some(format!("caption for {uid}"));
            let mut photo = PhotoRecord::new("same-pid", "post", PhotoStatus::Uploaded);
            photo.media_key = Some(format!("media-{uid}"));
            photo.dedup_key = Some(key.into());
            db.photos
                .record_batch_sync(uid, 1, &["post"], &[photo], None, &[post])
                .unwrap();
        }
        let backend = Arc::new(MockRpcBackend::default());
        *backend.rejected_caption_key.lock().unwrap() = Some("retry-key".into());
        let gp = MockRpcBackend::client(Arc::clone(&backend));
        let sync = || sync_missing_captions(&gp, &DbMetadataStore(&db), 0, None, 1).unwrap();
        let state = |uid| {
            let photo = db.query_photo_detail(uid, "same-pid").unwrap().unwrap();
            (photo.item.caption_status, photo.caption_attempts)
        };

        assert_eq!(sync(), 1);
        assert_eq!(state("100"), ("failed".into(), 1));
        assert_eq!(state("200"), ("applied".into(), 1));
        *backend.rejected_caption_key.lock().unwrap() = None;
        assert_eq!(sync(), 1);
        assert_eq!(state("100"), ("applied".into(), 2));
        assert_eq!(state("200"), ("applied".into(), 1));
        assert_eq!(
            backend.captioned_items.lock().unwrap().as_slice(),
            &[
                ("applied-key".into(), "caption for 200".into()),
                ("retry-key".into(), "caption for 100".into())
            ]
        );
    }

    #[test]
    fn progress_trackers_and_readonly_reporter() {
        assert_eq!(format_duration(9.0), "9s");
        assert_eq!(format_duration(252.0), "4m12s");
        assert_eq!(format_duration(7500.0), "2h05m");

        let batch = BatchProgress::new();
        batch.begin("Alb", 1, 2);
        assert_eq!(
            batch.snapshot(),
            Some(BatchSnapshot {
                album: "Alb".to_owned(),
                number: 1,
                total: 2,
            })
        );
        batch.finish();
        assert!(batch.snapshot().is_none());

        let activity = RunActivity::new();
        activity.start_discovery(3);
        activity.mark_uid_discovered();
        let act_snap = activity.snapshot();
        assert!(act_snap.discovering);
        assert_eq!(act_snap.done_uids, 1);
        assert_eq!(act_snap.total_uids, 3);
        activity.finish_discovery();
        assert!(!activity.snapshot().discovering);

        let dir = TempDir::new().unwrap();
        let (_settings, db) = temp_settings_and_db(dir.path(), vec![]);
        let reporter = ProgressReporter::new(&db.db_path, Some(batch), Some(activity), 60.0);
        reporter.start();
        reporter.report(true);
        reporter.report(true);
        reporter.stop();

        // Notifier hooks fire on BatchProgress & RunActivity transitions without double-counting.
        let batch_hits = Arc::new(AtomicUsize::new(0));
        let batch_cb = Arc::clone(&batch_hits);
        let tracked_batch = BatchProgress::with_notifier(Arc::new(move || {
            batch_cb.fetch_add(1, Ordering::SeqCst);
        }));
        tracked_batch.begin("Alb", 2, 5);
        tracked_batch.finish();
        assert_eq!(batch_hits.load(Ordering::SeqCst), 2);

        let act_hits = Arc::new(AtomicUsize::new(0));
        let act_cb = Arc::clone(&act_hits);
        let tracked_act = RunActivity::with_notifier(Arc::new(move || {
            act_cb.fetch_add(1, Ordering::SeqCst);
        }));
        tracked_act.start_discovery(2);
        let stats = SyncStats {
            no_face: 4,
            failed: 1,
            ..Default::default()
        };
        tracked_act.update_from_stats(&stats);
        assert_eq!(tracked_act.snapshot().photos_rejected, 4);
        assert_eq!(tracked_act.snapshot().photos_failed, 1);
        tracked_act.finish_discovery();
        assert_eq!(act_hits.load(Ordering::SeqCst), 3);
    }

    #[test]
    fn sync_missing_metadata_defers_and_applies_backlog() {
        let dir = TempDir::new().unwrap();
        let (mut settings, db) =
            temp_settings_and_db(dir.path(), vec![("Alb".to_owned(), vec!["100".to_owned()])]);
        settings.favorites.min_score = 75.0;

        let mut post = PostRecord::new("p1");
        post.content = Some("Hello Weibo".to_owned());
        post.posted_at = Some(local_now().strftime("%Y-%m-%dT%H:%M:%S%:z").to_string());
        let photo = PhotoRecord {
            pid: "pid1".to_owned(),
            post_id: "p1".to_owned(),
            status: PhotoStatus::Uploaded,
            media_key: Some("mk1".to_owned()),
            taken_at: None,
            photo_score: 85.0,
            filename: Some("u100-pp1-i01.jpg".to_owned()),
            ext: ".jpg".to_owned(),
            pic_idx: 1,
            total_pics: 1,
            taken_ts: Some(1_700_000_000.0),
            live_video_url: None,
            phash: Some(1),
            width: Some(500),
            height: Some(500),
            face_count: Some(1),
            face_confidence: Some(0.9),
            face_box_norm: None,
            live_embedded: false,
            live_bytes: None,
            final_bytes: Some(1024),
            screen_version: Some(1),
            mux_version: None,
            dedup_key: Some("dk_photo_1".to_owned()),
            caption_status: CaptionStatus::Pending,
            last_error: None,
        };
        db.photos
            .record_batch_sync("100", 1, &["p1".to_owned()], &[photo], Some("Alb"), &[post])
            .unwrap();

        let backend = Arc::new(MockRpcBackend::default());
        let gp = MockRpcBackend::client(Arc::clone(&backend));
        let deferred = sync_missing_metadata(&settings, &db, &gp, None, 10, true)
            .unwrap()
            .expect("deferred backlog populated");
        assert_eq!(deferred.captions.len(), 1);
        assert_eq!(deferred.favorites.len(), 1);
        assert_eq!(
            *backend.captioned_items.lock().unwrap(),
            Vec::<(String, String)>::new()
        );

        assert!(
            sync_missing_metadata(&settings, &db, &gp, None, 10, false)
                .unwrap()
                .is_none()
        );
        assert_eq!(backend.captioned_items.lock().unwrap().len(), 1);
        assert_eq!(
            *backend.favorited_keys.lock().unwrap(),
            vec![("dk_photo_1".to_owned(), true)]
        );
    }

    #[test]
    fn cpu_limiter_caps_concurrent_permits() {
        let limiter = Arc::new(CpuLimiter::new(2));
        let active = Arc::new(AtomicUsize::new(0));
        let peak = Arc::new(AtomicUsize::new(0));

        std::thread::scope(|scope| {
            for _ in 0..6 {
                let limiter_c = Arc::clone(&limiter);
                let active_c = Arc::clone(&active);
                let peak_c = Arc::clone(&peak);
                scope.spawn(move || {
                    let _permit = limiter_c.acquire();
                    let cur = active_c.fetch_add(1, Ordering::SeqCst) + 1;
                    peak_c.fetch_max(cur, Ordering::SeqCst);
                    std::thread::sleep(Duration::from_millis(15));
                    active_c.fetch_sub(1, Ordering::SeqCst);
                });
            }
        });

        assert_eq!(active.load(Ordering::SeqCst), 0);
        assert!(peak.load(Ordering::SeqCst) <= 2);

        lower_current_thread_priority();
        assert!((2..=3).contains(&default_cpu_permits()));
        assert_eq!(resolve_cpu_permits(0), default_cpu_permits());
        assert_eq!(resolve_cpu_permits(3), 3);
    }

    #[test]
    fn load_album_index_surfaces_invalid_phash_config() {
        let dir = TempDir::new().unwrap();
        let (mut settings, db) = temp_settings_and_db(dir.path(), vec![]);
        settings.phash.same_uid_threshold = 10;
        settings.phash.cross_uid_threshold = 2;
        let filters = w2g_sync::models::AlbumFilters::from_settings(&settings);
        let err = w2g_sync::sync_run::load_album_index(&db, "Alb", &filters).unwrap_err();
        assert!(
            matches!(err, w2g_sync::SyncError::Validation(_)),
            "unexpected error: {err}"
        );
    }
}
