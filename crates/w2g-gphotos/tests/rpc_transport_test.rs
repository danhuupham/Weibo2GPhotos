//! Offline and loopback HTTP tests for RPC transport, auth exchange, retries, and priority gating.

#[cfg(test)]
mod support;

#[cfg(test)]
mod tests {
    use std::collections::HashSet;
    use std::io::{Read, Write};
    use std::net::{TcpListener, ToSocketAddrs};
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::{Arc, Barrier, Mutex};
    use std::time::{Duration, Instant};

    use w2g_core::credentials::CredentialKey;
    use w2g_core::shutdown::StopEvent;
    use w2g_gphotos::error::{
        GOOGLE_AUTH_STATUSES, RpcError, as_auth_expired_error, google_auth_status, is_auth_failure,
        is_fatal_google_error, normalize_auth_error, redact_error_urls,
    };
    use w2g_gphotos::proto::ProtoWriter;
    use w2g_gphotos::rpc::client::{RpcBackend, encode_auth_pairs};
    use w2g_gphotos::rpc::protocol::{CommitItem, ScottyTicket, UploadQuality};
    use w2g_gphotos::rpc::transport::{
        ApiEndpoints, FastestIpResolver, HttpMethod, HttpResponse, PriorityGate,
        REQUIRED_AUTH_KEYS, RETRIES, RETRY_AFTER_MAX_SECS, ReqwestRpcTransport, RpcApi,
        RpcTransport, UploadConcurrencyGate, parse_language, upload_timeout_for_bytes,
    };

    use crate::support::{MockTransport, complete_auth_data, ok_resp};

    #[test]
    fn auth_data_validation_and_bearer_exchange() {
        let partial: Vec<(&str, &str)> = REQUIRED_AUTH_KEYS
            .iter()
            .copied()
            .filter(|&k| k != "Token")
            .map(|k| (k, "value"))
            .collect();
        let api_missing = RpcApi::new(&encode_auth_pairs(&partial), "", "en_US", 10).unwrap();
        let err = api_missing.fetch_auth_token().unwrap_err();
        let msg = err.to_string();
        assert!(msg.contains("Token"));
        assert!(msg.contains("GP_AUTH_DATA"));
        assert!(!msg.contains("SKILL.md"));

        // Successful bearer exchange + caching
        let hits = Arc::new(AtomicUsize::new(0));
        let hits_clone = Arc::clone(&hits);
        let transport = MockTransport::with_handler(move |_m, url, _b| {
            hits_clone.fetch_add(1, Ordering::SeqCst);
            Ok(ok_resp(
                url,
                b"Auth=fresh-bearer-123\nExpiry=9999999999\n".to_vec(),
            ))
        });
        let api = RpcApi::with_transport(
            &complete_auth_data(),
            "",
            "en_US",
            10,
            transport,
            ApiEndpoints::default(),
        );
        assert_eq!(api.bearer_token().unwrap(), "fresh-bearer-123");
        assert_eq!(api.bearer_token().unwrap(), "fresh-bearer-123");
        assert_eq!(hits.load(Ordering::SeqCst), 1);

        // NeedsBrowser caches GoogleAuthExpired
        let auth = format!("{}&test=exchange", complete_auth_data());
        let login = CredentialKey::GpAuthData.login_id(&auth);
        let err_transport = MockTransport::with_handler(|_m, url, _b| {
            Ok(ok_resp(url, b"Error=NeedsBrowser\n".to_vec()))
        });
        let err_api = RpcApi::with_transport(
            &auth,
            "",
            "en_US",
            10,
            err_transport,
            ApiEndpoints::default(),
        );
        let auth_err = err_api.bearer_token().unwrap_err();
        assert!(is_auth_failure(&auth_err));
        assert!(auth_err.to_string().contains("NeedsBrowser"));
        assert!(login.is_rejected());
        let cached_err = err_api.bearer_token().unwrap_err();
        assert!(is_auth_failure(&cached_err));

        // A bare transient 403 (no credential marker) is not cached forever:
        // the next call retries the exchange and succeeds.
        let hits403 = Arc::new(AtomicUsize::new(0));
        let hits403_clone = Arc::clone(&hits403);
        let flip_transport = MockTransport::with_handler(move |_m, url, _b| {
            if hits403_clone.fetch_add(1, Ordering::SeqCst) == 0 {
                Ok(HttpResponse {
                    status: 403,
                    url: url.to_owned(),
                    headers: Vec::new(),
                    body: Vec::new(),
                })
            } else {
                Ok(ok_resp(
                    url,
                    b"Auth=second-token\nExpiry=9999999999\n".to_vec(),
                ))
            }
        });
        let flip_api = RpcApi::with_transport(
            &auth,
            "",
            "en_US",
            10,
            flip_transport,
            ApiEndpoints::default(),
        );
        let first_err = flip_api.bearer_token().unwrap_err();
        assert!(
            matches!(first_err, RpcError::HttpStatus { status: 403, .. }),
            "{first_err:?}"
        );
        assert!(login.is_rejected());
        assert_eq!(flip_api.bearer_token().unwrap(), "second-token");
        assert!(!login.is_rejected());
        assert_eq!(flip_api.bearer_token().unwrap(), "second-token");
        assert_eq!(hits403.load(Ordering::SeqCst), 2);

        // Unknown expiry uses the bounded TTL instead of refetching per call.
        let hits_unknown = Arc::new(AtomicUsize::new(0));
        let hits_unknown_clone = Arc::clone(&hits_unknown);
        let unknown_transport = MockTransport::with_handler(move |_m, url, _b| {
            hits_unknown_clone.fetch_add(1, Ordering::SeqCst);
            Ok(ok_resp(url, b"Auth=unknown-expiry-token\n".to_vec()))
        });
        let unknown_api = RpcApi::with_transport(
            &complete_auth_data(),
            "",
            "en_US",
            10,
            unknown_transport,
            ApiEndpoints::default(),
        );
        assert_eq!(unknown_api.bearer_token().unwrap(), "unknown-expiry-token");
        assert_eq!(unknown_api.bearer_token().unwrap(), "unknown-expiry-token");
        assert_eq!(hits_unknown.load(Ordering::SeqCst), 1);
    }

