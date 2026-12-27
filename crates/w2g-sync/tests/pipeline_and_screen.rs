//! Offline unit and integration tests for `w2g_sync::discovery` and `w2g_sync::screen`.

#[cfg(test)]
mod support;

#[cfg(test)]
mod tests {
    use std::collections::HashSet;
    use std::sync::Mutex;

    use tempfile::TempDir;
    use w2g_core::datetime::{ArchiveTimestamp, parse_offset_datetime};
    use w2g_core::models::{CaptionStatus, PhotoStatus, PostStatus};
    use w2g_core::shutdown::StopEvent;
    use w2g_media::face_filter::FaceVerdict;
    use w2g_media::phash::compute_phash_from_bytes;
    use w2g_media::phash_index::AlbumHashIndex;
    use w2g_sync::SyncError;
    use w2g_sync::discovery::candidates::{
        candidate_from_pending, collect_candidates, pending_from_candidates, post_record_from_post,
    };
    use w2g_sync::discovery::watch::WatchBatch;
    use w2g_sync::discovery::{
        DiscoveryEnv, WALL_KNOWN_STREAK_LIMIT, discover_pages, discover_uid, open_discovery_state,
        retry_discovery_failures,
    };
    use w2g_sync::models::{Candidate, ScreenOutcome, SyncStats};
    use w2g_sync::ports::{FaceAnalyzer, MediaDownloader};
    use w2g_sync::screen::candidate::process_candidate;
    use w2g_sync::screen::live::mux_live_photo;
    use w2g_weibo::cdn::MediaFetchError;
    use w2g_weibo::models::{ImageWallItem, Post, WeiboError};

    use crate::support::{
        MockFaceAnalyzer, MockMedia, MockWeibo, default_screen_filters, make_test_jpeg,
        screening_ctx, temp_settings_and_db,
    };

    fn dt(iso: &str) -> ArchiveTimestamp {
        parse_offset_datetime(iso).expect("valid rfc3339")
    }

    #[test]
    fn collect_candidates_reverses_timestamps_and_merges_live_urls() {
        let p_valid_a = Post {
            id: "post_a".to_owned(),
            is_original: true,
            created_at: Some(dt("2026-01-01T12:00:00+08:00")),
            pic_urls: vec![
                "https://wx1.sinaimg.cn/orj360/pid1.jpg".to_owned(),
                "https://wx1.sinaimg.cn/orj360/pid2.jpg".to_owned(),
            ],
            ..Post::default()
        };
        let mut p_valid_b = Post {
            id: "post_b".to_owned(),
            is_original: true,
            created_at: Some(dt("2026-01-01T12:05:00+08:00")),
            pic_urls: vec!["https://wx1.sinaimg.cn/orj360/pid2.jpg".to_owned()],
            ..Post::default()
        };
        p_valid_b.live_photo_urls.insert(
            "pid2".to_owned(),
            "https://video.weibo.com/live/pid2.mov".to_owned(),
        );

        let rec = post_record_from_post(&p_valid_b, PostStatus::Pending);
        assert_eq!(rec.post_id, "post_b");
        assert_eq!(rec.pic_count, 1);
        assert_eq!(rec.live_count, 1);

        let cands = collect_candidates(&[p_valid_a, p_valid_b], &HashSet::new());
        assert_eq!(cands.len(), 2);
        assert_eq!(cands[0].pid, "pid1");
        assert_eq!(cands[1].pid, "pid2");
        assert!(cands[0].post_ts.unwrap() > cands[1].post_ts.unwrap());
        assert_eq!(
            cands[1].live_video_url.as_deref(),
            Some("https://video.weibo.com/live/pid2.mov")
        );
    }

    #[test]
    fn candidate_timestamp_archive_roundtrip_preserves_subseconds_and_order() {
        let post = Post {
            id: "synth_post".to_owned(),
            created_at: Some(dt("1970-01-01T07:59:59.1234+08:00")),
            is_original: true,
            pic_urls: ["synth1", "synth2", "synth3"]
                .map(|pid| format!("https://wx1.sinaimg.cn/large/{pid}.jpg"))
                .to_vec(),
            ..Post::default()
        };
        let record = post_record_from_post(&post, PostStatus::Pending);
        assert_eq!(
            record.posted_at.as_deref(),
            Some("1970-01-01T07:59:59.123400+08:00")
        );
        assert_eq!(
            record.posted_ts.map(f64::to_bits),
            Some((-1.0_f64 + 123_400_000.0 / 1e9).to_bits())
        );

        let candidates = collect_candidates(&[post], &HashSet::new());
        let pending = pending_from_candidates(&candidates);
        assert_eq!(candidates.len(), 3);
        for ((candidate, row), (wire, epoch)) in candidates.iter().zip(&pending).zip([
            ("1970-01-01T08:00:01.123400+08:00", 1.0_f64),
            ("1970-01-01T08:00:00.123400+08:00", 0.0),
            ("1970-01-01T07:59:59.123400+08:00", -1.0),
        ]) {
            let expected_bits = (epoch + 123_400_000.0 / 1e9).to_bits();
            assert_eq!(candidate.post_ts.map(f64::to_bits), Some(expected_bits));
            assert_eq!(row.taken_ts.map(f64::to_bits), Some(expected_bits));
            assert_eq!(row.taken_at.as_deref(), Some(wire));
            let serialized = serde_json::to_value(candidate).unwrap();
            assert_eq!(serialized["created_at"], wire);
            assert_eq!(
                serde_json::from_value::<Candidate>(serialized).unwrap(),
                *candidate
            );
            let restored = candidate_from_pending(row, None);
            assert_eq!(restored.created_at, candidate.created_at);
            assert_eq!(
                restored
                    .created_at
                    .map(ArchiveTimestamp::to_rfc3339)
                    .as_deref(),
                Some(wire)
            );
            assert_eq!(restored.post_ts.map(f64::to_bits), Some(expected_bits));
        }
        // Instant equality alone would also accept a normalized UTC offset.
        let normalized_utc = dt("1970-01-01T00:00:01.123400+00:00");
        assert_eq!(Some(normalized_utc), candidates[0].created_at);
        assert_ne!(
            normalized_utc.to_rfc3339(),
            pending[0].taken_at.as_deref().unwrap()
        );

        let mut row = pending[0].clone();
        row.taken_ts = Some(-43.5);
        assert_eq!(
            candidate_from_pending(&row, None).post_ts.map(f64::to_bits),
            Some((-43.5_f64).to_bits())
        );

        let zero = Candidate::new(
            "synth_post",
            "synth",
            "https://wx1.sinaimg.cn/large/synth.jpg",
        )
        .with_created_at(Some(dt("1970-01-01T00:00:00.1Z")));
        assert_eq!(
            serde_json::to_value(&zero).unwrap()["created_at"],
            "1970-01-01T00:00:00.100Z"
        );
        assert_eq!(
            pending_from_candidates(&[zero])[0].taken_at.as_deref(),
            Some("1970-01-01T00:00:00.100+00:00")
        );
        assert_eq!(
            serde_json::to_value(Candidate::default()).unwrap()["created_at"],
            serde_json::Value::Null
        );
    }

    #[test]
    fn archive_out_of_range_picture_order_keeps_source_timestamp() {
        let post = Post {
            id: "synth_post".to_owned(),
            is_original: true,
            created_at: Some(dt("+262142-12-31T23:59:59+00:00")),
            pic_urls: ["synth1", "synth2"]
                .map(|pid| format!("https://wx1.sinaimg.cn/large/{pid}.jpg"))
                .to_vec(),
            ..Post::default()
        };
        let candidates = collect_candidates(std::slice::from_ref(&post), &HashSet::new());
        assert_eq!(candidates.len(), 2);
        assert!(
            candidates
                .iter()
                .all(|candidate| candidate.created_at == post.created_at)
        );
    }

    #[test]
    fn pending_candidates_roundtrip_preserves_order_and_live_url() {
        let cand = Candidate::new("9001", "abc123", "https://wx1.sinaimg.cn/large/abc123.jpg")
            .with_preview_url("https://wx1.sinaimg.cn/mw1024/abc123.jpg")
            .with_position(2, 4)
            .with_created_at(Some(dt("2026-03-10T09:00:05+08:00")))
            .with_live_video_url(Some("https://live.sinaimg.cn/abc123.mov".to_owned()))
            .with_attempts(1);
        let pending = pending_from_candidates(std::slice::from_ref(&cand));
        let back = candidate_from_pending(&pending[0], Some("Hello caption"));
        assert_eq!(back.post_id, cand.post_id);
        assert_eq!(back.pid, cand.pid);
        assert_eq!(back.large_url, "https://wx1.sinaimg.cn/large/abc123.jpg");
        assert_eq!(back.preview_url, "https://wx1.sinaimg.cn/mw1024/abc123.jpg");
        assert_eq!(back.pic_idx, cand.pic_idx);
        assert_eq!(back.total_pics, cand.total_pics);
        assert_eq!(back.live_video_url, cand.live_video_url);
        assert_eq!(back.attempts, 1);
        assert_eq!(back.caption.as_deref(), Some("Hello caption"));

        let mut no_dot = pending[0].clone();
        no_dot.ext = "webp".to_owned();
        let back_no_dot = candidate_from_pending(&no_dot, None);
        assert_eq!(
            back_no_dot.large_url,
            "https://wx1.sinaimg.cn/large/abc123.webp"
        );
        assert_eq!(
            back_no_dot.preview_url,
            "https://wx1.sinaimg.cn/mw1024/abc123.webp"
        );

        let mut blank_ext = pending[0].clone();
        blank_ext.ext = " ".to_owned();
        let back_blank = candidate_from_pending(&blank_ext, None);
        assert_eq!(
            back_blank.large_url,
            "https://wx1.sinaimg.cn/large/abc123.jpg"
        );
        assert_eq!(
            back_blank.preview_url,
            "https://wx1.sinaimg.cn/mw1024/abc123.jpg"
        );
    }

    #[test]
    fn two_stage_preview_rejection_skips_original_download() {
        let dir = TempDir::new().unwrap();
        let (_settings, db) = temp_settings_and_db(dir.path(), vec![]);

        let media = MockMedia::default();
        let preview_url = "https://wx1.sinaimg.cn/mw1024/reject1.jpg";
        let large_url = "https://wx1.sinaimg.cn/large/reject1.jpg";
        media
            .previews
            .lock()
            .unwrap()
            .insert(preview_url.to_owned(), make_test_jpeg(120, 120, 10, 20, 30));

        let face = MockFaceAnalyzer::default();
        face.verdict_by_width
            .lock()
            .unwrap()
            .insert(120, FaceVerdict::NoFace);

        let (ratio, gif) = default_screen_filters();
        let ctx = screening_ctx(&db, &media, &face, &ratio, &gif, None);

        let cand = Candidate::new("p1", "reject1", large_url).with_preview_url(preview_url);
        let out = process_candidate(cand, &ctx);
        assert_eq!(out.result.status, ScreenOutcome::NoFace);
        let urls = media.fetched_urls.lock().unwrap().clone();
        assert_eq!(urls, vec![preview_url.to_owned()]);
    }

    #[test]
    fn higher_quality_candidate_displaces_committed_copy_in_album_index() {
        let dir = TempDir::new().unwrap();
        let (_settings, db) = temp_settings_and_db(dir.path(), vec![]);

        let big_img = image::DynamicImage::ImageRgb8(image::RgbImage::from_fn(320, 320, |x, y| {
            let bx = x / 64;
            let by = y / 64;
            let luma = (((bx * 3 + by * 5 + (bx ^ by)) % 5) * 55 + 20) as u8;
            image::Rgb([luma, luma.wrapping_add(30), 255 - luma])
        }));
        let mut big_jpg = Vec::new();
        big_img
            .write_to(
                &mut std::io::Cursor::new(&mut big_jpg),
                image::ImageFormat::Jpeg,
            )
            .unwrap();
        let small_img = big_img.resize_exact(160, 160, image::imageops::FilterType::Triangle);
        let mut small_jpg = Vec::new();
        small_img
            .write_to(
                &mut std::io::Cursor::new(&mut small_jpg),
                image::ImageFormat::Jpeg,
            )
            .unwrap();
        let small_hash = compute_phash_from_bytes(&small_jpg).unwrap();
        let big_hash = compute_phash_from_bytes(&big_jpg).unwrap();
        assert!(w2g_media::phash_index::hamming_distance(small_hash, big_hash) <= 8);

        let small_rec = w2g_db::records::PhotoRecord {
            pid: "old_pid".to_owned(),
            post_id: "old_post".to_owned(),
            status: PhotoStatus::Uploaded,
            media_key: Some("mk_old".to_owned()),
            dedup_key: Some("dk_old".to_owned()),
            taken_at: Some("2026-01-01T10:00:00+07:00".to_owned()),
            photo_score: 70.0,
            filename: Some("u200-pold_post-i01.jpg".to_owned()),
            ext: ".jpg".to_owned(),
            pic_idx: 1,
            total_pics: 1,
            taken_ts: Some(1_767_236_400.0),
            live_video_url: None,
            phash: Some(small_hash),
            width: Some(160),
            height: Some(160),
            face_count: Some(1),
            face_confidence: Some(0.95),
            face_box_norm: None,
            live_embedded: false,
            live_bytes: None,
            final_bytes: Some(small_jpg.len() as i64),
            screen_version: Some(1),
            mux_version: None,
            caption_status: CaptionStatus::Pending,
            last_error: None,
        };
        db.photos
            .record_batch_sync(
                "200",
                1,
                &["old_post".to_owned()],
                &[small_rec],
                Some("Album A"),
                &[w2g_db::records::PostRecord::new("old_post")],
            )
            .unwrap();

        let index = AlbumHashIndex::new(
            "Album A",
            std::sync::Arc::new(w2g_core::config_profiles::PhashConfig {
                same_uid_threshold: 2,
                cross_uid_threshold: 8,
                same_uid_overrides: std::collections::BTreeMap::default(),
            }),
            true,
            Some(&[(small_hash, "old_pid", Some("200"))]),
        )
        .unwrap();

        let media = MockMedia::default();
        let large_url = "https://wx1.sinaimg.cn/large/new_pid.jpg";
        media
            .originals
            .lock()
            .unwrap()
            .insert(large_url.to_owned(), Ok(Some(big_jpg)));

        let face = MockFaceAnalyzer::default();
        let (ratio, gif) = default_screen_filters();
        let ctx = screening_ctx(&db, &media, &face, &ratio, &gif, Some(&index));

        let cand = Candidate::new("new_post", "new_pid", large_url);
        let mut out = process_candidate(cand, &ctx);
        assert_eq!(out.result.status, ScreenOutcome::Matched);
        assert_eq!(out.result.displaced.len(), 1);
        assert_eq!(out.result.displaced[0].pid, "old_pid");
        assert!(out.reservation.is_some());
        out.reservation.as_mut().unwrap().commit();
    }

