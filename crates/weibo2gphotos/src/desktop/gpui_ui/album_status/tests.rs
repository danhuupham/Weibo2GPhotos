use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

use gpui::{
    Bounds, ScrollDelta, ScrollEvent, TestAppContext, VisualTestContext, WindowBounds,
    WindowHandle, WindowOptions, size,
};

use super::*;
use data::Discovery;

#[derive(Default)]
struct Fixture {
    detail_attempts: AtomicUsize,
    binding_reads: AtomicUsize,
    binding_saved: AtomicBool,
    reads: AtomicUsize,
    prepend_album: AtomicBool,
}

fn fixture_name(ix: usize) -> String {
    format!("Ảnh chân dung Đà Lạt và những buổi chiều nhiều mây số {ix:03}")
}

const FIXTURE_HAN: &str = "大叻山間午後人像攝影紀錄";

fn fixture_album(ix: usize) -> AlbumStatus {
    let discovery = match ix % 5 {
        0 => Discovery::NotStarted,
        1 => Discovery::Partial,
        2 => Discovery::Backfill,
        3 => Discovery::CatchingUp,
        _ => Discovery::Complete,
    };
    AlbumStatus {
        name: fixture_name(ix),
        han: Some(FIXTURE_HAN.to_owned()),
        accounts: vec![format!("100000000{ix}")],
        uploaded: (ix as i64) * 137,
        pending: (ix as i64) % 29,
        posts: (ix as i64) * 23,
        discovery,
        cursor: if ix == 2 {
            "1000000002:fixture-cursor".to_owned()
        } else {
            String::new()
        },
        last_full_sync: (!ix.is_multiple_of(2)).then(|| "2026-12-02 16:45:00".to_owned()),
        covers: (ix % 3, 3),
        overrides: ix.is_multiple_of(3),
    }
}

impl StatusReader for Fixture {
    fn status(&self) -> Result<Snapshot, String> {
        self.reads.fetch_add(1, Ordering::Relaxed);
        let mut rows = (0..560).map(fixture_album).collect::<Vec<_>>();
        if self.prepend_album.load(Ordering::Relaxed) {
            rows.insert(0, fixture_album(560));
        }
        Ok(Snapshot {
            rows: rows.into(),
            config_warning: None,
        })
    }

    fn destination(&self, album: &str) -> Result<SavedDestination, String> {
        if album == fixture_name(1) {
            self.binding_reads.fetch_add(1, Ordering::Relaxed);
            if !self.binding_saved.load(Ordering::Relaxed) {
                return Ok(SavedDestination::Unbound);
            }
        }
        if album == fixture_name(2) && self.detail_attempts.fetch_add(1, Ordering::Relaxed) == 0 {
            Err("temporary local fixture error".to_owned())
        } else {
            Ok(SavedDestination::Saved { shard_count: 1 })
        }
    }
}

async fn open_fixture(
    cx: &mut TestAppContext,
    reader: Arc<dyn StatusReader>,
) -> gpui::Result<WindowHandle<AlbumStatusPane>> {
    open_status_window(cx, reader, true).await
}

async fn open_status_window(
    cx: &mut TestAppContext,
    reader: Arc<dyn StatusReader>,
    start_refresh: bool,
) -> gpui::Result<WindowHandle<AlbumStatusPane>> {
    let options = WindowOptions {
        window_bounds: Some(WindowBounds::Windowed(Bounds::new(
            point(px(0.), px(0.)),
            size(px(1280.), px(768.)),
        ))),
        ..Default::default()
    };
    cx.update(|cx| {
        crate::desktop::gpui_ui::StudioRoot::init_kit(cx);
        AlbumStatusPane::bind_keys(cx);
        cx.open_window(options, move |window, cx| {
            if !start_refresh {
                use crate::desktop::gpui_ui::{
                    locale::lock_component_locale_for_test,
                    preferences::{Language, Style},
                    theme,
                };

                let _locale_guard = lock_component_locale_for_test();
                let mut style = Style::current(cx);
                style.language = Language::En;
                style.reduce_motion = true;
                theme::update(cx, style, window.appearance());
            }
            let view = cx.new(|cx| AlbumStatusPane::with_reader(reader, window, cx));
            view.update(cx, |screen, cx| {
                screen.focus.focus(window, cx);
                if start_refresh {
                    screen.refresh(cx);
                }
            });
            view
        })
    })
    .await
}

