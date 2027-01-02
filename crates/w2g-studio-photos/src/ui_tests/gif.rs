//! Exercise actual gallery -> Loupe -> next/close with a still CDN rendition and an animated original.
use super::*;
use std::sync::Mutex;

struct ConcertGif {
    still: Vec<u8>,
    animated: Vec<u8>,
    animation_requests: Mutex<Vec<String>>,
    original_oversized: bool,
    still_only: bool,
}

impl w2g_desktop::dashboard_cache::CdnFetcher for ConcertGif {
    fn fetch_bytes(&self, url: &str) -> Result<Vec<u8>, w2g_core::net::sina_cdn::CdnError> {
        // In the still-only case all separate Loupe-sized renditions are
        // missing. Gallery still has orj360, while the animation reader can
        // recover a complete first canvas from the actual GIF.
        if self.still_only
            && url.ends_with(".gif")
            && ["/mw2000/", "/mw1024/", "/mw690/"]
                .into_iter()
                .any(|size| url.contains(size))
        {
            return Err(w2g_core::net::sina_cdn::CdnError::Http(404));
        }
        Ok(if url.ends_with(".gif") && !url.contains("/mw2000/") {
            self.animated.clone()
        } else {
            self.still.clone()
        })
    }

    fn fetch_selected_gif(
        &self,
        source: &w2g_core::net::sina_cdn::SelectedGifSource,
        _: &std::sync::atomic::AtomicBool,
    ) -> Result<Vec<u8>, w2g_core::net::sina_cdn::CdnError> {
        let url = source.url();
        self.animation_requests.lock().unwrap().push(url.to_owned());
        if self.original_oversized && url.contains("/large/") {
            return Err(w2g_core::net::sina_cdn::CdnError::Oversized(
                "synthetic original exceeds limit".into(),
            ));
        }
        Ok(self.animated.clone())
    }
}

#[gpui::test]
fn only_the_opened_gif_plays_and_releases_its_atlas_frames(cx: &mut TestAppContext) {
    exercise_gif_playback(cx, false, true);
}

#[gpui::test]
fn opened_gif_animates_the_smaller_rendition_when_original_exceeds_budget(cx: &mut TestAppContext) {
    exercise_gif_playback(cx, true, true);
}

#[gpui::test]
fn opened_gif_without_a_complete_animation_labels_the_still(cx: &mut TestAppContext) {
    exercise_gif_playback(cx, false, false);
}

