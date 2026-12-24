//! Offline tests for first-party `PhotosFeService` maintenance RPCs: search, collections, trash, covers, and sort order.
#![expect(
    clippy::unwrap_used,
    reason = "test doubles and assertions use unwrap directly"
)]

use std::collections::{HashMap, HashSet};
use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use base64::Engine;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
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
    collect_keyword_dedup_keys, collect_search_dedup_keys, collection_label_from_url,
    collection_title_from_url, collection_url_hint, encode_collection_search_request_from_filter,
    extract_collection_filter_from_url,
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

fn build_documents_url(title: &str, ts_varint: i64) -> String {
    let mut w = ProtoWriter::new();
    w.write_str(1, title).unwrap();
    w.write_message(4, |m| m.write_int(1, 1)).unwrap();
    w.write_int(5, ts_varint).unwrap();
    let b64 = URL_SAFE_NO_PAD.encode(w.into_bytes());
    format!("https://photos.google.com/documents/{b64}")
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
fn collection_url_labels_and_proto_rewriting_extract_f4_into_f8_and_inject_token() {
    let url = build_documents_url("Books & magazines", 1_795_000_000);
    assert_eq!(
        collection_title_from_url(&url).as_deref(),
        Some("Books & magazines")
    );
    assert_eq!(collection_label_from_url(&url), "Books & magazines");
    assert_eq!(collection_url_hint(&url), "'Books & magazines'");

    let f4 = extract_collection_filter_from_url(&url).unwrap();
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

    // Title-only /documents/ tokens missing field 4 filter descriptor must be rejected.
    let mut title_only = ProtoWriter::new();
    title_only.write_str(1, "Identity").unwrap();
    title_only.write_int(5, 1_795_000_000).unwrap();
    let bad_url = format!(
        "https://photos.google.com/documents/{}",
        URL_SAFE_NO_PAD.encode(title_only.into_bytes())
    );
    assert!(extract_collection_filter_from_url(&bad_url).is_err());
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

#[test]
fn keyword_and_collection_search_paginate_and_enforce_budget() {
    let url_books = build_documents_url("Books & magazines", 1_795_000_000);
    let url_screens = build_documents_url("Screenshots", 1_795_000_000);

    let transport = MockFeTransport::new(|_m, url, headers, body| {
        let ct = headers
            .iter()
            .find(|(k, _)| k.eq_ignore_ascii_case("Content-Type"))
            .map_or("", |(_, v)| *v);
        assert_eq!(url, PHOTOS_FE_SEARCH_ITEMS_URL);
        if ct.starts_with("application/json+protobuf") {
            let v: Value = serde_json::from_slice(body).unwrap();
            let class_num = v[6].as_i64().unwrap();
            let tok = v[2].as_str();
            let payload = match (class_num, tok) {
                (1, None) => json!([
                    [["id1", null, null, "dk-a"], ["id2", null, null, "dk-b"]],
                    "p2-c1"
                ]),
                (1, Some("p2-c1")) => json!([[["id3", null, null, "dk-c"]], Value::Null]),
                (2, None) => json!([
                    [["id4", null, null, "dk-b"], ["id5", null, null, "dk-d"]],
                    Value::Null
                ]),
                _ => json!([[], Value::Null]),
            };
            Ok(json_ok(url, &payload))
        } else {
            Ok(mock_collection_proto_response(url, body))
        }
    });
    let client = mock_client(Arc::clone(&transport));

    let dir = tempdir().unwrap();
    let budget_path = dir.path().join(".search_rpc_budget.json");
    let clock: Arc<dyn Fn() -> f64 + Send + Sync> = Arc::new(|| 1_000.0);
    let mut budget = RpcBudget::new(10, 2700.0, Some(budget_path), Some(Arc::clone(&clock)));
    let kw_depths = HashMap::from([("poster".to_owned(), 2usize)]);
    let mut kw_results = HashMap::new();
    collect_keyword_dedup_keys(
        &client,
        &["poster".to_owned()],
        SearchOptions {
            max_pages: 1,
            keyword_max_pages: Some(&kw_depths),
            budget: Some(&mut budget),
            reserve_calls: 0,
            sleep_enabled: false,
            stop_event: None,
        },
        |kw, keys| {
            kw_results.insert(kw, keys);
        },
    )
    .unwrap();
    assert_eq!(kw_results["poster"], vec!["dk-a", "dk-b", "dk-c", "dk-d"]);
    assert_eq!(budget.used(), 3);

    let mut col_results = HashMap::new();
    collect_collection_dedup_keys(
        &client,
        &[url_books, url_screens],
        SearchOptions {
            max_pages: 2,
            keyword_max_pages: None,
            budget: Some(&mut budget),
            reserve_calls: 0,
            sleep_enabled: false,
            stop_event: None,
        },
        |label, keys| {
            col_results.insert(label, keys);
        },
    )
    .unwrap();
    assert_eq!(
        col_results["Books & magazines"],
        vec!["col-dk1", "col-dk2", "col-dk3"]
    );
    assert_eq!(
        col_results["Screenshots"],
        vec!["col-dk1", "col-dk2", "col-dk3"]
    );
    assert_eq!(budget.used(), 7);

    // Exhausted budget skips cleanly
    let mut tiny_budget = RpcBudget::new(1, 2700.0, None, Some(clock));
    assert!(tiny_budget.try_consume());
    let before = transport.calls().len();
    collect_keyword_dedup_keys(
        &client,
        &["meme".to_owned()],
        SearchOptions {
            max_pages: 1,
            keyword_max_pages: None,
            budget: Some(&mut tiny_budget),
            reserve_calls: 0,
            sleep_enabled: false,
            stop_event: None,
        },
        |_, _| {},
    )
    .unwrap();
    assert_eq!(transport.calls().len(), before);
}

#[test]
fn truncated_keyword_json_keeps_independently_completed_cleanup_sources() {
    for depth in [1, 2] {
        let transport = MockFeTransport::new(|_, url, headers, body| {
            assert_eq!(url, PHOTOS_FE_SEARCH_ITEMS_URL);
            if headers.iter().any(|(name, value)| {
                name.eq_ignore_ascii_case("content-type")
                    && value.starts_with("application/json+protobuf")
            }) {
                let request: Value = serde_json::from_slice(body).unwrap();
                if request[2] == "next" {
                    return Ok(HttpResponse {
                        status: 200,
                        url: url.to_owned(),
                        headers: Vec::new(),
                        body: b"[[[".to_vec(),
                    });
                }
                return Ok(json_ok(
                    url,
                    &if request[6] == 1 {
                        json!([[["id", null, null, "keyword-key"]], "next"])
                    } else {
                        json!([[], null])
                    },
                ));
            }
            Ok(mock_collection_proto_response(url, body))
        });
        let client = mock_client(Arc::clone(&transport));
        let mut budget = RpcBudget::new(10, 2700.0, None, None);
        let mut sources = HashMap::new();
        let report = collect_search_dedup_keys(
            &client,
            &["poster".into()],
            &[build_documents_url("Books", 1)],
            SearchOptions {
                max_pages: depth,
                keyword_max_pages: None,
                budget: Some(&mut budget),
                reserve_calls: 0,
                sleep_enabled: false,
                stop_event: None,
            },
            |_, label, keys| {
                sources.insert(label, keys);
            },
        )
        .unwrap();
        assert_eq!(sources.remove("Books").unwrap(), ["col-dk1", "col-dk2"]);
        if depth == 1 {
            assert_eq!(report.blocked, None);
            assert_eq!(report.completed_sources, 2);
            assert_eq!(sources.remove("poster").unwrap(), ["keyword-key"]);
            assert_eq!(budget.used(), 3 + RETRY_SEARCH.attempts);
        } else {
            assert_eq!(report.blocked, Some(SearchWalkBlock::Unavailable));
            assert_eq!(report.completed_sources, 1);
            assert_eq!(budget.used(), 2 + RETRY_SEARCH.attempts);
        }
        assert_eq!(budget.used(), transport.calls().len());
        assert!(sources.is_empty());
    }
}

#[test]
fn keyword_deepen_error_excludes_erroring_keyword() {
    // `poster` class 1 leaves a pending token after the guaranteed page, so the
    // deepen fetch runs it; HTTP 400 is fatal (no retries), marks the source
    // non-emittable, and the completed `meme` source is still yielded.
    let transport = MockFeTransport::new(|_m, url, _h, body| {
        let v: Value = serde_json::from_slice(body).unwrap();
        let kw = v[7][0].as_str().unwrap_or("").to_owned();
        let class_num = v[6].as_i64().unwrap_or(1);
        let tok = v[2].as_str().map(ToOwned::to_owned);
        if kw == "poster" && class_num == 1 && tok.as_deref() == Some("p2") {
            return Ok(HttpResponse {
                status: 400,
                url: url.to_owned(),
                headers: Vec::new(),
                body: b"bad request".to_vec(),
            });
        }
        let payload = match kw.as_str() {
            "poster" if class_num == 1 => {
                json!([[["id1", null, null, "dk-a"]], "p2"])
            }
            "meme" if class_num == 1 => json!([[["id-m", null, null, "dk-m"]], Value::Null]),
            _ => json!([[], Value::Null]),
        };
        Ok(json_ok(url, &payload))
    });
    let client = mock_client(Arc::clone(&transport));
    let clock: Arc<dyn Fn() -> f64 + Send + Sync> = Arc::new(|| 1_000.0);
    let mut budget = RpcBudget::new(10, 2700.0, None, Some(clock));
    let mut results = HashMap::new();
    let result = collect_keyword_dedup_keys(
        &client,
        &["poster".to_owned(), "meme".to_owned()],
        SearchOptions {
            max_pages: 1,
            keyword_max_pages: None,
            budget: Some(&mut budget),
            reserve_calls: 0,
            sleep_enabled: false,
            stop_event: None,
        },
        |kw, keys| {
            results.insert(kw, keys);
        },
    );
    assert!(result.is_err());
    assert_eq!(
        results,
        HashMap::from([("meme".to_owned(), vec!["dk-m".to_owned()])])
    );
}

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

#[test]
fn rpc_budget_concurrent_instances_share_disk_state_without_clobber() {
    let dir = tempdir().unwrap();
    let budget_path = dir.path().join(".search_rpc_budget.json");
    let clock: Arc<dyn Fn() -> f64 + Send + Sync> = Arc::new(|| 1_000.0);

    let b1_path = budget_path.clone();
    let b1_clock = Arc::clone(&clock);
    let b2_path = budget_path.clone();
    let b2_clock = Arc::clone(&clock);

    let h1 = std::thread::spawn(move || {
        let mut b1 = RpcBudget::new(5, 2700.0, Some(b1_path), Some(b1_clock));
        let mut ok = 0usize;
        for _ in 0..4 {
            if b1.try_consume() {
                ok += 1;
            }
        }
        ok
    });
    let h2 = std::thread::spawn(move || {
        let mut b2 = RpcBudget::new(5, 2700.0, Some(b2_path), Some(b2_clock));
        let mut ok = 0usize;
        for _ in 0..4 {
            if b2.try_consume() {
                ok += 1;
            }
        }
        ok
    });

    let total_consumed = h1.join().unwrap() + h2.join().unwrap();
    assert_eq!(total_consumed, 5);

    let mut reader = RpcBudget::new(5, 2700.0, Some(budget_path.clone()), Some(clock));
    assert_eq!(reader.used(), 5);
    assert!(!reader.try_consume());
    let lock_probe = std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .open(budget_path.with_extension("lock"))
        .unwrap();
    lock_probe
        .try_lock()
        .expect("OS budget lock must be released after concurrent try_consume");
    let _ = lock_probe.unlock();
    drop(lock_probe);
    let tmp_prefix = ".search_rpc_budget.";
    let leftover_tmp = std::fs::read_dir(dir.path())
        .unwrap()
        .filter_map(Result::ok)
        .any(|e| {
            let name = e.file_name().to_string_lossy().into_owned();
            name.starts_with(tmp_prefix)
                && std::path::Path::new(&name)
                    .extension()
                    .is_some_and(|ext| ext.eq_ignore_ascii_case("tmp"))
        });
    assert!(!leftover_tmp);
}

#[test]
fn named_utility_collections_resolve_static_and_cluster_filters() {
    use w2g_gphotos::rpc::protocol::{
        decode_library_clusters, encode_cluster_filter, encode_library_clusters_request,
        encode_special_category_filter,
    };
    use w2g_gphotos::rpc::transport::GET_LIBRARY_STATE_URL;

    let req = encode_library_clusters_request().unwrap();
    assert_ne!(req, Vec::<u8>::new());

    let expected_identity_filter =
        encode_cluster_filter("AF1QipSyntheticExample001000000000000000000000").unwrap();
    let expected_screens_filter = encode_special_category_filter(14).unwrap();
    assert_eq!(
        expected_screens_filter,
        vec![0x12, 0x07, 0x0a, 0x05, 0xb2, 0x01, 0x02, 0x18, 0x0e]
    );

    let mut cluster_resp = ProtoWriter::new();
    cluster_resp
        .write_message(1, |root| {
            root.write_message(10, |entry| {
                entry.write_message(1, |f1| {
                    f1.write_str(1, "AF1QipSyntheticExample001000000000000000000000")
                })?;
                entry.write_message(2, |f2| f2.write_str(6, "Identity"))?;
                entry.write_message(11, |f11| f11.write_bytes(1, &expected_identity_filter))?;
                // A trailing field 11 lacking field 1 must not clobber the earlier explicit filter.
                entry.write_message(11, |f11| f11.write_int(2, 99))
            })
        })
        .unwrap();
    let cluster_body = cluster_resp.into_bytes();
    let decoded = decode_library_clusters(&cluster_body).unwrap();
    assert_eq!(
        decoded.get("identity").map(|c| c.title.as_str()),
        Some("Identity")
    );
    assert_eq!(
        decoded.get("identity").map(|c| c.filter_bytes.as_slice()),
        Some(expected_identity_filter.as_slice())
    );

    let transport = MockFeTransport::new(move |_m, url, _h, body| {
        if url == GET_LIBRARY_STATE_URL {
            return Ok(HttpResponse {
                status: 200,
                url: url.to_owned(),
                headers: Vec::new(),
                body: cluster_body.clone(),
            });
        }
        assert_eq!(url, PHOTOS_FE_SEARCH_ITEMS_URL);
        let mut r = ProtoReader::new(body);
        let mut f8 = None;
        while let Some((f, w)) = r.read_tag().unwrap() {
            if f == 8 && w == WireKind::Bytes {
                f8 = Some(r.read_bytes().unwrap().to_vec());
            } else {
                r.skip_field(w).unwrap();
            }
        }
        let resp = if f8.as_deref() == Some(expected_screens_filter.as_slice()) {
            encode_proto_search_response(&["scr-1"], None)
        } else if f8.as_deref() == Some(expected_identity_filter.as_slice()) {
            encode_proto_search_response(&["id-1"], None)
        } else {
            encode_proto_search_response(&[], None)
        };
        Ok(HttpResponse {
            status: 200,
            url: url.to_owned(),
            headers: Vec::new(),
            body: resp,
        })
    });

    let client = mock_client(Arc::clone(&transport));
    let mut results = HashMap::new();
    let report = collect_collection_dedup_keys(
        &client,
        &[
            "Screenshots & recordings".to_owned(),
            "identity".to_owned(),
            "Missing Collection".to_owned(),
        ],
        SearchOptions {
            max_pages: 2,
            keyword_max_pages: None,
            budget: None,
            reserve_calls: 0,
            sleep_enabled: false,
            stop_event: None,
        },
        |label, keys| {
            results.insert(label, keys);
        },
    )
    .unwrap();

    assert_eq!(results["Screenshots & recordings"], vec!["scr-1"]);
    // Lowercase config entry resolves canonical cluster title casing "Identity".
    assert_eq!(results["Identity"], vec!["id-1"]);
    assert!(!results.contains_key("Missing Collection"));
    assert_eq!(report.unavailable_collections, ["Missing Collection"]);
    assert_eq!(report.pages_read, 2);

    // `GET_LIBRARY_STATE` was called once and cached for subsequent lookups;
    // `Missing Collection` made zero `PhotosSearchItems` calls.
    let lib_calls = transport
        .calls()
        .iter()
        .filter(|c| c.url == GET_LIBRARY_STATE_URL)
        .count();
    assert_eq!(lib_calls, 1);
}

#[test]
fn exhausted_budget_stops_before_resolving_named_collection() {
    use w2g_gphotos::rpc::transport::GET_LIBRARY_STATE_URL;

    let transport = MockFeTransport::new(|_m, url, _h, _b| {
        panic!("unexpected RPC to {url} under exhausted search budget");
    });
    let client = mock_client(Arc::clone(&transport));
    let mut zero_budget = RpcBudget::new(1, 2700.0, None, None);
    assert!(zero_budget.try_consume());
    let mut skipped_results = HashMap::new();
    let report = collect_collection_dedup_keys(
        &client,
        &["Identity".to_owned()],
        SearchOptions {
            max_pages: 1,
            keyword_max_pages: None,
            budget: Some(&mut zero_budget),
            reserve_calls: 0,
            sleep_enabled: false,
            stop_event: None,
        },
        |label, keys| {
            skipped_results.insert(label, keys);
        },
    )
    .unwrap();
    assert_eq!(skipped_results, HashMap::new());
    assert_eq!(report.pages_read, 0);
    assert_eq!(report.blocked, Some(SearchWalkBlock::Budget));
    let lib_calls = transport
        .calls()
        .iter()
        .filter(|c| c.url == GET_LIBRARY_STATE_URL)
        .count();
    assert_eq!(lib_calls, 0);
}

#[test]
fn decode_library_clusters_skips_unrelated_wires_and_prefers_explicit_filters() {
    use w2g_gphotos::rpc::protocol::{decode_library_clusters, encode_cluster_filter};

    let explicit_filter = encode_cluster_filter("AF1QipRealDocCluster").unwrap();
    let mut resp = ProtoWriter::new();
    resp.write_message(1, |root| {
        // Unrelated cluster with varint in entry.2.6 (should be skipped without failing decode)
        root.write_message(10, |entry| {
            entry.write_message(1, |f1| f1.write_str(1, "AF1QipOther"))?;
            entry.write_message(2, |f2| f2.write_int(6, 42))
        })?;
        // Earlier synthesized cluster sharing the same title "Social"
        root.write_message(10, |entry| {
            entry.write_message(1, |f1| f1.write_str(1, "AF1QipPeopleStub"))?;
            entry.write_message(2, |f2| f2.write_str(6, "Social"))
        })?;
        // Later explicit Document cluster for "Social" with entry.11.1 must override synthesized stub
        root.write_message(10, |entry| {
            entry.write_message(1, |f1| f1.write_str(1, "AF1QipRealDocCluster"))?;
            entry.write_message(2, |f2| f2.write_str(6, "Social"))?;
            entry.write_message(11, |f11| f11.write_bytes(1, &explicit_filter))
        })
    })
    .unwrap();

    let decoded = decode_library_clusters(&resp.into_bytes()).unwrap();
    assert_eq!(decoded.len(), 1);
    assert_eq!(decoded["social"].filter_bytes, explicit_filter);
}

#[test]
fn structured_search_query_and_autocomplete_wire_encodings_round_trip() {
    use w2g_gphotos::rpc::protocol::{
        AutoCompleteCategory, AutoCompleteQuerySpec, SearchItemOwnership, SearchPredicateSpec,
        SearchQuerySpec, SearchSortOrder, encode_search_autocomplete_jspb_request,
        encode_search_items_jspb_request, encode_search_items_proto_request,
        encode_special_category_filter,
    };
    use w2g_gphotos::rpc::transport::{
        PHOTOS_FE_GET_SEARCH_AUTOCOMPLETE_URL, PHOTOS_FE_SEARCH_USER_ITEMS_URL,
    };

    assert!(PHOTOS_FE_SEARCH_USER_ITEMS_URL.ends_with("/PhotosSearchUserItems"));
    assert!(PHOTOS_FE_GET_SEARCH_AUTOCOMPLETE_URL.ends_with("/PhotosGetSearchAutoComplete"));
    assert_eq!(SearchItemOwnership::MyItemsOnly.code(), 1);
    assert_eq!(SearchItemOwnership::SharedOnly.code(), 2);

    // Special category 14 via typed SearchQuerySpec matches encode_special_category_filter byte-for-byte.
    let spec_cat = SearchQuerySpec::Structured {
        predicates: vec![SearchPredicateSpec::FunctionalCategory {
            cluster_id: None,
            category: Some(14),
        }],
        label: None,
    };
    let proto_req =
        encode_search_items_proto_request(&spec_cat, None, None, Some("resume-2")).unwrap();
    let expected_req = encode_collection_search_request_from_filter(
        &encode_special_category_filter(14).unwrap(),
        Some("resume-2"),
    )
    .unwrap();
    assert_eq!(proto_req, expected_req);

    // Compound conjunctive (AND) query: TextPredicate(tag 19) + EntityPredicate(tag 3) + Favorites(tag 7).
    let compound = SearchQuerySpec::Structured {
        predicates: vec![
            SearchPredicateSpec::Text {
                query: "\"腾讯视频\"".to_owned(),
            },
            SearchPredicateSpec::Entity {
                entity_id: "/m/01n5jq".to_owned(),
                cluster_id: Some("AF1QipPosters".to_owned()),
            },
            SearchPredicateSpec::Favorites,
            SearchPredicateSpec::NoPeople,
            SearchPredicateSpec::Collection {
                media_key: "AF1QipAlbum".to_owned(),
            },
        ],
        label: Some("Posters".to_owned()),
    };
    let jspb =
        encode_search_items_jspb_request(&compound, SearchSortOrder::MostRecent, 50, Some("tok-1"));
    assert_eq!(jspb[2], "tok-1");
    assert_eq!(jspb[4], 50);
    assert_eq!(jspb[6], 1);
    assert_eq!(jspb[7][1][1], "Posters");
    assert_eq!(jspb[7][1][0][0][18], json!(["\"腾讯视频\""]));
    assert_eq!(jspb[7][1][0][1][2], json!(["/m/01n5jq", ["AF1QipPosters"]]));
    assert_eq!(jspb[7][1][0][2][6], json!([true]));
    assert_eq!(jspb[7][1][0][3][11], json!([]));
    assert_eq!(jspb[7][1][0][4][15], json!([["AF1QipAlbum"]]));

    let full_proto = encode_search_items_proto_request(
        &compound,
        Some(SearchSortOrder::MostRecent),
        Some(50),
        Some("tok-1"),
    )
    .unwrap();
    assert!(full_proto.windows(b"tok-1".len()).any(|w| w == b"tok-1"));

    let ac = encode_search_autocomplete_jspb_request(&[AutoCompleteQuerySpec::new(
        "poster",
        AutoCompleteCategory::Things,
    )]);
    assert_eq!(ac, json!([[[["poster", 3, 10, null, null]]]]));
}

#[test]
fn collection_follows_fresh_cursors_to_a_match_then_reads_the_next_collection() {
    use w2g_gphotos::rpc::protocol::encode_special_category_filter;

    let expected_screens_filter = encode_special_category_filter(14).unwrap();
    let url_books = build_documents_url("Books & magazines", 1_795_000_000);
    let expected_books_filter = extract_collection_filter_from_url(&url_books).unwrap();

    // A match on the fourth page still fits in the five-page window.
    let transport_ok = MockFeTransport::new(move |_m, url, _h, body| {
        assert_eq!(url, PHOTOS_FE_SEARCH_ITEMS_URL);
        let mut r = ProtoReader::new(body);
        let mut f8 = None;
        let mut tok = None;
        while let Some((f, w)) = r.read_tag().unwrap() {
            if f == 8 && w == WireKind::Bytes {
                f8 = Some(r.read_bytes().unwrap().to_vec());
            } else if f == 3 && w == WireKind::Bytes {
                tok = Some(r.read_str().unwrap());
            } else {
                r.skip_field(w).unwrap();
            }
        }
        let resp = if f8.as_deref() == Some(expected_screens_filter.as_slice()) {
            match tok.as_deref() {
                None => encode_proto_search_response(&[], Some("sparse-p2")),
                Some("sparse-p2") => encode_proto_search_response(&[], Some("sparse-p3")),
                Some("sparse-p3") => encode_proto_search_response(&[], Some("sparse-p4")),
                Some("sparse-p4") => encode_proto_search_response(&["scr-1"], Some("past-cap")),
                other => panic!("unexpected screens cursor {other:?}"),
            }
        } else if f8.as_deref() == Some(expected_books_filter.as_slice()) {
            assert!(tok.is_none());
            encode_proto_search_response(&["book-1"], None)
        } else {
            panic!("unexpected collection filter in test");
        };
        Ok(HttpResponse {
            status: 200,
            url: url.to_owned(),
            headers: Vec::new(),
            body: resp,
        })
    });

    let client_ok = mock_client(Arc::clone(&transport_ok));
    let mut results = HashMap::new();
    let report = collect_collection_dedup_keys(
        &client_ok,
        &["Screenshots & recordings".to_owned(), url_books],
        SearchOptions {
            max_pages: 1,
            keyword_max_pages: None,
            budget: None,
            reserve_calls: 0,
            sleep_enabled: false,
            stop_event: None,
        },
        |label, keys| {
            results.insert(label, keys);
        },
    )
    .unwrap();
    assert_eq!(report.blocked, None);
    assert_eq!(report.pages_read, 5);
    assert_eq!(report.unavailable_collections, Vec::<String>::new());
    assert_eq!(results["Screenshots & recordings"], vec!["scr-1"]);
    assert_eq!(results["Books & magazines"], vec!["book-1"]);
    assert_eq!(transport_ok.calls().len(), 5);
}

#[test]
fn collection_walk_is_bounded_even_when_the_rolling_quota_refills() {
    use std::sync::atomic::{AtomicU32, Ordering};

    for with_budget in [false, true] {
        for matched in [false, true] {
            for (fifth_cursor, stop_at_cap) in [
                (Some("next-5"), false),
                (None, false),
                (Some("next-4"), false),
                (Some("next-5"), true),
            ] {
                let clock = AtomicU32::new(0);
                let mut budget = RpcBudget::new(
                    1,
                    1.0,
                    None,
                    Some(Arc::new(move || {
                        f64::from(clock.fetch_add(2, Ordering::Relaxed))
                    })),
                );
                let mut page = 0;
                let stop = Arc::new(StopEvent::new());
                let stop_in_handler = Arc::clone(&stop);
                let transport = MockFeTransport::new(move |_m, url, _h, _body| {
                    page += 1;
                    assert!(page <= 5);
                    if page == 5 && stop_at_cap {
                        stop_in_handler.set();
                    }
                    let next = if page < 5 {
                        Some(format!("next-{page}"))
                    } else {
                        fifth_cursor.map(str::to_owned)
                    };
                    let keys: &[&str] = if page == 5 && matched {
                        &["fifth-key"]
                    } else {
                        &[]
                    };
                    Ok(HttpResponse {
                        status: 200,
                        url: url.to_owned(),
                        headers: Vec::new(),
                        body: encode_proto_search_response(keys, next.as_deref()),
                    })
                });
                let mut keys = Vec::new();
                let report = collect_collection_dedup_keys(
                    &mock_client(Arc::clone(&transport)),
                    &["Screenshots & recordings".to_owned()],
                    SearchOptions {
                        max_pages: 1,
                        keyword_max_pages: None,
                        budget: with_budget.then_some(&mut budget),
                        reserve_calls: 0,
                        sleep_enabled: false,
                        stop_event: Some(&stop),
                    },
                    |_, found| keys.extend(found),
                )
                .unwrap();
                let blocked = if stop_at_cap {
                    Some(SearchWalkBlock::Stopped)
                } else if fifth_cursor == Some("next-4") && !matched {
                    Some(SearchWalkBlock::Stalled)
                } else {
                    None
                };
                assert_eq!(report.blocked, blocked);
                assert_eq!(report.pages_read, 5);
                assert_eq!(report.completed_sources, usize::from(blocked.is_none()));
                assert_eq!(report.sources_checked, 1);
                assert_eq!(
                    keys,
                    if matched {
                        vec!["fifth-key"]
                    } else {
                        Vec::new()
                    }
                );
                let capped = fifth_cursor == Some("next-5") && !stop_at_cap;
                assert_eq!(
                    report.capped_collections,
                    if capped {
                        vec!["Screenshots & recordings"]
                    } else {
                        Vec::new()
                    },
                    "with_budget={with_budget}, matched={matched}, cursor={fifth_cursor:?}, stop={stop_at_cap}"
                );
                assert_eq!(transport.calls().len(), 5);
            }
        }
    }
}

#[test]
fn collection_empty_page_continuation_respects_budget_and_stop() {
    let url_books = build_documents_url("Books & magazines", 1_795_000_000);

    // 1. Running out of RPC budget before the bounded continuation blocks as `Budget`.
    let transport_budget = MockFeTransport::new(|_m, url, _h, _body| {
        Ok(HttpResponse {
            status: 200,
            url: url.to_owned(),
            headers: Vec::new(),
            body: encode_proto_search_response(&[], Some("sparse-p2")),
        })
    });
    let client_budget = mock_client(Arc::clone(&transport_budget));
    let clock: Arc<dyn Fn() -> f64 + Send + Sync> = Arc::new(|| 1_000.0);
    let mut one_slot_budget = RpcBudget::new(1, 2700.0, None, Some(clock));
    let blocked_budget = collect_collection_dedup_keys(
        &client_budget,
        &["Screenshots & recordings".to_owned(), url_books.clone()],
        SearchOptions {
            max_pages: 1,
            keyword_max_pages: None,
            budget: Some(&mut one_slot_budget),
            reserve_calls: 0,
            sleep_enabled: false,
            stop_event: None,
        },
        |_, _| {},
    )
    .unwrap();
    assert_eq!(blocked_budget.blocked, Some(SearchWalkBlock::Budget));
    assert_eq!(blocked_budget.pages_read, 1);
    assert_eq!(transport_budget.calls().len(), 1);

    // 2. Setting `StopEvent` before the bounded continuation blocks as `Stopped`.
    let stop = Arc::new(StopEvent::new());
    let stop_in_handler = Arc::clone(&stop);
    let transport_stop = MockFeTransport::new(move |_m, url, _h, _body| {
        stop_in_handler.set();
        Ok(HttpResponse {
            status: 200,
            url: url.to_owned(),
            headers: Vec::new(),
            body: encode_proto_search_response(&[], Some("sparse-p2")),
        })
    });
    let client_stop = mock_client(Arc::clone(&transport_stop));
    let blocked_stop = collect_collection_dedup_keys(
        &client_stop,
        &["Screenshots & recordings".to_owned(), url_books],
        SearchOptions {
            max_pages: 1,
            keyword_max_pages: None,
            budget: None,
            reserve_calls: 0,
            sleep_enabled: false,
            stop_event: Some(&stop),
        },
        |_, _| {},
    )
    .unwrap();
    assert_eq!(blocked_stop.blocked, Some(SearchWalkBlock::Stopped));
    assert_eq!(blocked_stop.pages_read, 1);
    assert_eq!(transport_stop.calls().len(), 1);

    // 3. A terminal empty page after multiple fresh cursors completes cleanly.
    let transport_end = MockFeTransport::new(|_m, url, _h, body| {
        let mut r = ProtoReader::new(body);
        let mut tok = None;
        while let Some((f, w)) = r.read_tag().unwrap() {
            if f == 3 && w == WireKind::Bytes {
                tok = Some(r.read_str().unwrap());
            } else {
                r.skip_field(w).unwrap();
            }
        }
        let resp = match tok.as_deref() {
            None => encode_proto_search_response(&[], Some("sparse-p2")),
            Some("sparse-p2") => encode_proto_search_response(&[], Some("sparse-p3")),
            Some("sparse-p3") => encode_proto_search_response(&[], None),
            other => panic!("unexpected terminal cursor {other:?}"),
        };
        Ok(HttpResponse {
            status: 200,
            url: url.to_owned(),
            headers: Vec::new(),
            body: resp,
        })
    });
    let client_end = mock_client(Arc::clone(&transport_end));
    let ended = collect_collection_dedup_keys(
        &client_end,
        &["Screenshots & recordings".to_owned()],
        SearchOptions {
            max_pages: 1,
            keyword_max_pages: None,
            budget: None,
            reserve_calls: 0,
            sleep_enabled: false,
            stop_event: None,
        },
        |_, _| {},
    )
    .unwrap();
    assert_eq!(ended.blocked, None);
    assert_eq!(ended.pages_read, 3);
    assert_eq!(transport_end.calls().len(), 3);
}

#[test]
fn decode_proto_search_page_distinguishes_empty_wire_page_from_unusable_rows() {
    use w2g_gphotos::search::decode_proto_search_page;

    // Truly empty wire page (zero tag 1 item messages) decodes cleanly.
    let empty_with_token = encode_proto_search_response(&[], Some("sparse-p2"));
    assert_eq!(
        decode_proto_search_page(&empty_with_token).unwrap(),
        (Vec::new(), Some("sparse-p2".to_owned()))
    );
    assert_eq!(decode_proto_search_page(&[]).unwrap(), (Vec::new(), None));

    // A mixed wire page containing at least one valid dedup key returns the usable keys.
    let mut mixed = ProtoWriter::new();
    mixed.write_message(1, |_empty_row| Ok(())).unwrap();
    mixed
        .write_message(1, |item| item.write_str(4, "dk-valid"))
        .unwrap();
    assert_eq!(
        decode_proto_search_page(&mixed.into_bytes()).unwrap(),
        (vec!["dk-valid".to_owned()], None)
    );

    // Non-empty wire page whose rows lack usable dedup keys fails as `WireDecode`
    // whether or not a continuation token is present.
    for next_tok in [None, Some("cursor-after-unusable")] {
        let mut malformed = ProtoWriter::new();
        malformed
            .write_message(1, |item| item.write_str(4, ""))
            .unwrap();
        malformed.write_message(1, |_empty_row| Ok(())).unwrap();
        if let Some(tok) = next_tok {
            malformed.write_str(2, tok).unwrap();
        }
        let body = malformed.into_bytes();
        let err = decode_proto_search_page(&body).unwrap_err();
        assert!(
            matches!(err, RpcError::WireDecode(ref msg) if msg.contains("without usable dedup keys")),
            "expected WireDecode for unusable rows, got: {err:?}"
        );

        let transport = MockFeTransport::new(move |_m, url, _h, _req| {
            Ok(HttpResponse {
                status: 200,
                url: url.to_owned(),
                headers: Vec::new(),
                body: body.clone(),
            })
        });
        let client = mock_client(Arc::clone(&transport));
        let walk_err = collect_collection_dedup_keys(
            &client,
            &["Screenshots & recordings".to_owned()],
            SearchOptions {
                max_pages: 1,
                keyword_max_pages: None,
                budget: None,
                reserve_calls: 0,
                sleep_enabled: false,
                stop_event: None,
            },
            |_, _| {},
        )
        .unwrap_err();
        assert!(
            matches!(walk_err, RpcError::WireDecode(_)),
            "expected WireDecode from collection walk, got: {walk_err:?}"
        );
        assert_eq!(transport.calls().len(), 1);
    }
}

#[test]
fn collection_repeated_token_before_cap_still_blocks_as_stalled() {
    let url_first = build_documents_url("Books & magazines", 1_795_000_000);
    let url_second = build_documents_url("Receipts", 1_795_000_000);

    // Direct repeat on an empty page before `max_pages` must still report `Stalled`.
    let transport_repeat = MockFeTransport::new(|_m, url, _h, body| {
        assert_eq!(url, PHOTOS_FE_SEARCH_ITEMS_URL);
        let mut r = ProtoReader::new(body);
        let mut tok = None;
        while let Some((f, w)) = r.read_tag().unwrap() {
            if f == 3 && w == WireKind::Bytes {
                tok = Some(r.read_str().unwrap());
            } else {
                r.skip_field(w).unwrap();
            }
        }
        let resp = match tok.as_deref() {
            None => encode_proto_search_response(&["col-1"], Some("stuck-tok")),
            Some("stuck-tok") => encode_proto_search_response(&[], Some("stuck-tok")),
            other => panic!("unexpected token {other:?}"),
        };
        Ok(HttpResponse {
            status: 200,
            url: url.to_owned(),
            headers: Vec::new(),
            body: resp,
        })
    });
    let client_repeat = mock_client(Arc::clone(&transport_repeat));
    let mut results = HashMap::new();
    let report = collect_collection_dedup_keys(
        &client_repeat,
        &[url_first.clone(), url_second.clone()],
        SearchOptions {
            max_pages: 2,
            keyword_max_pages: None,
            budget: None,
            reserve_calls: 0,
            sleep_enabled: false,
            stop_event: None,
        },
        |label, keys| {
            results.insert(label, keys);
        },
    )
    .unwrap();
    assert_eq!(report.blocked, Some(SearchWalkBlock::Stalled));
    assert_eq!(report.pages_read, 2);
    assert_eq!(results["Books & magazines"], vec!["col-1"]);
    assert!(!results.contains_key("Receipts"));
    assert_eq!(transport_repeat.calls().len(), 2);

    // Multi-step cursor cycle (tok-1 -> tok-2 -> tok-1) before `max_pages` also reports `Stalled`.
    let transport_cycle = MockFeTransport::new(|_m, url, _h, body| {
        assert_eq!(url, PHOTOS_FE_SEARCH_ITEMS_URL);
        let mut r = ProtoReader::new(body);
        let mut tok = None;
        while let Some((f, w)) = r.read_tag().unwrap() {
            if f == 3 && w == WireKind::Bytes {
                tok = Some(r.read_str().unwrap());
            } else {
                r.skip_field(w).unwrap();
            }
        }
        let resp = match tok.as_deref() {
            None => encode_proto_search_response(&["col-1"], Some("tok-1")),
            Some("tok-1") => encode_proto_search_response(&["col-2"], Some("tok-2")),
            Some("tok-2") => encode_proto_search_response(&[], Some("tok-1")),
            other => panic!("unexpected token {other:?}"),
        };
        Ok(HttpResponse {
            status: 200,
            url: url.to_owned(),
            headers: Vec::new(),
            body: resp,
        })
    });
    let client_cycle = mock_client(Arc::clone(&transport_cycle));
    let cycle_report = collect_collection_dedup_keys(
        &client_cycle,
        &[url_first, url_second],
        SearchOptions {
            max_pages: 3,
            keyword_max_pages: None,
            budget: None,
            reserve_calls: 0,
            sleep_enabled: false,
            stop_event: None,
        },
        |_, _| {},
    )
    .unwrap();
    assert_eq!(cycle_report.blocked, Some(SearchWalkBlock::Stalled));
    assert_eq!(cycle_report.pages_read, 3);
    assert_eq!(transport_cycle.calls().len(), 3);
}

#[test]
fn keyword_deepen_retry_stops_at_reserve_floor_and_preserves_collection_slots() {
    use w2g_gphotos::rpc::protocol::encode_special_category_filter;

    let screens_filter = encode_special_category_filter(14).unwrap();
    let url_books = build_documents_url("Books & magazines", 1_795_000_000);
    let books_filter = extract_collection_filter_from_url(&url_books).unwrap();
    let screens_filter_h = screens_filter;
    let books_filter_h = books_filter;

    let transport = MockFeTransport::new(move |_m, url, headers, body| {
        assert_eq!(url, PHOTOS_FE_SEARCH_ITEMS_URL);
        let ct = headers
            .iter()
            .find(|(k, _)| k.eq_ignore_ascii_case("Content-Type"))
            .map_or("", |(_, v)| *v);
        if ct.starts_with("application/json+protobuf") {
            let v: Value = serde_json::from_slice(body).unwrap();
            let class_num = v[6].as_i64().unwrap();
            let tok = v[2].as_str();
            return match (class_num, tok) {
                (1, None) => Ok(json_ok(url, &json!([[["id1", null, null, "dk-1"]], "p2"]))),
                (2, None) => Ok(json_ok(url, &json!([[], Value::Null]))),
                (1, Some("p2")) => Ok(HttpResponse {
                    status: 429,
                    url: url.to_owned(),
                    headers: Vec::new(),
                    body: b"rate limited".to_vec(),
                }),
                other => panic!("unexpected keyword search request {other:?}"),
            };
        }
        let mut r = ProtoReader::new(body);
        let mut f8 = None;
        let mut tok = None;
        while let Some((f, w)) = r.read_tag().unwrap() {
            if f == 8 && w == WireKind::Bytes {
                f8 = Some(r.read_bytes().unwrap().to_vec());
            } else if f == 3 && w == WireKind::Bytes {
                tok = Some(r.read_str().unwrap());
            } else {
                r.skip_field(w).unwrap();
            }
        }
        let resp = if f8.as_deref() == Some(screens_filter_h.as_slice()) {
            match tok.as_deref() {
                None => encode_proto_search_response(&[], Some("scr-p2")),
                Some("scr-p2") => encode_proto_search_response(&["scr-1"], None),
                other => panic!("unexpected screens cursor {other:?}"),
            }
        } else if f8.as_deref() == Some(books_filter_h.as_slice()) {
            match tok.as_deref() {
                None => encode_proto_search_response(&[], Some("book-p2")),
                Some("book-p2") => encode_proto_search_response(&["book-1"], None),
                other => panic!("unexpected books cursor {other:?}"),
            }
        } else {
            panic!("unexpected collection filter in test");
        };
        Ok(HttpResponse {
            status: 200,
            url: url.to_owned(),
            headers: Vec::new(),
            body: resp,
        })
    });

    let client = mock_client(Arc::clone(&transport));
    let dir = tempdir().unwrap();
    let budget_path = dir.path().join(".search_rpc_budget.json");
    let clock: Arc<dyn Fn() -> f64 + Send + Sync> = Arc::new(|| 1_000.0);
    // 7 total slots: 2 guaranteed keyword + 1 spare + 4 reserved for two 2-page collections.
    let mut budget = RpcBudget::new(7, 2700.0, Some(budget_path), Some(clock));

    let mut kw_results = HashMap::new();
    let kw_report = collect_keyword_dedup_keys(
        &client,
        &["poster".to_owned()],
        SearchOptions {
            max_pages: 1,
            keyword_max_pages: None,
            budget: Some(&mut budget),
            reserve_calls: 4,
            sleep_enabled: false,
            stop_event: None,
        },
        |kw, keys| {
            kw_results.insert(kw, keys);
        },
    )
    .unwrap();
    assert_eq!(kw_report.blocked, None);
    assert_eq!(kw_report.pages_read, 2);
    assert_eq!(kw_results["poster"], vec!["dk-1"]);
    // Attempt 1 of optional deepen spent the single spare slot and hit 429; retry stopped at reserve=4.
    assert_eq!(transport.calls().len(), 3);
    assert_eq!(budget.remaining(), 4);
    assert!(!budget.exhausted);

    let mut col_results = HashMap::new();
    let col_report = collect_collection_dedup_keys(
        &client,
        &["Screenshots & recordings".to_owned(), url_books],
        SearchOptions {
            max_pages: 1,
            keyword_max_pages: None,
            budget: Some(&mut budget),
            reserve_calls: 0,
            sleep_enabled: false,
            stop_event: None,
        },
        |label, keys| {
            col_results.insert(label, keys);
        },
    )
    .unwrap();
    assert_eq!(col_report.blocked, None);
    assert_eq!(col_report.pages_read, 4);
    assert_eq!(col_results["Screenshots & recordings"], vec!["scr-1"]);
    assert_eq!(col_results["Books & magazines"], vec!["book-1"]);
    assert_eq!(transport.calls().len(), 7);
    assert_eq!(budget.remaining(), 0);
}
