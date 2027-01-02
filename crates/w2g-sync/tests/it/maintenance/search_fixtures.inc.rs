#[derive(Clone, Copy, Default, PartialEq, Eq)]
enum KeywordFixture {
    #[default]
    Normal,
    TimeoutAfterFirst,
    MalformedAfterFirst,
    RepeatedCursor,
    AdvancingDuplicate,
    AdvancingEmpty,
    EmptyCollectionThenMatch,
    EndlessEmptyCollection,
    CollectionHttp(u16),
    OptionalHttp(u16),
    OptionalAborted,
    CatalogThrottled,
    CollectionCursorCycle,
    UnusableCollectionRows,
    BulkMatches,
    BulkLastBatchFailure,
}

impl KeywordFixture {
    fn uses_collection_filters(self) -> bool {
        matches!(
            self,
            Self::EmptyCollectionThenMatch
                | Self::EndlessEmptyCollection
                | Self::OptionalHttp(_)
                | Self::OptionalAborted
                | Self::CatalogThrottled
                | Self::CollectionCursorCycle
                | Self::UnusableCollectionRows
                | Self::CollectionHttp(_)
        )
    }
}

struct MultiItemSearchBackend {
    search_calls: AtomicUsize,
    keyword_fixture: KeywordFixture,
    trashed: Mutex<Vec<String>>,
    archived: Mutex<Vec<String>>,
    stop_on_fixture_event: Mutex<Option<Arc<StopEvent>>>,
}

impl MultiItemSearchBackend {
    fn request_fixture_stop(&self) {
        let stop = self.stop_on_fixture_event.lock().unwrap().take();
        if let Some(stop) = stop {
            stop.set();
        }
    }
}

fn bulk_search_key(index: usize) -> String {
    format!("dk-bulk-{index:02}")
}