    #[test]
    fn process_candidate_does_not_embed_iptc_caption() {
        let dir = TempDir::new().unwrap();
        let (_settings, db) = temp_settings_and_db(dir.path(), vec![]);

        let media = MockMedia::default();
        let jpg = make_test_jpeg(200, 240, 20, 40, 60);
        let url_ok = "https://wx1.sinaimg.cn/large/stage2_ok.jpg";
        let url_big = "https://wx1.sinaimg.cn/large/stage2_big.jpg";
        media
            .originals
            .lock()
            .unwrap()
            .insert(url_ok.to_owned(), Ok(Some(jpg.clone())));
        media
            .originals
            .lock()
            .unwrap()
            .insert(url_big.to_owned(), Ok(Some(jpg)));

        let face = MockFaceAnalyzer::default();
        let (ratio, gif) = default_screen_filters();
        let ctx = screening_ctx(&db, &media, &face, &ratio, &gif, None);

        let cand_ok = Candidate::new("p_ok", "stage2_ok", url_ok)
            .with_caption(Some("Hello Stage 2 🌸".to_owned()));
        let out_ok = process_candidate(cand_ok, &ctx);
        assert_eq!(out_ok.result.status, ScreenOutcome::Matched);
        assert_eq!(
            out_ok.result.cand.caption.as_deref(),
            Some("Hello Stage 2 🌸")
        );
        let data_ok = out_ok.result.data.as_ref().unwrap();
        assert!(!data_ok.windows(14).any(|w| w == b"Photoshop 3.0\x00"));

        let big_cap = "x".repeat(2001);
        let cand_big =
            Candidate::new("p_big", "stage2_big", url_big).with_caption(Some(big_cap.clone()));
        let out_big = process_candidate(cand_big, &ctx);
        assert_eq!(out_big.result.status, ScreenOutcome::Matched);
        assert_eq!(
            out_big.result.cand.caption.as_deref(),
            Some(big_cap.as_str())
        );
        let data_big = out_big.result.data.as_ref().unwrap();
        assert!(!data_big.windows(14).any(|w| w == b"Photoshop 3.0\x00"));
    }

    #[test]
    fn build_captions_by_post_keeps_empty_posts() {
        let mut raw = std::collections::HashMap::new();
        raw.insert(
            "p_empty".to_owned(),
            w2g_db::records::PostMetadataRow {
                post_id: "p_empty".to_owned(),
                content: None,
                posted_at: None,
                source: None,
                bid: None,
            },
        );
        raw.insert(
            "p_full".to_owned(),
            w2g_db::records::PostMetadataRow {
                post_id: "p_full".to_owned(),
                content: Some("Weibo text".to_owned()),
                posted_at: None,
                source: None,
                bid: Some("BID1".to_owned()),
            },
        );
        let out = w2g_sync::scheduler::queue::build_captions_by_post("100", &raw);
        assert_eq!(out.get("p_empty").map(String::as_str), Some(""));
        assert!(
            out.get("p_full").is_some_and(
                |c| c.contains("Weibo text") && c.contains("https://weibo.com/100/BID1")
            )
        );
    }

    #[test]
    fn discovery_resumes_cursor_handles_failures_and_aborts_on_login_required() {
        let dir = TempDir::new().unwrap();
        let (_settings, db) = temp_settings_and_db(dir.path(), vec![]);
        let weibo = MockWeibo::default();

        weibo.wall_pages.lock().unwrap().insert(
            "100".to_owned(),
            vec![
                (
                    None,
                    vec![wall_item("p_new"), wall_item("p_perm")],
                    Some("cur_2".to_owned()),
                ),
                (
                    Some("cur_2".to_owned()),
                    vec![wall_item("p_trans"), wall_item("p_old")],
                    None,
                ),
            ],
        );
        weibo.posts.lock().unwrap().insert(
            "p_new".to_owned(),
            Ok(Post {
                id: "p_new".to_owned(),
                created_at: Some(dt("2026-02-01T10:00:00+08:00")),
                pic_urls: vec!["https://wx1.sinaimg.cn/large/n1.jpg".to_owned()],
                ..Post::default()
            }),
        );
        weibo
            .posts
            .lock()
            .unwrap()
            .insert("p_perm".to_owned(), Err(WeiboError::parse("deleted post")));
        weibo.posts.lock().unwrap().insert(
            "p_trans".to_owned(),
            Err(WeiboError::network_with("502 bad gateway", None, Some(502))),
        );
        weibo.posts.lock().unwrap().insert(
            "p_old".to_owned(),
            Ok(Post {
                id: "p_old".to_owned(),
                created_at: Some(dt("2026-01-15T10:00:00+08:00")),
                pic_urls: vec!["https://wx1.sinaimg.cn/large/o1.jpg".to_owned()],
                ..Post::default()
            }),
        );

        let env = DiscoveryEnv {
            db: &db,
            weibo: &weibo,
            stop_event: None,
            on_page_committed: None,
            sleep_enabled: false,
        };

        let mut stats = SyncStats::default();
        let st1 = discover_uid(&env, "100", "User100", &mut stats, None, Some(1)).unwrap();
        assert_eq!(st1.next_cursor.as_deref(), Some("cur_2"));
        assert!(!st1.is_exhausted());
        assert_eq!(db.discovery.count_pending_photos(Some("100")).unwrap(), 1);
        assert_eq!(
            db.discovery.get_discovery_failure_ids("100").unwrap(),
            Vec::<String>::new()
        );

        let st2 = discover_uid(&env, "100", "User100", &mut stats, None, None).unwrap();
        assert!(st2.is_exhausted());
        assert_eq!(db.discovery.count_pending_photos(Some("100")).unwrap(), 2);
        assert_eq!(
            db.discovery.get_discovery_failure_ids("100").unwrap(),
            vec!["p_trans".to_owned()]
        );

        weibo.posts.lock().unwrap().insert(
            "p_trans".to_owned(),
            Ok(Post {
                id: "p_trans".to_owned(),
                created_at: Some(dt("2026-01-20T10:00:00+08:00")),
                pic_urls: vec!["https://wx1.sinaimg.cn/large/t1.jpg".to_owned()],
                ..Post::default()
            }),
        );
        let mut disc_state = open_discovery_state(&db, "100", "User100").unwrap();
        retry_discovery_failures(&env, &mut disc_state).unwrap();
        assert_eq!(
            db.discovery.get_discovery_failure_ids("100").unwrap(),
            Vec::<String>::new()
        );
        assert_eq!(db.discovery.count_pending_photos(Some("100")).unwrap(), 3);

        db.discovery
            .record_discovery_page("999", &["known"], &[], None, true, &[])
            .unwrap();
        db.discovery
            .record_discovery_failures("999", &[("prior", "committed page")])
            .unwrap();
        weibo.wall_pages.lock().unwrap().insert(
            "999".to_owned(),
            vec![(None, vec![wall_item("restricted"), wall_item("x1")], None)],
        );
        weibo.posts.lock().unwrap().insert(
            "restricted".to_owned(),
            Err(WeiboError::visitor_restricted("unavailable")),
        );
        weibo.posts.lock().unwrap().insert(
            "x1".to_owned(),
            Err(WeiboError::login_required("expired cookies")),
        );
        let mut login_state = open_discovery_state(&db, "999", "U999").unwrap();
        let stop = StopEvent::new();
        let stop_env = DiscoveryEnv {
            db: &db,
            weibo: &weibo,
            stop_event: Some(&stop),
            on_page_committed: None,
            sleep_enabled: false,
        };
        let err = discover_pages(&stop_env, &mut login_state, &mut stats, None, None).unwrap_err();
        assert!(matches!(err, SyncError::LoginRequired(_)));
        assert_eq!(
            db.discovery.get_discovery_failure_ids("999").unwrap(),
            ["prior"]
        );
    }

    #[test]
    fn discovery_retry_clears_only_permanent_failures() {
        let dir = TempDir::new().unwrap();
        let (_settings, db) = temp_settings_and_db(dir.path(), vec![]);
        db.discovery
            .record_discovery_page("100", &["known"], &[], None, true, &[])
            .unwrap();
        db.discovery
            .record_discovery_failures(
                "100",
                &[
                    ("temporary", "earlier failure"),
                    ("deleted", "earlier failure"),
                    ("restricted", "earlier failure"),
                ],
            )
            .unwrap();

        let weibo = MockWeibo::default();
        weibo.posts.lock().unwrap().extend([
            (
                "temporary".to_owned(),
                Err(WeiboError::network_with(
                    "temporary gateway error",
                    None,
                    Some(502),
                )),
            ),
            ("deleted".to_owned(), Err(WeiboError::parse("deleted post"))),
            (
                "restricted".to_owned(),
                Err(WeiboError::visitor_restricted("login required for post")),
            ),
        ]);
        let env = DiscoveryEnv {
            db: &db,
            weibo: &weibo,
            stop_event: None,
            on_page_committed: None,
            sleep_enabled: false,
        };

        let mut state = open_discovery_state(&db, "100", "U100").unwrap();
        retry_discovery_failures(&env, &mut state).unwrap();
        let mut remaining = db.discovery.get_discovery_failure_ids("100").unwrap();
        remaining.sort_unstable();
        assert_eq!(remaining, ["restricted", "temporary"]);
        assert_eq!(db.discovery.count_pending_photos(Some("100")).unwrap(), 0);

        weibo.posts.lock().unwrap().insert(
            "temporary".to_owned(),
            Ok(Post {
                id: "temporary".to_owned(),
                user_id: "100".to_owned(),
                is_original: true,
                pic_urls: vec!["https://example.test/photos/recovered.jpg".to_owned()],
                ..Post::default()
            }),
        );
        let mut state = open_discovery_state(&db, "100", "U100").unwrap();
        retry_discovery_failures(&env, &mut state).unwrap();
        assert_eq!(
            db.discovery.get_discovery_failure_ids("100").unwrap(),
            ["restricted"]
        );
        assert_eq!(db.discovery.count_pending_photos(Some("100")).unwrap(), 1);
    }

    #[test]
    fn discovery_defers_visitor_restricted_posts_to_failures_and_recovers_after_login() {
        let dir = TempDir::new().unwrap();
        let (_settings, db) = temp_settings_and_db(dir.path(), vec![]);
        let weibo = MockWeibo::default();

        let wall_item = |post_id: &str| ImageWallItem {
            post_id: post_id.to_owned(),
            pid_hint: None,
        };
        weibo.wall_pages.lock().unwrap().insert(
            "777".to_owned(),
            vec![(
                None,
                vec![wall_item("v_restricted"), wall_item("v_public")],
                None,
            )],
        );
        weibo.posts.lock().unwrap().insert(
            "v_restricted".to_owned(),
            Err(WeiboError::visitor_restricted("VIP post requires login")),
        );
        weibo.posts.lock().unwrap().insert(
            "v_public".to_owned(),
            Ok(Post {
                id: "v_public".to_owned(),
                created_at: Some(dt("2026-03-01T10:00:00+08:00")),
                pic_urls: vec!["https://wx1.sinaimg.cn/large/vp1.jpg".to_owned()],
                ..Post::default()
            }),
        );

        let env = DiscoveryEnv {
            db: &db,
            weibo: &weibo,
            stop_event: None,
            on_page_committed: None,
            sleep_enabled: false,
        };
        let mut stats = SyncStats::default();
        let outcome = discover_uid(&env, "777", "U777", &mut stats, None, None).unwrap();
        assert!(outcome.is_exhausted());
        assert_eq!(db.discovery.count_pending_photos(Some("777")).unwrap(), 1);
        assert_eq!(
            db.discovery.get_discovery_failure_ids("777").unwrap(),
            vec!["v_restricted".to_owned()]
        );
        assert!(!outcome.seen_post_ids.contains("v_restricted"));

        // Once WEIBO_COOKIE is configured, retry_discovery_failures recovers v_restricted without wiping the account.
        weibo.wall_pages.lock().unwrap().insert(
            "777".to_owned(),
            vec![(None, vec![wall_item("v_public")], None)],
        );
        weibo.posts.lock().unwrap().insert(
            "v_restricted".to_owned(),
            Ok(Post {
                id: "v_restricted".to_owned(),
                created_at: Some(dt("2026-03-02T10:00:00+08:00")),
                pic_urls: vec!["https://wx1.sinaimg.cn/large/v_vip.jpg".to_owned()],
                ..Post::default()
            }),
        );
        let outcome2 = discover_uid(&env, "777", "U777", &mut stats, None, None).unwrap();
        assert!(outcome2.is_exhausted());
        assert_eq!(db.discovery.count_pending_photos(Some("777")).unwrap(), 2);
        assert_eq!(
            db.discovery.get_discovery_failure_ids("777").unwrap(),
            Vec::<String>::new()
        );
    }

    struct ScriptedLiveDownloader {
        outcome: Mutex<Option<Result<Option<Vec<u8>>, MediaFetchError>>>,
    }

    impl ScriptedLiveDownloader {
        fn new(outcome: Result<Option<Vec<u8>>, MediaFetchError>) -> Self {
            Self {
                outcome: Mutex::new(Some(outcome)),
            }
        }
    }

    impl MediaDownloader for ScriptedLiveDownloader {
        fn fetch_preview_bytes(
            &self,
            _url: &str,
            _stop_event: Option<&StopEvent>,
        ) -> Option<Vec<u8>> {
            None
        }

        fn fetch_image_bytes(
            &self,
            _url: &str,
            _stop_event: Option<&StopEvent>,
        ) -> Result<Option<Vec<u8>>, MediaFetchError> {
            Ok(None)
        }

        fn fetch_live_video_bytes(
            &self,
            _url: &str,
            _stop_event: Option<&StopEvent>,
        ) -> Result<Option<Vec<u8>>, MediaFetchError> {
            self.outcome
                .lock()
                .ok()
                .and_then(|mut guard| guard.take())
                .unwrap_or(Ok(None))
        }
    }

    #[test]
    fn mux_live_photo_propagates_418_and_abort_while_keeping_gone_and_oversized_fallback() {
        let still = make_test_jpeg(160, 160, 15, 30, 45);
        let cand = Candidate::new(
            "p_live",
            "live_pid",
            "https://wx1.sinaimg.cn/large/live_pid.jpg",
        )
        .with_live_video_url(Some(
            "https://video.weibo.com/media/play?livephoto=live_pid".to_owned(),
        ));

        let dl_418 = ScriptedLiveDownloader::new(Err(MediaFetchError::Network {
            message: "Invalid live video response (HTTP 418) for https://video.weibo.com/media/play?livephoto=live_pid".to_owned(),
            status_code: Some(418),
            retry_after_secs: None,
            source: None,
        }));
        let res_418 = mux_live_photo(still.clone(), "u100-pp_live-i01.jpg", &cand, &dl_418, None);
        assert!(res_418.fetch_failed);
        assert!(!res_418.embedded);
        assert_eq!(
            res_418.fetch_error.as_deref(),
            Some("live photo video unavailable")
        );

        let dl_missing = ScriptedLiveDownloader::new(Ok(None));
        let res_missing = mux_live_photo(
            still.clone(),
            "u100-pp_live-i01.jpg",
            &cand,
            &dl_missing,
            None,
        );
        assert!(res_missing.fetch_failed);
        assert!(!res_missing.embedded);
        assert_eq!(
            res_missing.fetch_error.as_deref(),
            Some("live photo video unavailable")
        );

        let dl_abort = ScriptedLiveDownloader::new(Err(MediaFetchError::Aborted));
        let res_abort = mux_live_photo(
            still.clone(),
            "u100-pp_live-i01.jpg",
            &cand,
            &dl_abort,
            None,
        );
        assert!(res_abort.fetch_failed);
        assert!(!res_abort.embedded);
        assert_eq!(
            res_abort.fetch_error.as_deref(),
            Some("Download aborted by shutdown")
        );

        let dl_gone =
            ScriptedLiveDownloader::new(Err(MediaFetchError::LiveClipGone("HTTP 404".to_owned())));
        let res_gone = mux_live_photo(still.clone(), "u100-pp_live-i01.jpg", &cand, &dl_gone, None);
        assert!(!res_gone.fetch_failed);
        assert!(!res_gone.embedded);
        assert_eq!(res_gone.fetch_error, None);
        assert_eq!(res_gone.data, still);

        let dl_big = ScriptedLiveDownloader::new(Err(MediaFetchError::LiveClipTooLarge(
            "exceeds cap".to_owned(),
        )));
        let res_big = mux_live_photo(still.clone(), "u100-pp_live-i01.jpg", &cand, &dl_big, None);
        assert!(!res_big.fetch_failed);
        assert!(!res_big.embedded);
        assert_eq!(res_big.fetch_error, None);
        assert_eq!(res_big.data, still);
    }

