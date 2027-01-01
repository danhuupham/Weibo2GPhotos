use super::*;
use crate::credentials::{CredentialEdit, Service, credential_req};
use crate::search::{SectionExt as _, search_sections};
use crate::state::{SettingsFlags, timer_req};
use crate::view::schedule::{cleanup_search_state, cleanup_view, watch_check_summary};
use w2g_core::text::vietnamese_fold;
use w2g_desktop::types::CleanupScopeDto;
use w2g_desktop::types::{AuthStatusDto, CredentialsUpdateReq, LiveWatchStatusDto, ScheduleDto};
use w2g_studio_core::appearance::all_variant_names;
use w2g_studio_core::route::SettingsSection as Section;

#[test]
fn saved_credential_details_localize_field_names_without_claiming_service_access() {
    use std::sync::Arc;
    use w2g_core::credentials::{CredentialKey, CredentialStore, MemoryCredentialStore};
    use w2g_desktop::auth_probe::AuthProbe;
    let dir = tempfile::tempdir().unwrap();
    let store = Arc::new(MemoryCredentialStore::new());
    store
        .set(CredentialKey::WeiboCookie, "SUB=test-only-secret")
        .unwrap();
    let token = w2g_gphotos::auth::REQUIRED_AUTH_KEYS
        .map(|key| match key {
            "Email" => "Email=fixture%7B%7D%40example.invalid".to_owned(),
            _ => format!("{key}=test-only-secret"),
        })
        .join("&");
    store.set(CredentialKey::GpAuthData, &token).unwrap();
    let probe = AuthProbe::with_credential_store(dir.path().to_path_buf(), store.clone());
    let auth = probe.check_cached();
    for (service, expected) in [
        (
            Service::Weibo,
            "Đã thiết lập cookie cá nhân trên thiết bị này (SUB).",
        ),
        (
            Service::GooglePhotos,
            "Đã thiết lập mã xác thực trên thiết bị này (fixture{}@example.invalid).",
        ),
    ] {
        let view = service.state(Some(&auth));
        assert_eq!(
            view.rendered_detail(|key| Language::Vi.translate(key)),
            expected
        );
        assert!(view.rendered_detail(|key| key).contains("on this device"));
    }
    let ipc = serde_json::to_value(&auth).unwrap();
    assert_eq!(
        ipc["gp_auth_detail"],
        "Token configured (fixture{}@example.invalid). Checked locally."
    );
    assert!(!ipc.to_string().contains("test-only-secret"));
    assert!(ipc.get("gp_auth_local_detail").is_none());
    store
        .set(CredentialKey::GpAuthData, "Token=test-only-secret")
        .unwrap();
    probe.invalidate();
    let invalid = probe.check_cached();
    let detail = Service::GooglePhotos
        .state(Some(&invalid))
        .rendered_detail(|key| Language::Vi.translate(key));
    assert!(detail.starts_with("GP_AUTH_DATA thiếu các trường: androidId, "));
    assert!(detail.contains("Email"));
    assert!(!detail.contains("test-only-secret"));
}

#[test]
fn search_finds_group_titles_and_controls_in_either_language() {
    for (section, terms) in [
        (
            Section::Connections,
            &["Accounts", "tai khoan", "Connections", "ket noi"][..],
        ),
        (
            Section::General,
            &[
                "General",
                "Chung",
                "Startup and window",
                "khoi dong",
                "close to tray",
            ],
        ),
        (
            Section::Appearance,
            &[
                "Appearance & language",
                "Appearance & accessibility",
                "Giao diện và trợ năng",
                "Language",
                "English",
                "Vietnamese",
                "ngon ngu",
                "Tiếng Việt",
                "tieng Anh",
                "Color scheme",
                "che do mau",
                "Default font",
                "Window size",
                "kich thuoc cua so",
                "Reduce motion",
                "Giảm chuyển động",
            ],
        ),
        (
            Section::Schedule,
            &[
                "Sync & schedules",
                "Đồng bộ và lịch chạy",
                "theo doi bang tin",
            ],
        ),
        (
            Section::Library(w2g_desktop::config_service::ConfigGroup::Photos),
            &[
                "Original metadata",
                "Weibo metadata",
                "Siêu dữ liệu gốc",
                "Siêu dữ liệu Weibo",
            ],
        ),
        (
            Section::Storage,
            &[
                "Files & diagnostics",
                "Storage & diagnostics",
                "Cơ sở dữ liệu thư viện",
                "chan doan",
                "Advanced",
                "Nâng cao",
                "Configuration file",
            ],
        ),
    ] {
        for query in terms {
            assert!(
                search_sections(&vietnamese_fold(query)).any(|hit| hit == section),
                "{query}"
            );
        }
    }
    for query in [
        "Same UID distance",
        "Khoảng cách khi cùng UID",
        "khoang cach khi cung uid",
    ] {
        let dup = Section::Library(w2g_desktop::config_service::ConfigGroup::Duplicates);
        assert!(
            dup.keywords()
                .iter()
                .any(|term| term.to_lowercase().contains(&query.to_lowercase())),
            "{query}"
        );
        assert_eq!(
            search_sections(&vietnamese_fold(query)).collect::<Vec<_>>(),
            [dup]
        );
    }
    assert!(search_sections("unknown fixture").next().is_none());
    assert!(search_sections("personal workflow").next().is_none());
    assert!(search_sections("ai assistant").next().is_none());
}

