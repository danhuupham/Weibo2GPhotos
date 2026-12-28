#[test]
fn test_search_collections_and_excludes_normalization() {
    let dir = TempDir::new().unwrap();
    let token = "c2FtcGxlMDE=";
    let canonical = "https://photos.google.com/documents/c2FtcGxlMDE%3D";
    for form in [
        token,
        canonical,
        "/documents/c2FtcGxlMDE=",
        "https://photos.google.com/u/0/documents/c2FtcGxlMDE%3D?hl=en",
        "http://photos.google.com/documents/c2FtcGxlMDE=",
        "photos.google.com/documents/c2FtcGxlMDE=",
    ] {
        let cfg = format!("[search_trash]\ncollections = [\"{form}\"]\n");
        let s = load_with_overrides(dir.path(), &cfg).unwrap();
        assert_eq!(s.search_trash.collections, vec![canonical.to_owned()]);
    }

    let dedup = load_with_overrides(
        dir.path(),
        &format!("[search_trash]\ncollections = [\"{token}\", \"{canonical}\", \"{token}\"]\n"),
    )
    .unwrap();
    assert_eq!(dedup.search_trash.collections, vec![canonical.to_owned()]);

    // Base64url /documents/ tokens remain case-sensitive while plain names deduplicate case-insensitively.
    let case_tokens = load_with_overrides(
        dir.path(),
        "[search_trash]\ncollections = [\"https://photos.google.com/documents/C3ludGhldGlj\", \"https://photos.google.com/documents/c3ludGhldGlj\", \"Screenshots & recordings\", \"screenshots & recordings\", \"Ảnh tài liệu\", \"ảnh tài liệu\"]\n",
    )
    .unwrap();
    assert_eq!(
        case_tokens.search_trash.collections,
        vec![
            "https://photos.google.com/documents/C3ludGhldGlj",
            "https://photos.google.com/documents/c3ludGhldGlj",
            "Screenshots & recordings",
            "Ảnh tài liệu",
        ]
    );

    assert!(
        load_with_overrides(
            dir.path(),
            "[search_trash]\ncollections = [\"https://evil.com/documents/x\"]\n"
        )
        .is_err()
    );
    assert!(
        load_with_overrides(
            dir.path(),
            "[search_trash]\ncollections = [\"https://photos.google.com/album/abc\"]\n"
        )
        .is_err()
    );
    assert!(
        load_with_overrides(
            dir.path(),
            "[search_trash]\ncollections = [\"https://photos.google.com/documents\"]\n"
        )
        .is_err()
    );
    assert!(
        load_with_overrides(
            dir.path(),
            "[search_trash]\ncollections = [\"https://photos.google.com/screenshots\"]\n"
        )
        .is_err()
    );

    // A long plain single-word name (no padding, no `-`/`_`) is a collection
    // name, not a raw documents token.
    let plain_long = load_with_overrides(
        dir.path(),
        "[search_trash]\ncollections = [\"FamilyVacationPhotos2026\"]\n",
    )
    .unwrap();
    assert_eq!(
        plain_long.search_trash.collections,
        vec!["FamilyVacationPhotos2026".to_owned()]
    );
}

#[test]
fn test_search_keywords_and_album_scopes_normalization() {
    let dir = TempDir::new().unwrap();
    let ex = load_with_overrides(
        dir.path(),
        r#"[search_trash]
include_albums = [" Album ", "Album", "Second"]
exclude_albums = ["Other"]
[search_trash.keywords]
" kid " = { only = [" Album ", "Album", "Third"], except = ["Other", "Fourth", "Fourth", " "] }
mask = "all"
t-shirt = "all"
'"-literal"' = "all"
"#,
    )
    .unwrap();
    assert_eq!(
        ex.search_trash.keywords.keys().collect::<Vec<_>>(),
        ["kid", "mask", "t-shirt", "\"-literal\""]
    );
    assert_eq!(
        ex.search_trash.include_albums.as_deref().unwrap(),
        ["Album", "Second"]
    );
    assert_eq!(ex.search_trash.exclude_albums, ["Other"]);
    assert_eq!(
        ex.search_trash.keywords["kid"],
        KeywordScope::Filtered {
            only: Some(vec!["Album".to_owned(), "Third".to_owned()]),
            except: vec!["Other".to_owned(), "Fourth".to_owned()],
        }
    );
    assert_eq!(
        ex.search_trash.effective_keyword_albums("kid"),
        (
            Some(vec!["Album".to_owned()]),
            vec!["Other".to_owned(), "Fourth".to_owned()]
        )
    );
    assert_eq!(
        ex.search_trash.effective_keyword_albums("mask"),
        (
            Some(vec!["Album".to_owned(), "Second".to_owned()]),
            vec!["Other".to_owned()]
        )
    );
    assert_eq!(
        ex.search_trash.effective_collection_albums(),
        ex.search_trash.effective_keyword_albums("mask")
    );
}

