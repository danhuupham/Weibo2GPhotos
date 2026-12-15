use super::*;
use std::cell::RefCell;
use std::collections::VecDeque;
use std::time::Instant;

use w2g_core::constants::DESKTOP_USER_AGENT;
use w2g_core::pacing::{RETRY_LIVE_CLIP_PACED, RETRY_MEDIA, RetryPolicy};
use w2g_core::sina_cdn::{SINA_REFERER, extract_sina_shard};

use super::fetch::{
    ImageFetchRequest, fetch_live_video_inner, fetch_preview_bytes_checked_inner,
    fetch_sina_image_bytes_with_selector, read_capped, run_media_retry,
};
use crate::shard_selector::{ShardFailureKind, SinaShardSelector};

struct MockResponse {
    status: u16,
    content_length: Option<u64>,
    retry_after: Option<String>,
    content_type: Option<String>,
    location: Option<String>,
    chunks: VecDeque<Vec<u8>>,
}

impl MockResponse {
    fn ok(chunks: Vec<Vec<u8>>) -> Self {
        Self {
            status: 200,
            content_length: None,
            retry_after: None,
            content_type: None,
            location: None,
            chunks: chunks.into(),
        }
    }

    fn status(status: u16) -> Self {
        Self {
            status,
            content_length: None,
            retry_after: None,
            content_type: None,
            location: None,
            chunks: VecDeque::new(),
        }
    }
}

impl HttpResponseStream for MockResponse {
    fn status_code(&self) -> u16 {
        self.status
    }

    fn content_length(&self) -> Option<u64> {
        self.content_length
    }

    fn retry_after(&self) -> Option<&str> {
        self.retry_after.as_deref()
    }

    fn content_type(&self) -> Option<&str> {
        self.content_type.as_deref()
    }

    fn location(&self) -> Option<&str> {
        self.location.as_deref()
    }

    fn read_chunk(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        while let Some(front) = self.chunks.front_mut() {
            if front.is_empty() {
                self.chunks.pop_front();
                continue;
            }
            let n = buf.len().min(front.len());
            buf[..n].copy_from_slice(&front[..n]);
            front.drain(..n);
            return Ok(n);
        }
        Ok(0)
    }
}

struct MockTransport {
    responses: RefCell<VecDeque<Result<MockResponse, MediaFetchError>>>,
    calls: RefCell<Vec<(String, String, String)>>,
}

impl MockTransport {
    fn new(items: Vec<Result<MockResponse, MediaFetchError>>) -> Self {
        Self {
            responses: RefCell::new(items.into()),
            calls: RefCell::new(Vec::new()),
        }
    }
}

impl MediaTransport for MockTransport {
    type Response = MockResponse;

    fn get_stream(
        &self,
        url: &str,
        referer: &str,
        user_agent: &str,
        _timeout: Duration,
    ) -> Result<Self::Response, MediaFetchError> {
        self.calls
            .borrow_mut()
            .push((url.to_owned(), referer.to_owned(), user_agent.to_owned()));
        self.responses.borrow_mut().pop_front().unwrap_or_else(|| {
            Err(MediaFetchError::Network {
                message: "no mock response".to_owned(),
                status_code: None,
                retry_after_secs: None,
                source: None,
            })
        })
    }
}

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

#[test]
fn throttle_status_enforces_backoff_floor_while_transport_error_rotates_fast() {
    let recorded_throttle = RefCell::new(Vec::new());
    let record_throttle = |dur: Duration| recorded_throttle.borrow_mut().push(dur);
    let jpeg = b"\xff\xd8\xff\xe0\x00\x10JFIF".to_vec();

    let t_429 = MockTransport::new(vec![
        Ok(MockResponse::status(429)),
        Ok(MockResponse::ok(vec![jpeg.clone()])),
    ]);
    let got_429 = fetch_image_bytes(
        &t_429,
        "https://wx1.sinaimg.cn/large/x.jpg",
        IMAGE_MAX_BYTES,
        None,
        Some(&record_throttle),
    )
    .unwrap();
    assert_eq!(got_429.as_ref(), Some(&jpeg));
    assert!(recorded_throttle.borrow()[0] >= Duration::from_secs_f64(THROTTLE_BACKOFF_BASE_SECS));

    let recorded_fast = RefCell::new(Vec::new());
    let record_fast = |dur: Duration| recorded_fast.borrow_mut().push(dur);
    let t_503 = MockTransport::new(vec![
        Ok(MockResponse::status(503)),
        Ok(MockResponse::ok(vec![jpeg.clone()])),
    ]);
    let got_503 = fetch_image_bytes(
        &t_503,
        "https://wx1.sinaimg.cn/large/x.jpg",
        IMAGE_MAX_BYTES,
        None,
        Some(&record_fast),
    )
    .unwrap();
    assert_eq!(got_503.as_ref(), Some(&jpeg));
    assert!(recorded_fast.borrow()[0] < Duration::from_secs(2));
}

