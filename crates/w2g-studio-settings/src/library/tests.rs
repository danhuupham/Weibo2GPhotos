use super::*;
use gpui::{Modifiers, VisualTestContext, point, px, size};
use std::sync::Arc;
use w2g_core::{
    config::load_config_doc, config_profiles::MetadataMode, credentials::MemoryCredentialStore,
};
use w2g_desktop::runtime::DesktopRuntime;
use w2g_studio_core::preferences::{Language, Style};

fn draw(cx: &mut VisualTestContext) {
    cx.run_until_parked();
    cx.update(|window, cx| {
        window.refresh();
        window.draw(cx).clear(cx);
    });
}

fn click(cx: &mut VisualTestContext, id: &'static str) {
    draw(cx);
    let bounds = cx
        .debug_bounds(id)
        .unwrap_or_else(|| panic!("missing {id}"));
    cx.simulate_click(
        point(bounds.left() + px(10.), bounds.center().y),
        Modifiers::default(),
    );
    draw(cx);
}

#[cfg(windows)]
#[gpui::test]
fn collection_picker_repairs_legacy_config_and_saves_only_its_page(cx: &mut gpui::TestAppContext) {
    let tmp = tempfile::tempdir().unwrap();
    let path = tmp.path().join("config.toml");
    let original = "[search_trash]\ncollections = ['old token', 'Identity']\ninclude_albums = [' One, Two ']\n[search_trash.keywords]\nz = 'all' # first\na = { only = [' One, Two '] }\n";
    std::fs::write(&path, original).unwrap();
    let runtime = DesktopRuntime::with_credential_store(
        tmp.path().to_owned(),
        path.clone(),
        tmp.path().join("state.sqlite3"),
        Arc::new(MemoryCredentialStore::default()),
        Arc::new(|| {}),
        Arc::new(|| {}),
    );
    cx.update(gpui_component::init);
    let (pane, cx) = cx.add_window_view(|window, cx| {
        let mut style = Style::current(cx);
        style.language = Language::En;
        style.reduce_motion = true;
        w2g_studio_core::theme::update(cx, style, window.appearance());
        SettingsPane::new(runtime, window, cx)
    });
    cx.simulate_resize(size(px(1160.), px(1600.)));
    cx.simulate_accessibility_activation();
    draw(cx);
    let open = |group, cx: &mut VisualTestContext| {
        pane.update_in(cx, |pane, window, cx| {
            pane.open_section(Section::Library(group), window, cx)
        });
        draw(cx);
    };
    open(ConfigGroup::Search, cx);
    click(cx, "remove-unsupported");
    click(cx, "collection-Receipts");
    assert_eq!(std::fs::read_to_string(&path).unwrap(), original);
    pane.update_in(cx, |pane, window, cx| pane.save(window, cx));
    draw(cx);
    let saved = load_config_doc(&path).unwrap();
    assert_eq!(saved.search_trash.collections, ["Identity", "Receipts"]);
    assert!(
        std::fs::read_to_string(&path)
            .unwrap()
            .ends_with(original.split_once("include_albums").unwrap().1)
    );
    assert_eq!(
        saved.search_trash.keywords.keys().collect::<Vec<_>>(),
        ["z", "a"]
    );

    let tree = |cx: &mut VisualTestContext| {
        cx.update(|window, _| window.debug_a11y_tree_json())
            .unwrap()
    };
    assert!(tree(cx).contains("4 manual · 4 scheduled · 4 total"));
    click(cx, "shared-limit-albums");
    assert!(tree(cx).contains("4 manual · 1 scheduled · 4 total"));
    click(cx, "allow-scheduled-search");
    assert!(tree(cx).contains("4 manual · 4 scheduled · 4 total"));
    click(cx, "edit-schedule");
    assert!(tree(cx).contains("You have unsaved changes in Cleanup."));
    pane.update_in(cx, |pane, window, cx| {
        pane.cleanup_mode_choice = crate::ScheduledCleanup::Both;
        pane.refresh_dirty(cx);
        pane.save_schedule(window, cx);
    });
    draw(cx);
    let scheduled = load_config_doc(&path).unwrap();
    assert_eq!(
        scheduled.search_trash.scheduled_cleanup,
        crate::ScheduledCleanup::Both
    );
    assert_eq!(
        scheduled.search_trash.include_albums,
        saved.search_trash.include_albums
    );
    click(cx, "edit-trash-rules");
    pane.update_in(cx, |pane, window, cx| pane.save(window, cx));
    draw(cx);
    let saved = load_config_doc(&path).unwrap();
    assert!(saved.search_trash.include_albums.is_none());
    assert!(saved.search_trash.scheduled_search_allow_all_albums);
    assert!(saved.search_trash.scheduled_archive_allow_all_albums);
    assert_eq!(
        saved.search_trash.scheduled_cleanup,
        crate::ScheduledCleanup::Both
    );
    click(cx, "collection-Receipts");
    click(cx, "library-revert");
    assert_eq!(load_config_doc(&path).unwrap(), saved);
    click(cx, "edit-keywords");
    assert!(tree(cx).contains("Edit custom filters"));
    click(cx, "edit-keywords");

    open(ConfigGroup::Performance, cx);
    let input = cx.debug_bounds("cpu_threads").unwrap();
    cx.simulate_click(
        point(input.center().x, input.bottom() - px(12.)),
        Modifiers::default(),
    );
    cx.simulate_keystrokes("x");
    draw(cx);
    click(cx, "library-save");
    pane.update(cx, |pane, _| {
        assert!(pane.library.iter().any(|d| d.error.is_some() && d.dirty))
    });
    assert_eq!(load_config_doc(&path).unwrap(), saved);
    open(ConfigGroup::Photos, cx);
    click(cx, "metadata-mode");
    let labels = tree(cx);
    assert!(labels.contains("Original metadata"));
    assert!(labels.contains("Weibo metadata"));
    click(cx, "library-option-Original metadata");
    assert_eq!(
        load_config_doc(&path).unwrap().metadata.mode,
        MetadataMode::Weibo
    );
    click(cx, "screening-mode");
    click(cx, "library-option-All photos");
    click(cx, "solo_only");
    pane.update_in(cx, |pane, window, cx| pane.save(window, cx));
    draw(cx);
    assert_eq!(
        load_config_doc(&path).unwrap().screening.mode,
        w2g_core::config_profiles::ScreeningMode::AllPhotos
    );
    // An All photos draft must not change the retained Faces only toggle.
    assert_eq!(
        load_config_doc(&path).unwrap().screening.solo_only,
        saved.screening.solo_only
    );
    assert_eq!(
        load_config_doc(&path).unwrap().metadata.mode,
        MetadataMode::Original
    );

    click(cx, "metadata-mode");
    click(cx, "library-option-Weibo metadata");
    pane.update_in(cx, |pane, window, cx| pane.save(window, cx));
    draw(cx);
    assert_eq!(
        load_config_doc(&path).unwrap().metadata.mode,
        MetadataMode::Weibo
    );
    open(ConfigGroup::Duplicates, cx);
    let range = format!("0–{} bits", w2g_core::constants::PIGEONHOLE_MAX_DISTANCE);
    assert!(tree(cx).contains(&range));
    assert!(cx.debug_bounds("check_remote_duplicates").is_none());
    assert!(
        crate::search_sections("check_remote_duplicates")
            .next()
            .is_none()
    );
    assert!(cx.debug_bounds("trash_displaced_duplicates").is_none());
    assert!(tree(cx).contains("After a better duplicate uploads successfully, eligible replaced photos move to Google Photos Trash."));
    click(cx, "library-add");
    click(cx, "library-revert");
    pane.update(cx, |pane, _| assert!(pane.is_dirty()));
    open(ConfigGroup::Performance, cx);
    click(cx, "library-revert");
    pane.update(cx, |pane, _| assert!(!pane.is_dirty()));
}