#[gpui::test]
async fn keys_select_inspect_retry_and_close_in_virtualized_status(cx: &mut TestAppContext) {
    let window = open_fixture(cx, Arc::new(Fixture::default()))
        .await
        .expect("open Album Status fixture");
    let mut cx = VisualTestContext::from_window(window.into(), cx);
    cx.run_until_parked();
    let view = window.root(&mut cx).unwrap();
    assert_eq!(
        view.read_with(&cx, |screen, _| screen.value.rows.len()),
        560
    );
    cx.simulate_keystrokes("down down enter");
    assert!(view.read_with(&cx, |screen, _| {
        screen.selected == 2 && matches!(&screen.detail, Detail::Error(message) if message == "temporary local fixture error")
    }));
    cx.simulate_keystrokes("enter");
    assert!(view.read_with(&cx, |screen, _| {
        screen.detail == Detail::Ready(SavedDestination::Saved { shard_count: 1 })
    }));
    cx.simulate_keystrokes("escape up");
    assert!(view.read_with(&cx, |screen, _| screen.selected == 1
        && screen.detail == Detail::Closed));
}

#[gpui::test]
async fn refreshing_while_inspecting_reloads_the_saved_destination(cx: &mut TestAppContext) {
    let reader = Arc::new(Fixture::default());
    let source = Arc::clone(&reader);
    let window = open_fixture(cx, source).await.unwrap();
    let mut cx = VisualTestContext::from_window(window.into(), cx);
    cx.run_until_parked();
    let view = window.root(&mut cx).unwrap();
    cx.simulate_keystrokes("down down enter");
    assert!(view.read_with(&cx, |pane, _| matches!(pane.detail, Detail::Error(_))));
    reader.prepend_album.store(true, Ordering::Relaxed);
    cx.simulate_keystrokes("f5");
    assert!(view.read_with(&cx, |pane, _| {
        pane.selected == 3 && matches!(pane.detail, Detail::Ready(_))
    }));
    assert_eq!(reader.detail_attempts.load(Ordering::Relaxed), 2);
}

#[gpui::test]
async fn refreshing_an_open_destination_reads_the_new_local_binding(cx: &mut TestAppContext) {
    let reader = Arc::new(Fixture::default());
    let source = Arc::clone(&reader);
    let window = open_fixture(cx, source)
        .await
        .expect("open Album Status fixture");
    let mut cx = VisualTestContext::from_window(window.into(), cx);
    cx.run_until_parked();
    let view = window.root(&mut cx).unwrap();

    cx.simulate_keystrokes("down enter");
    cx.run_until_parked();
    view.read_with(&cx, |pane, _| {
        assert_eq!(pane.detail, Detail::Ready(SavedDestination::Unbound));
    });

    reader.binding_saved.store(true, Ordering::Relaxed);
    reader.prepend_album.store(true, Ordering::Relaxed);
    cx.simulate_keystrokes("f5");
    cx.run_until_parked();
    view.read_with(&cx, |pane, app| {
        assert_eq!(pane.value.rows[pane.selected].name, fixture_name(1));
        assert_eq!(pane.table.read(app).selected_row(), Some(2));
        assert_eq!(
            pane.detail,
            Detail::Ready(SavedDestination::Saved { shard_count: 1 }),
        );
    });
    assert_eq!(reader.binding_reads.load(Ordering::Relaxed), 2);
}

