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
    let ratio_no_auto = w2g_media::aspect_ratio::AspectRatioFilter::new::<&str>(None, true, false);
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
    let cand_small =
        Candidate::new("p_small", pid_small, &large_small_url).with_preview_url(&prev_small_url);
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
        live: include_bytes!("../../../../w2g-motion-photo/tests/fixtures/clip.mp4").to_vec(),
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
