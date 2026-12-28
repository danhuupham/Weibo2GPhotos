fn seed_prune_bindings(dir: &Path) -> std::path::PathBuf {
    let (_settings, db) =
        temp_settings_and_db(dir, vec![("Album Mẫu".to_owned(), vec!["u1".to_owned()])]);
    db.albums
        .upsert_album_entry(
            None,
            w2g_core::config_profiles::AlbumEntry::new("Album Mẫu", vec!["u1".to_owned()]),
        )
        .unwrap();
    db.albums.set_album_id("Album Mẫu", "cur-primary").unwrap();
    db.albums
        .upsert_album_shard("Album Mẫu", 2020, 2022, "cur-shard", true)
        .unwrap();
    // A real album whose name is also a shard title of "Album Mẫu".
    db.albums
        .upsert_album_entry(
            None,
            w2g_core::config_profiles::AlbumEntry::new(
                "Album Mẫu 2020\u{2013}2022",
                vec!["u2".to_owned()],
            ),
        )
        .unwrap();
    db.albums
        .set_album_id("Album Mẫu 2020\u{2013}2022", "real-2020")
        .unwrap();
    // A configured album without any recorded Google Photos id: it cannot be judged.
    db.albums
        .upsert_album_entry(
            None,
            w2g_core::config_profiles::AlbumEntry::new("Không ID", vec!["u3".to_owned()]),
        )
        .unwrap();
    db.albums
        .set_album_id("Archived", "retained-primary")
        .unwrap();
    db.db_path.clone()
}

#[test]
fn prune_shells_keeps_recorded_ids_and_removes_stale_titles() {
    use w2g_gphotos::rpc::protocol::AlbumItem;
    use w2g_sync::maint::prune_shells::prune_album_shells_with_client;

    let dir = TempDir::new().unwrap();
    let db_path = seed_prune_bindings(dir.path());
    let backend = Arc::new(split_repair::SplitMockBackend::new());
    *backend.library_albums.lock().unwrap() = [
        ("cur-primary", "Album Mẫu"),
        ("old-primary", "Album Mẫu"),
        ("retained-primary", "Album Mẫu"),
        // Duplicate pagination entry of the same remote album.
        ("old-primary", "Album Mẫu"),
        ("cur-shard", "Album Mẫu 2020\u{2013}2022"),
        ("old-shard", "Album Mẫu 2020\u{2013}2022"),
        ("real-2020", "Album Mẫu 2020\u{2013}2022"),
        ("old-layout", "Album Mẫu 2024\u{2013}2025"),
        ("anon-a", "Không ID"),
        ("anon-b", "Không ID"),
        ("other", "Người Khác"),
    ]
    .into_iter()
    .map(|(album_id, title)| AlbumItem {
        album_id: album_id.to_owned(),
        title: title.to_owned(),
        cover_photo_id: None,
    })
    .collect();
    let dyn_backend: Arc<dyn RpcBackend> = Arc::<split_repair::SplitMockBackend>::clone(&backend);
    let gp = GPhotosClient::with_backend("auth=mock", dyn_backend).with_retry_sleeps(false);

    // Preview: nothing is deleted, and an id recorded anywhere is never stale.
    let dry = prune_album_shells_with_client(&db_path, &[], false, Some(&gp), "", None).unwrap();
    let mut stale_ids: Vec<&str> = dry.stale.iter().map(|s| s.album_id.as_str()).collect();
    stale_ids.sort_unstable();
    assert_eq!(stale_ids, vec!["old-layout", "old-primary", "old-shard"]);
    assert_eq!(dry.removed, Vec::new());
    assert!(backend.removed.lock().unwrap().is_empty());
    assert!(
        dry.stale
            .iter()
            .any(|s| s.album_id == "old-layout" && !s.recorded)
    );
    assert!(
        dry.stale
            .iter()
            .any(|s| s.album_id == "old-primary" && s.recorded)
    );

    // A filter must not hide the recorded id of an album outside it.
    let filtered = prune_album_shells_with_client(
        &db_path,
        &["Album Mẫu".to_owned()],
        false,
        Some(&gp),
        "",
        None,
    )
    .unwrap();
    assert!(filtered.stale.iter().all(|s| s.album_id != "real-2020"));

    // A stop before the pass removes nothing and reports every shell as unattempted.
    let stopped = StopEvent::new();
    stopped.set();
    let stopped_sum =
        prune_album_shells_with_client(&db_path, &[], true, Some(&gp), "", Some(&stopped)).unwrap();
    assert_eq!(stopped_sum.removed, Vec::new());
    assert_eq!(stopped_sum.failed.len(), 3);
    assert!(stopped_sum.has_failures());
    assert!(backend.removed.lock().unwrap().is_empty());

    // Apply: only the stale ids are removed; kept albums are never touched.
    let applied = prune_album_shells_with_client(&db_path, &[], true, Some(&gp), "", None).unwrap();
    assert_eq!(applied.removed.len(), 3);
    assert!(!applied.has_failures());
    let mut removed: Vec<String> = backend
        .removed
        .lock()
        .unwrap()
        .iter()
        .flatten()
        .cloned()
        .collect();
    removed.sort();
    assert_eq!(removed, vec!["old-layout", "old-primary", "old-shard"]);

    // Unknown and empty filters fail instead of silently pruning nothing or everything.
    for filters in [
        vec!["Missing".to_owned()],
        vec![String::new()],
        vec![",".to_owned()],
    ] {
        assert!(matches!(
            prune_album_shells_with_client(&db_path, &filters, false, Some(&gp), "", None),
            Err(w2g_sync::maint::MaintError::InvalidInput(_))
        ));
    }
}
