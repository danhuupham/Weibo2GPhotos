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
    reads: AtomicUsize,
    prepend_album: AtomicBool,
}

fn fixture_album(ix: usize) -> AlbumStatus {
    let discovery = match ix % 5 {
        0 => Discovery::NotStarted,
        1 => Discovery::Partial,
        2 => Discovery::Backfill,
        3 => Discovery::CatchingUp,
        _ => Discovery::Complete,
    };
    AlbumStatus {
        name: format!("Ảnh Đà Lạt {ix}"),
        han: ix.is_multiple_of(2).then(|| "大叻".to_owned()),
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
            rows,
            config_warning: None,
        })
    }

    fn destination(&self, album: &str) -> Result<SavedDestination, String> {
        if album == "Ảnh Đà Lạt 2" && self.detail_attempts.fetch_add(1, Ordering::Relaxed) == 0
        {
            Err("temporary local fixture error".to_owned())
        } else {
            Ok(SavedDestination::Saved { shard_count: 1 })
        }
    }
}

async fn open_fixture(
    cx: &mut TestAppContext,
    reader: Arc<dyn StatusReader>,
) -> WindowHandle<AlbumStatusPane> {
    let options = WindowOptions {
        window_bounds: Some(WindowBounds::Windowed(Bounds::new(
            point(px(0.), px(0.)),
            size(px(1280.), px(768.)),
        ))),
        ..Default::default()
    };
    cx.update(|cx| {
        AlbumStatusPane::bind_keys(cx);
        cx.open_window(options, move |window, cx| {
            let view = cx.new(|cx| AlbumStatusPane::with_reader(reader, cx));
            view.update(cx, |screen, cx| {
                screen.focus.focus(window, cx);
                screen.refresh(cx);
            });
            view
        })
    })
    .await
    .unwrap()
}

#[gpui::test]
async fn keys_select_inspect_retry_and_close_in_virtualized_status(cx: &mut TestAppContext) {
    let window = open_fixture(cx, Arc::new(Fixture::default())).await;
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
async fn enter_activates_the_focused_close_button_instead_of_reopening_details(
    cx: &mut TestAppContext,
) {
    let window = open_fixture(cx, Arc::new(Fixture::default())).await;
    let mut cx = VisualTestContext::from_window(window.into(), cx);
    cx.run_until_parked();
    let view = window.root(&mut cx).unwrap();
    cx.simulate_keystrokes("enter");
    assert!(view.read_with(&cx, |pane, _| matches!(&pane.detail, Detail::Ready(_))));

    // Close is the last button in the pane. Enter on a button uses both key edges.
    window
        .update(&mut cx, |pane, window, cx| {
            window.focus_prev(cx);
            assert!(!pane.focus.is_focused(window));
        })
        .unwrap();
    cx.run_until_parked();
    let enter = gpui::Keystroke::parse("enter").unwrap();
    cx.simulate_event(gpui::KeyDownEvent {
        keystroke: enter.clone(),
        is_held: false,
        prefer_character_input: false,
    });
    cx.simulate_event(gpui::KeyUpEvent { keystroke: enter });
    cx.run_until_parked();
    assert!(view.read_with(&cx, |pane, _| pane.detail == Detail::Closed));
}

#[gpui::test]
async fn refreshed_status_retains_the_scrolled_album_until_keyboard_navigation(
    cx: &mut TestAppContext,
) {
    let fixture = Arc::new(Fixture::default());
    let reader = Arc::clone(&fixture);
    let window = open_fixture(cx, reader).await;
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
    view.update(&mut cx, AlbumStatusPane::refresh);
    cx.run_until_parked();
    assert_eq!(fixture.reads.load(Ordering::Relaxed), 2);
    view.read_with(&cx, |pane, _| {
        assert!(!pane.loading);
        assert_eq!(pane.scroll.0.borrow().base_handle.offset(), before);
    });

    fixture.prepend_album.store(true, Ordering::Relaxed);
    view.update(&mut cx, AlbumStatusPane::refresh);
    cx.run_until_parked();
    let anchored_y = before.y - px(ROW_H);
    assert_eq!(fixture.reads.load(Ordering::Relaxed), 3);
    view.read_with(&cx, |pane, _| {
        assert_eq!(pane.value.rows.len(), 561);
        assert_eq!(pane.value.rows[pane.selected].name, "Ảnh Đà Lạt 0");
        assert_eq!(pane.scroll.0.borrow().base_handle.offset().y, anchored_y);
    });

    cx.simulate_keystrokes("down");
    view.read_with(&cx, |pane, _| {
        assert_eq!(pane.value.rows[pane.selected].name, "Ảnh Đà Lạt 1");
        assert!(pane.scroll.0.borrow().base_handle.offset().y > anchored_y);
    });
}

#[gpui::test]
async fn status_columns_share_a_horizontal_viewport_only_when_too_narrow(cx: &mut TestAppContext) {
    let window = open_fixture(cx, Arc::new(Fixture::default())).await;
    let mut cx = VisualTestContext::from_window(window.into(), cx);
    cx.run_until_parked();
    let view = window.root(&mut cx).unwrap();

    // The Album Status pane has 852px at 1024px beside Studio's 172px rail.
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