    #[test]
    fn mux_live_photo_preserves_existing_motion_and_falls_back_without_losing_xmp() {
        let still = include_bytes!("../../w2g-motion-photo/tests/fixtures/still.jpg");
        let clip = include_bytes!("../../w2g-motion-photo/tests/fixtures/clip.mp4");
        let cand = Candidate::new(
            "p_live",
            "live_pid",
            "https://wx1.sinaimg.cn/large/live.jpg",
        )
        .with_live_video_url(Some(
            "https://video.weibo.com/media/play?live.mov".to_owned(),
        ));

        let already_muxed = w2g_motion_photo::mux_jpeg(still, clip).unwrap();
        let downloader = ScriptedLiveDownloader::new(Err(MediaFetchError::Aborted));
        let result = mux_live_photo(already_muxed.clone(), "live.jpg", &cand, &downloader, None);
        assert!(result.embedded);
        assert_eq!(result.data, already_muxed);
        assert!(downloader.outcome.lock().unwrap().is_some());

        let payload = b"http://ns.adobe.com/xap/1.0/\0<synthetic/>";
        let length = u16::try_from(payload.len() + 2).unwrap().to_be_bytes();
        let still_with_xmp = [&still[..2], b"\xff\xe1", &length, payload, &still[2..]].concat();
        let downloader = ScriptedLiveDownloader::new(Ok(Some(clip.to_vec())));
        let result = mux_live_photo(still_with_xmp.clone(), "live.jpg", &cand, &downloader, None);
        assert_eq!(result.data, still_with_xmp);
        assert!(!result.embedded);
        assert!(!result.fetch_failed);
    }

    #[test]
    fn process_candidate_skips_second_face_inference_when_preview_passes() {
        use std::sync::atomic::{AtomicUsize, Ordering};
        use w2g_media::face_filter::{FaceAnalysis, FacePolicy, FaceVerdict};

        struct CountingFaceAnalyzer {
            calls: AtomicUsize,
        }
        impl FaceAnalyzer for CountingFaceAnalyzer {
            fn analyze_rgb(
                &self,
                _rgb: &[u8],
                _orig_w: u32,
                _orig_h: u32,
                _policy: FacePolicy,
            ) -> FaceAnalysis {
                self.calls.fetch_add(1, Ordering::SeqCst);
                FaceAnalysis {
                    verdict: FaceVerdict::Ok,
                    photo_score: 82.0,
                    face_count: 1,
                    face_confidence: 0.96,
                    best_box_norm: None,
                    is_monochrome: false,
                }
            }
        }

        let dir = TempDir::new().unwrap();
        let (_settings, db) = temp_settings_and_db(dir.path(), vec![]);
        let media = MockMedia::default();
        let preview_url = "https://wx1.sinaimg.cn/mw1024/single_pass.jpg";
        let large_url = "https://wx1.sinaimg.cn/large/single_pass.jpg";
        let corrupt_url = "https://wx1.sinaimg.cn/large/corrupt_pass.jpg";
        media
            .previews
            .lock()
            .unwrap()
            .insert(preview_url.to_owned(), make_test_jpeg(160, 200, 10, 40, 80));
        media.originals.lock().unwrap().insert(
            large_url.to_owned(),
            Ok(Some(make_test_jpeg(320, 400, 12, 44, 88))),
        );
        media
            .originals
            .lock()
            .unwrap()
            .insert(corrupt_url.to_owned(), Ok(Some(b"not-a-jpeg".to_vec())));

        let face = CountingFaceAnalyzer {
            calls: AtomicUsize::new(0),
        };
        let (ratio, gif) = default_screen_filters();
        let ctx = screening_ctx(&db, &media, &face, &ratio, &gif, None);

        let cand = Candidate::new("p_ok", "single_pass", large_url).with_preview_url(preview_url);
        let out = process_candidate(cand, &ctx);
        assert_eq!(out.result.status, ScreenOutcome::Matched);
        assert_eq!(out.result.width, Some(320));
        assert_eq!(out.result.height, Some(400));
        assert!(out.result.phash.is_some());
        assert_eq!(face.calls.load(Ordering::SeqCst), 1);

        let corrupt_cand =
            Candidate::new("p_bad", "corrupt_pass", corrupt_url).with_preview_url(preview_url);
        let bad_out = process_candidate(corrupt_cand, &ctx);
        assert_eq!(bad_out.result.status, ScreenOutcome::Failed);
        assert_eq!(
            bad_out.result.error.as_deref(),
            Some("Image decode failed during original")
        );
    }

    #[test]
    fn discover_pages_invokes_on_page_committed_when_hitting_known_post() {
        let dir = TempDir::new().unwrap();
        let (_settings, db) = temp_settings_and_db(dir.path(), vec![]);

        let known_ids: Vec<String> = (1..=WALL_KNOWN_STREAK_LIMIT)
            .map(|i| format!("p_known_{i}"))
            .collect();
        let known_posts: Vec<w2g_db::records::PostRecord> = known_ids
            .iter()
            .map(w2g_db::records::PostRecord::new)
            .collect();
        db.discovery
            .record_discovery_page("100", &known_ids, &[], None, true, &known_posts)
            .unwrap();

        let mut wall_items = vec![ImageWallItem {
            post_id: "p_fresh".to_owned(),
            pid_hint: None,
        }];
        wall_items.extend(known_ids.iter().map(|id| ImageWallItem {
            post_id: id.clone(),
            pid_hint: None,
        }));
        let weibo = MockWeibo::default();
        weibo.wall_pages.lock().unwrap().insert(
            "100".to_owned(),
            vec![(None, wall_items, Some("cur_next".to_owned()))],
        );
        weibo.posts.lock().unwrap().insert(
            "p_fresh".to_owned(),
            Ok(Post {
                id: "p_fresh".to_owned(),
                created_at: Some(dt("2026-04-01T10:00:00+08:00")),
                pic_urls: vec!["https://wx1.sinaimg.cn/large/fresh1.jpg".to_owned()],
                ..Post::default()
            }),
        );

        let committed: Mutex<Vec<(String, usize)>> = Mutex::new(Vec::new());
        let on_committed = |uid: &str, count: usize| {
            committed.lock().unwrap().push((uid.to_owned(), count));
        };
        let env = DiscoveryEnv {
            db: &db,
            weibo: &weibo,
            stop_event: None,
            on_page_committed: Some(&on_committed),
            sleep_enabled: false,
        };
        let mut stats = SyncStats::default();
        let disc_state = discover_uid(&env, "100", "User100", &mut stats, None, None).unwrap();
        assert!(disc_state.hit_known_post());
        assert!(disc_state.is_exhausted());
        assert_eq!(*committed.lock().unwrap(), vec![("100".to_owned(), 1usize)]);
    }

    fn wall_item(id: &str) -> ImageWallItem {
        ImageWallItem {
            post_id: id.to_owned(),
            pid_hint: None,
        }
    }

    fn wall_photo(id: &str) -> Post {
        Post {
            id: id.to_owned(),
            pic_urls: vec![format!("https://wx1.sinaimg.cn/large/{id}.jpg")],
            ..Post::default()
        }
    }

    #[test]
    fn interrupted_then_capped_catch_up_resumes_without_scanning_old_history() {
        assert_interrupted_catch_up_replays_page(false);
    }

    #[test]
    fn interrupted_catch_up_discards_detail_failures_before_retry_and_replay() {
        assert_interrupted_catch_up_replays_page(true);
    }

    fn assert_interrupted_catch_up_replays_page(detail_fails: bool) {
        let dir = TempDir::new().unwrap();
        let (_settings, db) = temp_settings_and_db(dir.path(), vec![]);
        let known = ["old1", "old2", "old3"];
        db.discovery
            .record_discovery_page("100", &known, &[], None, true, &[])
            .unwrap();
        let stop = StopEvent::new();
        let weibo = MockWeibo {
            stop_after_details: Some((3, stop.clone())),
            ..MockWeibo::default()
        };
        weibo.wall_pages.lock().unwrap().insert(
            "100".to_owned(),
            vec![
                (
                    None,
                    vec![
                        wall_item("a"),
                        wall_item("b"),
                        wall_item("c"),
                        wall_item("old1"),
                    ],
                    Some("next".to_owned()),
                ),
                (
                    Some("next".to_owned()),
                    vec![
                        wall_item("new"),
                        wall_item("old1"),
                        wall_item("old2"),
                        wall_item("old3"),
                    ],
                    Some("history".to_owned()),
                ),
            ],
        );
        for id in ["a", "b", "c"] {
            let detail = if detail_fails {
                Err(WeiboError::visitor_restricted("unavailable"))
            } else {
                Ok(wall_photo(id))
            };
            weibo.posts.lock().unwrap().insert(id.to_owned(), detail);
        }
        let env = DiscoveryEnv {
            db: &db,
            weibo: &weibo,
            stop_event: Some(&stop),
            on_page_committed: None,
            sleep_enabled: false,
        };
        let before = db.discovery.get_user_state("100").unwrap();
        let interrupted =
            discover_uid(&env, "100", "", &mut SyncStats::default(), None, None).unwrap();
        assert!(interrupted.is_interrupted());
        assert_eq!(db.discovery.get_user_state("100").unwrap(), before);
        assert!(!db.discovery.is_post_known("100", "a").unwrap());
        assert_eq!(
            db.discovery.get_discovery_failure_ids("100").unwrap(),
            Vec::<String>::new()
        );
        stop.clear();
        for id in ["a", "b", "c", "new"] {
            weibo
                .posts
                .lock()
                .unwrap()
                .insert(id.to_owned(), Ok(wall_photo(id)));
        }

        let mut stats = SyncStats::default();
        let first = discover_uid(&env, "100", "", &mut stats, None, Some(1)).unwrap();
        assert!(!first.is_exhausted());
        let saved = db.discovery.get_user_state("100").unwrap();
        assert!(saved.discovery_completed);
        assert_eq!(saved.discovery_cursor.as_deref(), Some("next"));
        assert_eq!(saved.last_checked_ts, None);

        let resumed = discover_uid(&env, "100", "", &mut stats, None, None).unwrap();
        assert!(resumed.hit_known_post());
        assert_eq!(resumed.total_new_photos, 1);
        assert!(db.discovery.is_pid_known("100", "new").unwrap());
        assert_eq!(stats.wall_pages, 2);
        assert_eq!(
            db.discovery.get_user_state("100").unwrap().discovery_cursor,
            None
        );
    }

    #[test]
    fn capped_backfill_after_old_reset_reaches_unseen_history_past_known_posts() {
        let dir = TempDir::new().unwrap();
        let (_settings, db) = temp_settings_and_db(dir.path(), vec![]);
        let known = ["old1", "old2", "old3"];
        db.discovery.mark_full_sync_completed("100").unwrap();
        db.discovery
            .record_discovery_page("100", &known, &[], Some("next"), false, &[])
            .unwrap();
        // A full-sync marker is sufficient even if an older page cap cleared the discovery flag.
        assert!(
            open_discovery_state(&db, "100", "")
                .unwrap()
                .initial_discovery_completed
        );

        db.discovery
            .record_uid_wall_checked("100", 123, false)
            .unwrap();
        db.discovery.reset_account_discovery("100").unwrap();
        assert_eq!(
            db.discovery.get_user_state("100").unwrap().last_checked_ts,
            None
        );
        // Older resets retained the check time; a subsequent capped backfill can upload a batch.
        db.discovery
            .record_uid_wall_checked("100", 123, false)
            .unwrap();
        db.discovery
            .record_discovery_page("100", &known, &[], Some("next"), false, &[])
            .unwrap();
        db.photos
            .record_batch_sync("100", 1, &known, &[], None, &[])
            .unwrap();
        let saved = db.discovery.get_user_state("100").unwrap();
        assert!(!saved.discovery_completed && !saved.full_sync_completed);
        assert_eq!(saved.last_checked_ts, Some(123));
        assert!(saved.batches_synced > 0);

        let weibo = MockWeibo::default();
        weibo.wall_pages.lock().unwrap().insert(
            "100".to_owned(),
            vec![
                (
                    Some("next".to_owned()),
                    known.into_iter().map(wall_item).collect(),
                    Some("older".to_owned()),
                ),
                (Some("older".to_owned()), vec![wall_item("unseen")], None),
            ],
        );
        weibo
            .posts
            .lock()
            .unwrap()
            .insert("unseen".to_owned(), Ok(wall_photo("unseen")));
        let env = DiscoveryEnv {
            db: &db,
            weibo: &weibo,
            stop_event: None,
            on_page_committed: None,
            sleep_enabled: false,
        };
        let state = discover_uid(&env, "100", "", &mut SyncStats::default(), None, None).unwrap();
        assert!(state.is_exhausted() && !state.hit_known_post());
        assert_eq!(state.total_pages_fetched, 2);
        assert!(db.discovery.is_pid_known("100", "unseen").unwrap());
        let saved = db.discovery.get_user_state("100").unwrap();
        assert!(saved.discovery_completed);
        assert_eq!(saved.discovery_cursor, None);
    }

    #[test]
    fn single_known_post_mid_page_does_not_hide_newer_unseen_posts() {
        let dir = TempDir::new().unwrap();
        let (_settings, db) = temp_settings_and_db(dir.path(), vec![]);
        db.discovery
            .record_discovery_page(
                "100",
                &["p_known".to_owned()],
                &[],
                None,
                true,
                &[w2g_db::records::PostRecord::new("p_known")],
            )
            .unwrap();

        let post = |id: &str| {
            Ok(Post {
                id: id.to_owned(),
                created_at: Some(dt("2026-04-01T10:00:00+08:00")),
                pic_urls: vec![format!("https://wx1.sinaimg.cn/large/{id}.jpg")],
                ..Post::default()
            })
        };
        let weibo = MockWeibo::default();
        weibo.wall_pages.lock().unwrap().insert(
            "100".to_owned(),
            vec![
                (
                    None,
                    vec![
                        ImageWallItem {
                            post_id: "p_known".to_owned(),
                            pid_hint: None,
                        },
                        ImageWallItem {
                            post_id: "p_fresh_1".to_owned(),
                            pid_hint: None,
                        },
                    ],
                    Some("cur_2".to_owned()),
                ),
                (
                    Some("cur_2".to_owned()),
                    vec![ImageWallItem {
                        post_id: "p_fresh_2".to_owned(),
                        pid_hint: None,
                    }],
                    None,
                ),
            ],
        );
        weibo
            .posts
            .lock()
            .unwrap()
            .insert("p_fresh_1".to_owned(), post("p_fresh_1"));
        weibo
            .posts
            .lock()
            .unwrap()
            .insert("p_fresh_2".to_owned(), post("p_fresh_2"));

        let env = DiscoveryEnv {
            db: &db,
            weibo: &weibo,
            stop_event: None,
            on_page_committed: None,
            sleep_enabled: false,
        };
        let mut stats = SyncStats::default();
        let out = discover_uid(&env, "100", "User100", &mut stats, None, None).unwrap();
        assert!(out.is_exhausted());
        assert!(!out.hit_known_post());
        assert_eq!(out.known_post_streak, 0);
        assert_eq!(db.discovery.count_pending_photos(Some("100")).unwrap(), 2);
        assert_eq!(
            weibo.wall_calls.load(std::sync::atomic::Ordering::SeqCst),
            2
        );
    }

