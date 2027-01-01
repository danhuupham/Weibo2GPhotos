use super::*;
use w2g_desktop::types::AlbumOverrides;

#[test]
fn plan_command_does_not_require_an_available_job_or_dispatch_live_sync() {
    let entries = matching_entries("inspect sync plan", Some(&[]), None);
    assert_eq!(entries.len(), 1);
    assert_eq!(entries[0].action, LauncherAction::InspectSyncPlan);
}

#[test]
fn folded_query_keeps_exact_saved_album_and_never_widens_to_all() {
    let rows = vec![AlbumConfigDto {
        name: "Ảnh Đà Lạt, 2026".into(),
        han: Some("山".into()),
        uids: vec!["1234".into()],
        overrides: AlbumOverrides::default(),
    }];
    for query in ["da lat", "山", "1234"] {
        let entries = matching_entries(query, Some(&rows), Some(LauncherJob::FullSync));
        assert_eq!(entries.len(), 2);
        assert_eq!(
            entries[0].action,
            LauncherAction::Navigate(StudioRoute::PhotosAlbum("Ảnh Đà Lạt, 2026".into()))
        );
        assert_eq!(
            entries[1].action,
            LauncherAction::Navigate(StudioRoute::SelectAlbum("Ảnh Đà Lạt, 2026".into()))
        );
    }
    assert_eq!(
        matching_entries(
            "stop",
            Some(&rows),
            Some(LauncherJob::StopSync { job_id: 7 })
        )[0]
        .action,
        LauncherAction::Sync(LauncherJob::StopSync { job_id: 7 })
    );
}

#[test]
fn refresh_is_available_during_lookup_without_displacing_a_matching_album() {
    let name = "Refresh Studio";
    let album = AlbumConfigDto {
        name: name.into(),
        han: None,
        uids: Vec::new(),
        overrides: AlbumOverrides::default(),
    };
    let actions = |albums| {
        matching_entries(name, albums, None)
            .into_iter()
            .map(|entry| entry.action)
            .collect::<Vec<_>>()
    };
    assert_eq!(actions(None), [LauncherAction::Refresh]);
    assert_eq!(
        actions(Some(&[album])),
        [
            LauncherAction::Navigate(StudioRoute::PhotosAlbum(name.into())),
            LauncherAction::Navigate(StudioRoute::SelectAlbum(name.into())),
            LauncherAction::Refresh,
        ]
    );
}

#[test]
fn settings_fallback_does_not_append_to_existing_album_results() {
    use w2g_studio_core::route::SettingsSection as Section;

    for (query, section) in [
        ("cleanup mode", Section::Schedule),
        ("don dep dinh ky", Section::Schedule),
        (
            "don dep",
            Section::Library(w2g_desktop::config_service::ConfigGroup::Search),
        ),
    ] {
        assert!(matching_entries(query, None, None).is_empty(), "{query}");
        let entries = matching_entries(query, Some(&[]), None);
        assert_eq!(entries.len(), 1, "{query}");
        assert_eq!(
            entries[0].action,
            LauncherAction::Navigate(StudioRoute::Settings(section)),
            "{query}"
        );
    }
    let albums = [AlbumConfigDto {
        name: "Cleanup mode".into(),
        han: None,
        uids: vec!["1234".into()],
        overrides: AlbumOverrides::default(),
    }];
    let entries = matching_entries("cleanup mode", Some(&albums), None);
    assert_eq!(entries.len(), 2);
    assert_eq!(
        entries[0].action,
        LauncherAction::Navigate(StudioRoute::PhotosAlbum("Cleanup mode".into()))
    );
    assert_eq!(
        entries[1].action,
        LauncherAction::Navigate(StudioRoute::SelectAlbum("Cleanup mode".into()))
    );
}

#[test]
fn han_viet_prefix_keeps_its_exact_opt_in_and_original_term() {
    assert_eq!(lookup_term("  HV:    Đà Lạt  "), Some("Đà Lạt"));
    assert_eq!(lookup_term("hv:山"), Some("山"));
    assert_eq!(lookup_term("hv:   "), Some(""));
    assert_eq!(lookup_term("hvdic:山"), None);
    assert_eq!(lookup_term("山"), None);
}