#[test]
fn grouped_destinations_accept_natural_queries_without_the_separator() {
    use w2g_desktop::config_service::ConfigGroup;

    for (section, queries) in [
        (
            Section::Library(ConfigGroup::Photos),
            &[
                "Photo rules Defaults",
                "Quy tắc ảnh Mặc định",
                "quy tac anh mac dinh",
            ][..],
        ),
        (
            Section::Library(ConfigGroup::Performance),
            &[
                "System Performance",
                "Hệ thống Hiệu năng",
                "he thong hieu nang",
            ],
        ),
        (
            Section::Storage,
            &[
                "System Files & diagnostics",
                "Hệ thống Tệp và chẩn đoán",
                "he thong tep va chan doan",
            ],
        ),
    ] {
        for query in queries {
            assert!(
                section
                    .keywords()
                    .iter()
                    .any(|term| term.to_lowercase().contains(&query.to_lowercase())),
                "Kit must find {query}"
            );
            assert_eq!(
                search_sections(&vietnamese_fold(query)).collect::<Vec<_>>(),
                [section]
            );
        }
    }
}

#[test]
fn storage_advanced_and_accounts_search_are_distinct() {
    for (query, expected) in [
        ("storage & diagnostics", "Files & diagnostics"),
        ("local database", "Files & diagnostics"),
        ("Dữ liệu trên máy", "Files & diagnostics"),
        ("SQLite", "Files & diagnostics"),
        ("chan doan", "Files & diagnostics"),
        ("Cơ sở dữ liệu thư viện", "Files & diagnostics"),
        ("Lưu trữ và chẩn đoán", "Files & diagnostics"),
        ("Copy diagnostics", "Files & diagnostics"),
        ("configuration file", "Files & diagnostics"),
        ("config.toml", "Files & diagnostics"),
        ("tệp cấu hình", "Files & diagnostics"),
        ("nang cao", "Files & diagnostics"),
        ("Nâng cao", "Files & diagnostics"),
        ("giao dien va tro nang", "Appearance & language"),
        ("Language", "Appearance & language"),
        ("ngon ngu", "Appearance & language"),
        ("don dep", "Cleanup"),
        ("don dep dinh ky", "Sync & schedules"),
        ("Accounts", "Accounts"),
        ("Tài khoản", "Accounts"),
        ("Connections", "Accounts"),
        ("ket noi", "Accounts"),
    ] {
        assert!(
            search_sections(&vietnamese_fold(query))
                .map(Section::label_key)
                .eq([expected]),
            "{query} must open only {expected}"
        );
    }
}

#[test]
fn search_matches_rendered_labels_in_both_languages_without_substring_noise() {
    for (section, label) in [
        (Section::Schedule, WATCH_CHECK_LABEL),
        (Section::Appearance, DEFAULT_FONT_LABEL),
        (Section::Appearance, RESET_STYLE_LABEL),
    ]
    .into_iter()
    .chain(all_variant_names().map(|name| (Section::Appearance, name)))
    {
        for language in [Language::En, Language::Vi] {
            let label = language.translate(label);
            let query = vietnamese_fold(label);
            assert!(search_sections(&query).eq([section]), "{label}");
        }
    }
    assert!(search_sections("…").next().is_none());
}

