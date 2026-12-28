#[test]
fn keyword_and_collection_search_paginate_and_enforce_budget() {
    let books = "Books & magazines".to_owned();
    let screens = "Screenshots & recordings".to_owned();

    let transport = MockFeTransport::with_collections(|_m, url, headers, body| {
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
        &[books, screens],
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
        col_results["Screenshots & recordings"],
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
        let transport = MockFeTransport::with_collections(|_, url, headers, body| {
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
            &["Books & magazines".to_owned()],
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
        assert_eq!(
            sources.remove("Books & magazines").unwrap(),
            ["col-dk1", "col-dk2"]
        );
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
        assert_eq!(
            budget.used(),
            transport
                .calls()
                .iter()
                .filter(|call| call.url == PHOTOS_FE_SEARCH_ITEMS_URL)
                .count()
        );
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
