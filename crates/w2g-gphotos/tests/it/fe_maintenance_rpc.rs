//! Offline tests for first-party `PhotosFeService` maintenance RPCs: search, collections, trash, covers, and sort order.

use std::collections::{HashMap, HashSet};
use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use serde_json::{Value, json};
use tempfile::tempdir;
use w2g_core::pacing::RETRY_SEARCH;
use w2g_core::shutdown::StopEvent;
use w2g_gphotos::archive::{ARCHIVE_BATCH_SIZE, list_archive_dedup_keys, set_archive_batch};
use w2g_gphotos::collections::{
    AlbumPhoto, AlbumSortOrder, confirm_album_cover, find_album_item, find_album_item_with_stop,
    read_album_page, set_album_cover, set_album_sort_orders,
};
use w2g_gphotos::error::RpcError;
use w2g_gphotos::proto::{ProtoReader, ProtoWriter, WireKind};
use w2g_gphotos::rpc::client::{Client, encode_auth_pairs};
use w2g_gphotos::rpc::protocol::{
    DEFAULT_ANDROID_API_VERSION, DEFAULT_CLIENT_VERSION_CODE, encode_restore_from_trash_request,
    encode_set_archived_request,
};
use w2g_gphotos::rpc::transport::{
    ApiEndpoints, HttpMethod, HttpResponse, MOVE_TO_TRASH_URL, PHOTOS_FE_GET_COLLECTION_URL,
    PHOTOS_FE_GET_USER_ITEMS_URL, PHOTOS_FE_GET_USER_TRASH_URL, PHOTOS_FE_REMOVE_COLLECTIONS_URL,
    PHOTOS_FE_REMOVE_ITEMS_URL, PHOTOS_FE_REORDER_COLLECTION_URL, PHOTOS_FE_SEARCH_ITEMS_URL,
    PHOTOS_FE_SET_COLLECTION_COVER_URL, REQUIRED_AUTH_KEYS, RpcApi, RpcTransport, SET_ARCHIVED_URL,
};
use w2g_gphotos::search::{
    RpcBudget, SearchOptions, SearchWalkBlock, collect_collection_dedup_keys,
    collect_keyword_dedup_keys, collect_search_dedup_keys,
    encode_collection_search_request_from_filter,
};
use w2g_gphotos::trash::{RESTORE_BATCH_SIZE, list_trash_dedup_keys, restore_trash_batch};

type HandlerFn = Box<
    dyn FnMut(HttpMethod, &str, &[(&str, &str)], &[u8]) -> Result<HttpResponse, RpcError> + Send,
>;

#[derive(Default)]
struct RecordedCall {
    url: String,
    headers: Vec<(String, String)>,
    body: Vec<u8>,
}

struct MockFeTransport {
    calls: Mutex<Vec<RecordedCall>>,
    handler: Mutex<HandlerFn>,
}

impl MockFeTransport {
    fn new(
        handler: impl FnMut(HttpMethod, &str, &[(&str, &str)], &[u8]) -> Result<HttpResponse, RpcError>
        + Send
        + 'static,
    ) -> Arc<Self> {
        Arc::new(Self {
            calls: Mutex::new(Vec::new()),
            handler: Mutex::new(Box::new(handler)),
        })
    }

    fn with_collections(
        mut handler: impl FnMut(
            HttpMethod,
            &str,
            &[(&str, &str)],
            &[u8],
        ) -> Result<HttpResponse, RpcError>
        + Send
        + 'static,
    ) -> Arc<Self> {
        Self::new(move |method, url, headers, body| {
            if url != w2g_gphotos::rpc::transport::GET_LIBRARY_STATE_URL {
                return handler(method, url, headers, body);
            }
            let mut writer = ProtoWriter::new();
            writer.write_message(1, |root| {
                for title in ["Books & magazines", "Receipts"] {
                    root.write_message(10, |entry| {
                        entry.write_message(1, |id| id.write_str(1, "AF1QipMock"))?;
                        entry.write_message(2, |name| name.write_str(6, title))?;
                        entry.write_message(11, |filter| filter.write_bytes(1, &[8, 1]))
                    })?;
                }
                Ok(())
            })?;
            Ok(HttpResponse {
                status: 200,
                url: url.to_owned(),
                headers: Vec::new(),
                body: writer.into_bytes(),
            })
        })
    }