#[gpui::test]
async fn switching_or_closing_drops_pending_destination_reads(cx: &mut TestAppContext) {
    let window = open_fixture(cx, Arc::new(Fixture::default()))
        .await
        .expect("open Album Status fixture");
    let mut cx = VisualTestContext::from_window(window.into(), cx);
    cx.run_until_parked();
    let view = window.root(&mut cx).unwrap();

    // Switch before the first read can deliver its result, then drain the executor.
    window
        .update(&mut cx, |pane, _, cx| {
            pane.open_details(cx);
            assert_eq!(pane.detail, Detail::Loading);
            pane.select(1, cx);
            assert_eq!(pane.detail, Detail::Closed);
            pane.open_details(cx);
        })
        .unwrap();
    cx.run_until_parked();
    view.read_with(&cx, |pane, app| {
        assert_eq!(pane.table.read(app).selected_row(), Some(1));
        assert_eq!(pane.detail, Detail::Ready(SavedDestination::Unbound));
    });

    // Keep the same album selected: a name check alone cannot guard dismissal.
    window
        .update(&mut cx, |pane, window, cx| {
            pane.open_details(cx);
            assert_eq!(pane.detail, Detail::Ready(SavedDestination::Unbound));
            assert!(pane.pending_details.is_some());
            pane.dismiss_details(window, cx);
            assert!(pane.pending_details.is_none());
        })
        .unwrap();
    cx.run_until_parked();
    view.read_with(&cx, |pane, app| {
        assert_eq!(pane.table.read(app).selected_row(), Some(1));
        assert_eq!(pane.detail, Detail::Closed);
        assert!(pane.pending_details.is_none());
    });
}

#[gpui::test]
async fn enter_and_escape_on_the_focused_close_button_restore_grid_navigation(
    cx: &mut TestAppContext,
) {
    let window = open_fixture(cx, Arc::new(Fixture::default()))
        .await
        .expect("open Album Status fixture");
    let mut cx = VisualTestContext::from_window(window.into(), cx);
    cx.run_until_parked();
    let view = window.root(&mut cx).unwrap();

    for (index, dismissal) in ["enter", "escape"].into_iter().enumerate() {
        cx.simulate_keystrokes("enter");
        cx.run_until_parked();
        assert!(view.read_with(&cx, |pane, _| matches!(&pane.detail, Detail::Ready(_))));

        // Focus the exact Close button. Enter activation uses both key edges.
        window
            .update(&mut cx, |pane, window, cx| {
                pane.close_details_focus.focus(window, cx);
                assert!(pane.close_details_focus.is_focused(window));
            })
            .unwrap();
        cx.run_until_parked();
        let key = gpui::Keystroke::parse(dismissal).unwrap();
        cx.simulate_event(gpui::KeyDownEvent {
            keystroke: key.clone(),
            is_held: false,
            prefer_character_input: false,
        });
        cx.simulate_event(gpui::KeyUpEvent { keystroke: key });
        cx.run_until_parked();
        window
            .update(&mut cx, |pane, window, cx| {
                assert!(pane.table.focus_handle(cx).is_focused(window));
                assert_eq!(pane.detail, Detail::Closed);
                assert_eq!(pane.value.rows[pane.selected].name, fixture_name(index));
                assert_eq!(pane.table.read(cx).selected_row(), Some(index));
            })
            .unwrap();

        cx.simulate_keystrokes("down");
        cx.run_until_parked();
        view.read_with(&cx, |pane, app| {
            assert_eq!(pane.value.rows[pane.selected].name, fixture_name(index + 1));
            assert_eq!(pane.table.read(app).selected_row(), Some(index + 1));
            assert_eq!(pane.detail, Detail::Closed);
        });
    }
}

#[gpui::test]
async fn refreshed_status_retains_the_scrolled_album_until_keyboard_navigation(
    cx: &mut TestAppContext,
) {
    let fixture = Arc::new(Fixture::default());
    let reader = Arc::clone(&fixture);
    let window = open_fixture(cx, reader)
        .await
        .expect("open Album Status fixture");
    let mut cx = VisualTestContext::from_window(window.into(), cx);
    cx.run_until_parked();
    let view = window.root(&mut cx).unwrap();
    let bounds = view.read_with(&cx, |pane, _| pane.scroll.0.borrow().base_handle.bounds());
    cx.simulate_event(ScrollEvent {
        position: bounds.center(),
        delta: ScrollDelta::Pixels(point(px(0.), px(-(ROW_H * 18. + 9.)))),
        ..Default::default()
    });
    let before = view.read_with(&cx, |pane, _| pane.scroll.0.borrow().base_handle.offset());
    assert!(
        before.y < px(-ROW_H * 8.),
        "wheel did not move the viewport"
    );

    // The runtime refresh path, not a synthetic direct call to the snapshot setter.
    cx.simulate_keystrokes("f5");
    cx.run_until_parked();
    assert_eq!(fixture.reads.load(Ordering::Relaxed), 2);
    view.read_with(&cx, |pane, _| {
        assert!(!pane.loading);
        assert_eq!(pane.scroll.0.borrow().base_handle.offset(), before);
    });

    fixture.prepend_album.store(true, Ordering::Relaxed);
    cx.simulate_keystrokes("f5");
    cx.run_until_parked();
    let anchored_y = before.y - px(ROW_H);
    assert_eq!(fixture.reads.load(Ordering::Relaxed), 3);
    view.read_with(&cx, |pane, _| {
        assert_eq!(pane.value.rows.len(), 561);
        assert_eq!(pane.value.rows[pane.selected].name, fixture_name(0));
        assert_eq!(pane.scroll.0.borrow().base_handle.offset().y, anchored_y);
    });

    cx.simulate_keystrokes("down");
    view.read_with(&cx, |pane, _| {
        assert_eq!(pane.value.rows[pane.selected].name, fixture_name(1));
        assert!(pane.scroll.0.borrow().base_handle.offset().y > anchored_y);
    });
}

