use super::*;
use gpui::{Modifiers, MouseButton};
use w2g_core::config_profiles::AlbumEntry;
use w2g_core::credentials::MemoryCredentialStore;

const HANOI: &str = "Mùa thu A Hà Nội";
const HUE: &str = "Mùa thu B Huế";
const THIRD: &str = "Mùa thu C Sài Gòn";
const DALAT: &str = "Vườn Đà Lạt";

type PickerFixture<'a> = (
    tempfile::TempDir,
    Entity<StudioRoot>,
    Entity<PhotosPane>,
    &'a mut VisualTestContext,
);

fn fixture(cx: &mut TestAppContext) -> PickerFixture<'_> {
    let temp = tempfile::tempdir().expect("isolated Photos picker fixture");
    let path = temp.path().join("state.sqlite3");
    let db = w2g_db::SyncDatabase::open(&path).expect("create fixture db");
    for (title, uid) in [(HANOI, "31001"), (HUE, "31002"), (DALAT, "31003")] {
        db.albums
            .upsert_album_entry(None, AlbumEntry::new(title, vec![uid.to_owned()]))
            .expect("seed a configured album and account");
    }
    drop(db);
    let runtime = offline_runtime(DesktopRuntime::with_credential_store(
        temp.path().to_path_buf(),
        temp.path().join("config.toml"),
        path,
        Arc::new(MemoryCredentialStore::default()),
        Arc::new(|| {}),
        Arc::new(|| {}),
    ));
    cx.update(StudioRoot::init_kit);
    let (root, cx) = cx.add_window_view(|window, cx| StudioRoot::in_kit(runtime, true, window, cx));
    let studio = root
        .read_with(cx, |root, _| StudioRoot::entity(root))
        .expect("mount Studio inside Kit");
    cx.simulate_resize(size(px(1440.), px(800.)));
    cx.simulate_accessibility_activation();
    cx.update(|window, app| {
        window.activate_window();
        studio.update(app, |studio, cx| {
            studio.navigate(StudioRoute::Workspace(Workspace::Photos), window, cx);
        });
    });
    cx.run_until_parked();
    let pane = studio.read_with(cx, |studio, _| {
        studio.photos.clone().expect("mount Photos with test data")
    });
    pane.read_with(cx, |pane, _| {
        assert_eq!(pane.picker_choices, PickerChoices::Ready);
    });
    (temp, studio, pane, cx)
}

fn open(cx: &mut VisualTestContext, picker: Picker) {
    let trigger = cx.debug_bounds(picker.id()).expect("render stock picker");
    cx.simulate_click(trigger.center(), Modifiers::default());
    cx.run_until_parked();
    cx.update(|window, app| window.draw(app).clear(app));
}

fn type_query(cx: &mut VisualTestContext, query: &str) {
    cx.simulate_input(query);
    cx.run_until_parked();
    cx.update(|window, app| window.draw(app).clear(app));
}

fn update_roster(
    pane: &Entity<PhotosPane>,
    cx: &mut VisualTestContext,
    edit: impl FnOnce(&mut PhotosPane),
) {
    pane.update(cx, |pane, cx| {
        edit(pane);
        pane.picker_choices_revision = pane.picker_choices_revision.wrapping_add(1);
        cx.notify();
    });
    cx.update(|window, app| window.draw(app).clear(app));
    cx.run_until_parked();
}

fn query(pane: &Entity<PhotosPane>, cx: &mut VisualTestContext, picker: Picker) -> SharedString {
    pane.read_with(cx, |pane, app| {
        pane.pickers.states[picker.index()].read(app).query(app)
    })
}