impl RpcBackend for MultiItemSearchBackend {
    fn find_remote_media_by_hash(&self, _: &[u8]) -> Result<Option<String>, RpcError> {
        Ok(None)
    }
    fn upload_file(&self, _: &[u8], _: &str, _: usize) -> Result<ScottyTicket, RpcError> {
        Err(RpcError::Other(
            "unexpected upload_file in test mock".to_owned(),
        ))
    }
    fn commit_upload(&self, _: &CommitItem, _: UploadQuality) -> Result<String, RpcError> {
        Err(RpcError::Other(
            "unexpected commit_upload in test mock".to_owned(),
        ))
    }
    fn commit_uploads(
        &self,
        _: &[CommitItem],
        _: UploadQuality,
    ) -> Result<Vec<Option<String>>, RpcError> {
        Err(RpcError::Other(
            "unexpected commit_uploads in test mock".to_owned(),
        ))
    }
    fn create_album(&self, _: &str, _: &[String]) -> Result<String, RpcError> {
        Err(RpcError::Other(
            "unexpected create_album in test mock".to_owned(),
        ))
    }
    fn add_media_to_album(&self, _: &str, _: &[String]) -> Result<(), RpcError> {
        Err(RpcError::Other(
            "unexpected add_media_to_album in test mock".to_owned(),
        ))
    }
    fn get_library_state(&self, _: &str) -> Result<LibraryPage, RpcError> {
        Ok(LibraryPage::default())
    }
    fn get_library_page_init(&self, _: &str) -> Result<LibraryPage, RpcError> {
        Ok(LibraryPage::default())
    }
    fn set_item_caption(&self, _: &str, _: &str) -> Result<(), RpcError> {
        Ok(())
    }
    fn set_favorite(&self, _: &str, _: bool) -> Result<(), RpcError> {
        Ok(())
    }
    fn set_favorites(&self, _: &[String], _: bool) -> Result<(), RpcError> {
        Ok(())
    }
    fn move_remote_media_to_trash(&self, dedup_keys: &[String]) -> Result<(), RpcError> {
        if self.keyword_fixture == KeywordFixture::BulkLastBatchFailure && dedup_keys.len() == 1 {
            return Err(RpcError::HttpStatus {
                status: 500,
                url: "https://example.invalid/synthetic".to_owned(),
                body: "synthetic provider failure".to_owned(),
                retry_after: None,
            });
        }
        self.trashed
            .lock()
            .unwrap()
            .extend(dedup_keys.iter().cloned());
        self.request_fixture_stop();
        Ok(())
    }
    fn search_items_jspb(&self, args: &Value) -> Result<Value, RpcError> {
        let earlier = self.search_calls.fetch_add(1, Ordering::SeqCst);
        if self.keyword_fixture == KeywordFixture::TimeoutAfterFirst && earlier != 0 {
            return Err(RpcError::Transport {
                message: "fixture timeout during required search".to_owned(),
                is_timeout: true,
                url: None,
            });
        }
        if self.keyword_fixture == KeywordFixture::MalformedAfterFirst && earlier != 0 {
            return Ok(json!({}));
        }
        if matches!(
            self.keyword_fixture,
            KeywordFixture::AdvancingDuplicate | KeywordFixture::AdvancingEmpty
        ) {
            if args[6].as_i64() != Some(1) {
                return Ok(json!([[], null]));
            }
            return Ok(match args[2].as_str() {
                None => json!([[["id-a", null, null, "dk-a"]], "next-1"]),
                Some("next-1") if self.keyword_fixture == KeywordFixture::AdvancingEmpty => {
                    json!([[], "next-2"])
                }
                Some("next-1") => json!([[["id-a", null, null, "dk-a"]], "next-2"]),
                Some("next-2") => json!([[["id-b", null, null, "dk-b"]], null]),
                token => {
                    return Err(RpcError::Other(format!(
                        "unexpected synthetic search cursor {token:?}"
                    )));
                }
            });
        }
        if args[6].as_i64() == Some(1) {
            if matches!(
                self.keyword_fixture,
                KeywordFixture::BulkMatches | KeywordFixture::BulkLastBatchFailure
            ) {
                let items = (0..51)
                    .map(|i| json!(["fixture", null, null, bulk_search_key(i)]))
                    .collect::<Vec<_>>();
                return Ok(json!([items, null]));
            }
            if self.keyword_fixture.uses_collection_filters() {
                if args[2].as_str().is_some() {
                    match self.keyword_fixture {
                        KeywordFixture::OptionalHttp(status) => {
                            return Err(RpcError::HttpStatus {
                                status,
                                body: "fixture failure".to_owned(),
                                retry_after: None,
                                url: String::new(),
                            });
                        }
                        KeywordFixture::OptionalAborted => {
                            self.request_fixture_stop();
                            return Err(RpcError::Aborted("fixture stop".to_owned()));
                        }
                        _ => {}
                    }
                }
                if self.keyword_fixture == KeywordFixture::EmptyCollectionThenMatch
                    && args[2].as_str().is_some()
                {
                    return Ok(json!([
                        [["id-deepen", null, null, format!("dk-deepen-{earlier}")]],
                        format!("kw-deepen-{earlier}")
                    ]));
                }
                let token = matches!(
                    self.keyword_fixture,
                    KeywordFixture::EmptyCollectionThenMatch
                        | KeywordFixture::CollectionHttp(429)
                        | KeywordFixture::OptionalHttp(_)
                        | KeywordFixture::OptionalAborted
                        | KeywordFixture::CatalogThrottled
                )
                .then_some("kw-deepen");
                return Ok(json!([
                    [
                        ["id-a", null, null, "dk-a"],
                        ["id-overlap", null, null, "dk-overlap"]
                    ],
                    token
                ]));
            }
            let token =
                (self.keyword_fixture == KeywordFixture::RepeatedCursor).then_some("fixture-next");
            Ok(json!([
                [
                    ["id-a", null, null, "dk-a"],
                    ["id-b", null, null, "dk-b"],
                    ["id-c", null, null, "dk-c"],
                    ["id-x", null, null, "dk-foreign"]
                ],
                token
            ]))
        } else {
            Ok(json!([[], Value::Null]))
        }
    }
    fn search_items_proto(&self, req: &[u8]) -> Result<Vec<u8>, RpcError> {
        let earlier = self.search_calls.fetch_add(1, Ordering::SeqCst);
        let mut w = w2g_gphotos::proto::ProtoWriter::new();
        if matches!(
            self.keyword_fixture,
            KeywordFixture::RepeatedCursor | KeywordFixture::MalformedAfterFirst
        ) {
            w.write_message(1, |item| item.write_str(4, "dk-b"))
                .unwrap();
            return Ok(w.into_bytes());
        }
        if self.keyword_fixture.uses_collection_filters() {
            let screens_filter =
                w2g_gphotos::rpc::protocol::encode_special_category_filter(14).unwrap();
            let mut reader = w2g_gphotos::proto::ProtoReader::new(req);
            let mut f8 = None;
            let mut tok = None;
            while let Some((field, wire)) = reader.read_tag().unwrap() {
                if field == 8 && wire == w2g_gphotos::proto::WireKind::Bytes {
                    f8 = Some(reader.read_bytes().unwrap().to_vec());
                } else if field == 3 && wire == w2g_gphotos::proto::WireKind::Bytes {
                    tok = Some(reader.read_str().unwrap());
                } else {
                    reader.skip_field(wire).unwrap();
                }
            }
            if f8.as_deref() == Some(screens_filter.as_slice()) {
                match (self.keyword_fixture, tok.as_deref()) {
                    (KeywordFixture::EndlessEmptyCollection, _) => {
                        w.write_str(2, &format!("empty-{earlier}")).unwrap();
                    }
                    (KeywordFixture::CollectionHttp(status), Some("col-sparse-p2")) => {
                        return Err(RpcError::HttpStatus {
                            status,
                            body: if status == 403 {
                                "UNAUTHENTICATED"
                            } else {
                                "fixture"
                            }
                            .to_owned(),
                            url: String::new(),
                            retry_after: None,
                        });
                    }
                    (KeywordFixture::UnusableCollectionRows, None) => {
                        // Non-empty wire page whose rows lack usable dedup keys.
                        w.write_message(1, |item| item.write_str(4, "")).unwrap();
                        w.write_message(1, |_empty_row| Ok(())).unwrap();
                    }
                    (_, None) | (KeywordFixture::CollectionCursorCycle, Some("col-sparse-p3")) => {
                        w.write_str(2, "col-sparse-p2").unwrap();
                    }
                    (
                        KeywordFixture::OptionalHttp(_) | KeywordFixture::OptionalAborted,
                        Some("col-sparse-p2"),
                    )
                    | (KeywordFixture::EmptyCollectionThenMatch, Some("col-sparse-p4")) => {
                        for dk in ["dk-overlap", "dk-col-only"] {
                            w.write_message(1, |item| item.write_str(4, dk)).unwrap();
                        }
                    }
                    (_, Some("col-sparse-p2")) => {
                        w.write_str(2, "col-sparse-p3").unwrap();
                    }
                    (KeywordFixture::EmptyCollectionThenMatch, Some("col-sparse-p3")) => {
                        w.write_str(2, "col-sparse-p4").unwrap();
                    }
                    (_, other) => {
                        return Err(RpcError::Other(format!(
                            "unexpected synthetic collection cursor {other:?}"
                        )));
                    }
                }
            } else if matches!(
                self.keyword_fixture,
                KeywordFixture::OptionalHttp(_) | KeywordFixture::OptionalAborted
            ) {
                match tok.as_deref() {
                    None => w.write_str(2, "docs-sparse-p2").unwrap(),
                    Some("docs-sparse-p2") => {
                        if earlier != 5 {
                            return Err(RpcError::Other(format!(
                                "expected the last required page on call 6, got {}",
                                earlier + 1
                            )));
                        }
                        w.write_message(1, |item| item.write_str(4, "dk-b"))
                            .unwrap();
                    }
                    other => {
                        return Err(RpcError::Other(format!(
                            "unexpected synthetic docs cursor {other:?}"
                        )));
                    }
                }
            } else {
                w.write_message(1, |item| item.write_str(4, "dk-b"))
                    .unwrap();
            }
            return Ok(w.into_bytes());
        }
        for dk in ["dk-a", "dk-b", "dk-c", "dk-foreign"] {
            w.write_message(1, |item| item.write_str(4, dk)).unwrap();
        }
        Ok(w.into_bytes())
    }
    fn get_user_trash_page(&self, _: Option<&str>) -> Result<Value, RpcError> {
        Ok(json!([]))
    }
    fn restore_remote_media_from_trash(&self, _: &[String]) -> Result<(), RpcError> {
        Ok(())
    }
    fn set_archived(&self, keys: &[String], archive: bool) -> Result<(), RpcError> {
        if !archive {
            return Err(RpcError::Other(
                "unexpected unarchive in search mock".to_owned(),
            ));
        }
        self.archived.lock().unwrap().extend_from_slice(keys);
        self.request_fixture_stop();
        Ok(())
    }
    fn get_user_archive_page(&self, _: Option<&str>, _: usize) -> Result<Value, RpcError> {
        Ok(json!([]))
    }
    fn get_collection_page(&self, _: &str, _: &str) -> Result<Value, RpcError> {
        Ok(json!([]))
    }
    fn set_collection_cover(&self, _: &str, _: &str, _: &str, _: &str) -> Result<Value, RpcError> {
        Ok(json!([]))
    }
    fn reorder_collection_by_timestamp(&self, _: &str, _: bool) -> Result<Value, RpcError> {
        Ok(json!([]))
    }
    fn get_document_cluster_filters(
        &self,
    ) -> Result<HashMap<String, w2g_gphotos::rpc::protocol::DocumentCluster>, RpcError> {
        if self.keyword_fixture == KeywordFixture::CatalogThrottled {
            self.search_calls.fetch_add(1, Ordering::SeqCst);
            return Err(RpcError::HttpStatus {
                status: 429,
                body: "fixture catalog throttle".to_owned(),
                url: String::new(),
                retry_after: None,
            });
        }
        let mut clusters = HashMap::new();
        if self.keyword_fixture.uses_collection_filters() {
            clusters.insert(
                "fixture docs".to_owned(),
                w2g_gphotos::rpc::protocol::DocumentCluster {
                    title: "Fixture Docs".to_owned(),
                    filter_bytes: b"fixture-docs-filter".to_vec(),
                },
            );
        }
        Ok(clusters)
    }
}

