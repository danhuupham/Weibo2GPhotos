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
    let (_, db) = temp_settings_and_db(dir.path(), vec![("AlbDedup".to_owned(), uids.to_vec())]);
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
