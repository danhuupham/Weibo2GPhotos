#[gpui::test]
fn workflow_import_is_an_editable_draft_and_only_saves_to_home(cx: &mut TestAppContext) {
    let (studio, cx, home) = scaled_compact_settings(cx, Language::En, 1.25).unwrap();
    let saved = home.path().join("personal-workflow.md");
    let source = home.path().join("example.md");
    let original = "# My notes\r\nOne\r\nTwo\r\n";
    std::fs::write(&source, original).unwrap();
    focus_search(cx);
    cx.simulate_input("personal workflow");
    redraw(cx);
    let viewport = cx.debug_bounds("settings-form-viewport").unwrap();
    let save = cx.debug_bounds("workflow-save").unwrap();
    assert!(save.top() >= viewport.bottom());
    assert!(
        cx.debug_bounds("settings-workspace")
            .unwrap()
            .contains(&save.bottom_right())
    );
    let import = cx.debug_bounds("workflow-import").unwrap();
    assert!(viewport.contains(&import.origin) && viewport.contains(&import.bottom_right()));
    click(cx, "workflow-import").unwrap();
    assert!(cx.did_prompt_for_paths());
    cx.simulate_path_prompt_response(|options| {
        assert!(options.files && !options.directories && !options.multiple);
        Some(vec![source.clone()])
    });
    let view: serde_json::Value = serde_json::from_str(&tree(cx).unwrap()).unwrap();
    let focused = &view["nodes"][view["gpui_focus"].as_str().unwrap()]["aria"];
    assert_eq!(focused["label"], "Personal workflow");
    assert_eq!(focused["value"], original);
    assert!(studio.read_with(cx, |root, app| root.has_unsaved_form(app)));
    cx.simulate_keystrokes("ctrl-a");
    cx.simulate_input("# Edited");
    cx.simulate_keystrokes("enter");
    cx.simulate_input("Keep [this](https://example.invalid) literal.");
    assert!(!saved.exists());
    focus_search(cx);
    cx.simulate_keystrokes("ctrl-a");
    cx.simulate_input("no-such-setting");
    redraw(cx);
    assert!(cx.debug_bounds("workflow-save").is_none());
    cx.simulate_keystrokes("ctrl-s");
    redraw(cx);
    assert!(!saved.exists());
    select_page(cx, Section::Assistant);
    click(cx, "workflow-editor").unwrap();
    cx.simulate_keystrokes("ctrl-s");
    assert!(tree(cx).unwrap().contains("Changes saved"));
    assert_eq!(
        std::fs::read_to_string(&saved).unwrap(),
        "# Edited\nKeep [this](https://example.invalid) literal."
    );
    assert_eq!(std::fs::read_to_string(&source).unwrap(), original);
    assert!(!studio.read_with(cx, |root, app| root.has_unsaved_form(app)));
}

#[gpui::test]
fn workflow_and_appearance_footers_leave_the_last_settings_page_reachable(cx: &mut TestAppContext) {
    let (_studio, cx, home) = scaled_compact_settings(cx, Language::En, 1.5).unwrap();
    select_page(cx, Section::Appearance);
    click(cx, "style-color-scheme").unwrap();
    click(cx, "style-option-Light").unwrap();
    select_page(cx, Section::Assistant);
    let save = cx.debug_bounds("workflow-save").unwrap();
    let apply = cx.debug_bounds("apply-style").unwrap();
    assert_eq!(save.left(), apply.left());
    assert!(save.bottom() < apply.top());
    focus_search(cx);
    cx.simulate_keystrokes("tab end enter");
    redraw(cx);
    assert!(cx.debug_bounds("settings-storage-content").is_some());
    assert!(cx.debug_bounds("workflow-save").is_none());

    // The selected Storage row gives the real pointer target beside the footers.
    let workspace = cx.debug_bounds("settings-workspace").unwrap();
    let storage = cx.update(|window, app| {
        use gpui_component::ActiveTheme as _;
        let scale = window.scale_factor();
        let accent = app.theme().sidebar_accent;
        let row = window
            .painted_quads()
            .into_iter()
            .find(|quad| {
                quad.background.as_solid() == Some(accent)
                    && quad.bounds.left() >= workspace.left().scale(scale)
                    && quad.bounds.center().y > save.top().scale(scale)
                    && quad.bounds.right() <= save.left().scale(scale)
                    && quad.bounds.size.width > (window.rem_size() * 5.).scale(scale)
                    && quad.bounds.size.height > window.rem_size().scale(scale)
            })
            .expect("selected Storage row in the footer band");
        let center = row.bounds.center();
        point(px(center.x.0 / scale), px(center.y.0 / scale))
    });
    select_page(cx, Section::Assistant);
    assert!(cx.debug_bounds("workflow-save").is_some());
    cx.simulate_mouse_move(storage, None, Modifiers::default());
    redraw(cx);
    cx.simulate_click(storage, Modifiers::default());
    redraw(cx);
    assert!(cx.debug_bounds("settings-storage-content").is_some());
    assert!(!home.path().join("personal-workflow.md").exists());
}