    #[test]
    fn parse_language_and_error_classification() {
        assert_eq!(
            parse_language("Token=aas_et/secret_lang_value&lang=vi_VN"),
            "vi_VN"
        );
        assert_eq!(
            parse_language("Token=aas_et/secret_lang_value&dangling_lang"),
            ""
        );

        assert_eq!(GOOGLE_AUTH_STATUSES, [400, 401, 403]);
        let scotty_400 = RpcError::HttpStatus {
            status: 400,
            url: "https://photos.googleapis.com/data/upload/uploadmedia/interactive".to_owned(),
            body: String::new(),
            retry_after: None,
        };
        assert!(!is_auth_failure(&scotty_400));
        assert_eq!(google_auth_status(&scotty_400), None);
        assert!(is_fatal_google_error(&scotty_400));
        assert!(matches!(
            normalize_auth_error(scotty_400),
            RpcError::HttpStatus { status: 400, .. }
        ));

        let auth_403 = RpcError::HttpStatus {
            status: 403,
            url: "https://android.googleapis.com/auth".to_owned(),
            body: "Error=BadAuthentication".to_owned(),
            retry_after: None,
        };
        assert!(is_auth_failure(&auth_403));
        assert_eq!(google_auth_status(&auth_403), Some(403));
        assert!(matches!(
            normalize_auth_error(auth_403.clone()),
            RpcError::GoogleAuthExpired {
                status_code: Some(403),
                ..
            }
        ));
        let wrapped = as_auth_expired_error(auth_403);
        assert!(wrapped.to_string().contains("HTTP 403"));
        assert!(wrapped.to_string().contains("(BadAuthentication)"));
        assert_eq!(google_auth_status(&wrapped), Some(403));
    }

