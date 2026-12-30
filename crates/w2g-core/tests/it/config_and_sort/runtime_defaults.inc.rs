#[test]
fn test_feed_discovery_config_defaults_validation_and_scoped_flag() {
    let dir = TempDir::new().unwrap();

    // Omitting [discovery] feed keys keeps default values.
    let minimal = load_with_overrides(dir.path(), "[discovery]\nwall_page_delay = 2.0\n").unwrap();
    assert!(minimal.discovery.feed_discovery);
    assert_eq!(minimal.discovery.feed_group_id, "");
    assert_eq!(minimal.max_wall_pages, 0);
    assert!(minimal.scoped); // load_with_overrides sets --uids

    // Unscoped album load sets scoped = false and trims feed_group_id.
    let album_entry = AlbumEntry {
        name: "Alb".to_owned(),
        han: None,
        uids: vec!["12345".to_owned()],
        overrides: AlbumOverrides::default(),
    };
    let unscoped = load_with_configured_albums(
        dir.path(),
        "[discovery]\nfeed_discovery = false\nfeed_group_id = \" 110001000000001 \"\n",
        std::slice::from_ref(&album_entry),
    )
    .unwrap();
    assert!(!unscoped.scoped);
    assert!(!unscoped.discovery.feed_discovery);
    assert_eq!(unscoped.discovery.feed_group_id, "110001000000001");

    // --album sets scoped = true and --wall-pages populates Settings.max_wall_pages.
    let cfg_path = write_cfg(dir.path(), "scoped.toml", "");
    let scoped_album = load_settings_with_albums(
        &LoadSettingsArgs {
            config: cfg_path,
            db: dir.path().join("state.sqlite3"),
            album: Some("Alb".to_owned()),
            wall_pages: Some(3),
            ..Default::default()
        },
        dir.path(),
        &[album_entry],
    )
    .unwrap();
    assert!(scoped_album.scoped);
    assert_eq!(scoped_album.max_wall_pages, 3);

    // Validation rejects invalid feed_group_id.
    for bad_gid in ["abc", "0", "99999999999999999999999"] {
        let err_gid = load_with_overrides(
            dir.path(),
            &format!("[discovery]\nfeed_group_id = \"{bad_gid}\"\n"),
        )
        .unwrap_err();
        assert!(
            err_gid.contains("feed_group_id"),
            "gid={bad_gid} err={err_gid}"
        );
    }
}

#[test]
fn live_watch_default_is_hourly_and_explicit_intervals_win() {
    use w2g_core::config::parse_config_doc_str;

    let omitted = parse_config_doc_str("[desktop]\nlive_watch_enabled = true\n").unwrap();
    assert_eq!(omitted.desktop.live_watch_interval_minutes, 60);
    for interval in [10, 60, 35] {
        let config = format!("[desktop]\nlive_watch_interval_minutes = {interval}\n");
        let explicit = parse_config_doc_str(&config).unwrap();
        assert_eq!(explicit.desktop.live_watch_interval_minutes, interval);
    }
}