const OVERLAPPING_SEARCH_ITEMS: [(&str, &str); 4] = [
    ("kw-item", "dk-a"),
    ("overlap-item", "dk-overlap"),
    ("col-only-item", "dk-col-only"),
    ("second-col-item", "dk-b"),
];

fn keyword_scope(only: Option<&[&str]>, except: &[&str]) -> KeywordScope {
    KeywordScope::Filtered {
        only: only.map(|names| names.iter().map(|&name| name.to_owned()).collect()),
        except: except.iter().map(|&name| name.to_owned()).collect(),
    }
}

fn record_budget_fixture(db: &SyncDatabase, pid: &str, key: &str) {
    record_search_items(db, [(pid, key)]);
}

fn record_bulk_search_fixture(db: &SyncDatabase, keys: &[String]) {
    record_search_items(db, keys.iter().map(|key| (key.as_str(), key.as_str())));
}

fn record_search_items<'a>(db: &SyncDatabase, items: impl IntoIterator<Item = (&'a str, &'a str)>) {
    let (ids, photos): (Vec<_>, Vec<_>) = items
        .into_iter()
        .map(|(pid, key)| (pid, make_uploaded_dedup_photo(pid, pid, key)))
        .unzip();
    let posts: Vec<_> = ids.iter().copied().map(PostRecord::new).collect();
    db.photos
        .record_batch_sync("u1", 1, &ids, &photos, Some("FixtureAlbum"), &posts)
        .unwrap();
}