    #[test]
    fn same_album_pid_short_circuit_skips_network_fetch_for_sibling_uid() {
        let dir = TempDir::new().unwrap();
        let (_settings, db) = temp_settings_and_db(
            dir.path(),
            vec![(
                "Album A".to_owned(),
                vec!["100".to_owned(), "200".to_owned()],
            )],
        );
        let album_num = db
            .albums
            .ensure_runtime_album_for_uids("Album A", &["100".to_owned(), "200".to_owned()])
            .unwrap();

        let seeded = [
            ("pid_up", "p1", PhotoStatus::Uploaded),
            ("pid_gif", "p2", PhotoStatus::Gif),
            ("pid_nf", "p3", PhotoStatus::NoFace),
            ("pid_mf", "p4", PhotoStatus::MultiFace),
            ("pid_ir", "p5", PhotoStatus::InvalidRatio),
        ];
        let mut records = Vec::new();
        let mut post_ids = Vec::new();
        let mut posts = Vec::new();
        for (pid, post_id, status) in seeded {
            let mut rec = w2g_db::records::PhotoRecord::new(pid, post_id, status);
            rec.screen_version = Some(w2g_core::constants::SCREEN_VERSION);
            if status == PhotoStatus::Uploaded {
                rec.media_key = Some("mk_1".to_owned());
                rec.dedup_key = Some("dk_1".to_owned());
            }
            records.push(rec);
            post_ids.push(post_id.to_owned());
            posts.push(w2g_db::records::PostRecord::new(post_id));
        }
        db.photos
            .record_batch_sync("100", 1, &post_ids, &records, Some("Album A"), &posts)
            .unwrap();

        let media = MockMedia::default();
        let face = MockFaceAnalyzer::default();
        let (ratio, gif) = default_screen_filters();
        let mut ctx = screening_ctx(&db, &media, &face, &ratio, &gif, None);
        ctx.uid = "200";
        ctx.uid_rank = 1;
        ctx.album_num = Some(album_num);

        for (pid, expected) in [
            ("pid_up", ScreenOutcome::Duplicate),
            ("pid_gif", ScreenOutcome::Gif),
            ("pid_nf", ScreenOutcome::NoFace),
            ("pid_mf", ScreenOutcome::MultiFace),
            ("pid_ir", ScreenOutcome::InvalidRatio),
        ] {
            let cand = Candidate::new(
                "sib_post",
                pid,
                format!("https://wx1.sinaimg.cn/large/{pid}.jpg"),
            )
            .with_preview_url(format!("https://wx1.sinaimg.cn/mw1024/{pid}.jpg"))
            .with_uid("200", 1);
            let out = process_candidate(cand, &ctx);
            assert_eq!(out.result.status, expected);
            assert_eq!(out.bytes_downloaded, 0);
        }
        assert!(media.fetched_urls.lock().unwrap().is_empty());
    }

    #[test]
    fn open_discovery_state_completed_uid_uses_o_log_n_db_checks_without_loading_hashsets() {
        let dir = TempDir::new().unwrap();
        let (_settings, db) = temp_settings_and_db(dir.path(), vec![]);

        let known_ids: Vec<String> = (1..=WALL_KNOWN_STREAK_LIMIT)
            .map(|i| format!("p_known_{i}"))
            .collect();
        let known_pending: Vec<w2g_db::records::PendingPhoto> = known_ids
            .iter()
            .enumerate()
            .map(|(i, id)| {
                let pid = if i == 0 {
                    "pid_known".to_owned()
                } else {
                    format!("old_pid_{i}")
                };
                w2g_db::records::PendingPhoto::new(pid, id, None, 1, 1)
            })
            .collect();
        let known_posts: Vec<w2g_db::records::PostRecord> = known_ids
            .iter()
            .map(w2g_db::records::PostRecord::new)
            .collect();
        db.discovery
            .record_discovery_page("100", &known_ids, &known_pending, None, true, &known_posts)
            .unwrap();

        let opened = open_discovery_state(&db, "100", "U100").unwrap();
        assert!(opened.initial_discovery_completed);
        assert!(opened.seen_post_ids.is_empty());
        assert!(opened.seen_pids.is_empty());

        let weibo = MockWeibo::default();
        let mut wall_items = vec![ImageWallItem {
            post_id: "p_new".to_owned(),
            pid_hint: None,
        }];
        wall_items.extend(known_ids.iter().map(|id| ImageWallItem {
            post_id: id.clone(),
            pid_hint: None,
        }));
        weibo
            .wall_pages
            .lock()
            .unwrap()
            .insert("100".to_owned(), vec![(None, wall_items, None)]);
        weibo.posts.lock().unwrap().insert(
            "p_new".to_owned(),
            Ok(Post {
                id: "p_new".to_owned(),
                created_at: Some(dt("2026-04-02T10:00:00+08:00")),
                pic_urls: vec![
                    "https://wx1.sinaimg.cn/large/pid_known.jpg".to_owned(),
                    "https://wx1.sinaimg.cn/large/pid_brand_new.jpg".to_owned(),
                ],
                ..Post::default()
            }),
        );
        let env = DiscoveryEnv {
            db: &db,
            weibo: &weibo,
            stop_event: None,
            on_page_committed: None,
            sleep_enabled: false,
        };
        let mut stats = SyncStats::default();
        let out = discover_uid(&env, "100", "U100", &mut stats, None, None).unwrap();
        assert!(out.hit_known_post());
        assert!(out.seen_post_ids.is_empty());
        assert!(out.seen_pids.is_empty());
        assert_eq!(out.total_new_photos, 1);
        assert!(
            db.discovery
                .get_user_state("100")
                .unwrap()
                .last_checked_ts
                .is_some()
        );
    }

    #[test]
    fn pid_prefilter_rejects_invalid_ratio_zero_bytes_and_skips_preview_when_small() {
        let dir = TempDir::new().unwrap();
        let (_settings, db) = temp_settings_and_db(dir.path(), vec![]);
        let face = MockFaceAnalyzer::default();
        let (_unused_ratio, gif) = default_screen_filters();
        let ratio_auto = w2g_media::aspect_ratio::AspectRatioFilter::new::<&str>(None, true, true);

        // 1. 400x100 (4:1) j3 PID rejected without any CDN fetches when auto_orient = true.
        let pid_wide = "001SyntheticPidExamplj30b402sq00";
        let media = MockMedia::default();
        let ctx_auto = screening_ctx(&db, &media, &face, &ratio_auto, &gif, None);
        let cand_wide = Candidate::new(
            "p_wide",
            pid_wide,
            format!("https://wx1.sinaimg.cn/large/{pid_wide}.jpg"),
        )
        .with_preview_url(format!("https://wx1.sinaimg.cn/mw1024/{pid_wide}.jpg"));
        let res_wide = process_candidate(cand_wide, &ctx_auto);
        assert_eq!(res_wide.result.status, ScreenOutcome::InvalidRatio);
        assert_eq!(res_wide.bytes_downloaded, 0);
        assert_eq!(res_wide.result.width, Some(400));
        assert_eq!(res_wide.result.height, Some(100));
        assert!(media.fetched_urls.lock().unwrap().is_empty());

        // With auto_orient = false, PID pre-filter does not short-circuit before reading actual headers.
        let ratio_no_auto =
            w2g_media::aspect_ratio::AspectRatioFilter::new::<&str>(None, true, false);
        let large_sq_url = format!("https://wx1.sinaimg.cn/large/{pid_wide}.jpg");
        media.originals.lock().unwrap().insert(
            large_sq_url.clone(),
            Ok(Some(make_test_jpeg(400, 100, 1, 2, 3))),
        );
        let ctx_no_auto = screening_ctx(&db, &media, &face, &ratio_no_auto, &gif, None);
        let cand_no_auto = Candidate::new("p_wide2", pid_wide, &large_sq_url);
        let res_no_auto = process_candidate(cand_no_auto, &ctx_no_auto);
        assert_eq!(res_no_auto.result.status, ScreenOutcome::InvalidRatio);
        assert!(!media.fetched_urls.lock().unwrap().is_empty());

        // 2. 1280x1280 j2 PID skips mw1024 preview and goes straight to /large (1 fetch total).
        let pid_small = "001SyntheticPidExamplj20zk0zkq00";
        let prev_small_url = format!("https://wx1.sinaimg.cn/mw1024/{pid_small}.jpg");
        let large_small_url = format!("https://wx1.sinaimg.cn/large/{pid_small}.jpg");
        let media_small = MockMedia::default();
        media_small
            .previews
            .lock()
            .unwrap()
            .insert(prev_small_url.clone(), make_test_jpeg(180, 180, 5, 10, 15));
        media_small.originals.lock().unwrap().insert(
            large_small_url.clone(),
            Ok(Some(make_test_jpeg(180, 180, 5, 10, 15))),
        );
        let ctx_small = screening_ctx(&db, &media_small, &face, &ratio_auto, &gif, None);
        let cand_small = Candidate::new("p_small", pid_small, &large_small_url)
            .with_preview_url(&prev_small_url);
        let res_small = process_candidate(cand_small, &ctx_small);
        assert_eq!(res_small.result.status, ScreenOutcome::Matched);
        let fetched = media_small.fetched_urls.lock().unwrap().clone();
        assert_eq!(fetched, vec![large_small_url]);
    }

    #[test]
    fn concurrent_original_and_live_clip_fetch_runs_after_preview_passes() {
        use std::sync::{Arc, Barrier};

        struct BarrierLiveMedia {
            preview: Vec<u8>,
            large: Vec<u8>,
            live: Vec<u8>,
            barrier: Arc<Barrier>,
            calls: Mutex<Vec<String>>,
        }

        impl MediaDownloader for BarrierLiveMedia {
            fn fetch_preview_bytes(
                &self,
                url: &str,
                _stop_event: Option<&StopEvent>,
            ) -> Option<Vec<u8>> {
                self.calls.lock().unwrap().push(url.to_owned());
                Some(self.preview.clone())
            }

            fn fetch_image_bytes(
                &self,
                url: &str,
                _stop_event: Option<&StopEvent>,
            ) -> Result<Option<Vec<u8>>, MediaFetchError> {
                self.calls.lock().unwrap().push(url.to_owned());
                self.barrier.wait();
                Ok(Some(self.large.clone()))
            }

            fn fetch_live_video_bytes(
                &self,
                url: &str,
                _stop_event: Option<&StopEvent>,
            ) -> Result<Option<Vec<u8>>, MediaFetchError> {
                self.calls.lock().unwrap().push(url.to_owned());
                self.barrier.wait();
                Ok(Some(self.live.clone()))
            }
        }

        let dir = TempDir::new().unwrap();
        let (_settings, db) = temp_settings_and_db(dir.path(), vec![]);
        let face = MockFaceAnalyzer::default();
        let (ratio, gif) = default_screen_filters();
        let media = BarrierLiveMedia {
            preview: make_test_jpeg(160, 200, 10, 30, 60),
            large: make_test_jpeg(320, 400, 10, 30, 60),
            live: include_bytes!("../../w2g-motion-photo/tests/fixtures/clip.mp4").to_vec(),
            barrier: Arc::new(Barrier::new(2)),
            calls: Mutex::new(Vec::new()),
        };

        let ctx = screening_ctx(&db, &media, &face, &ratio, &gif, None);
        let cand = Candidate::new(
            "p_live",
            "live_pid",
            "https://wx1.sinaimg.cn/large/live.jpg",
        )
        .with_preview_url("https://wx1.sinaimg.cn/mw1024/live.jpg")
        .with_live_video_url(Some(
            "https://video.weibo.com/media/play?live.mov".to_owned(),
        ));

        let out = process_candidate(cand, &ctx);
        assert_eq!(out.result.status, ScreenOutcome::Matched);
        assert!(out.result.live_embedded);
        assert_eq!(media.calls.lock().unwrap().len(), 3);
    }

    struct WatchMockWeibo {
        wall_calls: std::sync::atomic::AtomicUsize,
        follow_calls: std::sync::atomic::AtomicUsize,
        posts: Mutex<std::collections::HashMap<String, Result<Post, WeiboError>>>,
        feed_pages:
            Mutex<std::collections::HashMap<Option<String>, w2g_weibo::models::FeedTimelinePage>>,
    }

    impl w2g_sync::ports::WeiboClientOps for WatchMockWeibo {
        fn get_image_wall(
            &self,
            _uid: &str,
            _since_id: Option<&str>,
        ) -> Result<w2g_weibo::models::ImageWallPage, WeiboError> {
            self.wall_calls
                .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            Ok(w2g_weibo::models::ImageWallPage::default())
        }

        fn get_post_detail(&self, post_id: &str) -> Result<Post, WeiboError> {
            self.posts
                .lock()
                .unwrap()
                .get(post_id)
                .cloned()
                .unwrap_or_else(|| Err(WeiboError::network("transient timeout")))
        }

        fn get_user_by_uid(&self, uid: &str) -> Result<w2g_weibo::models::User, WeiboError> {
            Ok(w2g_weibo::models::User {
                id: uid.to_owned(),
                screen_name: format!("U-{uid}"),
                ..w2g_weibo::models::User::default()
            })
        }

        fn supports_feed_discovery(&self) -> bool {
            true
        }

        fn get_feed_groups(&self) -> Result<Vec<w2g_weibo::models::FeedGroup>, WeiboError> {
            Ok(vec![w2g_weibo::models::FeedGroup {
                gid: "110001234567890".to_owned(),
                list_id: "110001234567890".to_owned(),
                title: "最新微博".to_owned(),
                uid: None,
            }])
        }

        fn get_group_timeline(
            &self,
            _list_id: &str,
            max_id: Option<&str>,
            _count: usize,
        ) -> Result<w2g_weibo::models::FeedTimelinePage, WeiboError> {
            Ok(self
                .feed_pages
                .lock()
                .unwrap()
                .get(&max_id.map(str::to_owned))
                .cloned()
                .unwrap_or_default())
        }

        fn fetch_followed_uids(
            &self,
            _wanted: &HashSet<String>,
            _stop_event: Option<&StopEvent>,
        ) -> Result<HashSet<String>, WeiboError> {
            self.follow_calls
                .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            Ok(HashSet::new())
        }
    }

