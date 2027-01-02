use super::*;
use gpui::{Modifiers, point, px, size};
use image::{Delay, Frame, Rgb, RgbImage, Rgba, RgbaImage, codecs::gif::GifEncoder};
use std::sync::atomic::{AtomicUsize, Ordering};
use w2g_core::{models::PhotoStatus, net::sina_cdn::CdnError};
use w2g_db::records::{PhotoRecord, PostRecord};
use w2g_desktop::dashboard_cache::CdnFetcher;

struct GeometryCdn {
    portrait_gif: Vec<u8>,
    panorama_gif: Vec<u8>,
    still: Vec<u8>,
    requests: AtomicUsize,
}

impl CdnFetcher for GeometryCdn {
    fn fetch_bytes(&self, url: &str) -> Result<Vec<u8>, CdnError> {
        // This wall only requests still renditions. It never downloads an
        // animated original or takes a different path for the GIF filter.
        if !url.contains("/mw690/") {
            return Err(CdnError::Fetch("unexpected gallery rendition".to_owned()));
        }
        self.requests.fetch_add(1, Ordering::SeqCst);
        Ok(if url.ends_with("panorama.gif") {
            self.panorama_gif.clone()
        } else if url.ends_with(".gif") {
            self.portrait_gif.clone()
        } else {
            self.still.clone()
        })
    }
}

fn gif(width: u32, height: u32) -> Vec<u8> {
    let mut bytes = Vec::new();
    let mut encoder = GifEncoder::new(&mut bytes);
    for color in [[200, 30, 10, 255], [10, 20, 200, 255]] {
        encoder
            .encode_frame(Frame::from_parts(
                RgbaImage::from_pixel(width, height, Rgba(color)),
                0,
                0,
                Delay::from_numer_denom_ms(100, 1),
            ))
            .unwrap();
    }
    drop(encoder);
    bytes
}

fn draw(cx: &mut gpui::VisualTestContext) {
    for _ in 0..2 {
        cx.run_until_parked();
        cx.update(|window, app| window.simulate_next_frame(app));
    }
    cx.run_until_parked();
}