#[gpui::test]
async fn status_columns_share_a_horizontal_viewport_only_when_too_narrow(cx: &mut TestAppContext) {
    let window = open_fixture(cx, Arc::new(Fixture::default()))
        .await
        .expect("open Album Status fixture");
    let mut cx = VisualTestContext::from_window(window.into(), cx);
    cx.run_until_parked();
    let view = window.root(&mut cx).unwrap();

    // Exercise the pane at several available widths, independent of the rail.
    for (width, does_overflow) in [
        (1280., false),
        (1024., false),
        (864., false),
        (852., false),
        (700., true),
    ] {
        cx.simulate_resize(size(px(width), px(768.)));
        cx.run_until_parked();
        view.read_with(&cx, |pane, _| {
            assert_eq!(
                pane.horizontal_scroll.max_offset().x > px(0.),
                does_overflow
            );
        });
    }

    let bounds = view.read_with(&cx, |pane, _| pane.horizontal_scroll.bounds());
    let vertical = view.read_with(&cx, |pane, _| pane.scroll.0.borrow().base_handle.offset().y);
    cx.simulate_event(ScrollEvent {
        position: bounds.center(),
        delta: ScrollDelta::Pixels(point(px(-100.), px(0.))),
        ..Default::default()
    });
    view.read_with(&cx, |pane, _| {
        assert!(pane.horizontal_scroll.offset().x < px(0.));
        assert_eq!(pane.scroll.0.borrow().base_handle.offset().y, vertical);
    });
    cx.simulate_keystrokes("left");
    assert_eq!(
        view.read_with(&cx, |pane, _| pane.horizontal_scroll.offset().x),
        px(0.)
    );
    cx.simulate_keystrokes("right");
    assert!(view.read_with(&cx, |pane, _| pane.horizontal_scroll.offset().x < px(0.)));

    cx.simulate_resize(size(px(1024.), px(768.)));
    cx.run_until_parked();
    view.read_with(&cx, |pane, _| {
        assert_eq!(pane.horizontal_scroll.offset().x, px(0.));
        assert_eq!(pane.horizontal_scroll.max_offset().x, px(0.));
    });
}