#[gpui::test]
fn duplicate_rules_explain_retirement_without_obsolete_toggle(cx: &mut gpui::TestAppContext) {
    let _locale = w2g_studio_core::locale::lock_component_locale_for_test();
    let tmp = tempfile::tempdir().unwrap();
    let path = tmp.path().join("config.toml");
    let original = "[safety]\ntrash_displaced_duplicates = false # legacy\n";
    std::fs::write(&path, original).unwrap();
    let runtime = DesktopRuntime::with_credential_store(
        tmp.path().to_owned(),
        path.clone(),
        tmp.path().join("state.sqlite3"),
        Arc::new(MemoryCredentialStore::default()),
        Arc::new(|| {}),
        Arc::new(|| {}),
    );
    cx.update(gpui_component::init);
    let (pane, cx) = cx.add_window_view(|window, cx| {
        let mut style = Style::current(cx);
        style.language = Language::En;
        style.reduce_motion = true;
        w2g_studio_core::theme::update(cx, style, window.appearance());
        SettingsPane::new(runtime, window, cx)
    });
    cx.simulate_resize(size(px(1200.), px(1600.)));
    cx.simulate_accessibility_activation();
    pane.update_in(cx, |pane, window, cx| {
        pane.open_section(Section::Library(ConfigGroup::Duplicates), window, cx)
    });
    let warning = "After a better duplicate uploads successfully, eligible replaced photos move to Google Photos Trash.";
    assert_ne!(Language::Vi.translate(warning), warning);
    for language in [Language::En, Language::Vi] {
        cx.update(|window, cx| {
            let mut style = Style::current(cx);
            style.language = language;
            w2g_studio_core::theme::update(cx, style, window.appearance());
        });
        draw(cx);
        let labels = cx
            .update(|window, _| window.debug_a11y_tree_json())
            .unwrap();
        assert!(labels.contains(language.translate(warning)), "{labels}");
        assert!(!labels.contains("Move replaced duplicates to Trash"));
        assert!(cx.debug_bounds("trash_displaced_duplicates").is_none());
        assert!(cx.debug_bounds("same_uid_threshold").is_some());
    }
    assert!(
        crate::search_sections("trash_displaced_duplicates")
            .next()
            .is_none()
    );
    assert!(
        crate::search_sections("replaced duplicates")
            .any(|section| { section == Section::Library(ConfigGroup::Duplicates) })
    );
    assert!(!pane.read_with(cx, |pane, _| pane.is_dirty()));
    assert_eq!(std::fs::read_to_string(&path).unwrap(), original);
}