#[test]
fn keyword_scope_rejects_ambiguous_or_invalid_rules() {
    let dir = TempDir::new().unwrap();
    for rule in [
        r#""-meme" = "all""#,
        r#""poster -white" = { only = ["Album"] }"#,
        r#"" " = "all""#,
        r#"poster = "any""#,
        "poster = {}",
        "poster = { all = {} }",
        "poster = [[], []]",
        r#"poster = { except = [" "] }"#,
        r#"poster = { only = ["Album"], excep = ["Other"] }"#,
        r#"poster = { only = "Album" }"#,
        "poster = \"all\"\n\" poster \" = { only = [] }",
        "poster = \"all\"\nposter = { only = [] }",
    ] {
        let text = format!("[search_trash.keywords]\n{rule}\n");
        assert!(
            load_with_overrides(dir.path(), &text).is_err(),
            "accepted {rule}"
        );
    }
    for old in [
        "allow_all_albums = true",
        "keywords = [\"poster\"]",
        "[search_trash.keyword_includes]",
        "[search_trash.keyword_excludes]",
    ] {
        assert!(parse_config_doc_str(&format!("[search_trash]\n{old}")).is_err());
    }
}

#[test]
fn test_album_profiles_bom_and_validation() {
    let dir = TempDir::new().unwrap();
    let bom_cfg = "\u{FEFF}# comment\n[runtime]\ndownload_ceiling = 6\n";
    let configured = vec![
        AlbumEntry::new("Plain", vec!["123".to_owned()]),
        AlbumEntry {
            name: "Solo".to_owned(),
            han: Some("单人".to_owned()),
            uids: vec!["77".to_owned()],
            overrides: AlbumOverrides {
                solo_only: Some(false),
                favorite_min_score: Some(80.5),
                ..Default::default()
            },
        },
    ];
    let s = load_with_configured_albums(dir.path(), bom_cfg, &configured).unwrap();
    assert_eq!(
        s.albums,
        vec![
            ("Plain".to_owned(), vec!["123".to_owned()]),
            ("Solo".to_owned(), vec!["77".to_owned()]),
        ]
    );
    assert!(s.settings_for_album(Some("Plain")).screening.solo_only);
    let view = s.settings_for_album(Some("Solo"));
    assert!(!view.screening.solo_only);
    assert_eq!(view.favorites.min_score, 80.5);

    let plain_only = load_settings_with_albums_and_store(
        &LoadSettingsArgs {
            config: dir.path().join("config.toml"),
            db: dir.path().join("state.sqlite3"),
            album: Some("Plain".to_owned()),
            ..Default::default()
        },
        dir.path(),
        &configured,
        &MemoryCredentialStore::new(),
    )
    .unwrap();
    assert!(
        plain_only
            .settings_for_album(Some("Solo"))
            .screening
            .solo_only
    );
    let (normalized, _) = validate_album_entry(&configured[1], &[]).unwrap();
    assert_eq!(normalized.han.as_deref(), Some("单人"));
}

#[test]
fn album_profile_validation_checks_ratios_confidence_and_ownership() {
    let dir = TempDir::new().unwrap();
    let default_ratios = vec!["3:4".to_owned()];
    assert!(
        validate_album_entry(
            &AlbumEntry {
                overrides: AlbumOverrides {
                    aspect_ratios: Some(Vec::new()),
                    ..Default::default()
                },
                ..AlbumEntry::new("Typo", vec!["12".to_owned()])
            },
            &default_ratios,
        )
        .is_err()
    );
    // Disabled aspect-ratio filter allows empty override list.
    assert!(
        validate_album_entry(
            &AlbumEntry {
                overrides: AlbumOverrides {
                    aspect_ratios: Some(Vec::new()),
                    ..Default::default()
                },
                ..AlbumEntry::new("Typo", vec!["12".to_owned()])
            },
            &[],
        )
        .is_ok()
    );

    for bad_val in [f64::NAN, f64::INFINITY, -0.01, 1.01] {
        assert!(
            validate_album_entry(
                &AlbumEntry {
                    overrides: AlbumOverrides {
                        face_confidence_threshold: Some(bad_val),
                        ..Default::default()
                    },
                    ..AlbumEntry::new("A", vec!["12".to_owned()])
                },
                &default_ratios,
            )
            .is_err(),
            "val={bad_val}"
        );
    }

    assert!(load_with_overrides(dir.path(), "[screening]\nsolo_only = \"false\"\n").is_err());

    assert!(
        load_with_configured_albums(
            dir.path(),
            "",
            &[
                AlbumEntry::new("A", vec!["12".to_owned()]),
                AlbumEntry::new("A", vec!["34".to_owned()]),
            ]
        )
        .is_err()
    );

    let dup_cross = load_with_configured_albums(
        dir.path(),
        "",
        &[
            AlbumEntry::new("A", vec!["12".to_owned()]),
            AlbumEntry::new("B", vec!["12".to_owned()]),
        ],
    )
    .unwrap_err();
    assert!(
        dup_cross.contains("Duplicate Weibo UID '12'"),
        "{dup_cross}"
    );

    let dup_same = load_with_configured_albums(
        dir.path(),
        "",
        &[AlbumEntry::new("A", vec!["12".to_owned(), "12".to_owned()])],
    )
    .unwrap_err();
    assert!(dup_same.contains("Duplicate Weibo UID '12'"), "{dup_same}");
}