#[cfg(debug_assertions)]
#[gpui::test]
fn kit_status_uses_one_virtual_grid_with_full_labels_in_the_compact_studio(
    cx: &mut TestAppContext,
) {
    use crate::desktop::gpui_ui::{StudioRoot, Workspace};
    use gpui::Modifiers;
    use gpui_component::table::TableDelegate as _;

    let temp = tempfile::tempdir().expect("isolated album status fixture");
    let runtime = DesktopRuntime::with_credential_store(
        temp.path().to_path_buf(),
        temp.path().join("config.toml"),
        temp.path().join("state.sqlite3"),
        Arc::new(w2g_core::credentials::MemoryCredentialStore::default()),
        Arc::new(|| {}),
        Arc::new(|| {}),
    );
    let (root, cx) = cx.add_window_view(|window, cx| StudioRoot::in_kit(runtime, true, window, cx));
    cx.simulate_resize(size(px(960.), px(560.)));
    let studio = root
        .read_with(cx, |root, _| StudioRoot::entity(root))
        .expect("Kit hosts Studio");
    let pane = cx.update(|window, app| {
        studio.update(app, |studio, cx| {
            AlbumStatusPane::bind_keys(cx);
            let pane =
                cx.new(|cx| AlbumStatusPane::with_reader(Arc::new(Fixture::default()), window, cx));
            studio.status = Some(pane.clone());
            studio.navigate(StudioRoute::Workspace(Workspace::AlbumStatus), window, cx);
            pane
        })
    });
    cx.run_until_parked();

    pane.read_with(cx, |pane, app| {
        let table = pane.table.read(app);
        assert_eq!(pane.value.rows.len(), 560);
        assert_eq!(table.selected_row(), Some(0));
        assert_eq!(table.delegate().columns_count(app), 9);
        assert_eq!(
            table.delegate().cell_label(0, 0, app).as_deref(),
            Some(format!("{} · {FIXTURE_HAN}", fixture_name(0)).as_str()),
        );
        let range = table.visible_range().rows();
        assert_eq!(range.start, 0);
        assert!(
            (3..32).contains(&range.len()),
            "compact visible range: {range:?}"
        );
        assert_eq!(pane.horizontal_scroll.max_offset().x, px(0.));
    });
    assert!(cx.debug_bounds("status-row-559").is_none());
    let row = cx
        .debug_bounds("status-row-2")
        .expect("row two is actually drawn");
    cx.simulate_click(row.center(), Modifiers::default());
    cx.run_until_parked();
    pane.read_with(cx, |pane, app| {
        assert_eq!(pane.value.rows[pane.selected].name, fixture_name(2));
        assert!(matches!(pane.detail, Detail::Error(_)));
        assert_eq!(pane.table.read(app).selected_row(), Some(2));
    });
    cx.simulate_keystrokes("enter");
    cx.run_until_parked();
    assert!(pane.read_with(cx, |pane, _| {
        pane.detail == Detail::Ready(SavedDestination::Saved { shard_count: 1 })
    }));

    // Use the stock horizontal viewport, which covers the header and
    // begins at the first leaf column (Album).
    let header = pane.read_with(cx, |pane, _| pane.horizontal_scroll.bounds());
    assert!(header.size.height > px(8.));
    cx.simulate_click(
        point(header.origin.x + px(24.), header.center().y),
        Modifiers::default(),
    );
    cx.run_until_parked();
    pane.read_with(cx, |pane, app| {
        assert_eq!(pane.table.read(app).selected_row(), Some(2));
        assert_eq!(
            pane.detail,
            Detail::Ready(SavedDestination::Saved { shard_count: 1 })
        );
    });

    cx.simulate_keystrokes("escape");
    cx.run_until_parked();
    pane.read_with(cx, |pane, app| {
        assert_eq!(pane.detail, Detail::Closed);
        assert_eq!(pane.table.read(app).selected_row(), Some(2));
    });
    for (width, height) in [(1024., 768.), (1600., 900.), (960., 560.)] {
        cx.simulate_resize(size(px(width), px(height)));
        cx.run_until_parked();
        pane.read_with(cx, |pane, app| {
            let table = pane.table.read(app);
            assert_eq!(pane.value.rows[pane.selected].name, fixture_name(2));
            assert_eq!(table.selected_row(), Some(2));
            assert_eq!(pane.horizontal_scroll.max_offset().x, px(0.));
            let used: f32 = (0..9).map(|i| f32::from(table.col_width(i).unwrap())).sum();
            let available = f32::from(pane.horizontal_scroll.bounds().size.width);
            assert!(
                (0.0..12.0).contains(&(available - used)),
                "{used} of {available} at {width}"
            );
        });
    }
}

#[cfg(debug_assertions)]
fn press_and_draw_before_loading_completes(
    cx: &mut VisualTestContext,
    key: &'static str,
) -> gpui::Result<()> {
    let key = gpui::Keystroke::parse(key)?;
    cx.update(|window, app| {
        // Use the same keys as the ordinary fixture, without draining the executor.
        window.dispatch_keystroke(key, app);
        window.draw(app).clear(app);
    });
    Ok(())
}

#[cfg(debug_assertions)]
fn draw_status_frame(cx: &mut VisualTestContext) {
    cx.update(|window, app| window.draw(app).clear(app));
}