    fn spawn_local_http_server<F>(handler: F) -> (String, std::thread::JoinHandle<()>)
    where
        F: Fn(&str, &str, &[u8]) -> (u16, &'static str, Vec<u8>) + Send + 'static,
    {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let handle = std::thread::spawn(move || {
            for stream in listener.incoming().flatten() {
                let mut s = stream;
                let mut buf = Vec::new();
                let mut tmp = [0u8; 4096];
                loop {
                    let n = match s.read(&mut tmp) {
                        Ok(0) | Err(_) => break,
                        Ok(n) => n,
                    };
                    buf.extend_from_slice(&tmp[..n]);
                    if buf.windows(4).any(|w| w == b"\r\n\r\n") {
                        break;
                    }
                }
                let Some(hdr_end) = buf.windows(4).position(|w| w == b"\r\n\r\n") else {
                    continue;
                };
                let hdr_str = String::from_utf8_lossy(&buf[..hdr_end]).into_owned();
                let mut content_len = 0usize;
                for line in hdr_str.lines() {
                    if let Some((k, v)) = line.split_once(':')
                        && k.trim().eq_ignore_ascii_case("content-length")
                    {
                        content_len = v.trim().parse().unwrap_or(0);
                    }
                }
                let body_start = hdr_end + 4;
                while buf.len() < body_start + content_len {
                    let n = match s.read(&mut tmp) {
                        Ok(0) | Err(_) => break,
                        Ok(n) => n,
                    };
                    buf.extend_from_slice(&tmp[..n]);
                }
                let first_line = hdr_str.lines().next().unwrap_or("");
                let mut parts = first_line.split_whitespace();
                let method = parts.next().unwrap_or("");
                let path = parts.next().unwrap_or("");
                let body = &buf[body_start..buf.len().min(body_start + content_len)];

                let (status, extra_hdr, resp_body) = handler(method, path, body);
                let resp = format!(
                    "HTTP/1.1 {status} OK\r\nContent-Length: {}\r\n{extra_hdr}Connection: close\r\n\r\n",
                    resp_body.len()
                );
                let _ = s.write_all(resp.as_bytes());
                let _ = s.write_all(&resp_body);
                let _ = s.flush();
                let _ = s.set_read_timeout(Some(Duration::from_millis(200)));
                let mut drain = [0u8; 64];
                while let Ok(n) = s.read(&mut drain) {
                    if n == 0 {
                        break;
                    }
                }
                if path == "/__shutdown" {
                    break;
                }
            }
        });
        (format!("http://127.0.0.1:{port}"), handle)
    }

    #[test]
    fn real_http_transport_enforces_zero_retries_on_put_and_create_album_and_retries_other_posts() {
        let put_count = Arc::new(AtomicUsize::new(0));
        let create_count = Arc::new(AtomicUsize::new(0));
        let find_count = Arc::new(AtomicUsize::new(0));

        let put_c = Arc::clone(&put_count);
        let create_c = Arc::clone(&create_count);
        let find_c = Arc::clone(&find_count);

        let (base, _handle) = spawn_local_http_server(move |method, path, _body| {
            if method == "PUT" && path == "/scotty" {
                put_c.fetch_add(1, Ordering::SeqCst);
                return (500, "", Vec::new());
            }
            if method == "POST" && path == "/create_album" {
                create_c.fetch_add(1, Ordering::SeqCst);
                return (503, "", Vec::new());
            }
            if method == "POST" && path == "/find_media" {
                let n = find_c.fetch_add(1, Ordering::SeqCst);
                if n < 2 {
                    return (429, "Retry-After: 0\r\n", Vec::new());
                }
                return (200, "", Vec::new());
            }
            (200, "", Vec::new())
        });

        let transport = Arc::new(ReqwestRpcTransport::new("", Duration::from_secs(10)).unwrap());
        let endpoints = ApiEndpoints {
            scotty_upload_url: format!("{base}/scotty"),
            create_album_url: format!("{base}/create_album"),
            find_remote_media_url: format!("{base}/find_media"),
            ..ApiEndpoints::default()
        };
        let api =
            RpcApi::with_transport(&complete_auth_data(), "", "en_US", 10, transport, endpoints);
        api.prime_bearer_token("fake-token", 9_999_999_999);

        assert_eq!(RETRIES, 2);
        assert!((RETRY_AFTER_MAX_SECS - 2.0).abs() < f64::EPSILON);

        // PUT fails cleanly with 0 retries
        let put_err = api.upload_file(b"photo-bytes", "sha1-b64", 11).unwrap_err();
        assert!(
            matches!(put_err, RpcError::HttpStatus { status: 500, .. }),
            "unexpected put_err: {put_err:?} (put_count={})",
            put_count.load(Ordering::SeqCst)
        );
        assert_eq!(put_count.load(Ordering::SeqCst), 1);

        // CREATE_ALBUM_URL fails cleanly with 0 retries
        let create_err = api.create_album("Album", &["mk_1".to_owned()]).unwrap_err();
        assert!(
            matches!(create_err, RpcError::HttpStatus { status: 503, .. }),
            "unexpected create_err: {create_err:?} (create_count={})",
            create_count.load(Ordering::SeqCst)
        );
        assert_eq!(create_count.load(Ordering::SeqCst), 1);

        // Other POST RPCs retry up to RETRIES (2) on 429/503/409
        let found = api
            .find_remote_media_by_hash(b"12345678901234567890")
            .unwrap();
        assert_eq!(found, None);
        assert_eq!(find_count.load(Ordering::SeqCst), 3);
    }

    #[test]
    fn priority_mutation_gate_and_caption_lock_coordinate_threads() {
        let events = Arc::new(Mutex::new(Vec::<String>::new()));
        let commit_entered = Arc::new(Barrier::new(2));
        let release_commit = Arc::new(Mutex::new(false));
        let commit_entered_c = Arc::clone(&commit_entered);
        let release_commit_c = Arc::clone(&release_commit);
        let events_c = Arc::clone(&events);

        let mut w = ProtoWriter::new();
        w.write_message(1, |f1| f1.write_message(3, |f3| f3.write_str(1, "mk_1")))
            .unwrap();
        let commit_reply = w.into_bytes();

        let transport = MockTransport::with_handler(move |_m, url, _b| {
            if url.contains("16538846908252377752") {
                events_c.lock().unwrap().push("commit_start".to_owned());
                commit_entered_c.wait();
                while !*release_commit_c.lock().unwrap() {
                    std::thread::sleep(Duration::from_millis(10));
                }
                events_c.lock().unwrap().push("commit_end".to_owned());
                return Ok(ok_resp(url, commit_reply.clone()));
            }
            events_c.lock().unwrap().push("caption".to_owned());
            Ok(ok_resp(url, Vec::new()))
        });

        let api = Arc::new(RpcApi::with_transport(
            &complete_auth_data(),
            "",
            "en_US",
            10,
            transport,
            ApiEndpoints::default(),
        ));
        api.prime_bearer_token("fake-token", 9_999_999_999);

        let api1 = Arc::clone(&api);
        let t_commit = std::thread::spawn(move || {
            api1.commit_uploads(
                &[CommitItem {
                    ticket: ScottyTicket {
                        status: 2,
                        session_token: b"tok".to_vec(),
                        ..ScottyTicket::default()
                    },
                    file_name: "a.jpg".to_owned(),
                    sha1_hash: vec![1; 20],
                    upload_timestamp: Some(100),
                    caption: None,
                }],
                UploadQuality::Original,
                None,
                None,
            )
            .unwrap();
        });

        commit_entered.wait();
        let api2 = Arc::clone(&api);
        let t_caption = std::thread::spawn(move || {
            api2.set_item_caption("DK1", "hello").unwrap();
        });

        std::thread::sleep(Duration::from_millis(50));
        *release_commit.lock().unwrap() = true;
        t_commit.join().unwrap();
        t_caption.join().unwrap();

        let recorded = events.lock().unwrap().clone();
        assert_eq!(recorded, vec!["commit_start", "commit_end", "caption"]);
    }

    #[test]
    fn transport_validation_empty_trash_model_override_and_nested_priority_gate() {
        // Blank Token= fails InvalidAuthData
        let blank_pairs: Vec<(&str, &str)> = REQUIRED_AUTH_KEYS
            .iter()
            .map(|&k| (k, if k == "Token" { "" } else { "value" }))
            .collect();
        let api_blank = RpcApi::new(&encode_auth_pairs(&blank_pairs), "", "en_US", 10).unwrap();
        assert!(matches!(
            api_blank.fetch_auth_token(),
            Err(RpcError::InvalidAuthData(_))
        ));

        // Invalid HTTP header returns Err instead of silently dropping
        let reqwest_transport = ReqwestRpcTransport::new("", Duration::from_secs(5)).unwrap();
        let bad_hdr_err = reqwest_transport
            .execute(
                HttpMethod::Get,
                "http://127.0.0.1:1/",
                &[("bad header name", "val")],
                &[],
                Duration::from_secs(1),
            )
            .unwrap_err();
        assert!(matches!(bad_hdr_err, RpcError::Other(_)));
        let bad_val_err = reqwest_transport
            .execute(
                HttpMethod::Get,
                "http://127.0.0.1:1/",
                &[("X-Test", "bad\nval")],
                &[],
                Duration::from_secs(1),
            )
            .unwrap_err();
        assert!(matches!(bad_val_err, RpcError::Other(_)));

        // Empty move_remote_media_to_trash skips transport call; RpcBackend respects api.model
        let seen_bodies: Arc<Mutex<Vec<Vec<u8>>>> = Arc::new(Mutex::new(Vec::new()));
        let seen_clone = Arc::clone(&seen_bodies);
        let mut single_resp_w = ProtoWriter::new();
        single_resp_w
            .write_message(1, |f1| f1.write_message(3, |f3| f3.write_str(1, "mk_m")))
            .unwrap();
        let commit_bytes = single_resp_w.into_bytes();
        let transport = MockTransport::with_handler(move |_m, url, body| {
            seen_clone.lock().unwrap().push(body.to_vec());
            Ok(ok_resp(url, commit_bytes.clone()))
        });
        let transport_for_api = Arc::clone(&transport);
        let mut api = RpcApi::with_transport(
            &complete_auth_data(),
            "",
            "en_US",
            10,
            transport_for_api,
            ApiEndpoints::default(),
        );
        api.prime_bearer_token("tok", 9_999_999_999);
        api.model = "Custom Pixel 9".to_owned();
        api.move_remote_media_to_trash(&[]).unwrap();
        assert!(transport.calls.lock().unwrap().is_empty());

        let backend: &dyn RpcBackend = &api;
        let ticket = ScottyTicket {
            status: 1,
            session_token: b"s".to_vec(),
            ..ScottyTicket::default()
        };
        backend
            .commit_upload(
                &CommitItem {
                    ticket,
                    file_name: "m.jpg".to_owned(),
                    sha1_hash: vec![0x11; 20],
                    upload_timestamp: Some(123),
                    caption: None,
                },
                UploadQuality::Original,
            )
            .unwrap();
        let bodies = seen_bodies.lock().unwrap();
        assert_eq!(bodies.len(), 1);
        assert!(
            bodies[0]
                .windows(b"Custom Pixel 9".len())
                .any(|w| w == b"Custom Pixel 9")
        );

        // Nested PriorityGate::enter_priority skips drain wait when priority > 1
        let mut gate = PriorityGate::default();
        gate.set_timeouts(Duration::from_millis(250), Duration::from_millis(250));
        let _bg = gate.enter_background();
        let _outer = gate.enter_priority();
        let start = Instant::now();
        let _inner = gate.enter_priority();
        assert!(start.elapsed() < Duration::from_millis(100));
    }

    #[test]
    fn upload_timeout_for_bytes_and_transport_error_formatting() {
        assert_eq!(
            upload_timeout_for_bytes(100, Duration::from_secs(60)),
            Duration::from_secs(120)
        );
        assert_eq!(
            upload_timeout_for_bytes(10 * 1024 * 1024, Duration::from_secs(60)),
            Duration::from_secs(190)
        );
        assert_eq!(
            upload_timeout_for_bytes(25 * 1024 * 1024, Duration::from_secs(60)),
            Duration::from_secs(300)
        );
        assert_eq!(
            upload_timeout_for_bytes(15 * 1024 * 1024, Duration::from_secs(10)),
            Duration::from_secs(10)
        );

        let mut err = RpcError::Transport {
            message: "request timed out after 120s: operation timed out".to_owned(),
            is_timeout: true,
            url: Some(
                "https://photos.googleapis.com/data/upload/uploadmedia/interactive?upload_id=SECRET"
                    .to_owned(),
            ),
        };
        redact_error_urls(&mut err);
        let msg = err.to_string();
        assert!(msg.contains("request timed out after 120s: operation timed out"));
        assert!(!msg.contains("SECRET"));
        assert_eq!(msg.matches("https://photos.googleapis.com").count(), 1);

        let dedup_err = RpcError::Transport {
            message: "error sending request for url (https://photos.googleapis.com/data/upload/uploadmedia/interactive)".to_owned(),
            is_timeout: false,
            url: Some(
                "https://photos.googleapis.com/data/upload/uploadmedia/interactive".to_owned(),
            ),
        };
        assert_eq!(
            dedup_err
                .to_string()
                .matches("https://photos.googleapis.com/data/upload/uploadmedia/interactive")
                .count(),
            1
        );

        let unredacted_err = RpcError::Transport {
            message: "error sending request for url (https://photos.googleapis.com/data/upload/uploadmedia/interactive?upload_id=LEAKED)".to_owned(),
            is_timeout: false,
            url: Some(
                "https://photos.googleapis.com/data/upload/uploadmedia/interactive?upload_id=LEAKED"
                    .to_owned(),
            ),
        };
        let unredacted_text = unredacted_err.to_string();
        assert!(!unredacted_text.contains("LEAKED"));
        assert_eq!(
            unredacted_text
                .matches("https://photos.googleapis.com/data/upload/uploadmedia/interactive")
                .count(),
            1
        );
    }

    #[test]
    fn reqwest_transport_put_timeout_reports_timeout_cause_without_duplicate_url() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let (done_tx, done_rx) = std::sync::mpsc::channel::<()>();
        let server = std::thread::spawn(move || {
            if let Ok((mut stream, _)) = listener.accept() {
                let mut buf = [0u8; 1024];
                let _ = stream.set_read_timeout(Some(Duration::from_millis(200)));
                let _ = stream.read(&mut buf);
                let _ = done_rx.recv_timeout(Duration::from_secs(2));
            }
        });

        let transport = ReqwestRpcTransport::new("", Duration::from_millis(150)).unwrap();
        let url = format!("http://127.0.0.1:{port}/scotty?upload_id=TOPSECRET");
        let mut err = transport
            .execute(
                HttpMethod::Put,
                &url,
                &[],
                b"payload",
                Duration::from_millis(150),
            )
            .unwrap_err();
        let _ = done_tx.send(());
        redact_error_urls(&mut err);

        assert!(
            matches!(
                err,
                RpcError::Transport {
                    is_timeout: true,
                    ..
                }
            ),
            "expected Transport timeout, got: {err:?}"
        );
        let text = err.to_string();
        assert!(text.contains("timed out"), "unexpected message: {text}");
        assert!(!text.contains("TOPSECRET"), "token leaked in: {text}");
        assert_eq!(
            text.matches(&format!("http://127.0.0.1:{port}/scotty"))
                .count(),
            1,
            "duplicate url in: {text}"
        );
        let _ = server.join();
    }