#[test]
fn search_continues_to_match_partial_words_within_the_same_section() {
    for (query, expected) in [
        ("syn", Section::Schedule),
        ("sch", Section::Schedule),
        ("goo", Section::Connections),
        ("eng", Section::Appearance),
        ("syn hou", Section::Schedule),
        ("goo tok", Section::Connections),
        ("viet lan", Section::Appearance),
        ("eng fon", Section::Appearance),
    ] {
        assert!(search_sections(query).eq([expected]), "{query}");
    }
    // Both the scheduler and its cross-scope Cleanup permissions mention scheduled cleanup.
    assert!(search_sections("sched clean").eq([
        Section::Schedule,
        Section::Library(w2g_desktop::config_service::ConfigGroup::Search),
    ]));
    assert!(search_sections("syn goo").next().is_none());
    for (query, other) in [("s", Section::Appearance), ("ti", Section::Appearance)] {
        let short = search_sections(query).collect::<Vec<_>>();
        assert!(
            short.contains(&Section::Schedule) && short.contains(&other),
            "{query}"
        );
    }
}

#[test]
fn search_distinguishes_schedule_prefixes_from_color_scheme() {
    for (query, expected) in [
        ("schedu", Section::Schedule),
        ("lịc", Section::Schedule),
        ("scheme", Section::Appearance),
        ("color sch", Section::Appearance),
        ("chế độ màu", Section::Appearance),
        ("che do mau", Section::Appearance),
    ] {
        let query = vietnamese_fold(query);
        assert!(search_sections(&query).eq([expected]), "{query}");
    }
    // Both visible terms are relevant: high-scoring favorites and advanced configuration.
    assert!(search_sections("cao").eq([
        Section::Library(w2g_desktop::config_service::ConfigGroup::Photos),
        Section::Storage,
    ]));
}

#[test]
fn cleanup_now_requires_status_summary_to_match_confirmed_saved_rules() {
    use crate::actions::cleanup_confirmation_mode;
    use w2g_core::config_profiles::{KeywordScope, SearchTrashConfig};
    use w2g_desktop::runtime::with_cleanup_scope;

    let mut rules = SearchTrashConfig {
        scheduled_cleanup: ScheduledCleanup::ArchiveToTrash,
        scheduled_archive_allow_all_albums: true,
        ..Default::default()
    };
    let scope = with_cleanup_scope(ScheduleDto::default(), Some(&rules), true).cleanup_scope;
    assert_eq!(
        cleanup_confirmation_mode(scope, &rules),
        Some(ScheduledCleanup::ArchiveToTrash)
    );
    assert_eq!(cleanup_confirmation_mode(None, &rules), None);

    rules.scheduled_cleanup = ScheduledCleanup::Both;
    rules.scheduled_search_allow_all_albums = true;
    rules
        .keywords
        .insert("Aster Vale".to_owned(), KeywordScope::All);
    // The status snapshot still says Archive only, but the captured rules
    // would now run both passes. It cannot authorize this new operation.
    assert_eq!(cleanup_confirmation_mode(scope, &rules), None);
    let scope = with_cleanup_scope(ScheduleDto::default(), Some(&rules), true).cleanup_scope;
    assert_eq!(
        cleanup_confirmation_mode(scope, &rules),
        Some(ScheduledCleanup::Both)
    );
    rules
        .keywords
        .insert("Bảo Lam".to_owned(), KeywordScope::All);
    // Even when allowed mode is unchanged, stale scope counts block confirmation.
    assert_eq!(cleanup_confirmation_mode(scope, &rules), None);
}