#[cfg(debug_assertions)]
fn has_loading_status(cx: &mut VisualTestContext, label: &str) -> bool {
    cx.update(|window, _| window.debug_a11y_tree_json())
        .and_then(|tree| serde_json::from_str::<serde_json::Value>(&tree).ok())
        .is_some_and(|tree| {
            tree["nodes"].as_object().is_some_and(|nodes| {
                nodes.values().any(|node| {
                    let aria = &node["aria"];
                    aria["role"].as_str() == Some("Status") && aria["label"].as_str() == Some(label)
                })
            })
        })
}

#[cfg(debug_assertions)]
#[gpui::test]
async fn album_status_only_uses_a_roster_skeleton_before_rows_arrive(cx: &mut TestAppContext) {
    let fixture = Arc::new(Fixture::default());
    let reader = Arc::clone(&fixture);
    let window = open_status_window(cx, reader, false)
        .await
        .expect("open before starting the initial read");
    let mut cx = VisualTestContext::from_window(window.into(), cx);
    cx.simulate_resize(size(px(960.), px(560.)));
    cx.simulate_accessibility_activation();
    draw_status_frame(&mut cx);
    let view = window.root(&mut cx).expect("Album Status pane");

    press_and_draw_before_loading_completes(&mut cx, "f5").expect("start initial read by key");
    assert!(view.read_with(&cx, |pane, _| pane.loading && pane.value.rows.is_empty()));
    let loading = cx
        .debug_bounds("album-status-roster-loading")
        .expect("table-shaped placeholder while rows are absent");
    let loading_title = cx
        .debug_bounds("album-status-title")
        .expect("normal Album Status heading");
    assert!(cx.debug_bounds("album-status-roster").is_none());
    assert!(has_loading_status(&mut cx, "Refreshing album profiles…"));

    cx.run_until_parked();
    draw_status_frame(&mut cx);
    assert_eq!(fixture.reads.load(Ordering::Relaxed), 1);
    assert_eq!(cx.debug_bounds("album-status-roster"), Some(loading));
    assert_eq!(
        cx.debug_bounds("album-status-title")
            .map(|bounds| bounds.origin),
        Some(loading_title.origin),
    );
    assert!(cx.debug_bounds("album-status-roster-loading").is_none());
    assert!(!has_loading_status(&mut cx, "Refreshing album profiles…"));

    cx.simulate_keystrokes("down down");
    let scroll_bounds = view.read_with(&cx, |pane, _| pane.scroll.0.borrow().base_handle.bounds());
    cx.simulate_event(ScrollEvent {
        position: scroll_bounds.center(),
        delta: ScrollDelta::Pixels(point(px(0.), px(-(ROW_H * 18. + 9.)))),
        ..Default::default()
    });
    let offset = view.read_with(&cx, |pane, _| pane.scroll.0.borrow().base_handle.offset());
    assert!(offset.y < px(0.));
    let title = cx
        .debug_bounds("album-status-title")
        .expect("profile count heading");

    press_and_draw_before_loading_completes(&mut cx, "f5").expect("refresh populated roster");
    assert_eq!(cx.debug_bounds("album-status-roster"), Some(loading));
    assert_eq!(cx.debug_bounds("album-status-title"), Some(title));
    assert!(cx.debug_bounds("album-status-roster-loading").is_none());
    assert!(has_loading_status(&mut cx, "Refreshing album profiles…"));
    view.read_with(&cx, |pane, app| {
        assert!(pane.loading);
        assert_eq!(pane.value.rows.len(), 560);
        assert_eq!(pane.table.read(app).selected_row(), Some(2));
        assert_eq!(pane.scroll.0.borrow().base_handle.offset(), offset);
    });

    cx.run_until_parked();
    assert_eq!(fixture.reads.load(Ordering::Relaxed), 2);
    view.read_with(&cx, |pane, app| {
        assert!(!pane.loading);
        assert_eq!(pane.table.read(app).selected_row(), Some(2));
        assert_eq!(pane.scroll.0.borrow().base_handle.offset(), offset);
    });
}