#[gpui::test]
fn keyboard_keeps_the_highlighted_match_during_roster_refresh(cx: &mut TestAppContext) {
    let (_temp, studio, pane, cx) = fixture(cx);
    open(cx, Picker::Account);
    type_query(cx, "31003");
    assert_eq!(query(&pane, cx, Picker::Account).as_ref(), "31003");
    studio.read_with(cx, |studio, _| {
        assert_eq!(studio.page, Workspace::Photos);
    });
    cx.simulate_keystrokes("enter");
    cx.run_until_parked();
    pane.read_with(cx, |pane, _| assert_eq!(pane.filters.uid, "31003"));
    let trigger = pane.read_with(cx, |pane, _| pane.pickers.triggers[1].clone());
    assert!(cx.update(|window, _| trigger.is_focused(window)));

    open(cx, Picker::Album);
    type_query(cx, "mua thu");
    assert!(
        cx.debug_bounds("photos-picker-choice-Mùa thu A Hà Nội")
            .is_some()
    );
    assert!(
        cx.debug_bounds("photos-picker-choice-Mùa thu B Huế")
            .is_some()
    );
    cx.simulate_keystrokes("down");
    update_roster(&pane, cx, |pane| {
        let mut extra = pane.albums[0].clone();
        THIRD.clone_into(&mut extra.album_name);
        pane.albums.push(extra);
    });
    assert_eq!(query(&pane, cx, Picker::Album).as_ref(), "mua thu");
    assert!(
        cx.debug_bounds("photos-picker-choice-Mùa thu C Sài Gòn")
            .is_none()
    );

    // Enter must use the highlighted second match, not reset to the first.
    cx.simulate_keystrokes("enter");
    cx.run_until_parked();
    pane.read_with(cx, |pane, _| {
        assert_eq!(pane.filters.album, HUE);
        assert!(
            pane.filters.uid.is_empty(),
            "clear accounts outside the chosen album"
        );
    });

    open(cx, Picker::Album);
    type_query(cx, "mua thu c");
    assert!(
        cx.debug_bounds("photos-picker-choice-Mùa thu C Sài Gòn")
            .is_some()
    );
    cx.simulate_keystrokes("escape");
    cx.run_until_parked();
    pane.read_with(cx, |pane, _| assert_eq!(pane.filters.album, HUE));
    let trigger = pane.read_with(cx, |pane, _| pane.pickers.triggers[0].clone());
    assert!(cx.update(|window, _| trigger.is_focused(window)));

    // The picker only excludes bare numbers while focused. The explicit
    // Alt shortcut still navigates, and bare numbers still work outside it.
    cx.simulate_keystrokes("alt-1");
    studio.read_with(cx, |studio, _| {
        assert_eq!(studio.page, Workspace::Dashboard);
    });
    cx.simulate_keystrokes("2");
    studio.read_with(cx, |studio, _| {
        assert_eq!(studio.page, Workspace::Photos);
    });
}