    fn calls(&self) -> Vec<RecordedCall> {
        let g = self.calls.lock().unwrap();
        g.iter()
            .map(|c| RecordedCall {
                url: c.url.clone(),
                headers: c.headers.clone(),
                body: c.body.clone(),
            })
            .collect()
    }
}

impl RpcTransport for MockFeTransport {
    fn execute(
        &self,
        method: HttpMethod,
        url: &str,
        headers: &[(&str, &str)],
        body: &[u8],
        _timeout: Duration,
    ) -> Result<HttpResponse, RpcError> {
        self.calls.lock().unwrap().push(RecordedCall {
            url: url.to_owned(),
            headers: headers
                .iter()
                .map(|(k, v)| ((*k).to_owned(), (*v).to_owned()))
                .collect(),
            body: body.to_vec(),
        });
        let mut h = self.handler.lock().unwrap();
        (h)(method, url, headers, body)
    }
}

fn mock_client(transport: Arc<MockFeTransport>) -> Client {
    let pairs: Vec<(&str, &str)> = REQUIRED_AUTH_KEYS.iter().map(|&k| (k, "v")).collect();
    let auth_data = encode_auth_pairs(&pairs);
    let api = RpcApi::with_transport(
        &auth_data,
        "",
        "en_US",
        30,
        transport,
        ApiEndpoints::default(),
    );
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_secs() as i64;
    api.prime_bearer_token("mock-bearer", now + 3600);
    Client::with_backend(&auth_data, Arc::new(api))
}

fn json_ok(url: &str, val: &Value) -> HttpResponse {
    HttpResponse {
        status: 200,
        url: url.to_owned(),
        headers: Vec::new(),
        body: serde_json::to_vec(val).unwrap(),
    }
}

fn encode_proto_search_response(dedup_keys: &[&str], next_token: Option<&str>) -> Vec<u8> {
    let mut w = ProtoWriter::new();
    for dk in dedup_keys {
        w.write_message(1, |item| {
            item.write_str(1, "AF1QipMock")?;
            item.write_str(4, dk)
        })
        .unwrap();
    }
    if let Some(tok) = next_token {
        w.write_str(2, tok).unwrap();
    }
    w.into_bytes()
}

#[test]
fn collection_search_embeds_filter_and_resume_token() {
    let f4 = [8, 1];
    let page1 = encode_collection_search_request_from_filter(&f4, None).unwrap();
    let page2 = encode_collection_search_request_from_filter(&f4, Some("tok-p2")).unwrap();

    let inspect = |bytes: &[u8]| -> (Vec<u32>, Option<Vec<u8>>, Option<String>) {
        let mut r = ProtoReader::new(bytes);
        let mut fields = Vec::new();
        let mut f8 = None;
        let mut tok = None;
        while let Some((f, w)) = r.read_tag().unwrap() {
            fields.push(f);
            if f == 8 && w == WireKind::Bytes {
                f8 = Some(r.read_bytes().unwrap().to_vec());
            } else if f == 3 && w == WireKind::Bytes {
                tok = Some(r.read_str().unwrap());
            } else {
                r.skip_field(w).unwrap();
            }
        }
        (fields, f8, tok)
    };

    let (f1, f8_1, t1) = inspect(&page1);
    assert_eq!(f1, vec![8]);
    assert_eq!(f8_1.as_deref(), Some(f4.as_slice()));
    assert!(t1.is_none());

    let (f2, f8_2, t2) = inspect(&page2);
    assert_eq!(f2, vec![8, 3]);
    assert_eq!(f8_2, f8_1);
    assert_eq!(t2.as_deref(), Some("tok-p2"));
}

