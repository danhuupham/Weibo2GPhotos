use super::*;

#[test]
fn test_fetch_live_video_errors_and_success() {
    let no_sleep = |_: Duration| {};

    // 404 -> LiveClipGone without retry
    let t404 = MockTransport::new(vec![Ok(MockResponse::status(404))]);
    assert!(matches!(
        fetch_live_video_inner(
            &t404,
            "https://video.weibo.com/media/play?x",
            LIVE_CLIP_MAX_BYTES,
            RETRY_LIVE_CLIP_PACED,
            None,
            None,
            Some(&no_sleep)
        ),
        Err(MediaFetchError::LiveClipGone(_))
    ));
    assert_eq!(t404.calls.borrow().len(), 1);

    // 200 JPEG still -> LiveClipGone without retry
    let t_still = MockTransport::new(vec![Ok(MockResponse::ok(vec![
        [b"\xff\xd8\xff\xe0\x00\x10JFIF".to_vec(), vec![0u8; 600]].concat(),
    ]))]);
    assert!(matches!(
        fetch_live_video_inner(
            &t_still,
            "https://video.weibo.com/media/play?x",
            LIVE_CLIP_MAX_BYTES,
            RETRY_LIVE_CLIP_PACED,
            None,
            None,
            Some(&no_sleep)
        ),
        Err(MediaFetchError::LiveClipGone(_))
    ));

    // Oversized -> LiveClipTooLarge
    let t_big = MockTransport::new(vec![Ok(MockResponse::ok(vec![
        [b"\x00\x00\x00\x14ftypqt  ".to_vec(), vec![0u8; 200]].concat(),
    ]))]);
    assert!(matches!(
        fetch_live_video_inner(
            &t_big,
            "https://video.weibo.com/media/play?x",
            100,
            RETRY_LIVE_CLIP_PACED,
            None,
            None,
            Some(&no_sleep)
        ),
        Err(MediaFetchError::LiveClipTooLarge(_))
    ));

    // Valid wide/mdat QuickTime clip -> Ok(bytes)
    let valid_clip = [
        b"\x00\x00\x00\x08wide\x00\x6b\x98\x08mdat".to_vec(),
        vec![0u8; 1024],
    ]
    .concat();
    let t_ok = MockTransport::new(vec![Ok(MockResponse::ok(vec![valid_clip.clone()]))]);
    assert_eq!(
        fetch_live_video_inner(
            &t_ok,
            "https://video.weibo.com/media/play?x",
            LIVE_CLIP_MAX_BYTES,
            RETRY_LIVE_CLIP_PACED,
            None,
            None,
            Some(&no_sleep)
        )
        .unwrap(),
        valid_clip
    );
}

#[test]
fn test_fetch_live_video_paced_and_gated_errors() {
    let no_sleep = |_: Duration| {};

    // 3x HTTP 418 propagates MediaFetchError::Network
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
    assert_eq!(t_418.calls.borrow().len(), RETRY_LIVE_CLIP_PACED.attempts);
    assert!(matches!(
        err,
        MediaFetchError::Network { ref message, .. } if message.contains("HTTP 418")
    ));

    // Pre-set stop_event returns MediaFetchError::Aborted without making HTTP calls.
    let stop = StopEvent::new();
    stop.set();
    let t_abort = MockTransport::new(vec![]);
    let err = fetch_live_video_inner(
        &t_abort,
        "https://video.weibo.com/media/play?x",
        LIVE_CLIP_MAX_BYTES,
        RETRY_LIVE_CLIP_PACED,
        None,
        Some(&stop),
        Some(&no_sleep),
    )
    .expect_err("expected abort");
    assert!(matches!(err, MediaFetchError::Aborted));
    assert!(t_abort.calls.borrow().is_empty());

    // Gated fetch records HTTP 418 cooldown and resets consecutive_throttles on 200 OK video.
    let fast_gate = LiveClipGate::with_timings(
        2,
        Duration::from_millis(1),
        Duration::from_millis(5),
        Duration::from_millis(15),
        Duration::from_millis(1),
    );
    let valid_clip = [
        b"\x00\x00\x00\x08wide\x00\x6b\x98\x08mdat".to_vec(),
        vec![0u8; 1024],
    ]
    .concat();
    let t_recover = MockTransport::new(vec![
        Ok(MockResponse::status(418)),
        Ok(MockResponse::ok(vec![valid_clip.clone()])),
    ]);
    let got = fetch_live_video_inner(
        &t_recover,
        "https://video.weibo.com/media/play?x",
        LIVE_CLIP_MAX_BYTES,
        RETRY_LIVE_CLIP_PACED,
        Some(&fast_gate),
        None,
        Some(&no_sleep),
    )
    .unwrap();
    assert_eq!(got, valid_clip);
    assert_eq!(t_recover.calls.borrow().len(), 2);
    assert_eq!(fast_gate.consecutive_throttles(), 0);
}