#[test]
fn cleanup_confirmation_discloses_effective_scope_even_with_skipped_sources() {
    use crate::actions::cleanup_confirmation_description;
    use w2g_core::config_profiles::{KeywordScope, SearchTrashConfig};
    use w2g_desktop::runtime::with_cleanup_scope;
    let mut rules = SearchTrashConfig {
        scheduled_cleanup: ScheduledCleanup::SearchAndTrash,
        scheduled_search_allow_all_albums: true,
        ..Default::default()
    };
    rules
        .keywords
        .insert("Aster Vale".into(), KeywordScope::All);
    rules.keywords.insert(
        "Bảo Lam".into(),
        KeywordScope::Filtered {
            only: Some(vec![]),
            except: vec![],
        },
    );
    let scope = with_cleanup_scope(ScheduleDto::default(), Some(&rules), true)
        .cleanup_scope
        .unwrap();
    let mode = scope.allowed_mode.unwrap();
    assert_eq!(mode, ScheduledCleanup::SearchAndTrash);
    let en = cleanup_confirmation_description(mode, scope, Language::En);
    assert!(en.contains("Using 1/2 sources · 1 across all tracked albums · 1 skipped"));
    assert!(!en.contains(ARCHIVE_WARNING));
    let vi = cleanup_confirmation_description(mode, scope, Language::Vi);
    assert!(vi.contains("Dùng 1/2 nguồn · 1 trên mọi album đang theo dõi · Bỏ qua 1"));
    let mut app = fixture();
    app.schedule.auto_trash_enabled = true;
    app.schedule.cleanup_scope = Some(scope);
    let schedule = cleanup_view(Some(&app), mode, true, false);
    assert!(schedule.state_warning);
    assert_eq!(
        schedule.state,
        "Using 1/2 sources · 1 across all tracked albums · 1 skipped"
    );

    rules.keywords.insert(
        "Mira Song".into(),
        KeywordScope::Filtered {
            only: Some(vec!["Concerts".into()]),
            except: vec![],
        },
    );
    rules.scheduled_archive_allow_all_albums = true;
    rules.scheduled_cleanup = ScheduledCleanup::Both;
    let scope = with_cleanup_scope(ScheduleDto::default(), Some(&rules), true)
        .cleanup_scope
        .unwrap();
    let mode = scope.allowed_mode.unwrap();
    assert_eq!(mode, ScheduledCleanup::Both);
    let en = cleanup_confirmation_description(mode, scope, Language::En);
    assert!(en.contains(
        "Using 2/3 sources · 1 across all tracked albums · 1 with album filters · 1 skipped"
    ));
    assert!(en.contains(ARCHIVE_WARNING));
    let vi = cleanup_confirmation_description(mode, scope, Language::Vi);
    assert!(vi.contains(
        "Dùng 2/3 nguồn · 1 trên mọi album đang theo dõi · 1 có bộ lọc album · Bỏ qua 1"
    ));
    assert!(vi.contains(Language::Vi.translate(ARCHIVE_WARNING)));

    rules.scheduled_cleanup = ScheduledCleanup::ArchiveToTrash;
    let scope = with_cleanup_scope(ScheduleDto::default(), Some(&rules), true)
        .cleanup_scope
        .unwrap();
    let mode = scope.allowed_mode.unwrap();
    assert_eq!(mode, ScheduledCleanup::ArchiveToTrash);
    let en = cleanup_confirmation_description(mode, scope, Language::En);
    assert!(!en.contains("Using "));
    let vi = cleanup_confirmation_description(mode, scope, Language::Vi);
    assert!(!vi.contains("Dùng "));
    assert!(vi.contains(Language::Vi.translate(ARCHIVE_WARNING)));
    assert!(en.contains(ARCHIVE_WARNING));

    rules.scheduled_cleanup = ScheduledCleanup::SearchAndTrash;
    rules.scheduled_search_allow_all_albums = false;
    let scope = with_cleanup_scope(ScheduleDto::default(), Some(&rules), true)
        .cleanup_scope
        .unwrap();
    let mode = scope.allowed_mode.unwrap();
    assert_eq!(mode, ScheduledCleanup::SearchAndTrash);
    let en = cleanup_confirmation_description(mode, scope, Language::En);
    assert!(en.contains("Using 1/3 sources · 1 with album filters · 2 skipped"));
    assert!(!en.contains("across all tracked albums"));
}

#[test]
fn search_reach_distinguishes_filters_from_skipped_sources_in_both_languages() {
    use crate::view::schedule::search_reach;
    for (active, total, all, en, vi) in [
        (0, 0, 0, "Using 0/0 sources", "Dùng 0/0 nguồn"),
        (
            0,
            1,
            0,
            "Using 0/1 source · 1 skipped",
            "Dùng 0/1 nguồn · Bỏ qua 1",
        ),
        (
            1,
            1,
            0,
            "Using 1/1 source · 1 with album filters",
            "Dùng 1/1 nguồn · 1 có bộ lọc album",
        ),
        (
            1,
            1,
            1,
            "Using 1/1 source · 1 across all tracked albums",
            "Dùng 1/1 nguồn · 1 trên mọi album đang theo dõi",
        ),
    ] {
        assert_eq!(search_reach(active, total, all, Language::En), en);
        assert_eq!(search_reach(active, total, all, Language::Vi), vi);
    }
}