#[gpui::test]
fn workflow_reloads_on_settings_return_but_preserves_a_dirty_draft(cx: &mut TestAppContext) {
    let (studio, cx, home) = compact_settings(cx, Language::En).unwrap();
    let saved = home.path().join("personal-workflow.md");
    std::fs::write(&saved, "First note").unwrap();
    select_page(cx, Section::Assistant);
    assert!(tree(cx).unwrap().contains("First note"));

    cx.simulate_keystrokes("alt-1");
    redraw(cx);
    assert!(cx.debug_bounds("workflow-editor").is_none());
    std::fs::write(&saved, "External revision").unwrap();
    cx.simulate_keystrokes("6");
    let visible = tree(cx).unwrap();
    assert!(visible.contains("External revision") && !visible.contains("First note"));
    assert!(!studio.read_with(cx, |root, app| root.has_unsaved_form(app)));

    click(cx, "workflow-editor").unwrap();
    cx.simulate_keystrokes("ctrl-a");
    cx.simulate_input("Local changes");
    std::fs::write(&saved, "Later revision").unwrap();
    cx.simulate_keystrokes("alt-6");
    assert!(tree(cx).unwrap().contains("Local changes"));
    assert!(studio.read_with(cx, |root, app| root.has_unsaved_form(app)));
    assert_eq!(std::fs::read_to_string(saved).unwrap(), "Later revision");
}

#[gpui::test]
fn workflow_reentry_during_a_read_never_publishes_the_old_note(cx: &mut TestAppContext) {
    let (studio, cx, home) = compact_settings(cx, Language::En).unwrap();
    let pane = studio
        .read_with(cx, |root, _| root.settings.clone())
        .unwrap();
    let saved = home.path().join("personal-workflow.md");
    std::fs::write(&saved, "Old snapshot").unwrap();
    let first = pane.update(cx, |pane, _| pane.hold_next_workflow_read_for_test());
    select_page(cx, Section::Assistant);
    first.try_recv().expect("first read captured the old note");

    let next = pane.update(cx, |pane, _| pane.hold_next_workflow_read_for_test());
    for revision in ["Intermediate revision", "Latest revision"] {
        cx.simulate_keystrokes("alt-1");
        redraw(cx);
        assert!(cx.debug_bounds("workflow-editor").is_none());
        std::fs::write(&saved, revision).unwrap();
        cx.simulate_keystrokes("6");
        redraw(cx);
        assert!(cx.debug_bounds("workflow-editor").is_some());
        assert!(next.is_empty(), "reads must not overlap");
    }
    drop(first);
    let loading = tree(cx).unwrap();
    assert!(loading.contains("Loading…") && !loading.contains("Old snapshot"));
    next.try_recv().expect("re-entry requested a fresh read");
    drop(next);
    let settled = tree(cx).unwrap();
    assert!(settled.contains("Latest revision") && !settled.contains("Old snapshot"));
    assert!(!studio.read_with(cx, |root, app| root.has_unsaved_form(app)));
}