fn set_recent_budget_usage(home: &Path, used: usize) {
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_secs_f64();
    std::fs::write(
        home.join(".search_rpc_budget.json"),
        serde_json::to_vec(&vec![now; used]).unwrap(),
    )
    .unwrap();
}

fn budget_fixture_backend() -> (Arc<MultiItemSearchBackend>, GPhotosClient) {
    search_fixture_backend(KeywordFixture::Normal)
}

fn search_fixture_backend(
    keyword_fixture: KeywordFixture,
) -> (Arc<MultiItemSearchBackend>, GPhotosClient) {
    let backend = Arc::new(MultiItemSearchBackend {
        search_calls: AtomicUsize::new(0),
        keyword_fixture,
        trashed: Mutex::default(),
        archived: Mutex::default(),
        stop_on_fixture_event: Mutex::default(),
    });
    let rpc: Arc<dyn RpcBackend> = Arc::<MultiItemSearchBackend>::clone(&backend);
    let client = GPhotosClient::with_backend("auth=mock", rpc).with_retry_sleeps(false);
    (backend, client)
}

fn assert_scan(
    pass: &w2g_sync::maint::search_trash::SearchTrashSummary,
    expected: w2g_sync::maint::search_trash::SearchScanStatus,
    counters: (usize, usize, usize),
) {
    assert_eq!(pass.status, expected);
    assert_eq!((pass.sources_checked, pass.matched, pass.trashed), counters);
    assert_eq!(pass.is_successful(), expected.is_complete());
}
