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
        out.get("p_full")
            .is_some_and(|c| c.contains("Weibo text") && c.contains("https://weibo.com/100/BID1"))
    );
}