#[test]
fn selector_routed_fetch_skips_penalized_shard_and_records_success() {
    let no_sleep = |_: Duration| {};
    let jpeg = b"\xff\xd8\xff\xe0\x00\x10JFIF".to_vec();
    let selector = SinaShardSelector::new();
    selector.record_failure(1, ShardFailureKind::Transport);
    selector.record_failure(2, ShardFailureKind::Transport);
    selector.record_failure(4, ShardFailureKind::Transport);

    // With shards 1, 2, 4 penalized, shard 3 must be attempted first and succeed.
    let transport = MockTransport::new(vec![Ok(MockResponse::ok(vec![jpeg.clone()]))]);
    let got = fetch_sina_image_bytes_with_selector(
        &transport,
        ImageFetchRequest {
            url: "https://wx1.sinaimg.cn/large/sel.jpg",
            timeout: Duration::from_secs(10),
            max_bytes: IMAGE_MAX_BYTES,
            reject_gif: false,
            policy: RETRY_MEDIA,
            selector: Some(&selector),
            stop_event: None,
            sleeper: Some(&no_sleep),
        },
    )
    .unwrap();
    assert_eq!(got, jpeg);
    assert_eq!(
        transport.calls.borrow()[0].0,
        "https://wx3.sinaimg.cn/large/sel.jpg"
    );
}

#[test]
fn selector_does_not_penalize_shard_on_404_but_penalizes_503_and_429() {
    let no_sleep = |_: Duration| {};
    let jpeg = b"\xff\xd8\xff\xe0\x00\x10JFIF".to_vec();
    let selector = SinaShardSelector::new();

    // 404 on shard 1 rotates to shard 2 and succeeds without placing shard 1 in cooldown.
    // Because healthy shards share a 2.0x EWMA round-robin band, unpenalized shard 1 stays in
    // the top band ahead of peer shards 3 and 4 rather than being pushed to cooldown at index 3.
    let t_404 = MockTransport::new(vec![
        Ok(MockResponse::status(404)),
        Ok(MockResponse::ok(vec![jpeg.clone()])),
    ]);
    let got = fetch_sina_image_bytes_with_selector(
        &t_404,
        ImageFetchRequest {
            url: "https://wx1.sinaimg.cn/large/notfound.jpg",
            timeout: Duration::from_secs(10),
            max_bytes: IMAGE_MAX_BYTES,
            reject_gif: false,
            policy: RETRY_MEDIA,
            selector: Some(&selector),
            stop_event: None,
            sleeper: Some(&no_sleep),
        },
    )
    .unwrap();
    assert_eq!(got, jpeg);
    let order_after_404 = selector.pick_order();
    assert_ne!(
        order_after_404[3], 1,
        "404 must not put shard 1 into cooldown behind baseline shards"
    );
    assert!(
        order_after_404.iter().position(|&s| s == 1) < order_after_404.iter().position(|&s| s == 3),
        "404 must keep shard 1 ahead of baseline shard 3: {order_after_404:?}"
    );

    // 503 followed by 429 penalizes the failing shards so healthy peers are tried first.
    let t_fail = MockTransport::new(vec![
        Ok(MockResponse::status(503)),
        Ok(MockResponse::status(429)),
        Ok(MockResponse::ok(vec![jpeg.clone()])),
    ]);
    let got_after_fail = fetch_sina_image_bytes_with_selector(
        &t_fail,
        ImageFetchRequest {
            url: "https://wx1.sinaimg.cn/large/retry.jpg",
            timeout: Duration::from_secs(10),
            max_bytes: IMAGE_MAX_BYTES,
            reject_gif: false,
            policy: RETRY_MEDIA,
            selector: Some(&selector),
            stop_event: None,
            sleeper: Some(&no_sleep),
        },
    )
    .unwrap();
    assert_eq!(got_after_fail, jpeg);
    let penalized_s1 = extract_sina_shard(&t_fail.calls.borrow()[0].0).unwrap();
    let penalized_s2 = extract_sina_shard(&t_fail.calls.borrow()[1].0).unwrap();
    let order_after = selector.pick_order();
    assert!(order_after[2..].contains(&penalized_s1));
    assert!(order_after[2..].contains(&penalized_s2));
}

#[test]
fn is_permanent_image_error_classifies_unrecoverable_and_transient_errors() {
    let net_err = |status_code| MediaFetchError::Network {
        message: format!("HTTP {status_code:?}"),
        status_code,
        retry_after_secs: None,
        source: None,
    };

    assert!(
        MediaFetchError::DisallowedHost("https://evil.test/x.jpg".to_owned())
            .is_permanent_image_error()
    );
    assert!(MediaFetchError::ResponseTooLarge("too large".to_owned()).is_permanent_image_error());
    assert!(net_err(Some(404)).is_permanent_image_error());
    assert!(net_err(Some(410)).is_permanent_image_error());

    assert!(!net_err(Some(403)).is_permanent_image_error());
    assert!(!net_err(Some(418)).is_permanent_image_error());
    assert!(!net_err(Some(429)).is_permanent_image_error());
    assert!(!net_err(Some(500)).is_permanent_image_error());
    assert!(!net_err(None).is_permanent_image_error());
    assert!(!MediaFetchError::Aborted.is_permanent_image_error());
    assert!(!MediaFetchError::LiveClipGone("gone".to_owned()).is_permanent_image_error());
    assert!(!MediaFetchError::LiveClipTooLarge("big".to_owned()).is_permanent_image_error());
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