fn mock_collection_proto_response(url: &str, body: &[u8]) -> HttpResponse {
    let mut r = ProtoReader::new(body);
    let mut has_f8 = false;
    let mut tok = None;
    while let Some((f, w)) = r.read_tag().unwrap() {
        if f == 8 && w == WireKind::Bytes {
            has_f8 = !r.read_bytes().unwrap().is_empty();
        } else if f == 3 && w == WireKind::Bytes {
            tok = Some(r.read_str().unwrap());
        } else {
            r.skip_field(w).unwrap();
        }
    }
    assert!(
        has_f8,
        "collection search must send filter bytes in field 8"
    );
    let resp = match tok.as_deref() {
        None => encode_proto_search_response(&["col-dk1", "col-dk2"], Some("c-p2")),
        Some("c-p2") => encode_proto_search_response(&["col-dk3"], None),
        _ => encode_proto_search_response(&[], None),
    };
    HttpResponse {
        status: 200,
        url: url.to_owned(),
        headers: Vec::new(),
        body: resp,
    }
}

include!("fe_maintenance_rpc/keyword_search.inc.rs");

#[test]
fn trash_listing_and_restore_batch_wire_encoding() {
    let transport = MockFeTransport::new(|_m, url, _h, body| {
        if url == PHOTOS_FE_GET_USER_TRASH_URL {
            let v: Value = serde_json::from_slice(body).unwrap();
            let resp = match v[0].as_str() {
                None => json!([[["p1", null, null, "t-dk1"]], "trash-p2"]),
                Some("trash-p2") => json!([[], "trash-p3"]),
                Some("trash-p3") => json!([[["p1", null, null, "t-dk1"]], "trash-p4"]),
                Some("trash-p4") => json!([[["p2", null, null, "t-dk2"]], Value::Null]),
                _ => json!([[], Value::Null]),
            };
            Ok(json_ok(url, &resp))
        } else {
            assert_eq!(url, MOVE_TO_TRASH_URL);
            Ok(HttpResponse {
                status: 200,
                url: url.to_owned(),
                headers: Vec::new(),
                body: Vec::new(),
            })
        }
    });
    let client = mock_client(Arc::clone(&transport));

    let found = list_trash_dedup_keys(&client, 10, 0.0, None).unwrap();
    assert_eq!(
        found,
        HashSet::from(["t-dk1".to_owned(), "t-dk2".to_owned()])
    );

    assert_eq!(RESTORE_BATCH_SIZE, 50);
    restore_trash_batch(
        &client,
        &["t-dk1".to_owned(), String::new(), "t-dk2".to_owned()],
        false,
        None,
    )
    .unwrap();

    let calls = transport.calls();
    let (restore_call, page_calls) = calls.split_last().unwrap();
    let expected_cursors = [
        Value::Null,
        json!("trash-p2"),
        json!("trash-p3"),
        json!("trash-p4"),
    ];
    assert_eq!(trash_list_request_cursors(page_calls), expected_cursors);
    assert_eq!(restore_call.url, MOVE_TO_TRASH_URL);
    let expected = encode_restore_from_trash_request(
        &["t-dk1".to_owned(), "t-dk2".to_owned()],
        DEFAULT_CLIENT_VERSION_CODE,
        DEFAULT_ANDROID_API_VERSION,
    )
    .unwrap();
    assert_eq!(restore_call.body, expected);
}

fn trash_list_request_cursors(calls: &[RecordedCall]) -> Vec<Value> {
    calls
        .iter()
        .map(|call| {
            assert_eq!(call.url, PHOTOS_FE_GET_USER_TRASH_URL);
            let request: Value = serde_json::from_slice(&call.body).unwrap();
            request[0].clone()
        })
        .collect()
}

#[test]
fn trash_listing_rejects_an_earlier_cursor_after_empty_pages() {
    let transport = MockFeTransport::new(|_m, url, _h, body| {
        if url != PHOTOS_FE_GET_USER_TRASH_URL {
            return Err(RpcError::Other("unexpected fixture RPC".to_owned()));
        }
        let request: Value = serde_json::from_slice(body).unwrap();
        let page = match request[0].as_str() {
            None => json!([[["p1", null, null, "t-dk1"]], "trash-a"]),
            Some("trash-a") => json!([[], "trash-b"]),
            Some("trash-b") => json!([[], "trash-a"]),
            _ => return Err(RpcError::Other("unexpected fixture cursor".to_owned())),
        };
        Ok(json_ok(url, &page))
    });
    let client = mock_client(Arc::clone(&transport));

    let err = list_trash_dedup_keys(&client, 6, 0.0, None).unwrap_err();
    assert_eq!(
        err.to_string(),
        "Trash walk is incomplete: Google Photos repeated a page token."
    );
    let expected_cursors = [Value::Null, json!("trash-a"), json!("trash-b")];
    assert_eq!(
        trash_list_request_cursors(&transport.calls()),
        expected_cursors
    );
}