    #[test]
    fn rpc_api_upload_file_passes_scaled_timeout_to_transport() {
        let ticket_bytes = {
            let mut w = ProtoWriter::new();
            w.write_int(1, 1).unwrap();
            w.write_str(2, "scotty-token").unwrap();
            w.into_bytes()
        };
        let transport = MockTransport::with_handler(move |method, _url, _body| match method {
            HttpMethod::Post => Ok(ok_resp(
                "https://android.googleapis.com/auth",
                b"Auth=bearer-123\nExpiry=9999999999\n".to_vec(),
            )),
            HttpMethod::Put => Ok(ok_resp(
                "https://photos.googleapis.com/data/upload/uploadmedia/interactive",
                ticket_bytes.clone(),
            )),
            HttpMethod::Get => panic!("unexpected GET in upload_file test"),
        });
        let transport_arg = Arc::clone(&transport);
        let api = RpcApi::with_transport(
            &complete_auth_data(),
            "",
            "en_US",
            60,
            transport_arg,
            ApiEndpoints::default(),
        );
        let ticket = api.upload_file(b"data", "hash", 10 * 1024 * 1024).unwrap();
        assert_eq!(ticket.session_token, b"scotty-token");
        let timeouts = transport.timeouts.lock().unwrap().clone();
        assert_eq!(
            timeouts,
            vec![Duration::from_secs(60), Duration::from_secs(190)]
        );
    }