    fn build_watch_mock_weibo() -> std::sync::Arc<WatchMockWeibo> {
        use std::collections::HashMap;
        use std::sync::Arc;
        use std::sync::atomic::AtomicUsize;
        use w2g_weibo::models::{FeedPostSummary, FeedTimelinePage};

        Arc::new(WatchMockWeibo {
            wall_calls: AtomicUsize::new(0),
            follow_calls: AtomicUsize::new(0),
            posts: Mutex::new(HashMap::from([(
                "500010".to_owned(),
                Ok(Post {
                    id: "500010".to_owned(),
                    bid: "BidNew".to_owned(),
                    user_id: "u_cfg".to_owned(),
                    text: "Fresh post".to_owned(),
                    created_at: Some(dt("2026-12-02T18:10:00+08:00")),
                    is_original: true,
                    pic_urls: vec!["https://wx1.sinaimg.cn/large/pic_watch_1.jpg".to_owned()],
                    ..Post::default()
                }),
            )])),
            feed_pages: Mutex::new(HashMap::from([(
                None,
                FeedTimelinePage {
                    items: vec![
                        FeedPostSummary {
                            post_id: "500012".to_owned(),
                            numeric_id: Some(500_012),
                            uid: "u_extra_followed".to_owned(),
                            created_ts: Some(1_796_206_300),
                            is_original: true,
                            has_photos: true,
                            is_pinned_or_promoted: false,
                        },
                        FeedPostSummary {
                            post_id: "500011".to_owned(),
                            numeric_id: Some(500_011),
                            uid: "u_cfg".to_owned(),
                            created_ts: Some(1_796_206_250),
                            is_original: false,
                            has_photos: true,
                            is_pinned_or_promoted: false,
                        },
                        FeedPostSummary {
                            post_id: "500010".to_owned(),
                            numeric_id: Some(500_010),
                            uid: "u_cfg".to_owned(),
                            created_ts: Some(1_796_206_200),
                            is_original: true,
                            has_photos: true,
                            is_pinned_or_promoted: false,
                        },
                        FeedPostSummary {
                            post_id: "499990".to_owned(),
                            numeric_id: Some(499_990),
                            uid: "u_other".to_owned(),
                            created_ts: Some(1_796_200_000),
                            is_original: true,
                            has_photos: true,
                            is_pinned_or_promoted: false,
                        },
                        FeedPostSummary {
                            post_id: "499980".to_owned(),
                            numeric_id: Some(499_980),
                            uid: "u_other".to_owned(),
                            created_ts: Some(1_796_199_000),
                            is_original: true,
                            has_photos: true,
                            is_pinned_or_promoted: false,
                        },
                    ],
                    next_max_id: None,
                },
            )])),
        })
    }

    struct LateWatchFixture {
        _dir: TempDir,
        db_path: std::path::PathBuf,
        uids: HashSet<String>,
        albums: w2g_sync::discovery::watch::UidAlbumMap,
        weibo: std::sync::Arc<WatchMockWeibo>,
        now: i64,
    }

    impl LateWatchFixture {
        fn seeded() -> Self {
            use w2g_sync::discovery::watch::{
                WatchPollRequest, build_uid_to_album_map, commit_watch_batch,
                fetch_watch_posts_details, poll_watch_feed,
            };

            let dir = TempDir::new().unwrap();
            let albums = vec![("Album A".to_owned(), vec!["u_cfg".to_owned()])];
            let (settings, db) = temp_settings_and_db(dir.path(), albums);
            db.albums
                .upsert_album_preserving_metadata(None, "Album A", None, vec!["u_cfg".to_owned()])
                .unwrap();
            db.albums
                .set_album_id("Album A", "fixture-bound-album")
                .unwrap();
            let weibo = build_watch_mock_weibo();
            let uids = HashSet::from(["u_cfg".to_owned()]);
            let poll = poll_watch_feed(
                &WatchPollRequest {
                    weibo: weibo.as_ref(),
                    cfg: &w2g_sync::discovery::feed::FeedDiscoveryConfig::default(),
                    configured_uids: &uids,
                    watermark: None,
                    stop_event: None,
                    sleep_enabled: false,
                    wall_page_delay: 0.0,
                },
                &mut None,
                |uid, post_id| db.discovery.is_post_known(uid, post_id),
            )
            .unwrap()
            .unwrap();
            let details =
                fetch_watch_posts_details(weibo.as_ref(), &poll.new_posts, None, false).unwrap();
            let now = dt("2026-12-02T18:11:00+08:00").timestamp();
            let albums = build_uid_to_album_map(&settings.albums);
            let commit = commit_watch_batch(
                &db,
                WatchBatch {
                    discovered: &details.posts,
                    rechecked: &[],
                    now,
                },
                &albums,
                Some((110_001_234_567_890, 500_010, now - 60)),
            )
            .unwrap();
            assert_eq!(commit.photos_inserted, 1);
            Self {
                _dir: dir,
                db_path: db.db_path.clone(),
                uids,
                albums,
                weibo,
                now,
            }
        }

        fn db(&self) -> w2g_db::SyncDatabase {
            w2g_db::SyncDatabase::open(&self.db_path).unwrap()
        }

        fn due(&self, now: i64) -> Vec<w2g_db::watch_rechecks::WatchRecheck> {
            w2g_db::ReadOnlyDb::open(&self.db_path)
                .unwrap()
                .due_watch_rechecks(&self.uids, now, 3)
                .unwrap()
        }

        fn detail(&self, value: Result<Post, WeiboError>) {
            self.weibo
                .posts
                .lock()
                .unwrap()
                .insert("500010".to_owned(), value);
        }

        fn apply(&self, now: i64) -> w2g_sync::discovery::watch::WatchCommitOutcome {
            use w2g_sync::discovery::watch::{
                WatchBatch, commit_watch_batch, fetch_watch_rechecks,
            };

            let updates =
                fetch_watch_rechecks(self.weibo.as_ref(), self.due(now), None, false, |ticket| {
                    Ok(self.db().discovery.claim_watch_recheck(ticket, now)?)
                })
                .unwrap();
            commit_watch_batch(
                &self.db(),
                WatchBatch {
                    discovered: &[],
                    rechecked: &updates,
                    now,
                },
                &self.albums,
                None,
            )
            .unwrap()
        }
    }

    #[test]
    fn live_watch_recovers_only_new_photo_pids_on_add_or_replace_after_reopening() {
        use w2g_core::models::PhotoStatus;
        use w2g_db::records::PhotoRecord;

        for still_lists_a in [true, false] {
            let fixture = LateWatchFixture::seeded();
            let db = fixture.db();
            let mut original = PhotoRecord::new("pic_watch_1", "500010", PhotoStatus::Uploaded);
            original.media_key = Some("fixture-original-media".to_owned());
            original.dedup_key = Some("fixture-original-key".to_owned());
            let filtered = PhotoRecord::new("already_filtered", "500010", PhotoStatus::NoFace);
            db.photos
                .record_batch_sync(
                    "u_cfg",
                    1,
                    &["500010"],
                    &[original, filtered],
                    Some("Album A"),
                    &[],
                )
                .unwrap();
            let saved_watermark = db.discovery.get_feed_watermark().unwrap();
            let before = db
                .query_photo_detail("u_cfg", "pic_watch_1")
                .unwrap()
                .unwrap();
            drop(db);

            let mut photos = vec![
                "https://wx1.sinaimg.cn/large/pic_late_b.jpg".to_owned(),
                "https://wx1.sinaimg.cn/large/already_filtered.jpg".to_owned(),
            ];
            if still_lists_a {
                photos.push("https://wx1.sinaimg.cn/large/pic_watch_1.jpg".to_owned());
            }
            fixture.detail(Ok(Post {
                id: "500010".to_owned(),
                user_id: "u_cfg".to_owned(),
                is_original: true,
                text: "Edited post text must not replace the original".to_owned(),
                pic_urls: photos,
                ..Post::default()
            }));
            let due = fixture.now + 30 * 60;
            assert_eq!(fixture.due(due - 1), Vec::new());
            let outcome = fixture.apply(due);
            assert_eq!(outcome.photos_inserted, 1);
            assert_eq!(outcome.fresh_posts, []);
            assert_eq!(fixture.apply(due + 60).photos_inserted, 0);
            let db = fixture.db();
            let original = db
                .query_photo_detail("u_cfg", "pic_watch_1")
                .unwrap()
                .unwrap();
            assert_eq!(original.item.status, "uploaded");
            assert_eq!(original.media_key, before.media_key);
            assert_eq!(original.post_content, before.post_content);
            assert_eq!(
                db.query_photo_detail("u_cfg", "already_filtered")
                    .unwrap()
                    .unwrap()
                    .item
                    .status,
                PhotoStatus::NoFace.as_str(),
            );
            assert_eq!(db.discovery.get_feed_watermark().unwrap(), saved_watermark);
            let album_num = db
                .read_view()
                .album_num_for_name("Album A")
                .unwrap()
                .unwrap();
            // This is a new DB session; no in-memory post submission grants eligibility.
            let scope = reopened_watch_scope(&db);
            assert_eq!(scope.len(), 1);
            let watch_scope = db
                .discovery
                .collect_album_pending_chunk_filtered(album_num, 10, &[], Some(&scope), None)
                .unwrap();
            assert_eq!(watch_scope.len(), 1);
            assert_eq!(watch_scope[0].1.len(), 1);
            assert_eq!(watch_scope[0].1[0].pid, "pic_late_b");
            let pending = db
                .discovery
                .collect_album_pending_chunk(album_num, 10, &[])
                .unwrap();
            assert_eq!(pending[0].1.len(), 1);
            assert_eq!(pending[0].1[0].pid, "pic_late_b");
            assert_eq!(original.item.pic_idx, 1);
            assert_eq!(pending[0].1[0].pic_idx, 2);
            assert_late_photo_still_subject_to_face_filter(&db, &pending[0].1[0]);
            db.albums
                .set_album_id("Album A", "fixture-rebound-album")
                .unwrap();
            let after_rebind = db
                .discovery
                .collect_album_pending_chunk(album_num, 10, &[])
                .unwrap();
            assert!(
                after_rebind
                    .iter()
                    .any(|(_, rows)| rows.iter().any(|row| row.pid == "pic_late_b"))
            );
            db.albums
                .set_album_id("Album A", "fixture-bound-album")
                .unwrap();
            assert_late_alias_is_in_metadata_backlog(&db, original);
        }
    }

    fn assert_late_alias_is_in_metadata_backlog(
        db: &w2g_db::SyncDatabase,
        original: w2g_db::PhotoDetail,
    ) {
        use w2g_db::records::PhotoRecord;
        let mut uploaded = PhotoRecord::new("pic_late_b", "500010", PhotoStatus::Uploaded);
        uploaded.media_key = original.media_key;
        uploaded.dedup_key = original.dedup_key;
        uploaded.photo_score = 100.0;
        db.photos
            .record_batch_sync("u_cfg", 2, &["500010"], &[uploaded], Some("Album A"), &[])
            .unwrap();
        assert_eq!(
            db.metadata
                .count_pending_captions("u_cfg", &["pic_late_b"])
                .unwrap(),
            1,
        );
        let mut caption_pids: Vec<_> = db
            .metadata
            .get_photos_needing_caption(0)
            .unwrap()
            .into_iter()
            .map(|row| row.pid)
            .collect();
        caption_pids.sort();
        assert_eq!(caption_pids, ["pic_late_b", "pic_watch_1"]);
        let mut favorite_pids: Vec<_> = db
            .metadata
            .get_favorite_candidates(0.0, None, None)
            .unwrap()
            .into_iter()
            .map(|row| row.pid)
            .collect();
        favorite_pids.sort();
        assert_eq!(favorite_pids, ["pic_late_b", "pic_watch_1"]);
    }

    fn assert_late_photo_still_subject_to_face_filter(
        db: &w2g_db::SyncDatabase,
        queued: &w2g_db::records::PendingPhoto,
    ) {
        let cand = candidate_from_pending(queued, Some("not replayed")).with_uid("u_cfg", 0);
        assert_eq!(cand.caption.as_deref(), Some("not replayed"));
        let media = MockMedia::default();
        let preview = cand.preview_url.clone();
        media
            .previews
            .lock()
            .unwrap()
            .insert(preview.clone(), make_test_jpeg(120, 120, 10, 20, 30));
        let face = MockFaceAnalyzer::default();
        face.verdict_by_width
            .lock()
            .unwrap()
            .insert(120, FaceVerdict::NoFace);
        let (ratio, gif) = default_screen_filters();
        let context = screening_ctx(db, &media, &face, &ratio, &gif, None);
        let result = process_candidate(cand, &context);
        assert_eq!(result.result.status, ScreenOutcome::NoFace);
        assert_eq!(*media.fetched_urls.lock().unwrap(), [preview]);
    }

    #[test]
    fn live_watch_recheck_limits_retries_and_follows_current_binding() {
        use w2g_sync::discovery::watch::fetch_watch_rechecks;

        let fixture = LateWatchFixture::seeded();
        let due = fixture.now + 30 * 60;
        assert_eq!(fixture.due(due + 3 * 60 * 60), Vec::new());
        let db = fixture.db();
        assert_eq!(
            db.read_view()
                .due_watch_rechecks(&HashSet::new(), due, 3)
                .unwrap(),
            Vec::new()
        );
        db.albums
            .set_album_id("Album A", "fixture-new-binding")
            .unwrap();
        assert_eq!(fixture.due(due).len(), 1);
        db.albums
            .set_album_id("Album A", "fixture-bound-album")
            .unwrap();

        fixture.detail(Err(WeiboError::login_required("fixture login required")));
        let tickets = fixture.due(due);
        let err = fetch_watch_rechecks(
            fixture.weibo.as_ref(),
            tickets.clone(),
            None,
            false,
            |ticket| Ok(db.discovery.claim_watch_recheck(ticket, due)?),
        )
        .unwrap_err();
        assert!(err.is_login_required());
        assert_eq!(
            db.discovery.claim_watch_recheck(&tickets[0], due).unwrap(),
            None
        );
        assert_eq!(fixture.due(due + 599).len(), 0);
        assert_eq!(fixture.due(due + 600).len(), 1);
        assert_eq!(db.discovery.count_pending_photos(Some("u_cfg")).unwrap(), 1);

        for status in [418, 429] {
            let fixture = LateWatchFixture::seeded();
            let due = fixture.now + 30 * 60;
            fixture.detail(Err(WeiboError::network_with(
                "fixture rate control",
                Some(1200.0),
                Some(status),
            )));
            assert_eq!(fixture.apply(due).photos_inserted, 0);
            assert_eq!(fixture.due(due + 1199).len(), 0);
            assert_eq!(fixture.due(due + 1200).len(), 1);
            assert_eq!(fixture.apply(due + 1200).photos_inserted, 0);
            assert_eq!(fixture.due(due + 1800).len(), 0);
        }
    }

    #[test]
    fn watch_recheck_keeps_another_authors_photo_out_of_the_owners_queue() {
        for (author, expected) in [("u_other", false), ("u_cfg", true)] {
            let fixture = LateWatchFixture::seeded();
            let due = fixture.now + 30 * 60;
            assert_eq!(fixture.due(due).len(), 1);
            fixture.detail(Ok(Post {
                id: "500010".into(),
                user_id: author.into(),
                is_original: true,
                pic_urls: vec!["https://fixtures.invalid/large/late_candidate.jpg".into()],
                ..Post::default()
            }));
            assert_eq!(fixture.apply(due).photos_inserted, usize::from(expected));
            let saved = fixture
                .db()
                .query_photo_detail("u_cfg", "late_candidate")
                .unwrap();
            assert_eq!(saved.is_some(), expected, "detail author: {author}");
            assert_eq!(fixture.due(due + 600), Vec::new());
        }
    }

