#[test]
fn test_config_search_trash_sync_and_atomic_save() {
    let dir = TempDir::new().unwrap();
    let cfg_path = dir.path().join("config.toml");

    fs::write(
        &cfg_path,
        "\u{FEFF}[discovery]\nwall_page_delay = 4.5\n\n\
         [search_trash]\ninclude_albums = [\"Album A\", \"Album B\"]\n\
         exclude_albums = [\"Album A\"]\n\
         [search_trash.keywords]\nposter = { only = [\" Album A \"], except = [\"Album A\"] }\n\
         '\"MENU\"' = \"all\"\n\
         \"group photo\" = { only = [\"Album A\", \"Another album with a long title\", \"One more album with a long title\"] }\n",
    )
    .unwrap();

    let clean = load_config_doc(&cfg_path).unwrap();
    assert!((clean.discovery.wall_page_delay - 4.5).abs() < f64::EPSILON);

    sync_search_trash_album_rename(&cfg_path, "Album A", "Album Alpha").unwrap();
    let after_rename = load_config_doc(&cfg_path).unwrap();
    assert_eq!(
        after_rename.search_trash.include_albums.as_deref().unwrap(),
        vec!["Album Alpha", "Album B"]
    );
    assert_eq!(
        after_rename.search_trash.exclude_albums,
        vec!["Album Alpha"]
    );
    assert_eq!(
        after_rename.search_trash.keywords["poster"],
        KeywordScope::Filtered {
            only: Some(vec!["Album Alpha".to_owned()]),
            except: vec!["Album Alpha".to_owned()]
        }
    );
    assert_eq!(
        after_rename
            .search_trash
            .keywords
            .keys()
            .collect::<Vec<_>>(),
        ["poster", "\"MENU\"", "group photo"]
    );
    let saved = fs::read_to_string(&cfg_path).unwrap();
    assert!(saved.contains("poster = { only = "), "{saved}");
    assert!(saved.contains("only = [\n    \"Album Alpha\","), "{saved}");
    assert!(!saved.contains("[search_trash.keywords."));

    sync_search_trash_album_remove(&cfg_path, " Album Alpha ").unwrap();
    let after_remove = load_config_doc(&cfg_path).unwrap();
    assert_eq!(
        after_remove.search_trash.include_albums.as_deref().unwrap(),
        vec!["Album B"]
    );
    assert_eq!(
        after_remove.search_trash.exclude_albums,
        vec!["Album Alpha"]
    );
    assert_eq!(
        after_remove.search_trash.keywords["poster"],
        KeywordScope::Filtered {
            only: Some(vec![]),
            except: vec!["Album Alpha".to_owned()]
        }
    );
    assert_eq!(
        after_remove
            .search_trash
            .effective_keyword_albums("poster")
            .0,
        Some(Vec::new())
    );

    sync_search_trash_album_remove(&cfg_path, "Album B").unwrap();
    let no_albums = load_config_doc(&cfg_path).unwrap();
    assert_eq!(no_albums.search_trash.include_albums, Some(Vec::new()));
    assert!(!no_albums.search_trash.has_scheduled_targets());

    // Atomic save leaves no sibling temp files behind.
    save_config_doc(&cfg_path, &ConfigDocument::default()).unwrap();
    let dir_entries: Vec<String> = fs::read_dir(dir.path())
        .unwrap()
        .filter_map(Result::ok)
        .map(|e| e.file_name().to_string_lossy().into_owned())
        .collect();
    assert_eq!(dir_entries, vec!["config.toml".to_owned()]);
}

#[test]
fn scheduled_cleanup_requires_explicit_search_scope() {
    use w2g_core::config_profiles::{ScheduledCleanup, SearchScopeSummary, validate_config_doc};

    for flags in [
        "",
        "scheduled_search_allow_all_albums = false\nscheduled_archive_allow_all_albums = false\n",
    ] {
        let config = format!(
            "[desktop]\nauto_trash_enabled = true\n[search_trash]\n{flags}\
             [search_trash.keywords]\nposter = {{ only = [\"Album A\"] }}\nmenu = \"all\""
        );
        let doc = parse_config_doc_str(&config).unwrap();
        assert!(validate_config_doc(&doc).is_ok());
        assert!(doc.desktop.auto_trash_enabled);
        assert_eq!(
            doc.search_trash.effective_scheduled_cleanup(),
            Some(ScheduledCleanup::SearchAndTrash)
        );
        assert_eq!(
            doc.search_trash.search_scope_summary(),
            SearchScopeSummary {
                configured_sources: 2,
                active_sources: 1,
                skipped_sources: 1,
                unrestricted_search_sources: 0,
                restricted_albums: true,
            }
        );
    }

    let mut doc = parse_config_doc_str(
        "[search_trash]\nscheduled_search_allow_all_albums = true\n\
         scheduled_cleanup = \"both\"\nscheduled_archive_allow_all_albums = true\n\
         [search_trash.keywords]\nposter = { only = [\"Album A\"] }\nmenu = \"all\"",
    )
    .unwrap();
    assert!(validate_config_doc(&doc).is_ok());
    assert_eq!(
        doc.search_trash.effective_scheduled_cleanup(),
        Some(ScheduledCleanup::Both)
    );
    assert_eq!(
        doc.search_trash.search_scope_summary(),
        SearchScopeSummary {
            configured_sources: 2,
            active_sources: 2,
            skipped_sources: 0,
            unrestricted_search_sources: 1,
            restricted_albums: true,
        }
    );

    // Explicit [] disables Search, not Archive.
    doc.search_trash.include_albums = Some(Vec::new());
    assert!(validate_config_doc(&doc).is_ok());
    assert_eq!(
        doc.search_trash.effective_scheduled_cleanup(),
        Some(ScheduledCleanup::ArchiveToTrash)
    );
    assert_eq!(
        doc.search_trash.search_scope_summary(),
        SearchScopeSummary {
            configured_sources: 2,
            active_sources: 0,
            skipped_sources: 2,
            unrestricted_search_sources: 0,
            restricted_albums: false,
        }
    );

    doc.search_trash.scheduled_cleanup = ScheduledCleanup::SearchAndTrash;
    assert_eq!(doc.search_trash.effective_scheduled_cleanup(), None);
}