    #[test]
    fn upload_concurrency_gate_caps_in_flight_prioritizes_retries_and_honors_stop() {
        let gate = Arc::new(UploadConcurrencyGate::default());
        let active = Arc::new(AtomicUsize::new(0));
        let max_seen = Arc::new(AtomicUsize::new(0));
        let start_barrier = Arc::new(Barrier::new(4));

        std::thread::scope(|scope| {
            for _ in 0..4 {
                let g = Arc::clone(&gate);
                let act = Arc::clone(&active);
                let max_s = Arc::clone(&max_seen);
                let bar = Arc::clone(&start_barrier);
                scope.spawn(move || {
                    bar.wait();
                    let _permit = g.acquire(2, false, None).unwrap();
                    let cur = act.fetch_add(1, Ordering::SeqCst) + 1;
                    max_s.fetch_max(cur, Ordering::SeqCst);
                    std::thread::sleep(Duration::from_millis(40));
                    act.fetch_sub(1, Ordering::SeqCst);
                });
            }
        });
        assert!(max_seen.load(Ordering::SeqCst) <= 2);

        // Retry priority blocks new non-retry acquisitions until retry finishes
        let retry_guard = gate.enter_retry();
        let non_retry_acquired = Arc::new(AtomicUsize::new(0));
        let flag = Arc::clone(&non_retry_acquired);
        let g_bg = Arc::clone(&gate);
        let bg_handle = std::thread::spawn(move || {
            let _permit = g_bg.acquire(4, false, None).unwrap();
            flag.store(1, Ordering::SeqCst);
        });
        std::thread::sleep(Duration::from_millis(40));
        assert_eq!(non_retry_acquired.load(Ordering::SeqCst), 0);

        // A retry acquisition succeeds immediately while retry priority is active
        let retry_permit = gate.acquire(4, true, None);
        assert!(retry_permit.is_some());
        drop(retry_permit);
        drop(retry_guard);
        bg_handle.join().unwrap();
        assert_eq!(non_retry_acquired.load(Ordering::SeqCst), 1);

        // StopEvent unblocks waiting callers cleanly
        let _retry_hold = gate.enter_retry();
        let stop = StopEvent::new();
        stop.set();
        assert!(gate.acquire(4, false, Some(&stop)).is_none());
    }