#[test]
fn trash_listing_completes_at_page_cap_only_with_a_terminal_page() {
    for terminal in [true, false] {
        let transport = MockFeTransport::new(move |_m, url, _h, body| {
            if url != PHOTOS_FE_GET_USER_TRASH_URL {
                return Err(RpcError::Other("unexpected fixture RPC".to_owned()));
            }
            let request: Value = serde_json::from_slice(body).unwrap();
            let after = (!terminal).then_some("cap-p3");
            let page = match request[0].as_str() {
                None => json!([[["p1", null, null, "cap-dk1"]], "cap-p2"]),
                Some("cap-p2") => json!([[["p2", null, null, "cap-dk2"]], after]),
                Some("cap-p3") => json!([[["p3", null, null, "cap-dk3"]], Value::Null]),
                _ => return Err(RpcError::Other("unexpected fixture cursor".to_owned())),
            };
            Ok(json_ok(url, &page))
        });
        let client = mock_client(Arc::clone(&transport));

        let result = list_trash_dedup_keys(&client, 2, 0.0, None);
        assert_eq!(
            trash_list_request_cursors(&transport.calls()),
            [Value::Null, json!("cap-p2")]
        );
        if terminal {
            assert_eq!(
                result.unwrap(),
                HashSet::from(["cap-dk1".to_owned(), "cap-dk2".to_owned()])
            );
        } else {
            assert_eq!(
                result.unwrap_err().to_string(),
                "Trash walk did not finish within 2 pages."
            );
        }
    }
}

#[test]
fn inspect_saved_destination_reads_one_exact_page_and_rejects_unknown_shape() {
    let transport = MockFeTransport::new(|_, url, _, body| {
        assert_eq!(
            url, PHOTOS_FE_GET_COLLECTION_URL,
            "no mutations, account catalog or other endpoints"
        );
        let request: Value = serde_json::from_slice(body).unwrap();
        assert!(request[1].is_null(), "no second page requested");
        Ok(json_ok(
            url,
            &match request[0].as_str().unwrap() {
                "readable" => {
                    let mut info = vec![Value::Null; 41];
                    info[40] = json!("actual-remote-photo-id");
                    json!([null, [], "a-second-page-exists", info])
                }
                "no-cover" => json!([null, []]),
                "blank-cover" => {
                    let mut info = vec![Value::Null; 41];
                    info[40] = json!(" ");
                    json!([null, [], null, info])
                }
                "malformed" => json!([null, null, null, []]),
                _ => panic!("unexpected destination"),
            },
        ))
    });
    let client = mock_client(Arc::clone(&transport));
    assert_eq!(
        client
            .inspect_album_destination("readable")
            .unwrap()
            .as_deref(),
        Some("actual-remote-photo-id")
    );
    assert_eq!(client.inspect_album_destination("no-cover").unwrap(), None);
    assert_eq!(
        client.inspect_album_destination("blank-cover").unwrap(),
        None
    );
    assert!(matches!(
        client.inspect_album_destination("malformed"),
        Err(RpcError::WireDecode(_))
    ));
    assert_eq!(transport.calls().len(), 4);
}