#[test]
fn scheduled_cleanup_ignores_legacy_archive_permission() {
    use w2g_core::config_profiles::ScheduledCleanup;

    for mode in [
        ScheduledCleanup::SearchAndTrash,
        ScheduledCleanup::ArchiveToTrash,
        ScheduledCleanup::Both,
    ] {
        let raw = format!(
            "[search_trash]\nscheduled_cleanup = \"{}\"\ninclude_albums = [\"Album A\"]\nkeywords = {{ poster = \"all\" }}\n",
            mode.as_str()
        );
        let doc = parse_config_doc_str(&raw).unwrap();
        assert_eq!(doc.search_trash.effective_scheduled_cleanup(), Some(mode));
        for value in [true, false] {
            let legacy = parse_config_doc_str(&format!(
                "{raw}scheduled_archive_allow_all_albums = {value}"
            ))
            .unwrap();
            assert_eq!(legacy, doc);
            assert!(
                !toml::to_string(&legacy)
                    .unwrap()
                    .contains("scheduled_archive_allow_all_albums")
            );
        }
    }
}

#[test]
fn scheduled_cleanup_respects_selected_pass_and_excluded_album() {
    use w2g_core::config_profiles::ScheduledCleanup;

    let dir = TempDir::new().unwrap();
    for (mode, excluded, expected) in [
        ("search_and_trash", "Album A", None),
        (
            "search_and_trash",
            "Album B",
            Some(ScheduledCleanup::SearchAndTrash),
        ),
        (
            "archive_to_trash",
            "Album B",
            Some(ScheduledCleanup::ArchiveToTrash),
        ),
    ] {
        let config = format!(
            r#"[search_trash]
scheduled_cleanup = "{mode}"
scheduled_search_allow_all_albums = true
exclude_albums = ["{excluded}"]
[search_trash.keywords]
poster = {{ only = ["Album A"] }}
"#
        );
        let settings = load_with_overrides(dir.path(), &config).unwrap();
        let search = &settings.search_trash;
        assert_eq!(
            search.effective_scheduled_cleanup(),
            expected,
            "{mode}/{excluded}"
        );
        assert_eq!(
            search.has_scheduled_targets(),
            expected.is_some(),
            "{mode}/{excluded}"
        );
    }
}

#[test]
fn scheduled_search_summary_normalizes_source_identity_and_counts_actual_filters() {
    use w2g_core::config_profiles::{SearchScopeSummary, validate_config_doc};

    let mut doc = ConfigDocument::default();
    assert_eq!(
        doc.search_trash.search_scope_summary(),
        SearchScopeSummary::default()
    );
    doc.search_trash.scheduled_search_allow_all_albums = true;
    doc.search_trash.collections = vec![
        "Receipts".to_owned(),
        "receipts".to_owned(),
        "Social".to_owned(),
    ];
    doc.search_trash
        .keywords
        .insert("poster".to_owned(), KeywordScope::All);
    doc.search_trash.exclude_albums = vec!["  ".to_owned()];
    assert!(validate_config_doc(&doc).is_ok());
    assert_eq!(
        doc.search_trash.search_scope_summary(),
        SearchScopeSummary {
            configured_sources: 3, // Two distinct collections and one keyword.
            active_sources: 3,
            skipped_sources: 0,
            unrestricted_search_sources: 3,
            restricted_albums: false,
        }
    );
    doc.search_trash.keywords.insert(
        "poster".to_owned(),
        KeywordScope::Filtered {
            only: None,
            except: vec!["Album A".to_owned()],
        },
    );
    assert_eq!(
        doc.search_trash
            .search_scope_summary()
            .unrestricted_search_sources,
        2
    );
}

#[test]
fn manual_and_scheduled_previews_respect_empty_includes_and_scheduled_permissions() {
    let mut search = ConfigDocument::default().search_trash;
    search.collections.push("Receipts".to_owned());
    search.keywords.insert(
        "poster".to_owned(),
        KeywordScope::Filtered {
            only: Some(vec!["Example".to_owned()]),
            except: vec![],
        },
    );
    assert_eq!(search.manual_search_scope_summary().active_sources, 2);
    assert_eq!(search.search_scope_summary().active_sources, 1);
    search.scheduled_search_allow_all_albums = true;
    assert_eq!(search.search_scope_summary().active_sources, 2);
    search.include_albums = Some(vec![]);
    assert_eq!(search.manual_search_scope_summary().active_sources, 0);
    assert_eq!(search.search_scope_summary().active_sources, 0);
}