    #[test]
    fn live_watch_recheck_cannot_commit_after_its_album_is_removed() {
        use w2g_sync::discovery::watch::{commit_watch_batch, fetch_watch_rechecks};

        let fixture = LateWatchFixture::seeded();
        let due = fixture.now + 30 * 60;
        fixture.detail(Ok(Post {
            id: "500010".to_owned(),
            user_id: "u_cfg".to_owned(),
            is_original: true,
            pic_urls: vec!["https://wx1.sinaimg.cn/large/pic_late_b.jpg".to_owned()],
            ..Post::default()
        }));
        let details = fetch_watch_rechecks(
            fixture.weibo.as_ref(),
            fixture.due(due),
            None,
            false,
            |ticket| Ok(fixture.db().discovery.claim_watch_recheck(ticket, due)?),
        )
        .unwrap();
        assert_eq!(details.len(), 1);
        let db = fixture.db();
        assert!(db.albums.remove_configured_album("Album A").unwrap());
        let outcome = commit_watch_batch(
            &db,
            WatchBatch {
                discovered: &[],
                rechecked: &details,
                now: due,
            },
            &fixture.albums,
            None,
        )
        .unwrap();
        assert_eq!(outcome.photos_inserted, 0);
        assert!(!db.discovery.is_pid_known("u_cfg", "pic_late_b").unwrap());
        assert_eq!(fixture.due(due), Vec::new());
    }

    #[test]
    fn live_watch_recheck_claim_is_durable_and_removed_on_account_wipe() {
        let fixture = LateWatchFixture::seeded();
        let db = fixture.db();
        let due = fixture.now + 30 * 60;
        let initial = fixture.due(due);
        let first_claim = db
            .discovery
            .claim_watch_recheck(&initial[0], due)
            .unwrap()
            .unwrap();
        drop(db);

        let db = fixture.db();
        assert_eq!(
            db.discovery.claim_watch_recheck(&initial[0], due).unwrap(),
            None
        );
        // A crash after making the first request last tick cannot replay that generation.
        let next = fixture.due(due + 600);
        let second_claim = db
            .discovery
            .claim_watch_recheck(&next[0], due + 600)
            .unwrap()
            .unwrap();
        assert_eq!(fixture.due(due + 1200).len(), 0);
        let late = w2g_db::records::PendingPhoto::new("late_then_wiped", "500010", None, 1, 1);
        assert_eq!(
            db.discovery
                .commit_watch_recheck(&first_claim, std::slice::from_ref(&late), due + 600, None)
                .unwrap(),
            0,
        );
        assert_eq!(
            db.discovery
                .commit_watch_recheck(&second_claim, std::slice::from_ref(&late), due + 600, None)
                .unwrap(),
            1,
        );
        assert!(db.discovery.wipe_account("u_cfg").unwrap().is_some());
        db.albums
            .upsert_album_preserving_metadata(None, "Album A", None, vec!["u_cfg".to_owned()])
            .unwrap();
        db.discovery
            .add_pending("u_cfg", &["500010"], &[late], &[])
            .unwrap();
        assert_eq!(fixture.due(due + 1800).len(), 0);
    }

    #[test]
    fn live_watch_recheck_late_photo_follows_current_binding_after_restart() {
        let fixture = LateWatchFixture::seeded();
        let db = fixture.db();
        db.albums
            .upsert_album_shard("Album A", 2026, 2026, "fixture-target-shard", true)
            .unwrap();
        db.albums
            .upsert_album_shard("Album A", 2025, 2025, "fixture-other-shard", true)
            .unwrap();
        let num = db
            .read_view()
            .album_num_for_name("Album A")
            .unwrap()
            .unwrap();
        fixture.detail(Ok(Post {
            id: "500010".to_owned(),
            user_id: "u_cfg".to_owned(),
            is_original: true,
            created_at: Some(dt("2026-12-02T18:10:00+08:00")),
            pic_urls: vec!["https://wx1.sinaimg.cn/large/pic_late_b.jpg".to_owned()],
            ..Post::default()
        }));
        assert_eq!(fixture.apply(fixture.now + 30 * 60).photos_inserted, 1);
        let has_late = |db: &w2g_db::SyncDatabase| {
            db.discovery
                .collect_album_pending_chunk(num, 10, &[])
                .unwrap()
                .iter()
                .any(|(_, rows)| rows.iter().any(|row| row.pid == "pic_late_b"))
        };
        assert!(has_late(&db));
        db.albums
            .upsert_album_shard("Album A", 2025, 2025, "fixture-other-rebound", true)
            .unwrap();
        assert!(has_late(&db));
        db.albums
            .upsert_album_shard("Album A", 2026, 2026, "fixture-target-rebound", true)
            .unwrap();
        assert!(has_late(&db));
        drop(db);
        let db = fixture.db();
        assert!(has_late(&db));
    }

    fn reopened_watch_scope(db: &w2g_db::SyncDatabase) -> w2g_db::PendingAttemptsByUid {
        db.read_view()
            .pending_watch_uids(3)
            .unwrap()
            .into_iter()
            .map(|uid| (uid, w2g_db::PendingAttempts::retries(3)))
            .collect()
    }

    #[test]
    fn quiet_watch_uploads_only_the_late_pid_after_restart() {
        let fixture = LateWatchFixture::seeded();
        fixture.detail(Ok(Post {
            id: "500010".to_owned(),
            user_id: "u_cfg".to_owned(),
            created_at: Some(dt("2026-12-02T18:10:00+08:00")),
            is_original: true,
            pic_urls: vec!["https://wx1.sinaimg.cn/large/pic_late_b.jpg".to_owned()],
            ..Post::default()
        }));
        assert_eq!(fixture.apply(fixture.now + 30 * 60).photos_inserted, 1);
        let albums = vec![("Album A".to_owned(), vec!["u_cfg".to_owned()])];
        let (settings, db) = temp_settings_and_db(fixture.db_path.parent().unwrap(), albums);
        let scope = reopened_watch_scope(&db);
        run_watch_drain_check(&settings, &db, &fixture.weibo, "pic_late_b", scope);
        assert_eq!(
            db.query_photo_detail("u_cfg", "pic_late_b")
                .unwrap()
                .unwrap()
                .item
                .status,
            PhotoStatus::Uploaded.as_str(),
        );
        // Original, still unattempted sibling from before the restart stays for ordinary Sync.
        let sibling = db
            .query_photo_detail("u_cfg", "pic_watch_1")
            .unwrap()
            .unwrap()
            .item;
        assert_eq!(sibling.status, PhotoStatus::Pending.as_str());
        assert_eq!(sibling.attempts, 0);
        assert!(reopened_watch_scope(&db).is_empty());
    }

    fn run_watch_drain_check(
        settings: &w2g_core::config::Settings,
        db: &std::sync::Arc<w2g_db::SyncDatabase>,
        weibo: &std::sync::Arc<WatchMockWeibo>,
        pid: &str,
        scope: w2g_db::PendingAttemptsByUid,
    ) {
        use crate::support::{MockRpcBackend, make_patterned_jpeg};
        use std::sync::Arc;
        use std::sync::atomic::Ordering;
        use w2g_core::shutdown::GracefulShutdown;
        use w2g_sync::ports::WeiboClientOps;
        use w2g_sync::sync_run::{SyncDeps, SyncRunOptions, run_sync_with_deps_options};

        let media = Arc::new(MockMedia::default());
        let jpg = make_patterned_jpeg(200, 200, 11);
        media.previews.lock().unwrap().insert(
            format!("https://wx1.sinaimg.cn/mw1024/{pid}.jpg"),
            jpg.clone(),
        );
        media.originals.lock().unwrap().insert(
            format!("https://wx1.sinaimg.cn/large/{pid}.jpg"),
            Ok(Some(jpg)),
        );
        let backend = Arc::new(MockRpcBackend::default());
        let gp_client = MockRpcBackend::client(Arc::clone(&backend));
        let face_filter = Arc::new(MockFaceAnalyzer::default());
        let shutdown = Arc::new(GracefulShutdown::new());

        let weibo_ops: Arc<dyn WeiboClientOps> = Arc::<WatchMockWeibo>::clone(weibo);
        crate::support::bind_test_destinations(settings, db);
        let stats = run_sync_with_deps_options(
            settings,
            SyncDeps {
                db: Arc::clone(db),
                weibo: weibo_ops,
                gp_client,
                media,
                face_filter: Some(face_filter),
                shutdown,
                report_interval_secs: None,
                batch_progress: None,
                activity: None,
            },
            None,
            true,
            SyncRunOptions {
                origin: w2g_sync::run_plan::PlanOrigin::Watch,
                trigger_name: Some("watch"),
                skip_discovery: true,
                skip_startup_metadata: true,
                pending_attempts_by_uid: Some(scope),
                on_bridge_ready: None,
                face_filter_override: None,
            },
        )
        .unwrap();

        assert_eq!(stats.uploaded, 1);
        assert_eq!(weibo.wall_calls.load(Ordering::SeqCst), 0);
        assert_eq!(weibo.follow_calls.load(Ordering::SeqCst), 0);
    }

    #[test]
    fn watch_poll_hydrates_commits_and_drains_without_wall_or_follow_calls() {
        use std::sync::atomic::Ordering;

        use w2g_db::FeedWatermark;
        use w2g_sync::discovery::feed::FeedDiscoveryConfig;
        use w2g_sync::discovery::watch::{
            WatchPollRequest, build_uid_to_album_map, commit_watch_posts,
            fetch_watch_posts_details, poll_watch_feed,
        };

        let dir = TempDir::new().unwrap();
        let albums = vec![("Album A".to_owned(), vec!["u_cfg".to_owned()])];
        let (settings, db) = temp_settings_and_db(dir.path(), albums);
        db.albums
            .ensure_runtime_album_for_uids("Album A", &[String::from("u_cfg")])
            .unwrap();
        // Set an existing partial discovery cursor to verify watch never overwrites it.
        db.discovery
            .record_discovery_page("u_cfg", &["known_post"], &[], Some("cur_keep"), false, &[])
            .unwrap();

        let weibo = build_watch_mock_weibo();
        let configured_uids = HashSet::from(["u_cfg".to_owned()]);
        let mut resolved_gid = None;
        let poll_out = poll_watch_feed(
            &WatchPollRequest {
                weibo: weibo.as_ref(),
                cfg: &FeedDiscoveryConfig::default(),
                configured_uids: &configured_uids,
                watermark: Some(FeedWatermark {
                    group_id: 110_001_234_567_890,
                    post_id: 500_000,
                    posted_ts: 1_796_205_000,
                }),
                stop_event: None,
                sleep_enabled: false,
                wall_page_delay: 0.0,
            },
            &mut resolved_gid,
            |uid, post_id| db.discovery.is_post_known(uid, post_id),
        )
        .unwrap()
        .expect("poll outcome");

        assert!(poll_out.reached_watermark);
        assert_eq!(poll_out.new_posts.len(), 1);
        assert_eq!(poll_out.new_posts[0].post_id, "500010");
        assert_eq!(weibo.follow_calls.load(Ordering::SeqCst), 0);
        assert_eq!(weibo.wall_calls.load(Ordering::SeqCst), 0);

        // Transient detail error sets had_transient_failure = true.
        let transient_fetch = fetch_watch_posts_details(
            weibo.as_ref(),
            &[w2g_sync::discovery::watch::WatchPollPost {
                uid: "u_cfg".to_owned(),
                post_id: "missing_transient".to_owned(),
            }],
            None,
            false,
        )
        .unwrap();
        assert!(transient_fetch.had_transient_failure);
        assert!(transient_fetch.posts.is_empty());

        let fetch =
            fetch_watch_posts_details(weibo.as_ref(), &poll_out.new_posts, None, false).unwrap();
        assert!(!fetch.had_transient_failure);
        assert_eq!(fetch.posts.len(), 1);

        let uid_to_album = build_uid_to_album_map(&settings.albums);
        let commit = commit_watch_posts(
            &db,
            &fetch.posts,
            &uid_to_album,
            Some((110_001_234_567_890, 500_012, 1_796_206_300)),
        )
        .unwrap();
        assert_eq!(commit.posts_committed, 1);
        assert_eq!(commit.photos_inserted, 1);

        // Discovery cursor and completion flag stayed untouched!
        let user_state = db.discovery.get_user_state("u_cfg").unwrap();
        assert!(!user_state.discovery_completed);
        assert_eq!(user_state.discovery_cursor.as_deref(), Some("cur_keep"));
        assert_eq!(
            db.discovery.get_feed_watermark().unwrap(),
            Some(FeedWatermark {
                group_id: 110_001_234_567_890,
                post_id: 500_012,
                posted_ts: 1_796_206_300,
            })
        );

        run_watch_drain_check(
            &settings,
            &db,
            &weibo,
            "pic_watch_1",
            w2g_db::PendingAttemptsByUid::from([(
                "u_cfg".to_owned(),
                w2g_db::PendingAttempts {
                    max_attempts: 3,
                    fresh_posts: ["500010".to_owned()].into(),
                },
            )]),
        );
    }

    fn seed_live_bridge_fixture() -> (std::sync::Arc<MockWeibo>, std::sync::Arc<MockMedia>) {
        use crate::support::make_patterned_jpeg;
        use std::sync::Arc;

        let weibo = Arc::new(MockWeibo::default());
        weibo.wall_pages.lock().unwrap().insert(
            "u_live".to_owned(),
            vec![(
                None,
                vec![ImageWallItem {
                    post_id: "p_seed".to_owned(),
                    pid_hint: Some("pic_seed".to_owned()),
                }],
                None,
            )],
        );
        weibo.posts.lock().unwrap().insert(
            "p_seed".to_owned(),
            Ok(Post {
                id: "p_seed".to_owned(),
                user_id: "u_live".to_owned(),
                created_at: Some(dt("2026-12-01T10:00:00+08:00")),
                is_original: true,
                pic_urls: vec!["https://wx1.sinaimg.cn/large/pic_seed.jpg".to_owned()],
                ..Post::default()
            }),
        );

        let media = Arc::new(MockMedia::default());
        let jpg_a = make_patterned_jpeg(200, 200, 21);
        let jpg_b = make_patterned_jpeg(200, 200, 99);
        media.previews.lock().unwrap().insert(
            "https://wx1.sinaimg.cn/mw1024/pic_seed.jpg".to_owned(),
            jpg_a.clone(),
        );
        media.originals.lock().unwrap().insert(
            "https://wx1.sinaimg.cn/large/pic_seed.jpg".to_owned(),
            Ok(Some(jpg_a)),
        );
        media.previews.lock().unwrap().insert(
            "https://wx1.sinaimg.cn/mw1024/pic_inj.jpg".to_owned(),
            jpg_b.clone(),
        );
        media.originals.lock().unwrap().insert(
            "https://wx1.sinaimg.cn/large/pic_inj.jpg".to_owned(),
            Ok(Some(jpg_b)),
        );
        (weibo, media)
    }