#[gpui::test]
fn filter_popups_are_compact_without_shrinking_the_toolbar(cx: &mut TestAppContext) {
    use gpui_component::ActiveTheme as _;

    let _locale = locale::lock_component_locale_for_test();
    let (_temp, _studio, _pane, cx) = fixture(cx);
    for (width, height, font) in [(640., 480., 18), (960., 560., 18), (1440., 900., 16)] {
        cx.simulate_resize(size(px(width), px(height)));
        cx.update(|window, app| {
            let mut style = Style::current(app);
            style.size = font;
            style.language = Language::Vi;
            style.reduce_motion = true;
            theme::update(app, style, window.appearance());
        });
        cx.run_until_parked();
        let (rem, scale) = cx.update(|window, _| (window.rem_size(), window.scale_factor()));
        let filter = cx.debug_bounds("photos-filter-group").unwrap();
        let view = cx.debug_bounds("photos-view-group").unwrap();
        assert!(!filter.intersects(&view), "toolbar groups must not overlap");
        if width >= 960. {
            // The filter controls stay together and sort/count/fullscreen stay
            // together. At a compact width the whole group may wrap, rather
            // than clipping labels or squeezing individual controls.
            for (group, selectors) in [
                (
                    filter,
                    ["photos-album", "photos-account", "photos-status"].as_slice(),
                ),
                (
                    view,
                    ["photos-sort", "photos-query-tools", "photos-fullscreen"].as_slice(),
                ),
            ] {
                for selector in selectors {
                    let control = cx.debug_bounds(selector).unwrap();
                    assert_eq!(group.intersect(&control), control, "{selector}");
                    assert!(
                        f32::from(control.center().y - group.center().y).abs() <= 1.,
                        "{selector} must stay with its group at {width}px"
                    );
                }
            }
        }
        if width == 1440. {
            assert!(
                f32::from(filter.center().y - view.center().y).abs() <= 1.,
                "both groups fit one row at a wide viewport"
            );
        }
        if width == 640. {
            assert!(
                view.top() >= filter.bottom(),
                "small-screen fallback should wrap the view group below the filters"
            );
        }
        for (id, option, max_width) in [
            ("photos-album", "photos-picker-all", 14.),
            ("photos-account", "photos-picker-all", 14.),
            ("photos-status", "photos-status-option-all", 12.),
            ("photos-sort", "photos-sort-option-newest", 10.5),
        ] {
            let trigger = cx.debug_bounds(id).unwrap();
            assert_eq!(trigger.size.height, rem * 2., "{id}");
            // Preserve room for the full default Vietnamese label at 18px;
            // on the minimum viewport the flex row wraps rather than clipping controls.
            let min_rems = if id == "photos-sort" { 8.25 } else { 8. };
            assert!(trigger.size.width >= rem * min_rems, "{id}: {trigger:?}");
            assert!(
                trigger.left() >= px(0.) && trigger.right() <= px(width),
                "{id}: {trigger:?}"
            );

            cx.simulate_click(trigger.center(), Modifiers::none());
            cx.run_until_parked();
            // Kit measures the menu on one frame and fits its scrollable items
            // on a later frame when neither side initially has enough room.
            for _ in 0..3 {
                crate::advance_motion(cx, 32);
                cx.update(|window, app| window.draw(app).clear(app));
            }
            let row = cx.debug_bounds(option).unwrap().scale(scale);
            let trigger = trigger.scale(scale);
            let menu = cx.update(|window, app| {
                let surfaces: Vec<_> = window.painted_quads().into_iter()
                    .filter(|q| q.background.as_solid() == Some(app.theme().popover))
                    .map(|q| q.bounds)
                    .collect();
                surfaces.iter().copied()
                    .find(|bounds| bounds.contains(&row.center()) && bounds.size.width >= trigger.size.width && bounds.size.width <= (rem * max_width).scale(scale))
                    .unwrap_or_else(|| panic!("{id} at {width}px: no menu containing row {row:?}, trigger {trigger:?}, surfaces {surfaces:?}"))
            });
            let gap = if menu.top() >= trigger.bottom() {
                menu.top() - trigger.bottom()
            } else {
                trigger.top() - menu.bottom()
            };
            assert!(
                (gap.0 - px(6.).scale(scale).0).abs() <= px(2.).scale(scale).0
                    && menu.left() <= trigger.center().x
                    && menu.right() >= trigger.center().x,
                "{id} at {width}px: menu {menu:?} must remain anchored to {trigger:?}, gap {gap:?}"
            );
            assert!(
                menu.size.width >= trigger.size.width
                    && menu.size.width <= (rem * max_width).scale(scale),
                "{id}: {menu:?}"
            );
            cx.simulate_keystrokes("escape");
            cx.run_until_parked();
            assert!(cx.debug_bounds(option).is_none());
        }
    }
}

#[gpui::test]
fn wrapped_account_rows_stay_stable_until_a_large_roster_reopens(cx: &mut TestAppContext) {
    let (_temp, _studio, pane, cx) = fixture(cx);
    cx.simulate_resize(size(px(960.), px(560.)));
    cx.run_until_parked();
    update_roster(&pane, cx, |pane| {
        pane.users.retain(|user| user.uid == "31001");
        pane.users[0].screen_name = Some(
            "A shared account with a long display name that pushes the UID onto another line"
                .into(),
        );
    });
    let account_row = |cx: &mut VisualTestContext| {
        cx.debug_bounds("photos-picker-choice-31001")
            .expect("visible account row")
    };
    let trigger = cx.debug_bounds("photos-account").expect("account trigger");
    open(cx, Picker::Account);
    let single = cx.debug_bounds("photos-picker-all").expect("all accounts");
    let wrapped = account_row(cx);
    assert!(wrapped.size.height > single.size.height);
    assert!(wrapped.top() >= single.bottom());

    let mut target = wrapped.center();
    target.y = wrapped.bottom() - px(2.);
    cx.simulate_mouse_move(target, None, Modifiers::none());
    cx.simulate_mouse_down(target, MouseButton::Left, Modifiers::none());
    update_roster(&pane, cx, |pane| {
        let mut extra = pane.users[0].clone();
        extra.screen_name = Some("Zed".into());
        for n in 0..100 {
            extra.uid = format!("4{n:04}");
            pane.users.push(extra.clone());
        }
    });
    assert_eq!(account_row(cx), wrapped);
    cx.simulate_mouse_up(target, MouseButton::Left, Modifiers::none());
    cx.run_until_parked();
    pane.read_with(cx, |pane, _| assert_eq!(pane.filters.uid, "31001"));
    let selected = cx.debug_bounds("photos-account").expect("selected account");
    assert_eq!(selected.size, trigger.size);

    open(cx, Picker::Account);
    assert_eq!(account_row(cx).size.height, single.size.height);
}

