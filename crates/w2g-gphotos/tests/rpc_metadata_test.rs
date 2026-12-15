//! Offline tests for caption RPCs, native Stage 2 commit captions, favorites, and metadata pools.

#[cfg(test)]
mod support;

#[cfg(test)]
mod tests {
    use std::collections::{HashMap, HashSet};
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::{Arc, Mutex};

    use w2g_core::pacing::RETRY_MUTATION;
    use w2g_gphotos::error::{RpcError, google_auth_status, is_auth_failure};
    use w2g_gphotos::metadata::captions::{
        CAPTION_WORKERS, PreparedCaption, apply_prepared_captions, backfill_dedup_keys,
    };
    use w2g_gphotos::metadata::favorites::{apply_favorites, favorite_photos};
    use w2g_gphotos::metadata::parallel::{MAX_METADATA_WORKERS, run_parallel};
    use w2g_gphotos::metadata::tasks::{
        MetadataEntry, MetadataTask, apply_metadata_tasks, count_metadata_outcomes,
    };
    use w2g_gphotos::metadata::{
        CaptionPhotoRow, FavoritePhotoRow, MetadataStore, MissingDedupPhotoRow,
    };
    use w2g_gphotos::proto::{ProtoReader, ProtoWriter, WireKind};
    use w2g_gphotos::rpc::client::{Client, UploadItem};
    use w2g_gphotos::rpc::protocol::{
        CommitItem, LibraryPage, MediaItem, ScottyTicket, UploadQuality,
    };
    use w2g_gphotos::rpc::transport::{ApiEndpoints, HttpResponse, RpcApi};

    use crate::support::{MockRpcBackend, MockTransport, complete_auth_data};

    #[test]
    fn set_item_caption_sends_proto_and_propagates_auth_expiry() {
        let seen_bodies: Arc<Mutex<Vec<Vec<u8>>>> = Arc::new(Mutex::new(Vec::new()));
        let seen_clone = Arc::clone(&seen_bodies);
        let transport = MockTransport::with_handler(move |_m, url, body| {
            seen_clone.lock().unwrap().push(body.to_vec());
            Ok(HttpResponse {
                status: 200,
                url: url.to_owned(),
                headers: Vec::new(),
                body: Vec::new(),
            })
        });
        let api = RpcApi::with_transport(
            &complete_auth_data(),
            "",
            "en_US",
            10,
            transport,
            ApiEndpoints::default(),
        );
        api.prime_bearer_token("tok", 9_999_999_999);
        let client = Client::with_backend("androidId=123", Arc::new(api));
        client.set_caption("DK0", "Bài viết 1 🌸").unwrap();
        let bodies = seen_bodies.lock().unwrap();
        assert_eq!(bodies.len(), 1);
        assert!(bodies[0].windows(3).any(|w| w == b"DK0"));

        // 401/403 BadAuthentication raises GoogleAuthExpired
        let auth_transport = MockTransport::with_handler(move |_m, url, _b| {
            Ok(HttpResponse {
                status: 403,
                url: url.to_owned(),
                headers: Vec::new(),
                body: b"Error=BadAuthentication".to_vec(),
            })
        });
        let api2 = RpcApi::with_transport(
            &complete_auth_data(),
            "",
            "en_US",
            10,
            auth_transport,
            ApiEndpoints::default(),
        );
        api2.prime_bearer_token("tok", 9_999_999_999);
        let client2 = Client::with_backend("androidId=123", Arc::new(api2));
        let err = client2.set_caption("DK0", "text").unwrap_err();
        assert!(is_auth_failure(&err));
        assert_eq!(google_auth_status(&err), Some(403));
    }

    #[derive(Default)]
    struct MemoryMetadataStore {
        applied: Mutex<Vec<(String, String)>>,
        failed: Mutex<Vec<(String, String)>>,
        favorited: Mutex<Vec<(String, String, bool)>>,
        dedup_updated: Mutex<Vec<(String, String, String)>>,
        needing_caption: Mutex<Vec<CaptionPhotoRow>>,
        missing_dedup: Mutex<Vec<MissingDedupPhotoRow>>,
        favorite_candidates: Mutex<Vec<FavoritePhotoRow>>,
        retired: Mutex<HashSet<(String, String)>>,
    }