#[test]
fn destination_observation_honors_rate_limits_without_replaying_auth_or_collection() {
    for (limited_url, status) in [
        (w2g_gphotos::rpc::transport::AUTH_TOKEN_URL, 429),
        (PHOTOS_FE_GET_COLLECTION_URL, 429),
        (w2g_gphotos::rpc::transport::AUTH_TOKEN_URL, 503),
        (PHOTOS_FE_GET_COLLECTION_URL, 503),
    ] {
        let mut attempts = 0;
        let transport = MockFeTransport::new(move |_, url, _, body| {
            assert_eq!(url, limited_url);
            if url == PHOTOS_FE_GET_COLLECTION_URL {
                let request: Value = serde_json::from_slice(body).unwrap();
                assert_eq!(request, json!(["saved", null, null, null, 1]));
            }
            attempts += 1;
            Ok(if attempts == 1 {
                HttpResponse {
                    status,
                    url: url.to_owned(),
                    headers: vec![("Retry-After".into(), "300".into())],
                    body: Vec::new(),
                }
            } else {
                // A sentinel response must remain unread: a retry could hide the throttle.
                json_ok(url, &json!([null, []]))
            })
        });
        let client = if limited_url == PHOTOS_FE_GET_COLLECTION_URL {
            mock_client(Arc::clone(&transport))
        } else {
            let pairs: Vec<(&str, &str)> = REQUIRED_AUTH_KEYS.iter().map(|&k| (k, "v")).collect();
            let auth_data = encode_auth_pairs(&pairs);
            let api = RpcApi::with_transport(
                &auth_data,
                "",
                "en_US",
                30,
                transport.clone(),
                ApiEndpoints::default(),
            );
            Client::with_backend(&auth_data, Arc::new(api))
        };
        let error = client.inspect_album_destination("saved").unwrap_err();
        assert!(
            matches!(
                error,
                RpcError::HttpStatus {
                    status: actual_status,
                    retry_after: Some(300.),
                    ..
                } if status == actual_status
            ),
            "{error:?}"
        );
        assert_eq!(
            transport.calls().len(),
            1,
            "no automatic retry of {status} at {limited_url}"
        );
    }
}

#[test]
fn destination_observation_does_not_replay_401_but_sync_verification_still_retries() {
    let transport = MockFeTransport::new(|_, url, _, _| {
        assert_eq!(
            url, PHOTOS_FE_GET_COLLECTION_URL,
            "must not refresh a rejected token automatically"
        );
        Ok(HttpResponse {
            status: 401,
            url: url.to_owned(),
            headers: Vec::new(),
            body: Vec::new(),
        })
    });
    let client = mock_client(Arc::clone(&transport));
    assert!(matches!(
        client.inspect_album_destination("saved"),
        Err(RpcError::GoogleAuthExpired {
            status_code: Some(401),
            ..
        })
    ));
    assert_eq!(transport.calls().len(), 1);

    let mut attempts = 0;
    let transport = MockFeTransport::new(move |_, url, _, _| {
        assert_eq!(url, PHOTOS_FE_GET_COLLECTION_URL);
        attempts += 1;
        Ok(if attempts == 1 {
            HttpResponse {
                status: 429,
                url: url.to_owned(),
                headers: vec![("Retry-After".into(), "0".into())],
                body: Vec::new(),
            }
        } else {
            json_ok(url, &json!([null, []]))
        })
    });
    let client = mock_client(Arc::clone(&transport));
    client.verify_album_destination("saved").unwrap();
    assert_eq!(
        transport.calls().len(),
        2,
        "existing sync verification retains transport retry"
    );
}