    #[test]
    fn active_sync_bridge_injects_while_open_and_rejects_after_close() {
        use std::sync::Arc;
        use std::sync::atomic::{AtomicBool, Ordering};

        use w2g_core::shutdown::GracefulShutdown;
        use w2g_sync::discovery::candidates::post_record_from_post;
        use w2g_sync::discovery::watch::HydratedWatchPost;
        use w2g_sync::ports::WeiboClientOps;
        use w2g_sync::sync_run::{
            ActiveSyncBridge, SyncDeps, SyncRunOptions, run_sync_with_deps_options,
        };

        use crate::support::MockRpcBackend;

        let dir = TempDir::new().unwrap();
        let albums = vec![("Album B".to_owned(), vec!["u_live".to_owned()])];
        let (settings, db) = temp_settings_and_db(dir.path(), albums);
        db.albums
            .ensure_runtime_album_for_uids("Album B", &[String::from("u_live")])
            .unwrap();

        let (weibo, media) = seed_live_bridge_fixture();

        let injected = Arc::new(AtomicBool::new(false));
        let captured_bridge: Arc<Mutex<Option<ActiveSyncBridge>>> = Arc::new(Mutex::new(None));
        let inj_flag = Arc::clone(&injected);
        let cap_ref = Arc::clone(&captured_bridge);

        let post_inj = Post {
            id: "p_inj".to_owned(),
            user_id: "u_live".to_owned(),
            created_at: Some(dt("2026-12-02T18:15:00+08:00")),
            is_original: true,
            pic_urls: vec!["https://wx1.sinaimg.cn/large/pic_inj.jpg".to_owned()],
            ..Post::default()
        };
        let hydrated = HydratedWatchPost {
            uid: "u_live".to_owned(),
            post_id: "p_inj".to_owned(),
            record: post_record_from_post(&post_inj, PostStatus::Pending),
            photos: w2g_sync::discovery::pending_from_post(&post_inj),
        };
        let hydrated_clone = hydrated.clone();

        let on_bridge_ready: Arc<dyn Fn(ActiveSyncBridge) + Send + Sync> =
            Arc::new(move |bridge: ActiveSyncBridge| {
                *cap_ref.lock().unwrap() = Some(bridge.clone());
                // Unowned UID must be refused cleanly.
                let unowned = HydratedWatchPost {
                    uid: "u_unknown".to_owned(),
                    post_id: "p_unk".to_owned(),
                    record: hydrated_clone.record.clone(),
                    photos: Vec::new(),
                };
                assert!(
                    bridge
                        .try_inject(WatchBatch::new(&[unowned]))
                        .unwrap()
                        .is_none()
                );
                let res = bridge
                    .try_inject(WatchBatch::new(std::slice::from_ref(&hydrated_clone)))
                    .unwrap()
                    .expect("injected while open");
                assert_eq!(res.photos_inserted, 1);
                inj_flag.store(true, Ordering::SeqCst);
            });

        let backend = Arc::new(MockRpcBackend::default());
        let gp_client = MockRpcBackend::client(Arc::clone(&backend));
        let face_filter = Arc::new(MockFaceAnalyzer::default());
        let shutdown = Arc::new(GracefulShutdown::new());

        let weibo_ops: Arc<dyn WeiboClientOps> = weibo;
        crate::support::bind_test_destinations(&settings, &db);
        let stats = run_sync_with_deps_options(
            &settings,
            SyncDeps {
                db: Arc::clone(&db),
                weibo: weibo_ops,
                gp_client,
                media,
                face_filter: Some(face_filter),
                shutdown,
                report_interval_secs: None,
                batch_progress: None,
                activity: None,
            },
            None,
            true,
            SyncRunOptions {
                origin: w2g_sync::run_plan::PlanOrigin::Cli,
                trigger_name: None,
                skip_discovery: false,
                skip_startup_metadata: true,
                pending_attempts_by_uid: None,
                on_bridge_ready: Some(on_bridge_ready),
                face_filter_override: None,
            },
        )
        .unwrap();

        assert!(injected.load(Ordering::SeqCst));
        assert_eq!(stats.uploaded, 2);
        assert!(db.discovery.get_feed_watermark().unwrap().is_none());

        // Once the run finished, the bridge is closed and rejects further injections.
        let bridge = captured_bridge.lock().unwrap().clone().expect("bridge");
        assert!(
            bridge
                .try_inject(WatchBatch::new(&[hydrated]))
                .unwrap()
                .is_none()
        );
    }

    #[test]
    fn active_sync_bridge_rejects_after_shutdown_stop_without_committing() {
        use std::sync::Arc;
        use std::sync::atomic::Ordering;

        use w2g_core::models::RunStatus;
        use w2g_core::shutdown::GracefulShutdown;
        use w2g_sync::discovery::candidates::post_record_from_post;
        use w2g_sync::discovery::watch::HydratedWatchPost;
        use w2g_sync::ports::WeiboClientOps;
        use w2g_sync::sync_run::{
            ActiveSyncBridge, SyncDeps, SyncRunOptions, run_sync_with_deps_outcome,
        };

        use crate::support::MockRpcBackend;

        let dir = TempDir::new().unwrap();
        let albums = vec![("Album B".to_owned(), vec!["u_live".to_owned()])];
        let (settings, db) = temp_settings_and_db(dir.path(), albums);
        db.albums
            .ensure_runtime_album_for_uids("Album B", &[String::from("u_live")])
            .unwrap();

        let (weibo, media) = seed_live_bridge_fixture();
        let shutdown = Arc::new(GracefulShutdown::new());
        let shutdown_cb = Arc::clone(&shutdown);
        let db_cb = Arc::clone(&db);

        let post_inj = Post {
            id: "p_stop_reject".to_owned(),
            user_id: "u_live".to_owned(),
            created_at: Some(dt("2026-12-02T18:20:00+08:00")),
            is_original: true,
            pic_urls: vec!["https://wx1.sinaimg.cn/large/pic_inj.jpg".to_owned()],
            ..Post::default()
        };
        let hydrated = HydratedWatchPost {
            uid: "u_live".to_owned(),
            post_id: "p_stop_reject".to_owned(),
            record: post_record_from_post(&post_inj, PostStatus::Pending),
            photos: w2g_sync::discovery::pending_from_post(&post_inj),
        };
        let on_bridge_ready: Arc<dyn Fn(ActiveSyncBridge) + Send + Sync> =
            Arc::new(move |bridge: ActiveSyncBridge| {
                shutdown_cb.request_stop("test stop");
                let res = bridge
                    .try_inject(WatchBatch::new(std::slice::from_ref(&hydrated)))
                    .unwrap();
                assert!(res.is_none());
                assert!(
                    !db_cb
                        .discovery
                        .is_post_known("u_live", "p_stop_reject")
                        .unwrap()
                );
                assert!(db_cb.discovery.get_feed_watermark().unwrap().is_none());
            });

        let backend = Arc::new(MockRpcBackend::default());
        let gp_client = MockRpcBackend::client(Arc::clone(&backend));
        let face_filter = Arc::new(MockFaceAnalyzer::default());
        let weibo_ops: Arc<dyn WeiboClientOps> = weibo;
        crate::support::bind_test_destinations(&settings, &db);
        let outcome = run_sync_with_deps_outcome(
            &settings,
            SyncDeps {
                db,
                weibo: weibo_ops,
                gp_client,
                media,
                face_filter: Some(face_filter),
                shutdown,
                report_interval_secs: None,
                batch_progress: None,
                activity: None,
            },
            None,
            true,
            SyncRunOptions {
                origin: w2g_sync::run_plan::PlanOrigin::Cli,
                trigger_name: None,
                skip_discovery: false,
                skip_startup_metadata: true,
                pending_attempts_by_uid: None,
                on_bridge_ready: Some(on_bridge_ready),
                face_filter_override: None,
            },
        )
        .unwrap();
        assert_eq!(outcome.status, RunStatus::Interrupted);
        assert_eq!(outcome.stats.uploaded, 0);
        assert_eq!(backend.stage_upload_calls.load(Ordering::SeqCst), 0);
    }

    #[test]
    fn permanent_image_errors_commit_as_failed_while_transient_stay_pending() {
        use std::sync::Arc;

        use w2g_core::models::PhotoStatus;
        use w2g_core::shutdown::GracefulShutdown;
        use w2g_db::records::{PendingPhoto, PostRecord};
        use w2g_sync::ports::{MediaDownloader, WeiboClientOps};
        use w2g_sync::sync_run::{SyncDeps, SyncRunOptions, run_sync_with_deps_options};
        use w2g_weibo::cdn::MediaFetchError;

        use crate::support::{MockRpcBackend, MockWeibo, make_patterned_jpeg};

        let dir = TempDir::new().unwrap();
        let albums = vec![("AlbFail".to_owned(), vec!["u_fail".to_owned()])];
        let (settings, db) = temp_settings_and_db(dir.path(), albums);
        db.albums
            .ensure_runtime_album_for_uids("AlbFail", &[String::from("u_fail")])
            .unwrap();

        let mut post = PostRecord::new("p_mix");
        post.posted_ts = Some(1_796_200_000.0);
        db.discovery
            .add_pending(
                "u_fail",
                &["p_mix"],
                &[
                    PendingPhoto::new("pid_404", "p_mix", None, 1, 4),
                    PendingPhoto::new("pid_big", "p_mix", None, 2, 4),
                    PendingPhoto::new("pid_bad_bytes", "p_mix", None, 3, 4),
                    PendingPhoto::new("pid_500", "p_mix", None, 4, 4),
                ],
                &[post],
            )
            .unwrap();

        let media: Arc<MockMedia> = Arc::new(MockMedia::default());
        for pid in ["pid_404", "pid_big", "pid_bad_bytes", "pid_500"] {
            media.previews.lock().unwrap().insert(
                format!("https://wx1.sinaimg.cn/mw1024/{pid}.jpg"),
                make_patterned_jpeg(160, 160, 7),
            );
        }
        let mut orig = media.originals.lock().unwrap();
        orig.insert(
            "https://wx1.sinaimg.cn/large/pid_404.jpg".to_owned(),
            Err(MediaFetchError::Network {
                message: "HTTP 404".to_owned(),
                status_code: Some(404),
                retry_after_secs: None,
                source: None,
            }),
        );
        orig.insert(
            "https://wx1.sinaimg.cn/large/pid_big.jpg".to_owned(),
            Ok(None),
        );
        orig.insert(
            "https://wx1.sinaimg.cn/large/pid_bad_bytes.jpg".to_owned(),
            Ok(Some(b"not-an-image".to_vec())),
        );
        orig.insert(
            "https://wx1.sinaimg.cn/large/pid_500.jpg".to_owned(),
            Err(MediaFetchError::Network {
                message: "HTTP 500".to_owned(),
                status_code: Some(500),
                retry_after_secs: None,
                source: None,
            }),
        );
        drop(orig);

        let weibo: Arc<dyn WeiboClientOps> = Arc::new(MockWeibo::default());
        let backend = Arc::new(MockRpcBackend::default());
        let gp_client = MockRpcBackend::client(Arc::clone(&backend));
        let face_filter = Arc::new(MockFaceAnalyzer::default());
        let shutdown = Arc::new(GracefulShutdown::new());
        let media_dl: Arc<dyn MediaDownloader> = media;

        crate::support::bind_test_destinations(&settings, &db);
        let stats = run_sync_with_deps_options(
            &settings,
            SyncDeps {
                db: Arc::clone(&db),
                weibo,
                gp_client,
                media: media_dl,
                face_filter: Some(face_filter),
                shutdown,
                report_interval_secs: None,
                batch_progress: None,
                activity: None,
            },
            None,
            true,
            SyncRunOptions {
                origin: w2g_sync::run_plan::PlanOrigin::Cli,
                trigger_name: None,
                skip_discovery: true,
                skip_startup_metadata: true,
                pending_attempts_by_uid: None,
                on_bridge_ready: None,
                face_filter_override: None,
            },
        )
        .unwrap();

        assert_eq!(stats.uploaded, 0);
        assert!(stats.failed >= 4);
        assert_eq!(
            db.discovery.count_pending_photos(Some("u_fail")).unwrap(),
            1
        );

        for pid in ["pid_404", "pid_big", "pid_bad_bytes"] {
            let detail = db.query_photo_detail("u_fail", pid).unwrap().unwrap().item;
            assert_eq!(detail.status, PhotoStatus::Failed.as_str(), "pid={pid}");
            assert_eq!(detail.attempts, 1, "pid={pid}");
        }
        let transient = db
            .query_photo_detail("u_fail", "pid_500")
            .unwrap()
            .unwrap()
            .item;
        assert_eq!(transient.status, PhotoStatus::Pending.as_str());
        assert_eq!(transient.attempts, 1);
    }

    #[test]
    fn watch_retries_transient_failure_once_per_poll_and_leaves_other_work_alone() {
        use std::sync::Arc;

        use crate::support::{MockRpcBackend, make_patterned_jpeg};
        use w2g_core::shutdown::GracefulShutdown;
        use w2g_db::{PendingAttemptsByUid, PendingPhoto, PostRecord};
        use w2g_sync::sync_run::{SyncDeps, SyncRunOptions, run_sync_with_deps_options};

        let dir = TempDir::new().unwrap();
        let albums = vec![("AlbWatch".to_owned(), vec!["u_watch".to_owned()])];
        let (settings, db) = temp_settings_and_db(dir.path(), albums);
        db.albums
            .ensure_runtime_album_for_uids("AlbWatch", &["u_watch".to_owned()])
            .unwrap();
        db.discovery
            .add_pending(
                "u_watch",
                &["p_mix"],
                &[
                    PendingPhoto::new("retry", "p_mix", None, 1, 2),
                    PendingPhoto::new("gone", "p_mix", None, 2, 2),
                ],
                &[PostRecord::new("p_mix")],
            )
            .unwrap();

        let media = Arc::new(MockMedia::default());
        let jpg = make_patterned_jpeg(200, 200, 15);
        for (pid, status) in [("retry", 503), ("gone", 404)] {
            media.previews.lock().unwrap().insert(
                format!("https://wx1.sinaimg.cn/mw1024/{pid}.jpg"),
                jpg.clone(),
            );
            media.originals.lock().unwrap().insert(
                format!("https://wx1.sinaimg.cn/large/{pid}.jpg"),
                Err(MediaFetchError::Network {
                    message: format!("HTTP {status}"),
                    status_code: Some(status),
                    retry_after_secs: None,
                    source: None,
                }),
            );
        }

        let drain = |fresh_posts| {
            crate::support::bind_test_destinations(&settings, &db);
            run_sync_with_deps_options(
                &settings,
                SyncDeps {
                    db: Arc::clone(&db),
                    weibo: Arc::new(MockWeibo::default()),
                    gp_client: MockRpcBackend::client(Arc::new(MockRpcBackend::default())),
                    media: Arc::<MockMedia>::clone(&media),
                    face_filter: Some(Arc::new(MockFaceAnalyzer::default())),
                    shutdown: Arc::new(GracefulShutdown::new()),
                    report_interval_secs: None,
                    batch_progress: None,
                    activity: None,
                },
                None,
                true,
                SyncRunOptions {
                    origin: w2g_sync::run_plan::PlanOrigin::Watch,
                    trigger_name: Some("watch"),
                    skip_discovery: true,
                    skip_startup_metadata: true,
                    pending_attempts_by_uid: Some(PendingAttemptsByUid::from([(
                        "u_watch".to_owned(),
                        w2g_db::PendingAttempts {
                            max_attempts: 3,
                            fresh_posts,
                        },
                    )])),
                    ..Default::default()
                },
            )
            .unwrap()
        };
        let photo = |pid| db.query_photo_detail("u_watch", pid).unwrap().unwrap().item;

        assert_eq!(drain(["p_mix".to_owned()].into()).uploaded, 0);
        assert_eq!(photo("retry").attempts, 1);
        assert_eq!(photo("gone").status, PhotoStatus::Failed.as_str());
        assert_eq!(db.read_view().pending_retry_uids(3).unwrap().len(), 1);

        db.discovery
            .add_pending(
                "u_watch",
                &["backlog"],
                &[PendingPhoto::new("other", "backlog", None, 1, 1)],
                &[PostRecord::new("backlog")],
            )
            .unwrap();
        media.fetched_urls.lock().unwrap().clear();
        media.originals.lock().unwrap().insert(
            "https://wx1.sinaimg.cn/large/retry.jpg".to_owned(),
            Ok(Some(jpg)),
        );
        assert_eq!(drain([].into()).uploaded, 1);
        assert_eq!(photo("retry").status, PhotoStatus::Uploaded.as_str());
        assert_eq!(photo("other").attempts, 0);
        assert!(db.read_view().pending_retry_uids(3).unwrap().is_empty());
        assert!(
            media
                .fetched_urls
                .lock()
                .unwrap()
                .iter()
                .all(|u| u.contains("retry"))
        );
    }