    impl MetadataStore for MemoryMetadataStore {
        fn mark_captions_applied(&self, items: &[(String, String)]) -> Result<(), RpcError> {
            self.applied.lock().unwrap().extend(items.iter().cloned());
            Ok(())
        }

        fn mark_captions_failed(&self, items: &[(String, String)]) -> Result<(), RpcError> {
            self.failed.lock().unwrap().extend(items.iter().cloned());
            Ok(())
        }

        fn get_photos_needing_caption(
            &self,
            _limit: usize,
        ) -> Result<Vec<CaptionPhotoRow>, RpcError> {
            Ok(self.needing_caption.lock().unwrap().clone())
        }

        fn get_photos_missing_dedup_key(
            &self,
            _limit: usize,
        ) -> Result<Vec<MissingDedupPhotoRow>, RpcError> {
            Ok(self.missing_dedup.lock().unwrap().clone())
        }

        fn set_photos_dedup_keys(
            &self,
            items: &[(String, String, String)],
        ) -> Result<(), RpcError> {
            self.dedup_updated
                .lock()
                .unwrap()
                .extend(items.iter().cloned());
            Ok(())
        }

        fn set_photo_favorite(
            &self,
            uid: &str,
            pid: &str,
            is_favorite: bool,
        ) -> Result<(), RpcError> {
            self.favorited
                .lock()
                .unwrap()
                .push((uid.to_owned(), pid.to_owned(), is_favorite));
            Ok(())
        }

        fn set_photos_favorite(
            &self,
            items: &[(String, String)],
            is_favorite: bool,
        ) -> Result<(), RpcError> {
            let mut guard = self.favorited.lock().unwrap();
            for (u, p) in items {
                guard.push((u.clone(), p.clone(), is_favorite));
            }
            Ok(())
        }

        fn get_favorite_candidates(
            &self,
            _min_score: f64,
            _limit: Option<usize>,
            _album_min_scores: Option<&HashMap<String, f64>>,
        ) -> Result<Vec<FavoritePhotoRow>, RpcError> {
            Ok(self.favorite_candidates.lock().unwrap().clone())
        }

        fn filter_favoritable_photos(
            &self,
            items: &[(String, String)],
        ) -> Result<HashSet<(String, String)>, RpcError> {
            let retired = self.retired.lock().unwrap();
            Ok(items
                .iter()
                .filter(|pair| !retired.contains(*pair))
                .cloned()
                .collect())
        }
    }

    fn assert_caption_auth_expiry_handling() {
        let auth_backend = MockRpcBackend::new();
        auth_backend.set_caption_by_key.lock().unwrap().insert(
            "DK_A1".to_owned(),
            Err(RpcError::GoogleAuthExpired {
                message: "Unauthorized".to_owned(),
                status_code: Some(401),
            }),
        );
        let auth_client = Client::with_backend("androidId=123", auth_backend);
        let auth_db = MemoryMetadataStore::default();
        let auth_entries = vec![
            PreparedCaption {
                uid: "u1".to_owned(),
                pid: "pa0".to_owned(),
                dedup_key: "DK_A0".to_owned(),
                caption: "Ok".to_owned(),
            },
            PreparedCaption {
                uid: "u1".to_owned(),
                pid: "pa1".to_owned(),
                dedup_key: "DK_A1".to_owned(),
                caption: "Fail".to_owned(),
            },
        ];
        let auth_err =
            apply_prepared_captions(&auth_client, &auth_db, &auth_entries, 1, None, 0, None)
                .unwrap_err();
        assert!(matches!(auth_err, RpcError::GoogleAuthExpired { .. }));
        assert_eq!(
            *auth_db.applied.lock().unwrap(),
            vec![("u1".to_owned(), "pa0".to_owned())]
        );
    }

