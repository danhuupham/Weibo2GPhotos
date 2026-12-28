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