#[test]
fn collections_cover_lookup_update_and_sort_order() {
    let transport = MockFeTransport::new(|_m, url, _h, body| {
        let v: Value = serde_json::from_slice(body).unwrap();
        if url == PHOTOS_FE_GET_COLLECTION_URL {
            assert_eq!(v[0], "alb-1");
            let tok = v[1].as_str();
            let resp = match tok {
                None => json!([
                    null,
                    [["ph-1", ["https://lh3/1"], "100", "dk-1"]],
                    "col-next",
                    { "40": "ph-1" }
                ]),
                Some("col-next") => {
                    let mut album_info = vec![Value::Null; 41];
                    album_info[40] = json!("ph-1");
                    json!([
                        null,
                        [["ph-2", ["https://lh3/2"], "200", "dk-2"]],
                        null,
                        album_info
                    ])
                }
                _ => json!([null, [], null, null]),
            };
            // On page 1 also provide valid 41-element album_info array for cover parsing
            let fixed = if tok.is_none() {
                let mut album_info = vec![Value::Null; 41];
                album_info[40] = json!("ph-1");
                json!([
                    null,
                    [["ph-1", ["https://lh3/1"], "100", "dk-1"]],
                    "col-next",
                    album_info
                ])
            } else {
                resp
            };
            Ok(json_ok(url, &fixed))
        } else if url == PHOTOS_FE_SET_COLLECTION_COVER_URL {
            assert_eq!(
                v,
                json!(["alb-1", null, "https://lh3/2", [["ph-2"], "dk-2"]])
            );
            Ok(json_ok(url, &json!([])))
        } else if url == PHOTOS_FE_REORDER_COLLECTION_URL {
            assert_eq!(
                v,
                json!(["alb-1", null, 4, null, null, null, null, [2, true]])
            );
            Ok(json_ok(url, &json!([])))
        } else {
            assert_eq!(url, PHOTOS_FE_REMOVE_COLLECTIONS_URL);
            Ok(json_ok(url, &json!([])))
        }
    });
    let client = mock_client(Arc::clone(&transport));

    let (items, cover, next) = read_album_page(&client, "alb-1", "").unwrap().unwrap();
    assert_eq!(items.len(), 1);
    assert_eq!(cover.as_deref(), Some("ph-1"));
    assert_eq!(next, "col-next");

    let (found, cur_cover) =
        find_album_item(&client, "alb-1", Some("dk-2"), "fallback", 10).unwrap();
    let photo: AlbumPhoto = found.unwrap();
    assert_eq!(photo.photo_id, "ph-2");
    assert_eq!(cur_cover.as_deref(), Some("ph-1"));

    assert!(set_album_cover(&client, "alb-1", &photo, false).unwrap());
    let get_collection_calls = || {
        transport
            .calls
            .lock()
            .unwrap()
            .iter()
            .filter(|call| call.url == PHOTOS_FE_GET_COLLECTION_URL)
            .count()
    };
    let before = get_collection_calls();
    assert!(!confirm_album_cover(&client, "alb-1", "ph-2", false).unwrap());
    assert_eq!(get_collection_calls() - before, 2);
    let before = get_collection_calls();
    assert!(confirm_album_cover(&client, "alb-1", "ph-1", false).unwrap());
    assert_eq!(get_collection_calls() - before, 1);

    let sorted = set_album_sort_orders(
        &client,
        &["alb-1".to_owned()],
        AlbumSortOrder::NewestFirst,
        false,
    )
    .unwrap();
    assert_eq!(sorted, HashSet::from(["alb-1".to_owned()]));
    client.remove_collections(&["alb-1".to_owned()]).unwrap();
}

#[test]
fn remove_items_from_album_posts_album_item_keys_jspb() {
    let transport = MockFeTransport::new(|_m, url, _h, _b| Ok(json_ok(url, &json!([]))));
    let client = mock_client(Arc::clone(&transport));
    client
        .remove_items_from_album(&["ak-1".to_owned(), "ak-2".to_owned()])
        .unwrap();
    // Empty input is a no-op and must not hit the wire.
    client.remove_items_from_album(&[]).unwrap();
    let calls = transport.calls();
    assert_eq!(calls.len(), 1);
    assert_eq!(calls[0].url, PHOTOS_FE_REMOVE_ITEMS_URL);
    let body: Value = serde_json::from_slice(&calls[0].body).unwrap();
    assert_eq!(body, json!([["ak-1", "ak-2"]]));
}

#[test]
fn find_album_item_with_stop_aborts_before_first_page_fetch() {
    let transport = MockFeTransport::new(|_m, url, _h, _b| Ok(json_ok(url, &json!([]))));
    let client = mock_client(Arc::clone(&transport));
    let stop = StopEvent::new();
    stop.set();
    let res = find_album_item_with_stop(&client, "alb-1", Some("dk-1"), "mk-1", 10, Some(&stop));
    assert!(matches!(res, Err(RpcError::Aborted(_))));
    assert!(transport.calls.lock().unwrap().is_empty());
}

