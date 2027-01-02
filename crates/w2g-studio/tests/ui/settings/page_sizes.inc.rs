#[gpui::test]
fn all_settings_pages_fit_their_fields_and_keep_a_common_action_lane(cx: &mut TestAppContext) {
    use w2g_desktop::config_service::ConfigGroup::*;
    let _locale = w2g_studio_core::locale::lock_component_locale_for_test();
    let (studio, cx, _home) = compact_settings(cx, Language::En).unwrap();

    for (language, width, height) in [
        (Language::En, 960., 560.),
        (Language::Vi, 960., 560.),
        (Language::En, 1600., 900.),
        (Language::Vi, 1600., 900.),
    ] {
        cx.update(|window, app| {
            studio.update(app, |studio, cx| {
                let mut style = Style::current(cx);
                style.language = language;
                studio.change_style(style, window, cx);
            })
        });
        cx.simulate_resize(size(px(width), px(height)));
        redraw(cx);
        let rem = cx.update(|w, _| w.rem_size());
        let mut previous_footer = None;
        for section in Section::ALL {
            select_page(cx, section);
            let workspace = cx.debug_bounds("settings-workspace").unwrap();
            let clip = cx.debug_bounds("scrollbar-overlay").unwrap();
            let bounds = |cx: &mut VisualTestContext, id: &'static str| {
                cx.debug_bounds(id)
                    .unwrap_or_else(|| panic!("{section:?}: missing {id}"))
            };
            let fields: &[&str] = match section {
                Section::General if cfg!(windows) => {
                    &["settings-at-login", "settings-close-to-tray"]
                }
                Section::General => &["settings-general-content"],
                Section::Appearance => &["style-color-scheme", "style-text-size-picker"],
                Section::Connections => &["settings-connections-content"],
                Section::Schedule => &["timer-0", "watch-check"],
                Section::Library(Search) => &[
                    "collection-Receipts",
                    "collection-Screenshots & recordings",
                    "collection-Books & magazines",
                    "library-add",
                ],
                Section::Library(Photos) => &["screening-mode", "min_score-input", "aspect_ratios"],
                Section::Library(Duplicates) => {
                    &["same_uid_threshold-input", "cross_uid_threshold-input"]
                }
                Section::Library(Performance) => {
                    &["cpu_threads-input", "inference-device", "feed_group_id"]
                }
                Section::Storage => &[
                    "settings-storage-content",
                    "settings-copy-diagnostics",
                    "studio-update-check",
                ],
            };
            for &id in fields {
                let field = bounds(cx, id);
                assert!(
                    field.left() >= clip.left()
                        && field.right() <= clip.right()
                        && field.size.height > px(0.)
                        && field.size.width > px(0.),
                    "{section:?} {language:?} {width}px: {id} {field:?} outside {clip:?}"
                );
                if matches!(id, "feed_group_id" | "aspect_ratios") {
                    let max_rems = if id == "feed_group_id" { 15. } else { 24. };
                    assert!(
                        field.size.width <= rem * max_rems + px(1.),
                        "{id}: {field:?}"
                    );
                }
                eprintln!("{section:?} {language:?} {width}px: {id} {field:?}");
            }
            if section == Section::Library(Search) {
                let first = bounds(cx, "collection-Screenshots & recordings");
                let second = bounds(cx, "collection-Books & magazines");
                // The first VI label wraps at the maximum text size. Checkbox rows
                // align at their starts rather than centering the shorter neighbor.
                assert!(
                    (first.right() <= second.left() && first.top() == second.top())
                        || first.bottom() <= second.top(),
                    "{language:?}: {first:?} {second:?}"
                );
            }
            if let Section::Library(_) | Section::Schedule = section {
                let (save, revert) = if section == Section::Schedule {
                    ("settings-save-schedule", "settings-revert-schedule")
                } else {
                    ("library-save", "library-revert")
                };
                let (save, revert) = (bounds(cx, save), bounds(cx, revert));
                assert!(workspace.contains(&save.center()) && workspace.contains(&revert.center()));
                assert_eq!(save.size.height, revert.size.height);
                assert_eq!(save.top(), revert.top());
                assert!(save.right() < revert.left() && save.top() >= clip.bottom() - px(1.));
                if let Some(previous) = previous_footer {
                    assert_eq!(
                        save.origin, previous,
                        "{section:?}: footer moved between pages"
                    );
                }
                previous_footer = Some(save.origin);
            }
            // Short numbers and clocks must not stretch like long GPU names or file paths.
            if let Some(id) = match section {
                Section::Schedule => Some("timer-0"),
                Section::Library(Photos) => Some("min_score-input"),
                Section::Library(Duplicates) => Some("same_uid_threshold-input"),
                Section::Library(Performance) => Some("cpu_threads-input"),
                _ => None,
            } {
                assert!(
                    bounds(cx, id).size.width <= rem * 6. + px(1.),
                    "{section:?}: {id}"
                );
            }
        }
    }
}