#[gpui::test]
fn unknown_gif_and_still_shapes_use_the_same_rendered_geometry_under_filters(
    cx: &mut TestAppContext,
) {
    let home = tempfile::tempdir().unwrap();
    let path = home.path().join("state.sqlite3");
    let db = w2g_db::SyncDatabase::open(&path).unwrap();
    let rows = [
        ("portrait-gif", ".gif"),
        ("portrait-still", ".jpg"),
        ("panorama", ".gif"),
        ("known", ".jpg"),
    ]
    .map(|(id, ext)| {
        // The GIF filter is a persisted lifecycle status, not an extension filter.
        let status = if ext == ".gif" {
            PhotoStatus::Gif
        } else {
            PhotoStatus::Uploaded
        };
        let mut row = PhotoRecord::new(id, "concert", status);
        ext.clone_into(&mut row.ext);
        if id == "known" {
            // Recorded dimensions take precedence over a different rendition.
            row.width = Some(200);
            row.height = Some(200);
        }
        row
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
    let version = w2g_db::db_version_token(&path);
    let (mut runtime, _) = synthetic_thumbnails(&home);
    let mut still = std::io::Cursor::new(Vec::new());
    RgbImage::from_pixel(120, 180, Rgb([72, 81, 90]))
        .write_to(&mut still, image::ImageFormat::Jpeg)
        .unwrap();
    let cdn = Arc::new(GeometryCdn {
        portrait_gif: gif(120, 180),
        panorama_gif: gif(240, 60),
        still: still.into_inner(),
        requests: AtomicUsize::new(0),
    });
    runtime.fixture_cdn = Some(Arc::<GeometryCdn>::clone(&cdn));
    cx.update(|app| {
        gpui_component::init(app);
        app.set_reduce_motion(true);
    });
    let (pane, cx) = mount_photos(cx, |window, cx| PhotosPane::new(runtime, window, cx)).unwrap();
    cx.simulate_resize(size(px(1600.), px(900.)));
    draw(cx);
    let assert_shapes = |cx: &mut gpui::VisualTestContext, expected_count| {
        let shapes = pane.read_with(cx, |pane, _| {
            assert_eq!(pane.page_items().len(), expected_count);
            pane.page_items()
                .iter()
                .zip(&pane.layout.tiles)
                .map(|(photo, tile)| {
                    let key = photo_key(photo);
                    let raster = pane.thumbnails[&key].as_ref().unwrap();
                    assert_eq!(raster.frame_count(), 1, "gallery stays static");
                    let ratio = match photo.pid.as_str() {
                        "portrait-gif" | "portrait-still" => {
                            assert!(photo.width.is_none() && photo.height.is_none());
                            assert!(pane.thumbnail_aspects.contains_key(&key));
                            2. / 3.
                        }
                        "panorama" => 2.,
                        "known" => {
                            assert!(!pane.thumbnail_aspects.contains_key(&key));
                            1.
                        }
                        _ => panic!("unexpected fixture"),
                    };
                    assert_eq!(tile.size.height, (tile.size.width / ratio).round());
                    (tile.size.width, tile.size.height)
                })
                .collect::<Vec<_>>()
        });
        for (index, (width, height)) in shapes.into_iter().enumerate() {
            let selector = [
                "photos-media-0",
                "photos-media-1",
                "photos-media-2",
                "photos-media-3",
            ][index];
            let rendered = cx.debug_bounds(selector).unwrap();
            assert_eq!(rendered.size, size(width, height));
        }
    };
    assert_shapes(cx, 4);
    let requests = cdn.requests.load(Ordering::SeqCst);
    assert_eq!(requests, 4);
    pane.update_in(cx, |pane, window, cx| {
        pane.show_status("gif".to_owned(), window, cx)
    });
    draw(cx);
    assert_shapes(cx, 2);
    pane.update_in(cx, |pane, window, cx| {
        pane.show_status(String::new(), window, cx)
    });
    draw(cx);
    assert_shapes(cx, 4);
    assert_eq!(cdn.requests.load(Ordering::SeqCst), requests);
    assert_eq!(w2g_db::db_version_token(&path), version);
}

#[gpui::test]
fn learned_aspects_survive_eviction_and_preserve_deep_viewport_on_late_decode(
    cx: &mut TestAppContext,
) {
    let home = tempfile::tempdir().unwrap();
    let path = home.path().join("state.sqlite3");
    seed_cleanup_pages(&path, 299).unwrap();
    let version = w2g_db::db_version_token(&path);
    let (runtime, _) = synthetic_thumbnails_at(&home, 120, 180);
    cx.update(|app| {
        gpui_component::init(app);
        app.set_reduce_motion(true);
    });
    let (pane, cx) = mount_photos(cx, |window, cx| PhotosPane::new(runtime, window, cx)).unwrap();
    cx.simulate_resize(size(px(1280.), px(720.)));
    draw(cx);
    let select = photo_control_bounds(cx, "photos-select-0").unwrap();
    cx.simulate_click(select.center(), Modifiers::none());
    pane.update_in(cx, |pane, window, cx| pane.focus.focus(window, cx));
    for _ in 0..64 {
        cx.simulate_keystrokes("pagedown");
        draw(cx);
        if pane.read_with(cx, |pane, _| {
            let page = pane.page.as_ref().unwrap();
            let retained: HashSet<_> = page
                .items
                .iter()
                .map(photo_key)
                .chain(pane.previews.next_row.iter().map(|(key, _, _)| key.clone()))
                .collect();
            assert!(
                pane.thumbnail_aspects
                    .keys()
                    .all(|key| retained.contains(key))
            );
            assert!(pane.thumbnail_aspects.len() <= retained.len());
            page.page >= 4
        }) {
            break;
        }
    }
    let (release, gate) = async_channel::bounded(1);
    let delayed = pane.update(cx, |pane, cx| {
        let page = pane.page.as_ref().unwrap();
        assert!(page.page >= 4);
        assert_eq!(page.items.len() as i64, 4 * page.per_page);
        let row = pane.layout.tiles[page.items.len() / 2];
        pane.gallery_scroll
            .set_offset(point(px(0.), -row.top() - px(17.)));
        let key = photo_key(&page.items[0]);
        // Model an earlier unknown placeholder whose first thumbnail is still
        // in flight. Only the actual fixture loader resolves its geometry.
        assert!(pane.thumbnail_aspects.remove(&key).is_some());
        if let Some(Ok(image)) = pane.thumbnails.remove(&key) {
            cx.drop_image(image, None);
        }
        pane.thumbnail_widths.remove(&key);
        pane.thumbnail_geometry_dirty = true;
        pane.thumbnail_gate = Some(gate);
        pane.prepare_thumbnails(cx);
        cx.notify();
        key
    });
    draw(cx);
    let (anchor, fraction, query, selected) = pane.read_with(cx, |pane, _| {
        assert!(pane.fetching.contains(&delayed));
        assert!(!pane.thumbnail_aspects.contains_key(&delayed));
        let (anchor, fraction) = crate::test_support::viewport_sample(pane, None).unwrap();
        assert!(!pane.selection.selected.is_empty());
        (
            anchor,
            fraction,
            pane.query_id,
            pane.selection.selected.clone(),
        )
    });
    release.try_send(()).unwrap();
    draw(cx);
    let settled = pane.read_with(cx, |pane, _| {
        assert!(pane.thumbnail_aspects.contains_key(&delayed));
        assert_eq!(pane.query_id, query);
        assert_eq!(pane.selection.selected, selected);
        let (visible, new_fraction) =
            crate::test_support::viewport_sample(pane, Some(&anchor)).unwrap();
        assert_eq!(visible, anchor);
        assert!((new_fraction - fraction).abs() < 0.01);
        pane.layout.tiles.clone()
    });
    let (release, gate) = async_channel::bounded(1);
    pane.update(cx, |pane, cx| {
        let image = pane.thumbnails.remove(&delayed).unwrap().unwrap();
        cx.drop_image(image, None);
        pane.thumbnail_widths.remove(&delayed);
        pane.thumbnail_gate = Some(gate);
        pane.prepare_thumbnails(cx);
        cx.notify();
    });
    draw(cx);
    pane.read_with(cx, |pane, _| assert_eq!(pane.layout.tiles, settled));
    release.try_send(()).unwrap();
    draw(cx);
    pane.read_with(cx, |pane, _| {
        assert_eq!(pane.layout.tiles, settled);
        assert_eq!(pane.query_id, query);
        assert_eq!(pane.selection.selected, selected);
    });
    assert_eq!(w2g_db::db_version_token(&path), version);
}