#[gpui::test]
fn photo_modes_preserve_values_and_leave_an_invalid_draft_correctable(
    cx: &mut gpui::TestAppContext,
) {
    let _locale = w2g_studio_core::locale::lock_component_locale_for_test();
    let tmp = tempfile::tempdir().unwrap();
    let path = tmp.path().join("config.toml");
    let original = "[screening]\nmode = 'portrait'\nsolo_only = false\nface_confidence_threshold = 0.81\n[favorites]\nbest_photos = true\nmin_score = 88.0\n";
    std::fs::write(&path, original).unwrap();
    let runtime = DesktopRuntime::with_credential_store(
        tmp.path().to_owned(),
        path.clone(),
        tmp.path().join("state.sqlite3"),
        Arc::new(MemoryCredentialStore::default()),
        Arc::new(|| {}),
        Arc::new(|| {}),
    );
    cx.update(gpui_component::init);
    let (pane, cx) = cx.add_window_view(|window, cx| {
        let mut style = Style::current(cx);
        style.language = Language::En;
        style.reduce_motion = true;
        w2g_studio_core::theme::update(cx, style, window.appearance());
        SettingsPane::new(runtime, window, cx)
    });
    let receipts = std::rc::Rc::new(std::cell::RefCell::new(Vec::new()));
    let observed = std::rc::Rc::clone(&receipts);
    let _observe = cx.update(|_, app| {
        app.subscribe(&pane, move |_, event: &crate::NoticeEvent, _| {
            if let crate::NoticeEvent::Show(
                crate::NoticeSource::Library,
                crate::NoticeLevel::Success,
                crate::NoticeText::Label(key),
            ) = event
            {
                observed.borrow_mut().push(*key);
            }
        })
    });
    cx.simulate_resize(size(px(1200.), px(1600.)));
    cx.simulate_accessibility_activation();
    draw(cx);
    pane.update_in(cx, |p, window, cx| {
        p.open_section(Section::Library(ConfigGroup::Photos), window, cx)
    });
    let edit_number = |cx: &mut VisualTestContext, id: &'static str, keys: &str| {
        draw(cx);
        let bounds = cx.debug_bounds(id).unwrap();
        cx.simulate_click(
            point(bounds.center().x, bounds.bottom() - px(10.)),
            Modifiers::default(),
        );
        cx.simulate_keystrokes("ctrl-a");
        cx.simulate_keystrokes(keys);
        draw(cx);
    };
    edit_number(cx, "face_confidence_threshold", "x");
    click(cx, "screening-mode");
    click(cx, "library-option-All photos");
    click(cx, "library-save");
    assert!(pane.read_with(cx, |p, _| {
        p.library.iter().any(|d| d.error.is_some() && d.dirty)
    }));
    assert!(
        receipts.borrow().is_empty(),
        "invalid draft has no success receipt"
    );
    assert_eq!(std::fs::read_to_string(&path).unwrap(), original);
    edit_number(cx, "face_confidence_threshold", "0 . 8 1");
    click(cx, "metadata-mode");
    click(cx, "library-option-Original metadata");
    click(cx, "solo_only");
    click(cx, "best_photos");
    click(cx, "library-save");
    assert_eq!(*receipts.borrow(), ["Photo defaults saved."]);
    let tree = cx.update(|window, _| window.debug_a11y_tree_json().unwrap());
    assert!(
        !tree.contains("Changes saved"),
        "no duplicate inline receipt"
    );
    let saved = load_config_doc(&path).unwrap();
    assert!(!saved.screening.uses_face_screening());
    assert_eq!(saved.metadata.mode, MetadataMode::Original);
    assert!(!saved.screening.solo_only);
    assert!(saved.favorites.best_photos);
    assert_eq!(saved.favorites.min_score, 88.0);
    assert_eq!(saved.screening.face_confidence_threshold, 0.81);
    // Neither All photos + Weibo nor Faces only + Original permits automatic
    // favorites. Ordinary interaction must retain both saved controls.
    click(cx, "metadata-mode");
    click(cx, "library-option-Weibo metadata");
    click(cx, "best_photos");
    edit_number(cx, "min_score", "7 2");
    click(cx, "library-save");
    let saved = load_config_doc(&path).unwrap();
    assert_eq!(saved.metadata.mode, MetadataMode::Weibo);
    assert!(!saved.screening.uses_face_screening());
    assert!(
        saved.favorites.best_photos,
        "All photos must not edit favorites"
    );
    assert_eq!(saved.favorites.min_score, 88.0);

    click(cx, "screening-mode");
    click(cx, "library-option-Faces only");
    click(cx, "metadata-mode");
    click(cx, "library-option-Original metadata");
    click(cx, "best_photos");
    edit_number(cx, "min_score", "7 2");
    click(cx, "library-save");
    let saved = load_config_doc(&path).unwrap();
    assert!(saved.screening.uses_face_screening());
    assert_eq!(saved.metadata.mode, MetadataMode::Original);
    assert!(saved.favorites.best_photos);
    assert_eq!(saved.favorites.min_score, 88.0);

    // Faces + Weibo permits both controls. Even when the global default is
    // off, an opted-in album may inherit the edited global threshold.
    click(cx, "metadata-mode");
    click(cx, "library-option-Weibo metadata");
    click(cx, "best_photos");
    edit_number(cx, "min_score", "7 2");
    click(cx, "library-save");
    let saved = load_config_doc(&path).unwrap();
    assert!(saved.screening.uses_face_screening());
    assert_eq!(saved.metadata.mode, MetadataMode::Weibo);
    assert!(!saved.favorites.best_photos);
    assert_eq!(saved.favorites.min_score, 72.0);

    // Category labels do not change the stored route or draft identity.
    for query in [
        "Same UID distance",
        "Khoảng cách khi cùng UID",
        "khoang cach khi cung uid",
    ] {
        pane.update_in(cx, |pane, window, cx| {
            pane.settings
                .update(cx, |s, cx| s.set_query(query, window, cx))
        });
        draw(cx);
        assert_eq!(
            pane.read_with(cx, |p, _| p.visible_page.get()),
            Some(Section::Library(ConfigGroup::Duplicates))
        );
        assert!(cx.debug_bounds("same_uid_threshold").is_some());
    }
    // Kit filters by literal text. Its scoped Save row must follow the same
    // bilingual result, including the actual category prefix and punctuation.
    for (query, group) in [
        ("Photo rules · Defaults", ConfigGroup::Photos),
        ("Photo rules Defaults", ConfigGroup::Photos),
        ("Quy tắc ảnh · Mặc định", ConfigGroup::Photos),
        ("quy tac anh · mac dinh", ConfigGroup::Photos),
        ("Quy tắc ảnh Mặc định", ConfigGroup::Photos),
        ("quy tac anh mac dinh", ConfigGroup::Photos),
        ("System · Performance", ConfigGroup::Performance),
        ("System Performance", ConfigGroup::Performance),
        ("Hệ thống · Hiệu năng", ConfigGroup::Performance),
        ("Hệ thống Hiệu năng", ConfigGroup::Performance),
        ("he thong hieu nang", ConfigGroup::Performance),
    ] {
        pane.update_in(cx, |pane, window, cx| {
            pane.settings
                .update(cx, |s, cx| s.set_query(query, window, cx))
        });
        draw(cx);
        assert_eq!(
            pane.read_with(cx, |p, _| p.visible_page.get()),
            Some(Section::Library(group)),
            "{query}"
        );
        assert!(cx.debug_bounds("library-save").is_some(), "{query}");
    }
}
