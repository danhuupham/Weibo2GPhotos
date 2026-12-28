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
    fn fetch_preview_bytes(&self, _url: &str, _stop_event: Option<&StopEvent>) -> Option<Vec<u8>> {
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
    let still = include_bytes!("../../../../w2g-motion-photo/tests/fixtures/still.jpg");
    let clip = include_bytes!("../../../../w2g-motion-photo/tests/fixtures/clip.mp4");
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