#[gpui::test]
fn pointer_release_does_not_pick_the_replacement_row(cx: &mut TestAppContext) {
    let (_temp, _studio, pane, cx) = fixture(cx);
    open(cx, Picker::Account);
    type_query(cx, "3100");
    assert_eq!(query(&pane, cx, Picker::Account).as_ref(), "3100");
    let row = cx
        .debug_bounds("photos-picker-choice-31001")
        .expect("first match");
    let target = row.center();
    let modifiers = Modifiers::default();
    cx.simulate_mouse_move(target, None, modifiers);
    cx.simulate_mouse_down(target, MouseButton::Left, modifiers);
    update_roster(&pane, cx, |pane| {
        let mut extra = pane.users[0].clone();
        "31000".clone_into(&mut extra.uid);
        extra.screen_name = None;
        pane.users.push(extra);
    });
    assert_eq!(cx.debug_bounds("photos-picker-choice-31001"), Some(row));
    assert!(cx.debug_bounds("photos-picker-choice-31000").is_none());
    cx.simulate_mouse_up(target, MouseButton::Left, modifiers);
    cx.run_until_parked();
    pane.read_with(cx, |pane, _| assert_eq!(pane.filters.uid, "31001"));

    open(cx, Picker::Account);
    type_query(cx, "3100");
    assert!(cx.debug_bounds("photos-picker-choice-31000").is_some());
    let removed = cx
        .debug_bounds("photos-picker-choice-31002")
        .expect("visible match");
    let target = removed.center();
    cx.simulate_mouse_move(target, None, modifiers);
    cx.simulate_mouse_down(target, MouseButton::Left, modifiers);
    update_roster(&pane, cx, |pane| {
        pane.users.retain(|user| user.uid != "31002");
    });
    cx.simulate_mouse_up(target, MouseButton::Left, modifiers);
    cx.run_until_parked();
    pane.read_with(cx, |pane, _| assert_eq!(pane.filters.uid, "31001"));

    open(cx, Picker::Account);
    type_query(cx, "31002");
    assert_eq!(query(&pane, cx, Picker::Account).as_ref(), "31002");
    assert!(cx.debug_bounds("photos-picker-choice-31002").is_none());
    assert!(cx.debug_bounds("photos-picker-all").is_none());
}