    fn assert_empty_caption_backfill_and_favorites(
        client: &Client,
        backend: &MockRpcBackend,
        db: &MemoryMetadataStore,
    ) {
        let empty_and_live = vec![
            PreparedCaption {
                uid: "u1".to_owned(),
                pid: "pid_empty".to_owned(),
                dedup_key: "DK_EMPTY".to_owned(),
                caption: String::new(),
            },
            PreparedCaption {
                uid: "u1".to_owned(),
                pid: "pid9".to_owned(),
                dedup_key: "DK9".to_owned(),
                caption: "Hi — https://weibo.com/u1/BID9".to_owned(),
            },
        ];
        assert_eq!(
            apply_prepared_captions(client, db, &empty_and_live, CAPTION_WORKERS, None, 0, None)
                .unwrap(),
            1
        );
        assert!(
            db.applied
                .lock()
                .unwrap()
                .contains(&("u1".to_owned(), "pid_empty".to_owned()))
        );

        backend.library_pages.lock().unwrap().push(Ok(LibraryPage {
            resume_token: String::new(),
            items: vec![MediaItem {
                photo_id: "wpid1".to_owned(),
                file_name: "u1-p1-i01.jpg".to_owned(),
                dedup_key: "DK_REC".to_owned(),
            }],
            albums: Vec::new(),
        }));

        db.missing_dedup.lock().unwrap().push(MissingDedupPhotoRow {
            uid: "u1".to_owned(),
            pid: "pid1".to_owned(),
            filename: "u1-p1-i01.jpg".to_owned(),
        });
        assert_eq!(backfill_dedup_keys(client, db, 0, 10).unwrap(), 1);
        assert_eq!(
            *db.dedup_updated.lock().unwrap(),
            vec![("u1".to_owned(), "pid1".to_owned(), "DK_REC".to_owned())]
        );

        db.favorite_candidates
            .lock()
            .unwrap()
            .push(FavoritePhotoRow {
                uid: "u1".to_owned(),
                pid: "p_f".to_owned(),
                dedup_key: "DK_F".to_owned(),
                ..FavoritePhotoRow::default()
            });
        assert_eq!(
            apply_favorites(client, db, 75.0, None, None, None).unwrap(),
            1
        );
    }

    #[test]
    fn metadata_captions_favorites_and_parallel_pool() {
        let backend = MockRpcBackend::new();
        backend.set_caption_by_key.lock().unwrap().insert(
            "DK1".to_owned(),
            Err(RpcError::HttpStatus {
                status: 400,
                url: String::new(),
                body: String::new(),
                retry_after: None,
            }),
        );

        let client = Client::with_backend("androidId=123", backend.as_backend());
        let db = MemoryMetadataStore::default();
        let entries: Vec<PreparedCaption> = (0..3)
            .map(|i| PreparedCaption {
                uid: "u1".to_owned(),
                pid: format!("pid{i}"),
                dedup_key: format!("DK{i}"),
                caption: format!("Hello — https://weibo.com/u1/B{i}"),
            })
            .collect();

        let applied =
            apply_prepared_captions(&client, &db, &entries, CAPTION_WORKERS, None, 0, None)
                .unwrap();
        assert_eq!(applied, 2);
        assert_eq!(db.applied.lock().unwrap().len(), 2);
        assert_eq!(
            *db.failed.lock().unwrap(),
            vec![("u1".to_owned(), "pid1".to_owned())]
        );

        assert_caption_auth_expiry_handling();

        let cap_calls_before = backend.set_caption_calls.lock().unwrap().len();
        let meta_entries = vec![
            MetadataEntry {
                pid: "pid1".to_owned(),
                post_id: "p1".to_owned(),
                dedup_key: "DK1".to_owned(),
                photo_score: 95.0,
                caption_applied: true,
            },
            MetadataEntry {
                pid: "pid2".to_owned(),
                post_id: "p1".to_owned(),
                dedup_key: "DK2".to_owned(),
                photo_score: 92.0,
                caption_applied: true,
            },
        ];
        let outcomes = apply_metadata_tasks(
            &client,
            &db,
            "u1",
            vec![MetadataTask::Favorite(meta_entries)],
            None,
            6,
        )
        .unwrap();
        let (caps, favs) = count_metadata_outcomes(&outcomes);
        assert_eq!((caps, favs), (0, 2));
        assert_eq!(
            backend.set_caption_calls.lock().unwrap().len(),
            cap_calls_before
        );
        assert_eq!(backend.set_favorites_calls.lock().unwrap().len(), 1);

        assert_empty_caption_backfill_and_favorites(&client, &backend, &db);

        assert_eq!(MAX_METADATA_WORKERS, 3);
        let doubled = run_parallel(&[1, 2, 3, 4], 10, |x| Ok(x * 2)).unwrap();
        assert_eq!(doubled, vec![2, 4, 6, 8]);
    }