    #[test]
    fn gif_pid_prefilter_and_j6_ratio_filter_skip_network_when_enabled() {
        let dir = TempDir::new().unwrap();
        let (_settings, db) = temp_settings_and_db(dir.path(), vec![]);
        let face = MockFaceAnalyzer::default();
        let ratio_auto = w2g_media::aspect_ratio::AspectRatioFilter::new::<&str>(None, true, true);
        let gif_on = w2g_media::gif_filter::GifFilter::new(true);
        let gif_off = w2g_media::gif_filter::GifFilter::new(false);

        // g2 (32), g3 (32), and g6 (34) GIF PIDs disguised with `.jpg` skip network when gif filter is enabled.
        for (idx, gif_pid) in [
            "001SyntheticPidExamplg20u01hcq00",
            "001SyntheticPidExamplg30k00k0q00",
            "001SyntheticPidExamplg641861uq00xx",
        ]
        .iter()
        .enumerate()
        {
            let media = MockMedia::default();
            let ctx = screening_ctx(&db, &media, &face, &ratio_auto, &gif_on, None);
            let cand = Candidate::new(
                format!("p_gif_{idx}"),
                *gif_pid,
                format!("https://wx1.sinaimg.cn/large/{gif_pid}.jpg"),
            )
            .with_preview_url(format!("https://wx1.sinaimg.cn/mw1024/{gif_pid}.jpg"));
            let out = process_candidate(cand, &ctx);
            assert_eq!(out.result.status, ScreenOutcome::Gif);
            assert_eq!(out.bytes_downloaded, 0);
            assert!(media.fetched_urls.lock().unwrap().is_empty());
        }

        // With gif filter disabled, a g3 PID still proceeds to download.
        let pid_g3 = "001SyntheticPidExamplg30k00k0q00";
        let large_url = format!("https://wx1.sinaimg.cn/large/{pid_g3}.jpg");
        let media_off = MockMedia::default();
        media_off.previews.lock().unwrap().insert(
            format!("https://wx1.sinaimg.cn/mw1024/{pid_g3}.jpg"),
            make_test_jpeg(720, 720, 5, 10, 15),
        );
        media_off.originals.lock().unwrap().insert(
            large_url.clone(),
            Ok(Some(make_test_jpeg(720, 720, 5, 10, 15))),
        );
        let ctx_off = screening_ctx(&db, &media_off, &face, &ratio_auto, &gif_off, None);
        let cand_off = Candidate::new("p_gif_allow", pid_g3, &large_url)
            .with_preview_url(format!("https://wx1.sinaimg.cn/mw1024/{pid_g3}.jpg"));
        let out_off = process_candidate(cand_off, &ctx_off);
        assert_eq!(out_off.result.status, ScreenOutcome::Matched);
        assert!(!media_off.fetched_urls.lock().unwrap().is_empty());

        // 34-char j6 PID encoding 400x100 rejects InvalidRatio with zero CDN requests.
        let pid_j6_wide = "001SyntheticPidExamplj60b402sq00xx";
        assert_eq!(
            w2g_core::sina_cdn::parse_sina_pid_dimensions(pid_j6_wide),
            Some((400, 100))
        );
        let media_j6 = MockMedia::default();
        let ctx_j6 = screening_ctx(&db, &media_j6, &face, &ratio_auto, &gif_on, None);
        let cand_j6 = Candidate::new(
            "p_j6_wide",
            pid_j6_wide,
            format!("https://wx1.sinaimg.cn/large/{pid_j6_wide}.jpg"),
        )
        .with_preview_url(format!("https://wx1.sinaimg.cn/mw1024/{pid_j6_wide}.jpg"));
        let out_j6 = process_candidate(cand_j6, &ctx_j6);
        assert_eq!(out_j6.result.status, ScreenOutcome::InvalidRatio);
        assert_eq!(out_j6.result.width, Some(400));
        assert_eq!(out_j6.result.height, Some(100));
        assert!(media_j6.fetched_urls.lock().unwrap().is_empty());
    }

    #[test]
    fn early_gif_preview_abort_rejects_without_large_fallback() {
        use w2g_weibo::cdn::PreviewFetch;

        struct EarlyGifMedia {
            calls: Mutex<Vec<String>>,
        }

        impl MediaDownloader for EarlyGifMedia {
            fn fetch_preview_bytes(
                &self,
                _url: &str,
                _stop_event: Option<&StopEvent>,
            ) -> Option<Vec<u8>> {
                panic!("screen_preview_stage should call fetch_preview_checked")
            }

            fn fetch_preview_checked(
                &self,
                url: &str,
                reject_gif: bool,
                _stop_event: Option<&StopEvent>,
            ) -> PreviewFetch {
                assert!(reject_gif);
                self.calls.lock().unwrap().push(url.to_owned());
                PreviewFetch::Gif
            }

            fn fetch_image_bytes(
                &self,
                url: &str,
                _stop_event: Option<&StopEvent>,
            ) -> Result<Option<Vec<u8>>, MediaFetchError> {
                self.calls.lock().unwrap().push(url.to_owned());
                Ok(None)
            }

            fn fetch_live_video_bytes(
                &self,
                _url: &str,
                _stop_event: Option<&StopEvent>,
            ) -> Result<Option<Vec<u8>>, MediaFetchError> {
                Ok(None)
            }
        }

        let dir = TempDir::new().unwrap();
        let (_settings, db) = temp_settings_and_db(dir.path(), vec![]);
        let face = MockFaceAnalyzer::default();
        let (ratio, gif) = default_screen_filters();
        let media = EarlyGifMedia {
            calls: Mutex::new(Vec::new()),
        };
        let ctx = screening_ctx(&db, &media, &face, &ratio, &gif, None);
        let cand = Candidate::new(
            "p_early_gif",
            "legacy_pid_001",
            "https://wx1.sinaimg.cn/large/legacy_pid_001.jpg",
        )
        .with_preview_url("https://wx1.sinaimg.cn/mw1024/legacy_pid_001.jpg");
        let out = process_candidate(cand, &ctx);
        assert_eq!(out.result.status, ScreenOutcome::Gif);
        assert_eq!(out.bytes_downloaded, 0);
        assert_eq!(
            media.calls.lock().unwrap().as_slice(),
            ["https://wx1.sinaimg.cn/mw1024/legacy_pid_001.jpg"]
        );
    }

    fn seed_uploaded_phash_row(
        db: &w2g_db::SyncDatabase,
        pid: &str,
        post_id: &str,
        batch_num: i64,
        phash: u64,
        live_embedded: bool,
        dims: (i64, i64),
    ) -> AlbumHashIndex {
        let mut rec = w2g_db::records::PhotoRecord::new(pid, post_id, PhotoStatus::Uploaded);
        rec.live_embedded = live_embedded;
        rec.width = Some(dims.0);
        rec.height = Some(dims.1);
        rec.final_bytes = Some(5_000_000);
        rec.phash = Some(phash);
        rec.media_key = Some(format!("mk_{pid}"));
        rec.dedup_key = Some(format!("dk_{pid}"));
        db.photos
            .record_batch_sync(
                "100",
                batch_num,
                &[post_id.to_owned()],
                &[rec],
                Some("AlbDedup"),
                &[w2g_db::records::PostRecord::new(post_id)],
            )
            .unwrap();
        AlbumHashIndex::new(
            "AlbDedup",
            std::sync::Arc::new(w2g_core::config_profiles::PhashConfig {
                same_uid_threshold: 2,
                cross_uid_threshold: 4,
                same_uid_overrides: std::collections::BTreeMap::default(),
            }),
            true,
            Some(&[(phash, pid, Some("100"))]),
        )
        .unwrap()
    }

    #[test]
    fn equal_quality_margin_requires_the_original_before_rejecting_a_duplicate() {
        use w2g_sync::dedup::arbitrate::{AlbumCollisionCtx, is_guaranteed_losing_duplicate};

        let dir = TempDir::new().unwrap();
        let uids = ["100".to_owned(), "200".to_owned()];
        let (_, db) =
            temp_settings_and_db(dir.path(), vec![("AlbDedup".to_owned(), uids.to_vec())]);
        db.albums
            .ensure_runtime_album_for_uids("AlbDedup", &uids)
            .unwrap();
        let hash = 0x1122_3344_5566_7788;
        let index =
            seed_uploaded_phash_row(&db, "existing", "existing-post", 1, hash, false, (105, 100));
        let ctx = AlbumCollisionCtx {
            db: &db,
            album_name: "AlbDedup",
            scoped_run: false,
            album_uids: &uids,
            hash_index: &index,
            batch_qualities: None,
            batch_in_flight: None,
            stop_flag: None,
        };
        let candidate = Candidate::new("new-post", "new", "synthetic.jpg").with_uid("200", 1);
        // The 5% margin is inclusive. Only a strictly smaller candidate can skip the fetch.
        for (width, should_skip) in [(99, true), (100, false), (101, false)] {
            assert_eq!(
                is_guaranteed_losing_duplicate(&candidate, "200", hash, (width, 100), &ctx),
                should_skip
            );
        }
    }

    // The preview supplies the pHash. Only the original's dimensions and byte size matter.
    fn blank_jpeg(width: u32, height: u32) -> Vec<u8> {
        let mut bytes = Vec::new();
        image::DynamicImage::new_luma8(width, height)
            .write_to(
                &mut std::io::Cursor::new(&mut bytes),
                image::ImageFormat::Jpeg,
            )
            .unwrap();
        bytes
    }

    #[test]
    fn pre_large_phash_short_circuit_skips_guaranteed_losers_and_keeps_close_or_better() {
        let dir = TempDir::new().unwrap();
        let uids = ["100".to_owned(), "200".to_owned()];
        let (_settings, db) =
            temp_settings_and_db(dir.path(), vec![("AlbDedup".to_owned(), uids.to_vec())]);
        let album_num = db
            .albums
            .ensure_runtime_album_for_uids("AlbDedup", &uids)
            .unwrap();

        let shared_jpg = crate::support::make_patterned_jpeg(240, 320, 77);
        let shared_phash = compute_phash_from_bytes(&shared_jpg).expect("valid phash");
        let small_idx = seed_uploaded_phash_row(
            &db,
            "existing_still_pid",
            "post_ex_still",
            1,
            shared_phash,
            false,
            (1080, 1440),
        );
        let big_jpg = crate::support::make_patterned_jpeg(240, 320, 55);
        let big_phash = compute_phash_from_bytes(&big_jpg).expect("valid big phash");
        let big_idx = seed_uploaded_phash_row(
            &db,
            "existing_big_pid",
            "post_ex_big",
            2,
            big_phash,
            false,
            (2000, 3000),
        );

        let run_case = |post_id: &str,
                        pid: &str,
                        preview: Vec<u8>,
                        orig: Option<Vec<u8>>,
                        index: &AlbumHashIndex| {
            let face = MockFaceAnalyzer::default();
            let (ratio, gif) = default_screen_filters();
            let media = MockMedia::default();
            media
                .previews
                .lock()
                .unwrap()
                .insert(format!("https://wx1.sinaimg.cn/mw1024/{pid}.jpg"), preview);
            if let Some(large_bytes) = orig {
                media.originals.lock().unwrap().insert(
                    format!("https://wx1.sinaimg.cn/large/{pid}.jpg"),
                    Ok(Some(large_bytes)),
                );
            }
            let mut ctx = screening_ctx(&db, &media, &face, &ratio, &gif, Some(index));
            ctx.uid = "200";
            ctx.uid_rank = 1;
            ctx.album_num = Some(album_num);
            ctx.album_name = "AlbDedup";
            ctx.album_uids = &uids;
            let out = process_candidate(
                Candidate::new(
                    post_id,
                    pid,
                    format!("https://wx1.sinaimg.cn/large/{pid}.jpg"),
                )
                .with_preview_url(format!("https://wx1.sinaimg.cn/mw1024/{pid}.jpg"))
                .with_uid("200", 1),
                &ctx,
            );
            let fetched = media.fetched_urls.lock().unwrap().clone();
            (out.result.status, fetched)
        };

        // 1. Lower-res (1080x1440 = 0u0140, max=1440>1280) vs existing 2000x3000 still -> Duplicate without /large fetch.
        let pid_lose = "001SyntheticPidExamplj30u0140q00";
        let (st1, urls1) = run_case("p_lose", pid_lose, big_jpg, None, &big_idx);
        assert_eq!(st1, ScreenOutcome::Duplicate);
        assert_eq!(
            urls1,
            [format!("https://wx1.sinaimg.cn/mw1024/{pid_lose}.jpg")]
        );

        // 2. Within 5% pixel margin (1080x1460 = 0u014k) vs 1080x1440 must NOT short-circuit; /large is fetched.
        let pid_within_margin = "001SyntheticPidExamplj30u014kq00";
        let (st2, urls2) = run_case(
            "p_within",
            pid_within_margin,
            shared_jpg.clone(),
            Some(blank_jpeg(1080, 1460)),
            &small_idx,
        );
        assert_eq!(st2, ScreenOutcome::Duplicate);
        assert_eq!(urls2.len(), 2);

        // 3. Higher-res (2000x3000 = 1jk2bc) vs 1080x1440 must NOT short-circuit; /large is fetched and displaces.
        let pid_better = "001SyntheticPidExamplj31jk2bcq00";
        let (st3, urls3) = run_case(
            "p_better",
            pid_better,
            shared_jpg,
            Some(blank_jpeg(2000, 3000)),
            &small_idx,
        );
        assert_eq!(st3, ScreenOutcome::Matched);
        assert_eq!(urls3.len(), 2);

        // 4. Existing Live Photo beats non-live higher-res candidate (2000x3000) without /large fetch.
        let live_jpg = crate::support::make_patterned_jpeg(240, 320, 99);
        let live_phash = compute_phash_from_bytes(&live_jpg).expect("valid live phash");
        let live_index = seed_uploaded_phash_row(
            &db,
            "existing_live_pid",
            "post_ex_live",
            3,
            live_phash,
            true,
            (1080, 1440),
        );
        let (st4, urls4) = run_case("p_still_vs_live", pid_better, live_jpg, None, &live_index);
        assert_eq!(st4, ScreenOutcome::Duplicate);
        assert_eq!(
            urls4,
            [format!("https://wx1.sinaimg.cn/mw1024/{pid_better}.jpg")]
        );
    }
}