#[gpui::test]
fn focus_leaving_the_picker_discards_uncommitted_search(cx: &mut TestAppContext) {
    let (_temp, _studio, pane, cx) = fixture(cx);
    open(cx, Picker::Album);
    type_query(cx, "ha noi");
    cx.simulate_keystrokes("enter");
    cx.run_until_parked();
    pane.read_with(cx, |pane, _| assert_eq!(pane.filters.album, HANOI));

    open(cx, Picker::Album);
    type_query(cx, "vuon da lat");
    assert_eq!(query(&pane, cx, Picker::Album).as_ref(), "vuon da lat");
    assert!(
        cx.debug_bounds("photos-picker-choice-Vườn Đà Lạt")
            .is_some()
    );
    assert!(cx.debug_bounds("photos-picker-all").is_none());
    let (account, scope) = pane.read_with(cx, |pane, _| {
        (
            pane.pickers.triggers[Picker::Account.index()].clone(),
            pane.pickers.scopes[Picker::Album.index()].clone(),
        )
    });
    assert!(cx.update(|window, app| scope.contains_focused(window, app)));
    cx.update(|window, app| {
        account.focus(window, app);
        // GPUI dispatches the stock control's blur on the next focused frame.
        window.draw(app).clear(app);
    });
    cx.run_until_parked();
    assert!(cx.update(|window, _| account.is_focused(window)));
    pane.read_with(cx, |pane, app| {
        let state = pane.pickers.states[0].read(app);
        assert_eq!(
            gpui::Focusable::focus_handle(state, app),
            pane.pickers.triggers[0]
        );
    });
    assert!(query(&pane, cx, Picker::Album).is_empty());
    pane.read_with(cx, |pane, _| assert_eq!(pane.filters.album, HANOI));

    open(cx, Picker::Album);
    assert!(query(&pane, cx, Picker::Album).is_empty());
    assert!(cx.debug_bounds("photos-picker-all").is_some());
    assert!(
        cx.debug_bounds("photos-picker-choice-Mùa thu B Huế")
            .is_some()
    );
}

#[gpui::test]
fn retry_choices_uses_one_stable_control_for_keyboard_and_pointer(cx: &mut TestAppContext) {
    let _locale = locale::lock_component_locale_for_test();
    let (_temp, _studio, pane, cx) = fixture(cx);
    cx.simulate_resize(size(px(960.), px(560.)));
    cx.update(|window, app| {
        let mut style = Style::current(app);
        style.language = Language::Vi;
        style.size = 18;
        theme::update(app, style, window.appearance());
        app.refresh_windows();
    });
    cx.run_until_parked();
    crate::advance_motion(cx, 180);
    let bounds = |cx: &mut VisualTestContext| {
        ["photos-album", "photos-account", "photos-picker-retry-slot"]
            .map(|id| cx.debug_bounds(id).expect("stable filter geometry"))
    };
    let settled = bounds(cx);
    let (album, account, retry) = pane.read_with(cx, |pane, _| {
        (
            pane.pickers.triggers[0].clone(),
            pane.pickers.triggers[1].clone(),
            pane.pickers.retry_focus.clone(),
        )
    });

    for input in ["enter", "f5", "click"] {
        update_roster(&pane, cx, |pane| {
            pane.picker_choices = PickerChoices::Unavailable;
        });
        assert_eq!(bounds(cx), settled);
        let before = pane.read_with(cx, |pane, _| pane.query_id);
        cx.update(|window, app| account.focus(window, app));
        if input == "enter" {
            open(cx, Picker::Account);
            cx.simulate_keystrokes("escape");
            cx.run_until_parked();
            assert!(cx.update(|window, _| account.is_focused(window)));
            // Reach Retry with ordinary traversal after leaving the failed popup.
            for _ in 0..3 {
                cx.simulate_keystrokes("tab");
                if cx.update(|window, _| retry.is_focused(window)) {
                    break;
                }
            }
            assert!(cx.update(|window, _| retry.is_focused(window)));
            cx.simulate_keystrokes("enter");
            cx.simulate_event(gpui::KeyUpEvent {
                keystroke: gpui::Keystroke::parse("enter").expect("valid Enter event"),
            });
        } else if input == "f5" {
            cx.simulate_mouse_move(settled[2].center(), None, Modifiers::none());
            cx.executor()
                .advance_clock(std::time::Duration::from_secs(1));
            cx.run_until_parked();
            cx.update(|window, app| window.draw(app).clear(app));
            assert!(cx.debug_bounds("kbd:F5").is_some());
            cx.simulate_keystrokes("f5");
        } else {
            let retry = cx
                .debug_bounds("photos-picker-retry")
                .expect("clickable Retry");
            cx.simulate_click(retry.center(), Modifiers::none());
        }
        cx.run_until_parked();
        pane.read_with(cx, |pane, _| {
            assert_eq!(pane.query_id, before.wrapping_add(1));
            assert_eq!(pane.picker_choices, PickerChoices::Ready);
        });
        assert_eq!(bounds(cx), settled);
        assert!(cx.debug_bounds("photos-picker-retry").is_none());
        if input == "enter" {
            assert!(cx.update(|window, _| album.is_focused(window)));
        }
    }
}