    fn make_commit_item(
        ticket: ScottyTicket,
        file_name: &str,
        hash_byte: u8,
        caption: Option<&str>,
    ) -> CommitItem {
        CommitItem {
            ticket,
            file_name: file_name.to_owned(),
            sha1_hash: vec![hash_byte; 20],
            upload_timestamp: Some(100),
            caption: caption.map(str::to_owned),
        }
    }

    fn extract_commit_captions(buf: &[u8]) -> Vec<Option<String>> {
        let mut r = ProtoReader::new(buf);
        let mut out = Vec::new();
        while let Some((f, w)) = r.read_tag().unwrap() {
            if f == 1 {
                assert_eq!(w, WireKind::Bytes);
                let mut er = r.read_nested().unwrap();
                let mut cap = None;
                while let Some((ef, ew)) = er.read_tag().unwrap() {
                    if ef == 20 {
                        cap = Some(er.read_str().unwrap());
                    } else {
                        er.skip_field(ew).unwrap();
                    }
                }
                out.push(cap);
            } else {
                r.skip_field(w).unwrap();
            }
        }
        out
    }

    #[test]
    fn commit_upload_and_commit_uploads_encode_field_20_when_caption_present() {
        let seen_bodies: Arc<Mutex<Vec<Vec<u8>>>> = Arc::new(Mutex::new(Vec::new()));
        let seen_clone = Arc::clone(&seen_bodies);

        let mut sw = ProtoWriter::new();
        sw.write_message(1, |f1| {
            f1.write_message(3, |f3| f3.write_str(1, "mk_single"))
        })
        .unwrap();
        let single_resp_bytes = sw.into_bytes();

        let mut bw = ProtoWriter::new();
        for _ in 0..3 {
            bw.write_message(1, |f1| f1.write_message(3, |f3| f3.write_str(1, "mk_b0")))
                .unwrap();
        }
        let batch_resp_bytes = bw.into_bytes();

        let call_idx = Arc::new(AtomicUsize::new(0));
        let call_idx_clone = Arc::clone(&call_idx);
        let transport = MockTransport::with_handler(move |_m, url, body| {
            seen_clone.lock().unwrap().push(body.to_vec());
            let idx = call_idx_clone.fetch_add(1, Ordering::SeqCst);
            let resp_body = if idx < 3 {
                single_resp_bytes.clone()
            } else {
                batch_resp_bytes.clone()
            };
            Ok(HttpResponse {
                status: 200,
                url: url.to_owned(),
                headers: Vec::new(),
                body: resp_body,
            })
        });

        let api = RpcApi::with_transport(
            &complete_auth_data(),
            "",
            "en_US",
            10,
            transport,
            ApiEndpoints::default(),
        );
        api.prime_bearer_token("tok", 9_999_999_999);

        let ticket = ScottyTicket {
            status: 2,
            session_token: b"tok".to_vec(),
            ..ScottyTicket::default()
        };

        for (name, byte, cap) in [
            ("a.jpg", 1, Some("Hello 🌸")),
            ("b.jpg", 2, None),
            ("c.jpg", 3, Some("")),
        ] {
            api.commit_upload(
                &make_commit_item(ticket.clone(), name, byte, cap),
                UploadQuality::Original,
                None,
                None,
            )
            .unwrap();
        }

        api.commit_uploads(
            &[
                make_commit_item(ticket.clone(), "b0.jpg", 4, Some("Batch desc")),
                make_commit_item(ticket.clone(), "b1.jpg", 5, None),
                make_commit_item(ticket, "b2.jpg", 6, Some("")),
            ],
            UploadQuality::Original,
            None,
            None,
        )
        .unwrap();

        let bodies = seen_bodies.lock().unwrap();
        assert_eq!(bodies.len(), 4);
        assert_eq!(
            extract_commit_captions(&bodies[0]),
            vec![Some("Hello 🌸".to_owned())]
        );
        assert_eq!(extract_commit_captions(&bodies[1]), vec![None]);
        assert_eq!(extract_commit_captions(&bodies[2]), vec![None]);
        assert_eq!(
            extract_commit_captions(&bodies[3]),
            vec![Some("Batch desc".to_owned()), None, None]
        );
    }