#[test]
fn search_rpc_counts_retries_one_to_one_in_budget() {
    let attempts = std::sync::atomic::AtomicUsize::new(0);
    let transport = MockFeTransport::new(move |_m, _url, _h, _body| {
        if attempts.fetch_add(1, std::sync::atomic::Ordering::SeqCst) == 0 {
            Ok(HttpResponse {
                status: 503,
                url: PHOTOS_FE_SEARCH_ITEMS_URL.to_owned(),
                headers: Vec::new(),
                body: b"busy".to_vec(),
            })
        } else {
            Ok(json_ok(
                PHOTOS_FE_SEARCH_ITEMS_URL,
                &json!([[["id1", null, null, "dk-retry"]], Value::Null]),
            ))
        }
    });
    let client = mock_client(Arc::clone(&transport));
    let clock: Arc<dyn Fn() -> f64 + Send + Sync> = Arc::new(|| 1_000.0);
    let mut budget = RpcBudget::new(10, 2700.0, None, Some(clock));
    let mut found = HashMap::new();
    collect_keyword_dedup_keys(
        &client,
        &["poster".to_owned()],
        SearchOptions {
            max_pages: 1,
            keyword_max_pages: None,
            budget: Some(&mut budget),
            reserve_calls: 0,
            sleep_enabled: false,
            stop_event: None,
        },
        |k, keys| {
            found.insert(k, keys);
        },
    )
    .unwrap();
    assert_eq!(found["poster"], vec!["dk-retry"]);
    // Class 1 took 2 HTTP attempts (503 + 200) and Class 2 took 1 attempt (200) -> 3 exact HTTP & budget calls.
    assert_eq!(transport.calls().len(), 3);
    assert_eq!(budget.used(), 3);
}

#[test]
fn archive_listing_and_set_archived_wire_encoding() {
    let transport = MockFeTransport::new(|_m, url, _h, body| {
        if url == PHOTOS_FE_GET_USER_ITEMS_URL {
            let v: Value = serde_json::from_slice(body).unwrap();
            assert!(v[1].is_null());
            assert_eq!(v[5], 2);
            let resp = match v[0].as_str() {
                None => json!([
                    [
                        ["mk-a", null, 1000, "a-dk1"],
                        [
                            "mk-skip",
                            null,
                            900,
                            "a-unarchived",
                            null,
                            null,
                            null,
                            null,
                            null,
                            null,
                            null,
                            null,
                            null,
                            false
                        ]
                    ],
                    "arch-p2",
                    "900"
                ]),
                Some("arch-p2") => json!([[["mk-b", null, 800, "a-dk2"]], Value::Null, "800"]),
                _ => json!([]),
            };
            Ok(json_ok(url, &resp))
        } else {
            assert_eq!(url, SET_ARCHIVED_URL);
            Ok(HttpResponse {
                status: 200,
                url: url.to_owned(),
                headers: Vec::new(),
                body: Vec::new(),
            })
        }
    });
    let client = mock_client(Arc::clone(&transport));

    let found = list_archive_dedup_keys(&client, 10, 0.0, None).unwrap();
    assert_eq!(
        found,
        HashSet::from(["a-dk1".to_owned(), "a-dk2".to_owned()])
    );

    assert_eq!(ARCHIVE_BATCH_SIZE, 50);
    set_archive_batch(
        &client,
        &["a-dk1".to_owned(), String::new(), "a-dk2".to_owned()],
        true,
        false,
        None,
    )
    .unwrap();

    let calls = transport.calls();
    let archive_call = calls.last().unwrap();
    assert_eq!(archive_call.url, SET_ARCHIVED_URL);
    let expected =
        encode_set_archived_request(&["a-dk1".to_owned(), "a-dk2".to_owned()], true).unwrap();
    assert_eq!(archive_call.body, expected);
}

#[test]
fn photos_fe_403_unauthenticated_is_classified_as_auth_failure() {
    use w2g_gphotos::error::is_auth_failure;
    let unauth = RpcError::HttpStatus {
        status: 403,
        url: PHOTOS_FE_SEARCH_ITEMS_URL.to_owned(),
        body: r#"[16,"Request had invalid authentication credentials.",[["type.googleapis.com/google.rpc.ErrorInfo",["UNAUTHENTICATED"]]]]"#.to_owned(),
        retry_after: None,
    };
    assert!(is_auth_failure(&unauth));

    let perm_denied = RpcError::HttpStatus {
        status: 403,
        url: PHOTOS_FE_SEARCH_ITEMS_URL.to_owned(),
        body: r#"[7,"Permission denied on the service.",[["type.googleapis.com/google.rpc.ErrorInfo",["ACCESS_DENIED"]]]]"#.to_owned(),
        retry_after: None,
    };
    assert!(!is_auth_failure(&perm_denied));
}

include!("fe_maintenance_rpc/filters_and_budgets.inc.rs");

include!("fe_maintenance_rpc/bounded_pagination.inc.rs");
