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
    assert!(tree(cx).contains("You have unsaved changes in Trash rules."));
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
    assert_ne!(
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
    click(cx, "trash_displaced_duplicates");
    click(cx, "library-save");
    assert!(
        load_config_doc(&path)
            .unwrap()
            .safety
            .trash_displaced_duplicates
    );
    click(cx, "library-add");
    click(cx, "library-revert");
    pane.update(cx, |pane, _| assert!(pane.is_dirty()));
    open(ConfigGroup::Performance, cx);
    click(cx, "library-revert");
    pane.update(cx, |pane, _| assert!(!pane.is_dirty()));
}