    #[test]
    fn client_forwards_upload_item_caption_into_commit_items() {
        let backend = MockRpcBackend::new();
        let client = Client::with_backend("androidId=123", backend.as_backend());
        let items = vec![
            UploadItem::new(
                "cap.jpg",
                b"bytes-1".to_vec(),
                Some(100),
                None,
                Some("Native Stage 2 caption".to_owned()),
            ),
            UploadItem::new("nocap.jpg", b"bytes-2".to_vec(), Some(101), None, None),
        ];
        let staged = client.stage_upload(&items, 1, true, None).unwrap();
        let _ = client.commit_staged(&staged, 1).unwrap();
        assert_eq!(
            *backend.committed_captions.lock().unwrap(),
            vec![
                (
                    "cap.jpg".to_owned(),
                    Some("Native Stage 2 caption".to_owned())
                ),
                ("nocap.jpg".to_owned(), None),
            ]
        );
    }

    struct RetireOn400Store {
        inner: MemoryMetadataStore,
        retire_on_second_call: (String, String),
        filter_calls: AtomicUsize,
    }

    impl MetadataStore for RetireOn400Store {
        fn mark_captions_applied(&self, items: &[(String, String)]) -> Result<(), RpcError> {
            self.inner.mark_captions_applied(items)
        }
        fn mark_captions_failed(&self, items: &[(String, String)]) -> Result<(), RpcError> {
            self.inner.mark_captions_failed(items)
        }
        fn get_photos_needing_caption(
            &self,
            limit: usize,
        ) -> Result<Vec<CaptionPhotoRow>, RpcError> {
            self.inner.get_photos_needing_caption(limit)
        }
        fn get_photos_missing_dedup_key(
            &self,
            limit: usize,
        ) -> Result<Vec<MissingDedupPhotoRow>, RpcError> {
            self.inner.get_photos_missing_dedup_key(limit)
        }
        fn set_photos_dedup_keys(
            &self,
            items: &[(String, String, String)],
        ) -> Result<(), RpcError> {
            self.inner.set_photos_dedup_keys(items)
        }
        fn set_photo_favorite(
            &self,
            uid: &str,
            pid: &str,
            is_favorite: bool,
        ) -> Result<(), RpcError> {
            self.inner.set_photo_favorite(uid, pid, is_favorite)
        }
        fn set_photos_favorite(
            &self,
            items: &[(String, String)],
            is_favorite: bool,
        ) -> Result<(), RpcError> {
            self.inner.set_photos_favorite(items, is_favorite)
        }
        fn get_favorite_candidates(
            &self,
            min_score: f64,
            limit: Option<usize>,
            album_min_scores: Option<&HashMap<String, f64>>,
        ) -> Result<Vec<FavoritePhotoRow>, RpcError> {
            self.inner
                .get_favorite_candidates(min_score, limit, album_min_scores)
        }
        fn filter_favoritable_photos(
            &self,
            items: &[(String, String)],
        ) -> Result<HashSet<(String, String)>, RpcError> {
            let call = self.filter_calls.fetch_add(1, Ordering::SeqCst);
            if call >= 1 {
                self.inner
                    .retired
                    .lock()
                    .unwrap()
                    .insert(self.retire_on_second_call.clone());
            }
            self.inner.filter_favoritable_photos(items)
        }
    }