    #[test]
    fn fastest_ip_resolver_probes_loopback_and_serves_cached_http() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let probe_hits = Arc::new(AtomicUsize::new(0));
        let probe_hits_srv = Arc::clone(&probe_hits);

        let srv = std::thread::spawn(move || {
            let mut http_hits = 0usize;
            while http_hits < 2 {
                let Ok((mut stream, _)) = listener.accept() else {
                    break;
                };
                let _ = stream.set_read_timeout(Some(Duration::from_millis(200)));
                let mut buf = [0_u8; 512];
                match stream.read(&mut buf) {
                    Ok(0) => {
                        probe_hits_srv.fetch_add(1, Ordering::SeqCst);
                    }
                    Err(err)
                        if matches!(
                            err.kind(),
                            std::io::ErrorKind::WouldBlock
                                | std::io::ErrorKind::TimedOut
                                | std::io::ErrorKind::ConnectionReset
                        ) =>
                    {
                        probe_hits_srv.fetch_add(1, Ordering::SeqCst);
                    }
                    Ok(_) => {
                        http_hits += 1;
                        let _ = stream.write_all(
                            b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\nConnection: close\r\n\r\nok",
                        );
                    }
                    Err(_) => break,
                }
            }
        });

        let resolver = Arc::new(FastestIpResolver::with_config(
            vec!["localhost".to_owned()],
            port,
            Duration::from_millis(500),
            Duration::from_secs(60),
            "rpc.dns",
        ));
        let client = reqwest::blocking::Client::builder()
            .dns_resolver(Arc::clone(&resolver))
            .build()
            .unwrap();