#[test]
fn cleanup_view_reports_mode_sources_and_blockers() {
    let mut app = fixture();
    app.schedule.cleanup_scope = Some(CleanupScopeDto {
        configured_mode: ScheduledCleanup::Both,
        allowed_mode: Some(ScheduledCleanup::ArchiveToTrash),
        configured_search_sources: 2,
        active_search_sources: 0,
        skipped_search_sources: 2,
        unrestricted_search_sources: 0,
        restricted_albums: false,
        archive_allowed: true,
    });
    let off = cleanup_view(Some(&app), ScheduledCleanup::Both, false, false);
    assert_eq!(off.state, "Saved schedule: Off");
    assert!(!off.state_warning && off.archive_warning);

    app.schedule.auto_trash_enabled = true;
    let all_excluded = cleanup_view(Some(&app), ScheduledCleanup::Both, true, false);
    assert!(all_excluded.state.contains("Archive to Trash only"));
    assert!(all_excluded.state_warning && all_excluded.archive_warning);

    app.schedule.cleanup_scope = Some(CleanupScopeDto {
        configured_mode: ScheduledCleanup::SearchAndTrash,
        allowed_mode: Some(ScheduledCleanup::SearchAndTrash),
        configured_search_sources: 17,
        active_search_sources: 16,
        skipped_search_sources: 1,
        unrestricted_search_sources: 0,
        restricted_albums: true,
        archive_allowed: false,
    });
    let partial = cleanup_view(Some(&app), ScheduledCleanup::SearchAndTrash, true, false);
    assert_eq!(
        partial.state,
        "Using 16/17 sources · 16 with album filters · 1 skipped"
    );
    assert!(partial.state_warning && !partial.archive_warning);

    app.schedule.cleanup_scope = Some(CleanupScopeDto {
        configured_mode: ScheduledCleanup::SearchAndTrash,
        allowed_mode: Some(ScheduledCleanup::SearchAndTrash),
        configured_search_sources: 17,
        active_search_sources: 17,
        skipped_search_sources: 0,
        unrestricted_search_sources: 17,
        restricted_albums: false,
        archive_allowed: false,
    });
    let all_active = cleanup_view(Some(&app), ScheduledCleanup::SearchAndTrash, true, false);
    assert_eq!(
        all_active.state,
        "Using 17/17 sources · 17 across all tracked albums"
    );
    assert!(!all_active.state_warning && !all_active.archive_warning);

    if let Some(scope) = &mut app.schedule.cleanup_scope {
        scope.restricted_albums = true;
        scope.unrestricted_search_sources = 5;
    }
    let mixed = cleanup_view(Some(&app), ScheduledCleanup::SearchAndTrash, true, false);
    assert!(
        mixed
            .state
            .contains("5 across all tracked albums · 12 with album filters")
    );
    assert!(mixed.state_warning);
    let scope = app.schedule.cleanup_scope.as_mut().unwrap();
    scope.unrestricted_search_sources = 1;
    let (one, warning) = cleanup_search_state(scope, false);
    assert!(one.contains("1 across all tracked albums · 16 with album filters") && warning);

    if let Some(scope) = &mut app.schedule.cleanup_scope {
        scope.configured_mode = ScheduledCleanup::ArchiveToTrash;
        scope.archive_allowed = false;
        scope.allowed_mode = None;
    }
    let blocked = cleanup_view(Some(&app), ScheduledCleanup::ArchiveToTrash, true, false);
    assert!(blocked.state.contains("Archive to Trash is blocked."));
    assert!(!blocked.state.contains("Sweeps"));
    assert!(blocked.state_warning);
    let preview = cleanup_view(Some(&app), ScheduledCleanup::ArchiveToTrash, true, true);
    assert!(preview.state.contains("Sweeps"));
    assert!(!preview.state.contains("blocked"));

    app.db_exists = false;
    let missing_db = cleanup_view(Some(&app), ScheduledCleanup::Both, true, false);
    assert_eq!(
        missing_db.state,
        "Cleanup blocked: no library database found. Archive to Trash is blocked. Select an Archive mode and save to allow it."
    );
    assert!(missing_db.state_warning);
}