    #[test]
    fn favorite_photos_skips_retired_items_and_retries_clean_batch_on_inflight_400() {
        let backend = MockRpcBackend::new();
        let client = Client::with_backend("androidId=123", backend.as_backend());
        let db = MemoryMetadataStore::default();
        db.retired
            .lock()
            .unwrap()
            .insert(("u1".to_owned(), "p_trashed".to_owned()));

        let items = vec![
            ("u1".to_owned(), "p1".to_owned(), "DK1".to_owned()),
            (
                "u1".to_owned(),
                "p_trashed".to_owned(),
                "DK_TRASH".to_owned(),
            ),
            ("u1".to_owned(), "p2".to_owned(), "DK2".to_owned()),
        ];
        assert_eq!(favorite_photos(&client, &db, &items, None).unwrap(), 2);
        assert_eq!(
            *backend.set_favorites_calls.lock().unwrap(),
            vec![(vec!["DK1".to_owned(), "DK2".to_owned()], true)]
        );
        assert!(backend.set_favorite_calls.lock().unwrap().is_empty());

        // When every item in a batch is already retired, no RPC is sent at all.
        let all_retired = vec![(
            "u1".to_owned(),
            "p_trashed".to_owned(),
            "DK_TRASH".to_owned(),
        )];
        assert_eq!(
            favorite_photos(&client, &db, &all_retired, None).unwrap(),
            0
        );
        assert_eq!(backend.set_favorites_calls.lock().unwrap().len(), 1);
        assert!(backend.set_favorite_calls.lock().unwrap().is_empty());

        // Simulate an in-flight race: the first batched set_favorites call returns HTTP 400
        // because one item is retired concurrently; favorite_photos re-filters and retries the
        // clean subset as a single batch instead of falling back to per-item calls.
        let race_backend = MockRpcBackend::new();
        race_backend
            .set_favorites_results
            .lock()
            .unwrap()
            .push(Err(RpcError::HttpStatus {
                status: 400,
                url: "https://photosdata-pa.googleapis.com/fav".to_owned(),
                body: String::new(),
                retry_after: None,
            }));
        race_backend
            .set_favorites_results
            .lock()
            .unwrap()
            .push(Ok(()));
        let race_client = Client::with_backend("androidId=123", race_backend.as_backend());
        let race_store = RetireOn400Store {
            inner: MemoryMetadataStore::default(),
            retire_on_second_call: ("u1".to_owned(), "p_mid".to_owned()),
            filter_calls: AtomicUsize::new(0),
        };
        let race_items = vec![
            ("u1".to_owned(), "p_a".to_owned(), "DKA".to_owned()),
            ("u1".to_owned(), "p_mid".to_owned(), "DKM".to_owned()),
            ("u1".to_owned(), "p_b".to_owned(), "DKB".to_owned()),
        ];
        assert_eq!(
            favorite_photos(&race_client, &race_store, &race_items, None).unwrap(),
            2
        );
        assert_eq!(
            *race_backend.set_favorites_calls.lock().unwrap(),
            vec![
                (
                    vec!["DKA".to_owned(), "DKM".to_owned(), "DKB".to_owned()],
                    true
                ),
                (vec!["DKA".to_owned(), "DKB".to_owned()], true),
            ]
        );
        assert!(race_backend.set_favorite_calls.lock().unwrap().is_empty());
        assert_eq!(
            *race_store.inner.favorited.lock().unwrap(),
            vec![
                ("u1".to_owned(), "p_a".to_owned(), true),
                ("u1".to_owned(), "p_b".to_owned(), true),
            ]
        );
    }

