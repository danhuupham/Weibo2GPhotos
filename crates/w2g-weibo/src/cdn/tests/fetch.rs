use super::*;

#[test]
fn test_filename_and_ext() {
    assert_eq!(
        generate_photo_filename(
            "1234567890",
            "1000000000000001",
            7,
            "https://wx1.sinaimg.cn/large/abc.jpg"
        ),
        "u1234567890-p1000000000000001-i07.jpg"
    );
    assert_eq!(
        generate_photo_filename("123456", "9999", 10, "https://wx1.sinaimg.cn/large/pid.PNG"),
        "u123456-p9999-i10.png"
    );
    assert_eq!(photo_ext(""), ".jpg");
    assert_eq!(photo_ext("https://wx1.sinaimg.cn/large/noext"), ".jpg");
    assert_eq!(photo_ext("https://wx1.sinaimg.cn"), ".jpg");
}

#[test]
fn test_redirect_policy_allows_weibo_cdn_and_rejects_off_host() {
    use w2g_core::net::sina_cdn::is_sina_redirect_allowed;

    assert!(is_sina_redirect_allowed(
        "https://wx1.sinaimg.cn/large/abc.jpg",
        1
    ));
    assert!(is_sina_redirect_allowed(
        "https://livephoto.us.sinaimg.cn/abc.mp4",
        1
    ));
    assert!(is_sina_redirect_allowed(
        "https://video.weibo.com/media/play?x",
        5
    ));
    assert!(!is_sina_redirect_allowed("https://evil.example/x.jpg", 1));
    assert!(!is_sina_redirect_allowed(
        "https://wx1.sinaimg.cn/large/abc.jpg",
        6
    ));
}

#[test]
fn test_fetch_image_and_preview_rotation_and_caps() {
    let no_sleep = |_: Duration| {};
    let jpeg = b"\xff\xd8\xff\xe0\x00\x10JFIF".to_vec();

    // Disallowed host refused before request
    let t0 = MockTransport::new(vec![]);
    assert!(matches!(
        fetch_image_bytes(
            &t0,
            "https://evil.example/x.jpg",
            IMAGE_MAX_BYTES,
            None,
            Some(&no_sleep)
        ),
        Err(MediaFetchError::DisallowedHost(_))
    ));
    assert!(t0.calls.borrow().is_empty());

    // Non-image rotates shards then succeeds
    let t1 = MockTransport::new(vec![
        Ok(MockResponse::ok(vec![b"<html>oops</html>".to_vec()])),
        Ok(MockResponse::ok(vec![jpeg.clone()])),
    ]);
    let got = fetch_image_bytes(
        &t1,
        "https://wx1.sinaimg.cn/large/x.jpg",
        IMAGE_MAX_BYTES,
        None,
        Some(&no_sleep),
    )
    .unwrap();
    assert_eq!(got, Some(jpeg));
    assert_eq!(t1.calls.borrow().len(), 2);
    assert_eq!(t1.calls.borrow()[0].1, SINA_REFERER);
    assert_eq!(t1.calls.borrow()[0].2, DESKTOP_USER_AGENT);
    assert_ne!(t1.calls.borrow()[0].0, t1.calls.borrow()[1].0);

    // Oversized Content-Length returns Ok(None) without retry
    let t2 = MockTransport::new(vec![Ok(MockResponse {
        status: 200,
        content_length: Some(999),
        ..MockResponse::ok(vec![b"x".repeat(999)])
    })]);
    assert_eq!(
        fetch_image_bytes(
            &t2,
            "https://wx1.sinaimg.cn/large/x.jpg",
            100,
            None,
            Some(&no_sleep)
        )
        .unwrap(),
        None
    );
    assert_eq!(t2.calls.borrow().len(), 1);
}

#[test]
fn test_fetch_thumbnail_bytes_validates_host_cap_and_rotation() {
    let no_sleep = |_: Duration| {};
    let jpeg = b"\xff\xd8\xff\xe0\x00\x10JFIF".to_vec();

    let t_bad = MockTransport::new(vec![]);
    assert!(matches!(
        fetch_thumbnail_bytes(&t_bad, "https://evil.example/a.jpg", None, Some(&no_sleep)),
        Err(MediaFetchError::DisallowedHost(_))
    ));

    let t_big = MockTransport::new(vec![Ok(MockResponse {
        content_length: Some((THUMBNAIL_MAX_BYTES + 1) as u64),
        ..MockResponse::status(200)
    })]);
    assert!(matches!(
        fetch_thumbnail_bytes(
            &t_big,
            "https://wx1.sinaimg.cn/thumb180/a.jpg",
            None,
            Some(&no_sleep)
        ),
        Err(MediaFetchError::ResponseTooLarge(_))
    ));
    assert_eq!(t_big.calls.borrow().len(), 1);

    let t_rot = MockTransport::new(vec![
        Ok(MockResponse::status(503)),
        Ok(MockResponse::ok(vec![jpeg.clone()])),
    ]);
    let got = fetch_thumbnail_bytes(
        &t_rot,
        "https://wx2.sinaimg.cn/thumb180/a.jpg",
        None,
        Some(&no_sleep),
    )
    .unwrap();
    assert_eq!(got, jpeg);
    assert_eq!(t_rot.calls.borrow().len(), 2);
    assert_ne!(t_rot.calls.borrow()[0].0, t_rot.calls.borrow()[1].0);
}