#[cfg(debug_assertions)]
#[gpui::test]
async fn populated_destination_stays_visible_through_every_refresh_task(cx: &mut TestAppContext) {
    let clock = cx.background_executor.clone();
    let fixture = Arc::new(Fixture::default());
    let reader = Arc::clone(&fixture);
    let window = open_status_window(cx, reader, false)
        .await
        .expect("open Album Status fixture");
    let mut cx = VisualTestContext::from_window(window.into(), cx);
    cx.simulate_accessibility_activation();
    cx.simulate_keystrokes("f5");
    cx.simulate_keystrokes("down enter");
    cx.run_until_parked();
    let view = window.root(&mut cx).expect("Album Status pane");
    let mut previous = SavedDestination::Unbound;
    assert!(view.read_with(&cx, |pane, _| pane.detail == Detail::Ready(previous)));

    for (width, height, next) in [
        (960., 560., SavedDestination::Saved { shard_count: 1 }),
        (1440., 900., SavedDestination::Unbound),
    ] {
        cx.simulate_resize(size(px(width), px(height)));
        let scroll_bounds =
            view.read_with(&cx, |pane, _| pane.scroll.0.borrow().base_handle.bounds());
        cx.simulate_event(ScrollEvent {
            position: scroll_bounds.center(),
            delta: ScrollDelta::Pixels(point(px(0.), px(-(ROW_H * 18. + 9.)))),
            ..Default::default()
        });
        draw_status_frame(&mut cx);
        let offset = view.read_with(&cx, |pane, _| pane.scroll.0.borrow().base_handle.offset());
        assert!(offset.y < px(0.));
        let roster = cx.debug_bounds("album-status-roster").expect("roster");
        let header = cx
            .debug_bounds("status-destination-header")
            .expect("saved destination header");
        let binding_reads_before = fixture.binding_reads.load(Ordering::Relaxed);
        fixture
            .binding_saved
            .store(next != SavedDestination::Unbound, Ordering::Relaxed);
        press_and_draw_before_loading_completes(&mut cx, "f5").expect("refresh via F5");

        let mut saw_destination_read = false;
        // Paint after each runnable task, including the interval between the roster
        // replacement and delivery of its destination read. Draining the executor
        // in one call would skip precisely that interval.
        for _ in 0..256 {
            assert_eq!(cx.debug_bounds("album-status-roster"), Some(roster));
            assert_eq!(cx.debug_bounds("status-destination-header"), Some(header));
            assert!(cx.debug_bounds("status-destination-message").is_some());
            assert!(cx.debug_bounds("status-destination-loading").is_none());
            let (loading, ready) = view.read_with(&cx, |pane, app| {
                assert_eq!(pane.value.rows[pane.selected].name, fixture_name(1));
                assert_eq!(pane.table.read(app).selected_row(), Some(1));
                assert_eq!(pane.scroll.0.borrow().base_handle.offset(), offset);
                assert!(
                    pane.detail == Detail::Ready(previous) || pane.detail == Detail::Ready(next),
                    "loaded binding disappeared: {:?}",
                    pane.detail
                );
                (pane.loading, pane.detail == Detail::Ready(next))
            });
            if !loading && ready {
                break;
            }
            if !loading {
                saw_destination_read = true;
                assert!(has_loading_status(
                    &mut cx,
                    "Reading the saved destination…"
                ));
            }
            assert!(clock.tick(), "refresh work must still be runnable");
            draw_status_frame(&mut cx);
        }
        assert!(
            saw_destination_read,
            "inspect the second read before it settles"
        );
        assert!(view.read_with(&cx, |pane, _| !pane.loading
            && pane.detail == Detail::Ready(next)));
        assert_eq!(
            fixture.binding_reads.load(Ordering::Relaxed),
            binding_reads_before + 1
        );
        assert!(!has_loading_status(
            &mut cx,
            "Reading the saved destination…"
        ));
        cx.run_until_parked();
        previous = next;
    }
}

