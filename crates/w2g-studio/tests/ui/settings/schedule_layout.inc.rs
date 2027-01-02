#[gpui::test]
fn compact_and_standard_schedule_use_aligned_reachable_controls_in_both_languages(
    cx: &mut TestAppContext,
) {
    let _locale_guard = w2g_studio_core::locale::lock_component_locale_for_test();
    let (studio, cx, _home) = compact_settings(cx, Language::En).unwrap();
    cx.update(|window, _| window.activate_window());
    select_page(cx, Section::Schedule);
    let pane = studio
        .read_with(cx, |studio, _| studio.settings.clone())
        .unwrap();
    pane.update_in(cx, |pane, window, cx| {
        let mut app = fixture();
        app.schedule.auto_sync_enabled = true;
        app.schedule.auto_sync_interval_hours = 12;
        app.schedule.auto_sync_interval_start = Some("2027-02-03T12:34:00Z".into());
        app.schedule.auto_trash_enabled = true;
        app.schedule.auto_trash_times = vec!["08:30".into(), "21:00".into()];
        app.schedule.live_watch_enabled = true;
        app.live_watch.enabled = true;
        pane.bind_schedule_for_test(&app.schedule, window, cx);
        pane.app = Some(app);
        pane.refresh_dirty_for_test(cx);
        cx.notify();
    });

    for language in [Language::En, Language::Vi] {
        cx.update(|window, app| {
            studio.update(app, |studio, cx| {
                let mut style = Style::current(cx);
                style.language = language;
                // Use the largest supported text size at both desktop presets.
                style.size = 18;
                studio.change_style(style, window, cx);
            });
        });
        for (width, height) in [(960., 560.), (1280., 720.)] {
            cx.simulate_resize(size(px(width), px(height)));
            redraw(cx);
            let clip = cx.debug_bounds("scrollbar-overlay").unwrap();
            let workspace = cx.debug_bounds("settings-workspace").unwrap();
            // A wheel event over a nested status area belongs to that area's
            // scrollbar. Scroll from the form's padding to test its own clip.
            let gutter = point(clip.left() + px(6.), clip.center().y);
            scroll_at(cx, gutter, 2000.);
            let bounds = |cx: &mut VisualTestContext, id: &'static str| {
                let bounds = cx
                    .debug_bounds(id)
                    .unwrap_or_else(|| panic!("missing {id} at {width}x{height} {language:?}"));
                assert!(
                    bounds.left() >= clip.left()
                        && bounds.right() <= clip.right()
                        && bounds.size.height > px(0.),
                    "{id} at {width}x{height} {language:?}: {bounds:?} outside {clip:?}",
                );
                bounds
            };
            let controls = [
                "settings-watch-switch",
                "timer-0",
                "watch-check",
                "sync-toggle-frequency",
                "sync-toggle-run-now",
                "timer-2",
                "sync-toggle-start-input",
                "cleanup-toggle-frequency",
                "cleanup-toggle-run-now",
                "edit-trash-rules",
                "cleanup-toggle-daily-list",
                "timer-3",
                "cleanup-toggle-add-time",
                "settings-include-archive",
            ]
            .map(|id| (id, bounds(cx, id)));

            let find = |id| controls.iter().find(|(key, _)| *key == id).unwrap().1;
            let consistent = |left, right| {
                let left = find(left);
                let right = find(right);
                assert!(
                    (left.size.height - right.size.height).abs() <= px(1.)
                        && (left.center().y - right.center().y).abs() <= px(1.)
                        && left.right() <= right.left(),
                    "{width}x{height} {language:?}: mismatched neighbors {left:?}, {right:?}"
                );
            };
            let rem = cx.update(|window, _| window.rem_size());
            for id in ["timer-0", "timer-2", "sync-toggle-start-input"] {
                assert!(find(id).size.width <= rem * 6. + px(1.), "oversized {id}");
            }
            consistent("timer-3", "cleanup-toggle-add-time");
            // A narrow form may wrap whole fields, but may not overlap or
            // stagger the input baselines when they do share a row.
            for (left, right) in [
                ("timer-2", "sync-toggle-start-input"),
                ("cleanup-toggle-daily-list", "timer-3"),
            ] {
                let left = find(left);
                let right = find(right);
                assert_eq!(left.size.height, right.size.height);
                assert!(
                    left.bottom() <= right.top()
                        || (left.right() <= right.left()
                            && (left.bottom() - right.bottom()).abs() <= px(1.)),
                    "{width}x{height} {language:?}: field order {left:?}, {right:?}"
                );
            }
            let search = bounds(cx, "settings-cleanup-search");
            let edit = find("edit-trash-rules");
            assert!(search.bottom() <= edit.top() || search.right() <= edit.left());
            assert!(edit.bottom() <= find("settings-include-archive").top());
            let watch = bounds(cx, "watch-check");
            let sync_run = bounds(cx, "sync-toggle-run-now");
            let cleanup_run = bounds(cx, "cleanup-toggle-run-now");
            for command in [sync_run, cleanup_run] {
                assert!((watch.size.height - command.size.height).abs() <= px(1.));
            }
            assert!((watch.right() - sync_run.right()).abs() <= px(1.));
            assert!((watch.right() - cleanup_run.right()).abs() <= px(1.));

            let footer = ["settings-save-schedule", "settings-revert-schedule"]
                .map(|id| cx.debug_bounds(id).unwrap());
            for command in footer {
                assert!(command.top() >= clip.bottom() - px(1.));
                assert!(workspace.contains(&command.center()));
            }
            // Every actual control can be scrolled completely into the viewport,
            // without the sticky footer moving across it or the rail disappearing.
            let mut rendered = String::new();
            for (id, _) in controls {
                let control = bounds(cx, id);
                if control.intersect(&clip) != control {
                    scroll_at(
                        cx,
                        gutter,
                        f32::from(clip.center().y - control.center().y),
                    );
                }
                let control = bounds(cx, id);
                assert_eq!(
                    control.intersect(&clip),
                    control,
                    "{id} remains clipped at {width}x{height} {language:?}"
                );
                assert_eq!(cx.debug_bounds("settings-save-schedule"), Some(footer[0]));
                assert_eq!(cx.debug_bounds("settings-revert-schedule"), Some(footer[1]));
                assert!(cx.debug_bounds("studio-rail").is_some());
                rendered.push_str(&tree(cx).unwrap());
            }

            for label in [
                "Sync frequency",
                "Cleanup frequency",
                "Also move archived uploads to Trash",
                "Sync start time (HH:mm)",
                "Daily cleanup times",
            ] {
                assert!(
                    rendered.contains(language.translate(label)),
                    "missing {language:?} label {label} at {width}x{height}"
                );
            }
            assert!(
                !pane.read_with(cx, |pane, _| pane.schedule_dirty),
                "layout, localization and scrolling must not edit the draft"
            );
            eprintln!(
                "schedule {width}x{height} {language:?}: clip {clip:?}; \
                 footer {footer:?}; controls {controls:?}"
            );
        }
    }
    // The real Settings sidebar keyboard traversal still reaches the final page.
    select_page(cx, Section::Storage);
    assert!(cx.debug_bounds("settings-storage-content").is_some());
}