#[test]
fn test_fetch_image_interrupts_default_sleep_on_stop_event() {
    let stop = StopEvent::new();
    let stop_bg = stop.clone();
    let t = MockTransport::new(vec![
        Ok(MockResponse {
            retry_after: Some("10".to_owned()),
            ..MockResponse::status(429)
        }),
        Ok(MockResponse::status(200)),
    ]);
    let killer = std::thread::spawn(move || {
        std::thread::sleep(Duration::from_millis(20));
        stop_bg.set();
    });
    let started = Instant::now();
    let res = fetch_image_bytes(
        &t,
        "https://wx1.sinaimg.cn/large/x.jpg",
        1024,
        Some(&stop),
        None,
    );
    killer.join().expect("join stop thread");
    assert!(matches!(res, Err(MediaFetchError::Aborted)));
    assert!(started.elapsed() < Duration::from_secs(1));
}

#[test]
fn test_read_capped_aborts_between_chunks_when_stop_event_sets() {
    let stop = StopEvent::new();
    let mut resp = MockResponse::ok(vec![b"\xff\xd8\xff\xe0".to_vec(), b"second".to_vec()]);
    let mut first_chunk = [0u8; 4];
    assert_eq!(resp.read_chunk(&mut first_chunk).expect("first chunk"), 4);
    stop.set();
    let err = read_capped(&mut resp, 1024, Some(&stop)).expect_err("expected abort");
    assert!(matches!(err, MediaFetchError::Aborted));
}

struct FailingReadResponse;

impl HttpResponseStream for FailingReadResponse {
    fn status_code(&self) -> u16 {
        200
    }

    fn content_length(&self) -> Option<u64> {
        None
    }

    fn retry_after(&self) -> Option<&str> {
        None
    }

    fn read_chunk(&mut self, _buf: &mut [u8]) -> io::Result<usize> {
        Err(io::Error::new(
            io::ErrorKind::ConnectionReset,
            "stream reset",
        ))
    }
}

#[test]
fn media_fetch_error_preserves_http_status_source_and_invalid_policy() {
    use std::error::Error;

    let no_sleep = |_: Duration| {};
    let t_418 = MockTransport::new(vec![
        Ok(MockResponse::status(418)),
        Ok(MockResponse::status(418)),
        Ok(MockResponse::status(418)),
    ]);
    let err = fetch_live_video_inner(
        &t_418,
        "https://video.weibo.com/media/play?x",
        LIVE_CLIP_MAX_BYTES,
        RETRY_LIVE_CLIP_PACED,
        None,
        None,
        Some(&no_sleep),
    )
    .unwrap_err();
    assert_eq!(RetryErrorInfo::http_status(&err), Some(418));

    let mut bad_stream = FailingReadResponse;
    let read_err = read_capped(&mut bad_stream, 1024, None).unwrap_err();
    assert!(read_err.source().is_some());
    assert!(read_err.to_string().contains("stream reset"));

    let bad_policy = RetryPolicy {
        attempts: 0,
        ..RETRY_MEDIA
    };
    let policy_err = run_media_retry(bad_policy, None, Some(&no_sleep), |_| Ok(()))
        .expect_err("0 attempts must return InvalidPolicy");
    assert!(matches!(policy_err, MediaFetchError::InvalidPolicy(_)));
}

#[test]
fn read_capped_preallocates_declared_content_length_and_enforces_cap() {
    let payload = b"\xff\xd8\xff\xe0\x00\x10JFIF_payload".to_vec();
    let mut resp = MockResponse {
        content_length: Some(payload.len() as u64),
        ..MockResponse::ok(vec![payload.clone()])
    };
    let out = read_capped(&mut resp, 4096, None).unwrap();
    assert_eq!(out, payload);
    assert!(out.capacity() >= payload.len());
}