#[gpui::test]
fn deferred_picker_feedback_uses_the_studio_language(cx: &mut TestAppContext) {
    let _locale = locale::lock_component_locale_for_test();
    let (_temp, _studio, pane, cx) = fixture(cx);
    cx.update(|window, app| {
        let mut style = Style::current(app);
        style.language = Language::Vi;
        theme::update(app, style.clone(), window.appearance());
        style.language = Language::En;
        theme::update(app, style.clone(), window.appearance());
        // Leave English as the thread's fallback while this App paints in Vietnamese.
        let _outside_photos = paint_scope(app);
        style.language = Language::Vi;
        theme::update(app, style, window.appearance());
        app.refresh_windows();
    });
    let tree = |cx: &mut VisualTestContext| {
        assert_eq!(language(), Language::En);
        cx.update(|window, app| {
            window.draw(app).clear(app);
            window.debug_a11y_tree_json().expect("read picker labels")
        })
    };

    open(cx, Picker::Album);
    type_query(cx, "no such album");
    let empty = tree(cx);
    assert!(empty.contains("Không có lựa chọn phù hợp."));
    assert!(!empty.contains("No matching choices."));

    cx.simulate_keystrokes("escape");
    cx.run_until_parked();
    pane.read_with(cx, |pane, _| {
        let snapshot = pane.pickers.snapshots[0]
            .as_ref()
            .expect("closed picker snapshot");
        assert_eq!(snapshot.language, Language::Vi);
    });
    update_roster(&pane, cx, |pane| {
        pane.picker_choices = PickerChoices::Unavailable;
    });
    let toolbar = tree(cx);
    assert!(toolbar.contains("Thử tải lại"));
    assert!(!toolbar.contains("Retry choices"));
    open(cx, Picker::Album);
    let failed = tree(cx);
    assert!(failed.contains("Không tải được tùy chọn lọc."));
    assert!(!failed.contains("Could not load filter options."));
}

#[gpui::test]
fn input_audit_picker_feedback_matches_populated_row_metrics(cx: &mut TestAppContext) {
    let _locale = locale::lock_component_locale_for_test();
    let (_temp, _studio, _pane, cx) = fixture(cx);
    for (width, language, font) in [(1440., Language::En, 16), (960., Language::Vi, 18)] {
        cx.simulate_resize(size(px(width), px(700.)));
        cx.update(|window, app| {
            let mut style = Style::current(app);
            style.language = language;
            style.size = font;
            theme::update(app, style, window.appearance());
        });
        cx.run_until_parked();
        open(cx, Picker::Album);
        let row = cx
            .debug_bounds("photos-picker-all")
            .expect("populated label");
        type_query(cx, "sda");
        let empty = cx.debug_bounds("photos-picker-status").expect("no match");
        // A narrow, translated empty message can legitimately wrap. Measure the
        // line count at the result rows' Kit small-text size, not at the
        // observed empty-state height: this still detects a larger default font.
        let (padding, lines) = cx.update(|window, _| {
            let rem = window.rem_size();
            let label = language.translate("No matching choices.");
            let shaped = window
                .text_system()
                .shape_text(
                    label.into(),
                    rem * 0.875,
                    &[window.text_style().to_run(label.len())],
                    Some(empty.size.width - rem),
                    None,
                )
                .expect("shape the status text at the result font");
            (rem * 0.5, 1 + shaped[0].wrap_boundaries.len())
        });
        assert_eq!(
            empty.size.height - padding,
            row.size.height * lines as f32,
            "feedback and result labels at {font}px"
        );
        cx.simulate_keystrokes("escape");
        cx.run_until_parked();
    }
}

