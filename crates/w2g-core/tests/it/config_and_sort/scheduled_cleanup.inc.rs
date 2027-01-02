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
    assert!(
        no_albums.search_trash.has_scheduled_targets(),
        "unfiltered keyword remains active"
    );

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
fn existing_schedule_requires_reenabling_without_losing_timing_or_archive_selection() {
    use w2g_core::config_profiles::ScheduledCleanup;
    for (mode, normalized) in [
        ("archive_to_trash", ScheduledCleanup::Both),
        ("both", ScheduledCleanup::Both),
        ("search_and_trash", ScheduledCleanup::SearchAndTrash),
    ] {
        for old_permission in [false, true] {
            let config = format!(
                r#"[desktop]
auto_trash_enabled = true
auto_trash_interval_hours = 11
auto_trash_interval_start = "2026-12-27T09:00:00+07:00"
[search_trash]
scheduled_cleanup = "{mode}"
scheduled_search_allow_all_albums = {old_permission}
scheduled_archive_allow_all_albums = {old_permission}
include_albums = []
[search_trash.keywords]
poster = {{ only = ["Album A"], except = ["Album A"] }}
menu = "all"
"#
            );
            let mut doc = parse_config_doc_str(&config).unwrap();
            assert!(!doc.desktop.auto_trash_enabled);
            assert_eq!(doc.desktop.auto_trash_interval_hours, 11);
            assert_eq!(
                doc.desktop.auto_trash_interval_start.as_deref(),
                Some("2026-12-27T09:00:00+07:00")
            );
            assert_eq!(
                doc.search_trash.effective_scheduled_cleanup(),
                Some(normalized)
            );
            let scope = doc.search_trash.search_scope_summary();
            assert_eq!(
                (scope.active_sources, scope.unrestricted_search_sources),
                (2, 1)
            );
            doc.desktop.auto_trash_enabled = true;
            let saved = toml::to_string(&doc).unwrap();
            assert!(!saved.contains("auto_trash_enabled") && !saved.contains("_allow_all_albums"));
            assert_eq!(doc, parse_config_doc_str(&saved).unwrap());
        }
    }
}

#[test]
fn cleanup_runs_archive_only_when_checked_and_no_search_source_can_run() {
    use w2g_core::config_profiles::ScheduledCleanup;
    let mut rules = ConfigDocument::default().search_trash;
    rules.keywords.insert(
        "disabled".into(),
        KeywordScope::Filtered {
            only: Some(vec![]),
            except: vec![],
        },
    );
    assert_eq!(rules.effective_scheduled_cleanup(), None);
    rules.scheduled_cleanup = ScheduledCleanup::Both;
    assert_eq!(
        rules.effective_scheduled_cleanup(),
        Some(ScheduledCleanup::ArchiveToTrash)
    );
    rules.collections.push("Receipts".into());
    assert_eq!(
        rules.effective_scheduled_cleanup(),
        Some(ScheduledCleanup::Both)
    );
}

#[test]
fn scheduled_search_summary_normalizes_source_identity_and_counts_actual_filters() {
    use w2g_core::config_profiles::{SearchScopeSummary, validate_config_doc};

    let mut doc = ConfigDocument::default();
    assert_eq!(
        doc.search_trash.search_scope_summary(),
        SearchScopeSummary::default()
    );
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
fn keyword_inclusions_take_precedence_and_only_an_empty_inclusion_skips_a_source() {
    let mut search = ConfigDocument::default().search_trash;
    search.collections.push("Receipts".to_owned());
    search.include_albums = Some(vec![]);
    search.exclude_albums = vec!["A".to_owned()];
    search.keywords.insert(
        "poster".into(),
        KeywordScope::Filtered {
            only: Some(vec!["A".into()]),
            except: vec!["A".into()],
        },
    );
    let (only, except) = search.trash_keyword_albums("poster");
    assert_eq!(only.unwrap(), ["A"]);
    assert!(except.is_empty());
    assert_eq!(search.search_scope_summary().active_sources, 2);
    search.keywords.insert(
        "poster".into(),
        KeywordScope::Filtered {
            only: Some(vec![]),
            except: vec!["A".into()],
        },
    );
    assert_eq!(search.search_scope_summary().active_sources, 1);
    assert_eq!(search.search_scope_summary().skipped_sources, 1);
}