#[test]
fn preview_early_aborts_on_gif_content_type_and_magic_without_retry() {
    struct ChunkTrackingStream {
        reads: std::rc::Rc<RefCell<usize>>,
    }
    impl HttpResponseStream for ChunkTrackingStream {
        fn status_code(&self) -> u16 {
            200
        }
        fn content_length(&self) -> Option<u64> {
            None
        }
        fn retry_after(&self) -> Option<&str> {
            None
        }
        fn content_type(&self) -> Option<&str> {
            Some("image/jpeg")
        }
        fn read_chunk(&mut self, buf: &mut [u8]) -> io::Result<usize> {
            let mut count = self.reads.borrow_mut();
            *count += 1;
            if *count == 1 {
                let first = b"GIF89a_first_chunk";
                buf[..first.len()].copy_from_slice(first);
                Ok(first.len())
            } else {
                Ok(0)
            }
        }
    }
    struct MagicTransport {
        reads: std::rc::Rc<RefCell<usize>>,
        calls: RefCell<usize>,
    }
    impl MediaTransport for MagicTransport {
        type Response = ChunkTrackingStream;
        fn get_stream(
            &self,
            _url: &str,
            _referer: &str,
            _user_agent: &str,
            _timeout: Duration,
        ) -> Result<Self::Response, MediaFetchError> {
            *self.calls.borrow_mut() += 1;
            Ok(ChunkTrackingStream {
                reads: std::rc::Rc::clone(&self.reads),
            })
        }
    }

    let no_sleep = |_: Duration| {};

    // Content-Type: image/gif aborts immediately before reading any body chunk and without retrying.
    let t_ct = MockTransport::new(vec![Ok(MockResponse {
        content_type: Some("image/gif".to_owned()),
        ..MockResponse::ok(vec![b"GIF89a...".to_vec(), vec![0u8; 4096]])
    })]);
    assert_eq!(
        fetch_preview_bytes_checked_inner(
            &t_ct,
            "https://wx1.sinaimg.cn/mw1024/anim.jpg",
            true,
            None,
            None,
            Some(&no_sleep),
        ),
        PreviewFetch::Gif
    );
    assert_eq!(t_ct.calls.borrow().len(), 1);

    // First-chunk GIF89a magic aborts early when Content-Type is image/jpeg and avoids retrying.
    let reads = std::rc::Rc::new(RefCell::new(0));
    let t_magic = MagicTransport {
        reads: std::rc::Rc::clone(&reads),
        calls: RefCell::new(0),
    };
    assert_eq!(
        fetch_preview_bytes_checked_inner(
            &t_magic,
            "https://wx1.sinaimg.cn/mw1024/disguised.jpg",
            true,
            None,
            None,
            Some(&no_sleep),
        ),
        PreviewFetch::Gif
    );
    assert_eq!(*t_magic.calls.borrow(), 1);
    assert_eq!(*reads.borrow(), 1, "must stop right after first GIF chunk");

    // When reject_gif is false, GIF previews still download completely.
    let gif_payload = [b"GIF89a".to_vec(), vec![1u8; 64]].concat();
    let t_allow = MockTransport::new(vec![Ok(MockResponse {
        content_type: Some("image/gif".to_owned()),
        ..MockResponse::ok(vec![gif_payload.clone()])
    })]);
    assert_eq!(
        fetch_preview_bytes_checked_inner(
            &t_allow,
            "https://wx1.sinaimg.cn/mw1024/allow.jpg",
            false,
            None,
            None,
            Some(&no_sleep),
        ),
        PreviewFetch::Bytes(gif_payload)
    );
}