#[test]
fn watch_summary_distinguishes_one_new_post_and_never_truncates_a_label_as_a_timestamp() {
    let mut watch = fixture().live_watch;
    watch.last_check_at = None;
    for (count, expected) in [
        (0, "0 new posts"),
        (1, "1 new post this"),
        (2, "2 new posts"),
    ] {
        watch.total_new_posts = count;
        let text = watch_check_summary(&watch);
        assert!(
            text.contains(expected) && text.contains("Pending"),
            "{text}"
        );
    }
}

#[test]
fn schedule_validation_and_hidden_tray_values_are_preserved() {
    let flags = SettingsFlags {
        cleanup: true,
        ..Default::default()
    };
    let req = timer_req(
        flags,
        Default::default(),
        None,
        ["5", "", "0", "03:00, 03:00", "6"],
        [None, None],
    )
    .expect("validate the fixture schedule");
    assert_eq!(req.auto_trash_times, ["03:00"]);
    assert_eq!(req.cleanup_change, None);
    assert_eq!(req.close_to_tray, None);
    assert_eq!(req.run_at_login, None);
    for (field, label) in [
        (0, "Watch interval"),
        (2, "Sync interval"),
        (4, "Cleanup interval"),
    ] {
        let mut draft = ["5", "", "0", "03:00", "6"];
        draft[field] = "not an integer";
        assert_eq!(
            timer_req(flags, Default::default(), None, draft, [None, None])
                .unwrap_err()
                .display(),
            format!("{label} must be a whole number.")
        );
    }
    let invalid = timer_req(
        flags,
        Default::default(),
        None,
        ["5", "", "0", "25:00", "6"],
        [None, None],
    )
    .unwrap_err()
    .display();
    assert!(invalid.contains("HH:MM") && invalid.contains("25:00"));
}

#[test]
fn read_only_auth_never_produces_writes_and_clear_targets_only_one_key() {
    let auth = AuthStatusDto {
        weibo_keyring_configured: true,
        gp_auth_keyring_configured: true,
        ..Default::default()
    };
    let drafts = ["fixture-weibo", "fixture-gp"];
    for edit in [
        CredentialEdit::Save(Service::Weibo),
        CredentialEdit::Clear(Service::GooglePhotos),
        CredentialEdit::Save(Service::GooglePhotos),
    ] {
        assert!(credential_req(false, edit, Some(&auth), drafts).is_none());
    }
    assert_eq!(
        credential_req(
            true,
            CredentialEdit::Clear(Service::GooglePhotos),
            Some(&auth),
            drafts
        ),
        Some(CredentialsUpdateReq {
            gp_auth_data: Some(String::new()),
            weibo_cookie: None,
        })
    );
    assert!(
        credential_req(
            true,
            CredentialEdit::Clear(Service::GooglePhotos),
            None,
            drafts
        )
        .is_none()
    );
    for (service, weibo_cookie, gp_auth_data) in [
        (Service::Weibo, Some("fixture-weibo".to_owned()), None),
        (Service::GooglePhotos, None, Some("fixture-gp".to_owned())),
    ] {
        let req = credential_req(true, CredentialEdit::Save(service), Some(&auth), drafts)
            .expect("save exactly one credential");
        assert_eq!(
            req,
            CredentialsUpdateReq {
                gp_auth_data,
                weibo_cookie,
            }
        );
        assert!(!format!("{req:?}").contains("fixture"));
    }
}

fn fixture() -> AppStateDto {
    AppStateDto {
        active_jobs: Vec::new(),
        active_job: None,
        maintenance_job: None,
        last_outcome: None,
        external_lock_holder: None,
        sync_start_blocked: None,
        db_exists: true,
        db_path: "fixture/state.sqlite3".to_owned(),
        config_path: "fixture/config.toml".to_owned(),
        config_error: None,
        auth: AuthStatusDto::default(),
        schedule: ScheduleDto::default(),
        live_watch: LiveWatchStatusDto::default(),
        album_count: 0,
        rev: 0,
        db_version: String::new(),
    }
}