#[cfg(debug_assertions)]
#[gpui::test]
async fn album_destination_skeleton_keeps_controls_in_place_without_hiding_errors(
    cx: &mut TestAppContext,
) {
    let window = open_status_window(cx, Arc::new(Fixture::default()), false)
        .await
        .expect("open Album Status fixture");
    let mut cx = VisualTestContext::from_window(window.into(), cx);
    cx.simulate_resize(size(px(960.), px(560.)));
    cx.simulate_accessibility_activation();
    cx.simulate_keystrokes("f5");
    cx.simulate_keystrokes("down down");
    let view = window.root(&mut cx).expect("Album Status pane");

    press_and_draw_before_loading_completes(&mut cx, "enter").expect("inspect selected album");
    let header = cx
        .debug_bounds("status-destination-header")
        .expect("selected name and controls");
    assert!(cx.debug_bounds("status-destination-loading").is_some());
    assert!(cx.debug_bounds("status-destination-message").is_none());
    assert!(has_loading_status(
        &mut cx,
        "Reading the saved destination…"
    ));
    assert!(view.read_with(&cx, |pane, _| pane.selected == 2
        && pane.detail == Detail::Loading));

    cx.run_until_parked();
    draw_status_frame(&mut cx);
    assert_eq!(cx.debug_bounds("status-destination-header"), Some(header));
    assert!(cx.debug_bounds("status-destination-loading").is_none());
    assert!(cx.debug_bounds("status-destination-message").is_some());
    assert!(!has_loading_status(
        &mut cx,
        "Reading the saved destination…"
    ));
    assert!(view.read_with(&cx, |pane, _| {
        matches!(&pane.detail, Detail::Error(error) if error == "temporary local fixture error")
    }));

    press_and_draw_before_loading_completes(&mut cx, "enter")
        .expect("retry local destination read");
    assert_eq!(cx.debug_bounds("status-destination-header"), Some(header));
    assert!(cx.debug_bounds("status-destination-loading").is_some());
    assert!(cx.debug_bounds("status-destination-message").is_none());
    cx.run_until_parked();
    draw_status_frame(&mut cx);
    assert_eq!(cx.debug_bounds("status-destination-header"), Some(header));
    assert!(cx.debug_bounds("status-destination-loading").is_none());
    assert!(cx.debug_bounds("status-destination-message").is_some());
    assert!(view.read_with(&cx, |pane, _| {
        pane.detail == Detail::Ready(SavedDestination::Saved { shard_count: 1 })
    }));
    cx.simulate_keystrokes("escape");
    assert!(view.read_with(&cx, |pane, _| pane.selected == 2
        && pane.detail == Detail::Closed));
}

#[cfg(debug_assertions)]
#[gpui::test]
async fn album_status_columns_update_when_studio_language_changes(cx: &mut TestAppContext) {
    use crate::desktop::gpui_ui::{
        locale::{apply_component_locale, lock_component_locale_for_test},
        preferences::{Language, Style},
        theme,
    };

    let window = open_status_window(cx, Arc::new(Fixture::default()), false)
        .await
        .expect("open Album Status fixture");
    let _guard = lock_component_locale_for_test();
    apply_component_locale(Language::En);
    let mut cx = VisualTestContext::from_window(window.into(), cx);
    cx.simulate_accessibility_activation();
    cx.simulate_keystrokes("f5");
    cx.run_until_parked();
    let view = window.root(&mut cx).expect("Album Status pane");

    let english = cx
        .update(|window, app| {
            window.draw(app).clear(app);
            window.debug_a11y_tree_json()
        })
        .expect("collect English Album Status accessibility tree");
    assert!(english.contains(r#""label": "Accounts""#), "{english}");
    assert!(!english.contains(r#""label": "Tài khoản""#), "{english}");

    cx.update(|window, app| {
        let mut style = Style::current(app);
        style.language = Language::Vi;
        theme::update(app, style, window.appearance());
        app.refresh_windows();
    });
    cx.run_until_parked();
    cx.update(|window, app| window.draw(app).clear(app));
    cx.run_until_parked();
    let vietnamese = cx
        .update(|window, app| {
            window.draw(app).clear(app);
            window.debug_a11y_tree_json()
        })
        .expect("collect Vietnamese Album Status accessibility tree");

    assert!(
        vietnamese.contains(r#""label": "Tài khoản""#),
        "{vietnamese}"
    );
    assert!(
        !vietnamese.contains(r#""label": "Accounts""#),
        "{vietnamese}"
    );
    view.read_with(&cx, |pane, app| {
        assert_eq!(pane.table.read(app).delegate().language, Language::Vi);
    });
}