#[gpui::test]
fn input_audit_picker_search_matches_choices_not_photo_errors(cx: &mut TestAppContext) {
    use w2g_core::models::PhotoStatus;
    use w2g_db::records::{PhotoRecord, PostRecord};

    let (temp, _studio, pane, cx) = fixture(cx);
    let db = w2g_db::SyncDatabase::open(temp.path().join("state.sqlite3")).unwrap();
    let mut with_error = PhotoRecord::new("timeout", "post", PhotoStatus::Failed);
    with_error.last_error = Some("timeout".to_owned());
    db.photos
        .record_batch_sync(
            "31001",
            1,
            &["post"],
            &[
                with_error,
                PhotoRecord::new("ok", "post", PhotoStatus::Uploaded),
            ],
            Some(HANOI),
            &[PostRecord::new("post")],
        )
        .unwrap();
    drop(db);
    pane.update_in(cx, |pane, window, cx| pane.refresh(window, cx));
    cx.run_until_parked();
    let totals = |cx: &mut VisualTestContext| {
        pane.read_with(cx, |pane, _| {
            (pane.page.as_ref().unwrap().total, pane.query_id)
        })
    };
    let all = totals(cx);
    assert_eq!(all.0, 2);
    assert!(cx.debug_bounds("photos-note-search").is_none());
    cx.simulate_keystrokes("ctrl-f");
    let album = pane.read_with(cx, |pane, _| {
        pane.pickers.triggers[Picker::Album.index()].clone()
    });
    assert!(cx.update(|window, _| album.is_focused(window)));
    cx.simulate_keystrokes("enter");
    type_query(cx, "timeout");
    assert_eq!(query(&pane, cx, Picker::Album).as_ref(), "timeout");
    assert!(cx.debug_bounds("photos-picker-status").is_some());
    cx.simulate_keystrokes("escape");
    cx.run_until_parked();
    assert!(query(&pane, cx, Picker::Album).is_empty());
    assert_eq!(
        totals(cx),
        all,
        "an uncommitted picker query must not filter photo results"
    );
    open(cx, Picker::Album);
    type_query(cx, "ha noi");
    cx.simulate_keystrokes("enter");
    cx.run_until_parked();
    pane.read_with(cx, |pane, _| {
        assert_eq!(pane.filters.album, HANOI);
        assert_eq!(
            pane.page.as_ref().unwrap().total,
            2,
            "include photos without errors"
        );
    });
}

#[gpui::test]
fn photo_sort_picker_offers_only_date_orders_in_both_languages(cx: &mut TestAppContext) {
    use w2g_db::queries::PhotoSortOrder;

    let _locale = locale::lock_component_locale_for_test();
    let (_temp, _studio, pane, cx) = fixture(cx);
    for language in [Language::En, Language::Vi] {
        cx.update(|window, app| {
            let mut style = Style::current(app);
            style.language = language;
            theme::update(app, style, window.appearance());
        });
        cx.run_until_parked();
        let tree = |cx: &mut VisualTestContext| {
            cx.update(|window, app| {
                window.refresh();
                window.draw(app).clear(app);
                window.debug_a11y_tree_json().unwrap()
            })
        };
        let trigger = cx.debug_bounds("photos-sort").unwrap();
        cx.simulate_click(trigger.center(), Modifiers::none());
        cx.run_until_parked();
        let options = tree(cx);
        for (selector, label) in [
            ("photos-sort-option-newest", "Newest taken"),
            ("photos-sort-option-oldest", "Oldest taken"),
            ("photos-sort-option-uploads", "Latest uploaded"),
        ] {
            assert!(cx.debug_bounds(selector).is_some(), "{selector}");
            assert!(options.contains(language.translate(label)), "{label}");
        }
        assert!(cx.debug_bounds("photos-sort-option-score").is_none());
        assert!(!options.contains("Highest score") && !options.contains("Điểm cao nhất"));
        cx.simulate_keystrokes("down down enter");
        cx.run_until_parked();
        assert_eq!(
            pane.read_with(cx, |pane, _| pane.filters.order),
            PhotoSortOrder::Uploads
        );

        cx.simulate_click(trigger.center(), Modifiers::none());
        cx.run_until_parked();
        cx.simulate_keystrokes("up up enter");
        cx.run_until_parked();
        assert_eq!(
            pane.read_with(cx, |pane, _| pane.filters.order),
            PhotoSortOrder::Newest
        );
    }
}