#[test]
fn live_video_302_releases_gate_permit_before_streaming_redirected_mov() {
    struct SplitRedirectTransport<'a> {
        gate: &'a LiveClipGate,
        clip: Vec<u8>,
        no_redirect_calls: RefCell<Vec<String>>,
        redirect_target_calls: RefCell<Vec<String>>,
        gate_was_free_during_cdn_fetch: RefCell<bool>,
    }

    impl MediaTransport for SplitRedirectTransport<'_> {
        type Response = MockResponse;

        fn get_stream(
            &self,
            url: &str,
            _referer: &str,
            _user_agent: &str,
            _timeout: Duration,
        ) -> Result<Self::Response, MediaFetchError> {
            self.redirect_target_calls.borrow_mut().push(url.to_owned());
            // A 1-slot gate must already be free when streaming the redirected .mov from Baishan CDN.
            let probe_permit = self.gate.acquire(None)?;
            *self.gate_was_free_during_cdn_fetch.borrow_mut() = true;
            drop(probe_permit);
            Ok(MockResponse::ok(vec![self.clip.clone()]))
        }

        fn get_stream_no_redirect(
            &self,
            url: &str,
            _referer: &str,
            _user_agent: &str,
            _timeout: Duration,
        ) -> Result<Self::Response, MediaFetchError> {
            self.no_redirect_calls.borrow_mut().push(url.to_owned());
            Ok(MockResponse {
                status: 302,
                location: Some(
                    "https://livephoto.us.sinaimg.cn/008abc.mov?Expires=999&ssig=ok".to_owned(),
                ),
                ..MockResponse::status(302)
            })
        }
    }

    let no_sleep = |_: Duration| {};
    let single_slot_gate = LiveClipGate::with_timings(
        1,
        Duration::ZERO,
        Duration::from_millis(5),
        Duration::from_millis(20),
        Duration::from_millis(1),
    );
    let valid_clip = [
        b"\x00\x00\x00\x14ftypqt  \x00\x00\x02\x00qt  ".to_vec(),
        vec![7u8; 640],
    ]
    .concat();

    let transport = SplitRedirectTransport {
        gate: &single_slot_gate,
        clip: valid_clip.clone(),
        no_redirect_calls: RefCell::new(Vec::new()),
        redirect_target_calls: RefCell::new(Vec::new()),
        gate_was_free_during_cdn_fetch: RefCell::new(false),
    };
    let got = fetch_live_video_inner(
        &transport,
        "https://video.weibo.com/media/play?livephoto=1",
        LIVE_CLIP_MAX_BYTES,
        RETRY_LIVE_CLIP_PACED,
        Some(&single_slot_gate),
        None,
        Some(&no_sleep),
    )
    .unwrap();
    assert_eq!(got, valid_clip);
    assert!(*transport.gate_was_free_during_cdn_fetch.borrow());
    assert_eq!(transport.no_redirect_calls.borrow().len(), 1);
    assert_eq!(
        transport.redirect_target_calls.borrow().as_slice(),
        ["https://livephoto.us.sinaimg.cn/008abc.mov?Expires=999&ssig=ok"]
    );

    // Redirect to a non-Weibo host must be rejected cleanly with DisallowedHost.
    let t_evil = MockTransport::new(vec![Ok(MockResponse {
        status: 302,
        location: Some("https://evil.example/steal.mov".to_owned()),
        ..MockResponse::status(302)
    })]);
    assert!(matches!(
        fetch_live_video_inner(
            &t_evil,
            "https://video.weibo.com/media/play?livephoto=2",
            LIVE_CLIP_MAX_BYTES,
            RETRY_LIVE_CLIP_PACED,
            None,
            None,
            Some(&no_sleep),
        ),
        Err(MediaFetchError::DisallowedHost(_))
    ));
}

#[test]
fn reqwest_transport_runs_outside_tokio_and_handles_redirects_and_gif_abort() {
    use std::io::{Read, Write};
    use std::net::TcpListener;

    let listener = TcpListener::bind("127.0.0.1:0").expect("bind loopback");
    let addr = listener.local_addr().expect("local addr");
    let jpeg = b"\xff\xd8\xff\xe0\x00\x10JFIF".to_vec();
    let jpeg_clone = jpeg.clone();

    let server = std::thread::spawn(move || {
        for _ in 0..3 {
            let (mut stream, _) = listener.accept().expect("accept loopback client");
            let mut req_buf = [0u8; 2048];
            let n = stream.read(&mut req_buf).unwrap_or(0);
            let req = String::from_utf8_lossy(&req_buf[..n]);
            if req.starts_with("GET /ok.jpg ") {
                let hdr = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: image/jpeg\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                    jpeg_clone.len()
                );
                let _ = stream.write_all(hdr.as_bytes());
                let _ = stream.write_all(&jpeg_clone);
            } else if req.starts_with("GET /gif.jpg ") {
                let hdr = "HTTP/1.1 200 OK\r\nContent-Type: image/gif\r\nContent-Length: 4096\r\nConnection: close\r\n\r\nGIF89a";
                let _ = stream.write_all(hdr.as_bytes());
            } else if req.starts_with("GET /redirect ") {
                let hdr = "HTTP/1.1 302 Found\r\nLocation: https://livephoto.us.sinaimg.cn/test.mov\r\nContent-Length: 0\r\nConnection: close\r\n\r\n";
                let _ = stream.write_all(hdr.as_bytes());
            }
        }
    });

    let transport = ReqwestTransport::new().expect("build ReqwestTransport");

    let mut ok_resp = transport
        .get_stream(
            &format!("http://{addr}/ok.jpg"),
            SINA_REFERER,
            DESKTOP_USER_AGENT,
            Duration::from_secs(5),
        )
        .expect("ok.jpg stream");
    assert_eq!(ok_resp.status_code(), 200);
    assert_eq!(ok_resp.read_all_capped(1024, true, None).unwrap(), jpeg);

    let mut gif_resp = transport
        .get_stream(
            &format!("http://{addr}/gif.jpg"),
            SINA_REFERER,
            DESKTOP_USER_AGENT,
            Duration::from_secs(5),
        )
        .expect("gif.jpg stream");
    assert!(matches!(
        gif_resp.read_all_capped(1024, true, None),
        Err(MediaFetchError::GifPayload(_))
    ));

    let redirect_resp = transport
        .get_stream_no_redirect(
            &format!("http://{addr}/redirect"),
            SINA_REFERER,
            DESKTOP_USER_AGENT,
            Duration::from_secs(5),
        )
        .expect("redirect stream");
    assert_eq!(redirect_resp.status_code(), 302);
    assert_eq!(
        redirect_resp.location(),
        Some("https://livephoto.us.sinaimg.cn/test.mov")
    );

    drop(transport);
    server.join().expect("join loopback server");
}
