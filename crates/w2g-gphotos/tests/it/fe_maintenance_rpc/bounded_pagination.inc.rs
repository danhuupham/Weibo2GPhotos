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