        for _ in 0..2 {
            let resp = client
                .get(format!("http://localhost:{port}/"))
                .header("Connection", "close")
                .send()
                .unwrap();
            assert_eq!(resp.status().as_u16(), 200);
            assert_eq!(resp.text().unwrap(), "ok");
        }

        srv.join().unwrap();
        let localhost_ips: HashSet<_> = ("localhost", port)
            .to_socket_addrs()
            .unwrap()
            .map(|addr| addr.ip())
            .collect();
        let expected_probes = usize::from(localhost_ips.len() > 1);
        assert_eq!(probe_hits.load(Ordering::SeqCst), expected_probes);
    }

    #[test]
    fn commit_rpcs_are_not_retried_after_a_response_timeout() {
        let timeout = || {
            Err::<HttpResponse, _>(RpcError::Transport {
                message: "response timeout after server-side commit".to_owned(),
                is_timeout: true,
                url: None,
            })
        };
        let item = CommitItem {
            ticket: ScottyTicket {
                status: 2,
                session_token: b"tok".to_vec(),
                ..ScottyTicket::default()
            },
            file_name: "a.jpg".to_owned(),
            sha1_hash: vec![0x11; 20],
            upload_timestamp: Some(100),
            caption: None,
        };

        let check = |batch: bool| {
            let transport = MockTransport::with_handler(move |_m, _url, _b| timeout());
            let calls = Arc::<MockTransport>::clone(&transport);
            let api = RpcApi::with_transport(
                &complete_auth_data(),
                "",
                "en_US",
                10,
                transport,
                ApiEndpoints::default(),
            );
            api.prime_bearer_token("tok", 9_999_999_999);
            if batch {
                assert!(
                    api.commit_uploads(
                        std::slice::from_ref(&item),
                        UploadQuality::Original,
                        None,
                        None
                    )
                    .is_err()
                );
            } else {
                assert!(
                    api.commit_upload(&item, UploadQuality::Original, None, None)
                        .is_err()
                );
            }
            assert_eq!(calls.calls.lock().unwrap().len(), 1);
        };
        check(false);
        check(true);
    }

    #[test]
    fn commit_rpc_401_does_not_replay_with_a_fresh_token() {
        let transport = MockTransport::with_handler(|_m, url, _b| {
            Ok(HttpResponse {
                status: 401,
                url: url.to_owned(),
                headers: Vec::new(),
                body: Vec::new(),
            })
        });
        let calls = Arc::<MockTransport>::clone(&transport);
        let api = RpcApi::with_transport(
            &format!("{}&test=commit", complete_auth_data()),
            "",
            "en_US",
            10,
            transport,
            ApiEndpoints::default(),
        );
        api.prime_bearer_token("tok", 9_999_999_999);
        let item = CommitItem {
            ticket: ScottyTicket {
                status: 2,
                ..ScottyTicket::default()
            },
            file_name: "a.jpg".to_owned(),
            sha1_hash: vec![0x11; 20],
            upload_timestamp: Some(100),
            caption: None,
        };

        let err = api
            .commit_upload(&item, UploadQuality::Original, None, None)
            .unwrap_err();
        assert!(matches!(err, RpcError::HttpStatus { status: 401, .. }));
        assert!(
            CredentialKey::GpAuthData
                .login_id(&api.auth_data)
                .is_rejected()
        );
        assert_eq!(calls.calls.lock().unwrap().len(), 1);
    }
}