fn exercise_gif_playback(cx: &mut TestAppContext, original_oversized: bool, animated: bool) {
    use image::{Delay, Frame, Rgba, RgbaImage, codecs::gif::GifEncoder};
    use w2g_core::models::PhotoStatus;
    use w2g_db::records::{PhotoRecord, PostRecord};

    let _locale = w2g_studio_core::locale::lock_component_locale_for_test();
    let home = tempfile::tempdir().unwrap();
    let path = home.path().join("state.sqlite3");
    let (mut runtime, still) = synthetic_thumbnails(&home);
    let db = w2g_db::SyncDatabase::open(&path).unwrap();
    let rows = ["concert-encore", "concert-bow", "concert-still"].map(|pid| {
        let mut photo = PhotoRecord::new(pid, "concert", PhotoStatus::Uploaded);
        if pid != "concert-still" {
            ".gif".clone_into(&mut photo.ext);
        }
        photo
    });
    db.photos
        .record_batch_sync(
            "100",
            1,
            &["concert"],
            &rows,
            None,
            &[PostRecord::new("concert")],
        )
        .unwrap();
    db.close();
    let mut gif = Vec::new();
    let mut enc = GifEncoder::new(&mut gif);
    for color in [[0, 255, 0, 255], [200, 0, 255, 255]]
        .into_iter()
        .take(if animated { 2 } else { 1 })
    {
        enc.encode_frame(Frame::from_parts(
            RgbaImage::from_pixel(24, 16, Rgba(color)),
            0,
            0,
            Delay::from_numer_denom_ms(120, 1),
        ))
        .unwrap();
    }
    drop(enc);
    let cdn = Arc::new(ConcertGif {
        still: still.png.clone(),
        animated: gif,
        animation_requests: Mutex::default(),
        original_oversized,
        still_only: !animated,
    });
    runtime.fixture_cdn = Some(Arc::<ConcertGif>::clone(&cdn));
    cx.update(|app| {
        gpui_component::init(app);
        app.set_reduce_motion(false);
    });
    let (pane, cx) = mount_photos(cx, |window, cx| PhotosPane::new(runtime, window, cx)).unwrap();
    cx.update(|window, app| {
        use w2g_studio_core::preferences::{Language, Style};
        let mut style = Style::current(app);
        style.language = Language::En;
        style.reduce_motion = false;
        w2g_studio_core::theme::update(app, style, window.appearance());
        window.activate_window();
    });
    cx.simulate_accessibility_activation();
    cx.simulate_resize(gpui::size(gpui::px(1280.), gpui::px(720.)));
    cx.run_until_parked();
    let tick = |cx: &mut gpui::VisualTestContext, ms| {
        cx.background_executor
            .advance_clock(Duration::from_millis(ms));
        cx.update(|window, app| window.simulate_next_frame(app));
        cx.run_until_parked();
    };
    tick(cx, 500);
    assert!(
        cdn.animation_requests.lock().unwrap().is_empty(),
        "no gallery autoplay"
    );
    let index = pane.read_with(cx, |p, _| {
        p.page_items()
            .iter()
            .position(|p| p.pid == "concert-encore")
            .unwrap()
    });
    let selector = ["photos-media-0", "photos-media-1", "photos-media-2"][index];
    let at = cx
        .debug_bounds(selector)
        .expect("visible fixture tile")
        .center();
    cx.simulate_click(at, gpui::Modifiers::default());
    cx.run_until_parked();
    let animation = pane.read_with(cx, |p, _| {
        assert_eq!(p.loupe_thumbnail().unwrap().frame_count(), 1);
        Arc::clone(p.loupe.gif_preview.as_ref().expect("selected GIF decoded"))
    });
    assert_eq!(animation.frame_count(), if animated { 2 } else { 1 });
    let expected = if !animated {
        vec![
            "https://wx1.sinaimg.cn/large/concert-encore.gif",
            "https://wx1.sinaimg.cn/mw1024/concert-encore.gif",
            "https://wx1.sinaimg.cn/mw690/concert-encore.gif",
        ]
    } else if original_oversized {
        vec![
            "https://wx1.sinaimg.cn/large/concert-encore.gif",
            "https://wx1.sinaimg.cn/mw1024/concert-encore.gif",
        ]
    } else {
        vec!["https://wx1.sinaimg.cn/large/concert-encore.gif"]
    };
    assert_eq!(*cdn.animation_requests.lock().unwrap(), expected);
    if !animated {
        cx.update(|window, app| {
            window.refresh();
            window.draw(app).clear(app);
            let tree = window.debug_a11y_tree_json().unwrap();
            assert!(
                tree.contains("Animation unavailable. Showing still preview."),
                "{tree}"
            );
        });
        assert!(pane.read_with(cx, |p, _| p.loupe.gif_failed
            && p.loupe.preview.as_ref().is_some_and(Result::is_err)));
        return;
    }
    assert!(cx.update(|window, _| window.has_image_frame_atlas_entry(animation.id, 0)));
    // Unlike other GPUI transitions, Img measures GIF delays with wall-clock Instant::now,
    // not TestDispatcher::now. Wait for a real deadline, driving the actual frame loop.
    let start = std::time::Instant::now();
    while !cx.update(|window, _| window.has_image_frame_atlas_entry(animation.id, 1)) {
        assert!(
            start.elapsed() < Duration::from_secs(2),
            "second frame was never painted"
        );
        std::thread::sleep(Duration::from_millis(16));
        tick(cx, 16);
    }
    cx.simulate_keystrokes("escape");
    tick(cx, 400);
    assert!(!cx.update(|window, _| window.has_image_frame_atlas_entry(animation.id, 0)));
    assert!(!cx.update(|window, _| window.has_image_frame_atlas_entry(animation.id, 1)));
    cx.update(|_, app| app.set_reduce_motion(true));
    cx.simulate_click(at, gpui::Modifiers::default());
    cx.run_until_parked();
    assert!(pane.read_with(cx, |p, _| p.loupe_is_open()
        && p.loupe.gif_preview.is_none()
        && p.loupe.preview.as_ref().is_some_and(Result::is_ok)));
    assert_eq!(
        cdn.animation_requests.lock().unwrap().len(),
        expected.len(),
        "reduced motion uses the still rendition"
    );
}