#[test]
fn test_desktop_live_watch_config_roundtrip_and_bounds() {
    use w2g_core::config::{load_config_doc, parse_config_doc_str, save_config_doc};
    use w2g_core::config_profiles::{
        DEFAULT_WATCH_INTERVAL_MINUTES, MAX_WATCH_INTERVAL_MINUTES, MIN_WATCH_INTERVAL_MINUTES,
        validate_config_doc, validate_watch_interval_minutes,
    };

    let dir = TempDir::new().unwrap();
    let cfg_path = dir.path().join("config.toml");

    let defaults = parse_config_doc_str("").unwrap();
    assert!(!defaults.desktop.live_watch_enabled);
    assert_eq!(
        defaults.desktop.live_watch_interval_minutes,
        DEFAULT_WATCH_INTERVAL_MINUTES
    );

    let mut custom = defaults;
    custom.desktop.live_watch_enabled = true;
    custom.desktop.live_watch_interval_minutes = MIN_WATCH_INTERVAL_MINUTES;
    save_config_doc(&cfg_path, &custom).unwrap();
    let reloaded = load_config_doc(&cfg_path).unwrap();
    assert!(reloaded.desktop.live_watch_enabled);
    assert_eq!(
        reloaded.desktop.live_watch_interval_minutes,
        MIN_WATCH_INTERVAL_MINUTES
    );

    assert_eq!(
        validate_watch_interval_minutes(MAX_WATCH_INTERVAL_MINUTES).unwrap(),
        MAX_WATCH_INTERVAL_MINUTES
    );

    for bad_mins in [0, 1, MAX_WATCH_INTERVAL_MINUTES + 1] {
        assert!(validate_watch_interval_minutes(bad_mins).is_err());
        let doc = parse_config_doc_str(&format!(
            "[desktop]\nlive_watch_enabled = true\nlive_watch_interval_minutes = {bad_mins}\n"
        ))
        .unwrap();
        let err = validate_config_doc(&doc).unwrap_err().to_string();
        assert!(
            err.contains("live_watch_interval_minutes"),
            "bad_mins={bad_mins} err={err}"
        );
    }
}

#[test]
fn test_runtime_cpu_threads_default_and_roundtrip() {
    let dir = TempDir::new().unwrap();
    let cfg_path = dir.path().join("config.toml");

    // Missing `cpu_threads` defaults to 0 (auto) and preserves `0` through load_settings_with_albums.
    let omitted = load_with_overrides(dir.path(), "[runtime]\ndownload_ceiling = 6\n").unwrap();
    assert_eq!(omitted.runtime.cpu_threads, 0);

    // Explicit `cpu_threads` parses and round-trips through save_config_doc / load_config_doc.
    let mut doc = parse_config_doc_str("[runtime]\ncpu_threads = 3\n").unwrap();
    assert_eq!(doc.runtime.cpu_threads, 3);
    save_config_doc(&cfg_path, &doc).unwrap();
    let reloaded = load_config_doc(&cfg_path).unwrap();
    assert_eq!(reloaded.runtime.cpu_threads, 3);

    let explicit = load_with_overrides(dir.path(), "[runtime]\ncpu_threads = 3\n").unwrap();
    assert_eq!(explicit.runtime.cpu_threads, 3);

    doc.runtime.cpu_threads = 0;
    save_config_doc(&cfg_path, &doc).unwrap();
    assert_eq!(load_config_doc(&cfg_path).unwrap().runtime.cpu_threads, 0);
}

#[test]
fn inference_device_round_trips_for_cli_and_studio_without_hardware() {
    use w2g_core::config_profiles::InferenceDevice;
    let dir = TempDir::new().unwrap();
    let omitted = load_with_overrides(dir.path(), "[runtime]\ncpu_threads = 3").unwrap();
    assert_eq!(omitted.runtime.inference_device, InferenceDevice::Auto);
    for (value, expected) in [
        ("auto", InferenceDevice::Auto),
        ("cpu", InferenceDevice::Cpu),
        (
            "gpu:fixture-1",
            InferenceDevice::Gpu("fixture-1".to_owned()),
        ),
    ] {
        let input = format!("[runtime]\ninference_device = '{value}'");
        assert_eq!(
            load_with_overrides(dir.path(), &input)
                .unwrap()
                .runtime
                .inference_device,
            expected
        );
        let doc = parse_config_doc_str(&input).unwrap();
        assert_eq!(
            parse_config_doc_str(&render_config_toml(&doc).unwrap()).unwrap(),
            doc
        );
    }
    for invalid in ["cuda", "gpu:", "gpu:has space"] {
        assert!(
            parse_config_doc_str(&format!("[runtime]\ninference_device = '{invalid}'")).is_err()
        );
    }
}

