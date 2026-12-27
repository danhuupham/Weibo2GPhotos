use super::*;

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