#[gpui::test]
fn workflow_discarded_revert_cannot_settle_a_new_read(cx: &mut TestAppContext) {
    let (studio, cx, home) = compact_settings(cx, Language::En).unwrap();
    let pane = studio
        .read_with(cx, |root, _| root.settings.clone())
        .unwrap();
    let saved = home.path().join("personal-workflow.md");
    std::fs::write(&saved, "Initial note").unwrap();
    select_page(cx, Section::Assistant);
    assert!(tree(cx).unwrap().contains("Initial note"));

    for (old_first, latest) in [(true, "New revision"), (false, "Final revision")] {
        click(cx, "workflow-editor").unwrap();
        cx.simulate_keystrokes("ctrl-a");
        cx.simulate_input("Discard this draft");
        std::fs::write(&saved, "Abandoned revert").unwrap();
        let old = pane.update(cx, |pane, _| pane.hold_next_workflow_read_for_test());
        click(cx, "workflow-revert").unwrap();
        old.try_recv().expect("revert read captured its snapshot");
        cx.simulate_keystrokes("alt-1");
        assert!(tree(cx).unwrap().contains("Discard unsaved changes?"));
        click(cx, "discard").unwrap();
        assert!(cx.debug_bounds("workflow-editor").is_none());

        std::fs::write(&saved, latest).unwrap();
        let new = pane.update(cx, |pane, _| pane.hold_next_workflow_read_for_test());
        cx.simulate_keystrokes("6");
        redraw(cx);
        new.try_recv().expect("re-entry captured the latest note");
        let (first, last) = if old_first { (old, new) } else { (new, old) };
        drop(first);
        let view = tree(cx).unwrap();
        assert!(!view.contains("Abandoned revert"));
        assert!(view.contains(if old_first { "Loading…" } else { latest }));
        drop(last);
        let view = tree(cx).unwrap();
        assert!(view.contains(latest) && !view.contains("Abandoned revert"));
        assert!(!studio.read_with(cx, |root, app| root.has_unsaved_form(app)));
        assert_eq!(std::fs::read_to_string(&saved).unwrap(), latest);
    }
}

#[gpui::test]
fn workflow_discloses_sharing_and_explains_recovery_in_vietnamese(cx: &mut TestAppContext) {
    let (_studio, cx, home) = compact_settings(cx, Language::Vi).unwrap();
    let saved = home.path().join("personal-workflow.md");
    std::fs::write(&saved, [0xff]).unwrap();
    let localized = |key: &'static str| {
        let text = Language::Vi.translate(key);
        assert_ne!(text, key, "missing translation for {key}");
        text
    };
    let invalid = "Use nonempty UTF-8 Markdown without null characters.";
    let query = w2g_core::text::vietnamese_fold(localized("AI instructions"));
    focus_search(cx);
    cx.simulate_input(&query);
    let view = tree(cx).unwrap();
    for key in [
        "AI Assistant",
        "Personal workflow",
        "Import Markdown…",
        "workflow show prints the note. mcp --share-workflow sends the entire note to the client at startup. Use only trusted clients. Set the same absolute --home or W2G_HOME and restart MCP after edits.",
        invalid,
        "Retry loading",
    ] {
        assert!(view.contains(localized(key)), "missing localized {key}");
    }
    assert!(view.contains("mcp --share-workflow"));
    assert!(cx.debug_bounds("workflow-editor").is_none());
    let save = cx.debug_bounds("workflow-save").unwrap();
    let retry = cx.debug_bounds("workflow-revert").unwrap();
    let workspace = cx.debug_bounds("settings-workspace").unwrap();
    assert!(save.right() <= retry.left());
    assert!(workspace.contains(&retry.origin) && workspace.contains(&retry.bottom_right()));

    std::fs::write(&saved, "Restored note").unwrap();
    click(cx, "workflow-revert").unwrap();
    assert!(tree(cx).unwrap().contains("Restored note"));
    click(cx, "workflow-editor").unwrap();
    cx.simulate_keystrokes("ctrl-a backspace");
    let view = tree(cx).unwrap();
    assert!(view.contains(localized(invalid)));
    assert_eq!(std::fs::read_to_string(saved).unwrap(), "Restored note");
}