#[test]
fn test_runtime_auto_ceilings_and_ready_pool_mb() {
    use w2g_core::constants::{
        DEFAULT_AUTO_DOWNLOAD_CEILING, DEFAULT_AUTO_UPLOAD_CEILING, DEFAULT_READY_POOL_MB,
        MAX_READY_POOL_MB,
    };

    let dir = TempDir::new().unwrap();
    let cfg_path = dir.path().join("config.toml");

    // Defaults preserve 0 (auto ceiling) for download/upload and 1024 MiB for ready_pool_mb.
    let defaults = load_with_overrides(dir.path(), "").unwrap();
    assert_eq!(defaults.runtime.download_ceiling, 0);
    assert_eq!(defaults.runtime.upload_ceiling, 0);
    assert_eq!(
        defaults.runtime.resolved_download_ceiling(),
        DEFAULT_AUTO_DOWNLOAD_CEILING
    );
    assert_eq!(
        defaults.runtime.resolved_upload_ceiling(),
        DEFAULT_AUTO_UPLOAD_CEILING
    );
    assert_eq!(defaults.runtime.ready_pool_mb, DEFAULT_READY_POOL_MB);
    assert_eq!(
        defaults.runtime.resolved_ready_pool_bytes(),
        DEFAULT_READY_POOL_MB * 1024 * 1024
    );

    // Explicit > 0 values act as ceilings and round-trip cleanly.
    let explicit = load_with_overrides(
        dir.path(),
        "[runtime]\ndownload_ceiling = 12\nupload_ceiling = 6\nready_pool_mb = 2048\n",
    )
    .unwrap();
    assert_eq!(explicit.runtime.download_ceiling, 12);
    assert_eq!(explicit.runtime.upload_ceiling, 6);
    assert_eq!(explicit.runtime.resolved_download_ceiling(), 12);
    assert_eq!(explicit.runtime.resolved_upload_ceiling(), 6);
    assert_eq!(explicit.runtime.ready_pool_mb, 2048);
    assert_eq!(
        explicit.runtime.resolved_ready_pool_bytes(),
        2048 * 1024 * 1024
    );

    // ready_pool_mb = 0 resolves to the shipped default; values above MAX_READY_POOL_MB fail validation.
    let zero_pool = load_with_overrides(dir.path(), "[runtime]\nready_pool_mb = 0\n").unwrap();
    assert_eq!(zero_pool.runtime.ready_pool_mb, 0);
    assert_eq!(
        zero_pool.runtime.resolved_ready_pool_bytes(),
        DEFAULT_READY_POOL_MB * 1024 * 1024
    );

    let mut bad_doc = parse_config_doc_str("[runtime]\nready_pool_mb = 1024\n").unwrap();
    bad_doc.runtime.ready_pool_mb = MAX_READY_POOL_MB + 1;
    assert!(w2g_core::config_profiles::validate_config_doc(&bad_doc).is_err());

    bad_doc.runtime.ready_pool_mb = 4096;
    save_config_doc(&cfg_path, &bad_doc).unwrap();
    assert_eq!(
        load_config_doc(&cfg_path).unwrap().runtime.ready_pool_mb,
        4096
    );

    // Thread counts are capped too (typo guard against spawning thousands).
    for field in ["download_ceiling", "upload_ceiling"] {
        let mut bad = parse_config_doc_str("[runtime]\nready_pool_mb = 1024\n").unwrap();
        match field {
            "download_ceiling" => bad.runtime.download_ceiling = 100_000,
            _ => bad.runtime.upload_ceiling = 100_000,
        }
        assert!(
            w2g_core::config_profiles::validate_config_doc(&bad).is_err(),
            "{field}"
        );
    }
    let mut bad_cpu = parse_config_doc_str("[runtime]\nready_pool_mb = 1024\n").unwrap();
    bad_cpu.runtime.cpu_threads = 100_000;
    assert!(w2g_core::config_profiles::validate_config_doc(&bad_cpu).is_err());
}