    #[test]
    fn favorite_batch_500_aborts_chunk_without_per_item_fallback() {
        let backend = MockRpcBackend::new();
        let server_error = || {
            Err(RpcError::HttpStatus {
                status: 500,
                url: "https://photosdata-pa.googleapis.com/fav".to_owned(),
                body: String::new(),
                retry_after: None,
            })
        };
        backend
            .set_favorites_results
            .lock()
            .unwrap()
            .resize_with(RETRY_MUTATION.attempts, server_error);
        let client =
            Client::with_backend("androidId=123", backend.as_backend()).with_retry_sleeps(false);
        let db = MemoryMetadataStore::default();
        let items = vec![
            ("u1".to_owned(), "p1".to_owned(), "DK1".to_owned()),
            ("u1".to_owned(), "p2".to_owned(), "DK2".to_owned()),
            ("u1".to_owned(), "p3".to_owned(), "DK3".to_owned()),
        ];
        assert_eq!(favorite_photos(&client, &db, &items, None).unwrap(), 0);
        assert!(backend.set_favorite_calls.lock().unwrap().is_empty());
        let keys = vec!["DK1".to_owned(), "DK2".to_owned(), "DK3".to_owned()];
        assert_eq!(
            *backend.set_favorites_calls.lock().unwrap(),
            vec![(keys, true); RETRY_MUTATION.attempts]
        );
        assert!(db.favorited.lock().unwrap().is_empty());

        // A later single-photo request can still retry and persist its own success.
        backend
            .set_favorite_results
            .lock()
            .unwrap()
            .push(server_error());
        assert_eq!(favorite_photos(&client, &db, &items[..1], None).unwrap(), 1);
        assert_eq!(
            *backend.set_favorite_calls.lock().unwrap(),
            vec![("DK1".to_owned(), true); 2]
        );
        assert_eq!(
            *db.favorited.lock().unwrap(),
            vec![("u1".to_owned(), "p1".to_owned(), true)]
        );
    }

    #[test]
    fn favorite_photos_dedups_rpc_keys_while_persisting_all_rows_and_skips_single_400_retired() {
        // Two distinct (uid, pid) rows sharing one dedup_key: send dedup_key once, persist both.
        let backend = MockRpcBackend::new();
        let client = Client::with_backend("androidId=123", backend.as_backend());
        let db = MemoryMetadataStore::default();
        let shared_items = vec![
            ("u1".to_owned(), "p1".to_owned(), "DK_SHARED".to_owned()),
            ("u2".to_owned(), "p2".to_owned(), "DK_SHARED".to_owned()),
        ];
        assert_eq!(
            favorite_photos(&client, &db, &shared_items, None).unwrap(),
            2
        );
        assert_eq!(
            *backend.set_favorites_calls.lock().unwrap(),
            vec![(vec!["DK_SHARED".to_owned()], true)]
        );
        assert_eq!(
            *db.favorited.lock().unwrap(),
            vec![
                ("u1".to_owned(), "p1".to_owned(), true),
                ("u2".to_owned(), "p2".to_owned(), true),
            ]
        );

        // Single-item in-flight HTTP 400 where the photo retires concurrently: returns 0 cleanly.
        let single_backend = MockRpcBackend::new();
        single_backend
            .set_favorite_results
            .lock()
            .unwrap()
            .push(Err(RpcError::HttpStatus {
                status: 400,
                url: "https://photosdata-pa.googleapis.com/fav".to_owned(),
                body: String::new(),
                retry_after: None,
            }));
        let single_client = Client::with_backend("androidId=123", single_backend.as_backend());
        let single_store = RetireOn400Store {
            inner: MemoryMetadataStore::default(),
            retire_on_second_call: ("u1".to_owned(), "p_solo".to_owned()),
            filter_calls: AtomicUsize::new(0),
        };
        let solo = vec![("u1".to_owned(), "p_solo".to_owned(), "DK_SOLO".to_owned())];
        assert_eq!(
            favorite_photos(&single_client, &single_store, &solo, None).unwrap(),
            0
        );
        assert!(single_store.inner.favorited.lock().unwrap().is_empty());
        assert_eq!(single_store.filter_calls.load(Ordering::SeqCst), 2);
    }
}