#[gpui::test]
fn workflow_retries_an_unreadable_note_without_overwriting_it(cx: &mut TestAppContext) {
    let (_studio, cx, home) = compact_settings(cx, Language::En).unwrap();
    let saved = home.path().join("personal-workflow.md");
    std::fs::write(&saved, [0xff]).unwrap();
    select_page(cx, Section::Assistant);
    let view = tree(cx).unwrap();
    assert!(view.contains("UTF-8") && view.contains("Retry loading"));
    assert!(cx.debug_bounds("workflow-editor").is_none());
    cx.simulate_keystrokes("ctrl-s");
    click(cx, "workflow-import").unwrap();
    assert!(!cx.did_prompt_for_paths());
    assert_eq!(std::fs::read(&saved).unwrap(), [0xff]);
    std::fs::write(&saved, "Restored").unwrap();
    click(cx, "workflow-revert").unwrap();
    assert!(tree(cx).unwrap().contains("Restored"));
    click(cx, "workflow-editor").unwrap();
    cx.simulate_keystrokes("ctrl-a");
    cx.simulate_input("Updated");
    click(cx, "workflow-save").unwrap();
    assert_eq!(std::fs::read_to_string(&saved).unwrap(), "Updated");
}

#[gpui::test]
fn workflow_keeps_the_editor_on_cancel_invalid_text_and_conflicts(cx: &mut TestAppContext) {
    let (studio, cx, home) = compact_settings(cx, Language::En).unwrap();
    let saved = home.path().join("personal-workflow.md");
    let invalid = home.path().join("invalid.txt");
    std::fs::write(&saved, "Original").unwrap();
    std::fs::write(&invalid, "Not a Markdown file").unwrap();
    select_page(cx, Section::Assistant);
    click(cx, "workflow-import").unwrap();
    cx.simulate_path_prompt_response(|_| None);
    assert!(tree(cx).unwrap().contains("Original"));
    click(cx, "workflow-import").unwrap();
    cx.simulate_path_prompt_response(|_| Some(vec![invalid]));
    let view = tree(cx).unwrap();
    assert!(view.contains("Original") && view.contains("regular Markdown"));
    assert!(!studio.read_with(cx, |root, app| root.has_unsaved_form(app)));
    click(cx, "workflow-editor").unwrap();
    cx.simulate_keystrokes("ctrl-a backspace ctrl-s");
    assert!(tree(cx).unwrap().contains("nonempty"));
    assert_eq!(std::fs::read_to_string(&saved).unwrap(), "Original");
    cx.simulate_input("Local draft");
    click(cx, "workflow-import").unwrap();
    assert!(!cx.did_prompt_for_paths());
    std::fs::write(&saved, "Other edit").unwrap();
    click(cx, "workflow-save").unwrap();
    let view = tree(cx).unwrap();
    assert!(view.contains("Local draft") && view.contains("The saved note changed"));
    assert_eq!(std::fs::read_to_string(&saved).unwrap(), "Other edit");
    assert!(studio.read_with(cx, |root, app| root.has_unsaved_form(app)));
    click(cx, "workflow-revert").unwrap();
    assert!(tree(cx).unwrap().contains("Other edit"));
    assert!(!studio.read_with(cx, |root, app| root.has_unsaved_form(app)));
    click(cx, "workflow-editor").unwrap();
    cx.simulate_keystrokes("ctrl-a");
    cx.simulate_input("Discard me");
    cx.simulate_keystrokes("alt-1");
    assert!(tree(cx).unwrap().contains("Discard unsaved changes?"));
    click(cx, "discard").unwrap();
    cx.simulate_keystrokes("6");
    redraw(cx);
    assert!(tree(cx).unwrap().contains("Other edit"));
    assert!(!studio.read_with(cx, |root, app| root.has_unsaved_form(app)));
}