#[test]
fn screening_receives_each_configured_aspect_ratio() {
    let dir = TempDir::new().unwrap();
    let settings = load_with_overrides(
        dir.path(),
        r#"[screening]
aspect_ratios = [" 3:2, 4:3 ", "", "1:1"]
"#,
    )
    .unwrap();
    assert_eq!(settings.screening.aspect_ratios, ["3:2", "4:3", "1:1"]);
}

#[test]
fn equal_same_and_cross_owner_phash_limits_are_valid() {
    let dir = TempDir::new().unwrap();
    let settings = load_with_overrides(
        dir.path(),
        "[phash]\nsame_uid_threshold = 4\ncross_uid_threshold = 4",
    )
    .unwrap();
    assert_eq!(settings.phash.same_uid_threshold, 4);
    assert_eq!(settings.phash.cross_uid_threshold, 4);
}

#[test]
fn test_phash_and_path_helpers() {
    let dir = TempDir::new().unwrap();
    assert!(
        load_with_overrides(
            dir.path(),
            "[phash]\nsame_uid_threshold = 6\ncross_uid_threshold = 2\n"
        )
        .is_err()
    );
    assert!(load_with_overrides(dir.path(), "[phash]\ncross_uid_threshold = 9\n").is_err());

    let ok = load_with_overrides(
        dir.path(),
        "[phash]\ncross_uid_threshold = 8\n[phash.same_uid_overrides]\n0 = [\" 12345 \"]\n8 = [\"67890\"]\n",
    )
    .unwrap();
    assert_eq!(ok.phash.same_uid_overrides.get("12345"), Some(&0));
    assert_eq!(ok.phash.same_uid_overrides.get("67890"), Some(&8));

    assert!(
        load_with_overrides(dir.path(), "[phash.same_uid_overrides]\n1 = [\"../bad\"]\n").is_err()
    );
    assert!(
        load_with_overrides(
            dir.path(),
            "[phash.same_uid_overrides]\n6 = [\"12345\", \"12345\"]\n"
        )
        .is_err()
    );
    assert!(
        load_with_overrides(
            dir.path(),
            "[phash]\ncross_uid_threshold = 2\n[phash.same_uid_overrides]\n6 = [\"12345\"]\n"
        )
        .is_err()
    );
    let trimmed_key = load_with_overrides(
        dir.path(),
        "[phash.same_uid_overrides]\n\" 6 \" = [\"12345\"]\n",
    )
    .unwrap();
    assert_eq!(trimmed_key.phash.same_uid_overrides.get("12345"), Some(&6));
    assert!(
        load_with_overrides(dir.path(), "[phash.same_uid_overrides]\nx = [\"12345\"]\n").is_err()
    );

    assert_eq!(
        parse_csv_values(&[
            "Album B, Album A".to_owned(),
            " Album A , Album C ".to_owned()
        ]),
        vec!["Album B", "Album A", "Album C"]
    );
    assert_eq!(
        parse_uid_list_str("123, 456,789").unwrap(),
        vec!["123", "456", "789"]
    );
    assert!(parse_uid_list_str("../evil").is_err());

    let all = vec![
        (
            "Album A".to_owned(),
            vec!["111".to_owned(), "222".to_owned()],
        ),
        ("Album B".to_owned(), vec!["333".to_owned()]),
    ];
    assert_eq!(
        resolve_albums(&all, Some("My Target"), Some("999, 888")).unwrap(),
        vec![(
            "My Target".to_owned(),
            vec!["999".to_owned(), "888".to_owned()]
        )]
    );
    assert_eq!(
        resolve_albums(&all, Some("Album A"), None).unwrap(),
        vec![(
            "Album A".to_owned(),
            vec!["111".to_owned(), "222".to_owned()]
        )]
    );
    assert!(resolve_albums(&all, Some("Unknown"), None).is_err());

    let db_path = dir.path().join("nested").join("state.sqlite3");
    assert_eq!(
        resolve_lock_path_with_root(&db_path, dir.path()),
        resolve_path_from_root(dir.path(), &dir.path().join("nested/.weibo2gphotos.lock"))
    );

    assert!(is_maintenance_mode(&LoadSettingsArgs {
        maintenance: true,
        ..Default::default()
    }));
    assert!(!is_maintenance_mode(&LoadSettingsArgs {
        maintenance: false,
        ..Default::default()
    }));
}
