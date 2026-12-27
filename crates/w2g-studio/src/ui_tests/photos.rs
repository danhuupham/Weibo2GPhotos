//! Cross-workspace `StudioRoot` GPUI tests for Photos gallery, pickers, and notices.

use std::sync::Arc;

use gpui::{Entity, RenderImage, SharedString, TestAppContext, VisualTestContext, px, size};
use w2g_db::queries::{PhotoDetail, PhotoItem, PhotosPage};
use w2g_desktop::runtime::DesktopRuntime;
use w2g_studio_core::{
    input::content_viewport,
    locale,
    notices::{NoticeEvent, NoticeLevel, NoticeSource},
    preferences::{Language, Style},
    route::{StudioRoute, Workspace},
    theme::{self, language, paint_scope},
};
use w2g_studio_photos::{PhotosPane, test_support::*};
use w2g_sync::maint::photo_actions::{PhotoActionKind, PhotoActionOutcome, PhotoActionSummary};

use crate::root::StudioRoot;

pub(super) fn make_cleanup_fixture(
    path: &std::path::Path,
) -> Result<PhotoItem, Box<dyn std::error::Error>> {
    make_cleanup_detail_fixture(path).map(|detail| detail.item)
}

fn make_cleanup_detail_fixture(
    path: &std::path::Path,
) -> Result<PhotoDetail, Box<dyn std::error::Error>> {
    use w2g_core::config_profiles::AlbumEntry;
    use w2g_core::models::PhotoStatus;
    use w2g_db::records::{PhotoRecord, PostRecord};

    let db = w2g_db::SyncDatabase::open(path)?;
    db.albums
        .upsert_album_entry(None, AlbumEntry::new("Album A", vec!["100".to_owned()]))?;
    db.albums.set_album_id("Album A", "saved-fixture")?;
    let mut photo = PhotoRecord::new("current-page", "post", PhotoStatus::Uploaded);
    photo.dedup_key = Some("dedup-fixture".to_owned());
    photo.media_key = Some("media-fixture".to_owned());
    db.photos.record_batch_sync(
        "100",
        1,
        &["post"],
        &[photo],
        Some("Album A"),
        &[PostRecord::new("post")],
    )?;
    let detail = w2g_db::ReadOnlyDb::open(path)?
        .query_photo_detail("100", "current-page")?
        .ok_or("missing current-page fixture photo")?;
    Ok(detail)
}

pub(super) fn seed_cleanup_pages(
    path: &std::path::Path,
    per_page: i64,
) -> Result<Vec<PhotoKey>, Box<dyn std::error::Error>> {
    use w2g_core::config_profiles::AlbumEntry;
    use w2g_core::models::PhotoStatus;
    use w2g_db::records::{PhotoRecord, PostRecord};

    let db = w2g_db::SyncDatabase::open(path)?;
    db.albums
        .upsert_album_entry(None, AlbumEntry::new("Album A", vec!["100".to_owned()]))?;
    db.albums.set_album_id("Album A", "saved-fixture")?;
    let photos: Vec<_> = (0..=per_page)
        .map(|n| {
            let mut photo = PhotoRecord::new(format!("fixture-{n}"), "post", PhotoStatus::Uploaded);
            photo.dedup_key = Some(format!("dedup-{n}"));
            photo.media_key = Some(format!("media-{n}"));
            photo
        })
        .collect();
    db.photos.record_batch_sync(
        "100",
        1,
        &["post"],
        &photos,
        Some("Album A"),
        &[PostRecord::new("post")],
    )?;
    Ok(photos
        .into_iter()
        .map(|photo| ("100".to_owned(), photo.pid))
        .collect())
}

fn note_search_status(
    cx: &mut VisualTestContext,
) -> Result<([String; 2], bool), Box<dyn std::error::Error>> {
    let tree = cx
        .update(|window, cx| {
            window.refresh();
            window.draw(cx).clear(cx);
            window.debug_a11y_tree_json()
        })
        .ok_or("capture the rendered Photos accessibility tree")?;
    let tree: serde_json::Value = serde_json::from_str(&tree)?;
    let nodes = tree["nodes"].as_object().ok_or("find AccessKit nodes")?;
    let read_label = |id: &'static str| {
        let element_id = format!("{:?}", gpui::ElementId::from(id));
        nodes
            .values()
            .find(|node| {
                node["element_id"].as_str() == Some(element_id.as_str())
                    && node["aria"]["role"].as_str() == Some("Status")
            })
            .and_then(|node| node["aria"]["label"].as_str())
            .map(str::to_owned)
            .ok_or_else(|| format!("Photos Status node {id} has no accessible label"))
    };
    let labels = [
        read_label("photos-state")?,
        read_label("photos-page-summary")?,
    ];
    let pending = labels[0] == "Loading photos";
    let square = cx.debug_bounds("photos-loading-square");
    if pending != square.is_some() || pending != cx.debug_bounds("photos-pending-summary").is_some()
    {
        return Err("gallery/footer skeleton visibility disagrees with loading status".into());
    }
    if square.is_some_and(|bounds| {
        bounds.size.width <= px(0.) || bounds.size.width != bounds.size.height
    }) {
        return Err("the empty-gallery skeleton is not a nonzero square".into());
    }
    Ok((labels, cx.debug_bounds("clear-note").is_some()))
}

fn click_cleanup_control(cx: &mut VisualTestContext, selector: &'static str) -> Result<(), String> {
    let bounds = cx
        .debug_bounds(selector)
        .ok_or_else(|| format!("missing {selector}"))?;
    cx.simulate_click(bounds.center(), gpui::Modifiers::default());
    cx.run_until_parked();
    Ok(())
}

#[cfg(debug_assertions)]
#[gpui::test]
fn first_scoped_entry_queries_only_the_requested_album_and_viewport(cx: &mut TestAppContext) {
    use gpui::{px, size};
    use w2g_core::config_profiles::AlbumEntry;

    let home = tempfile::tempdir().expect("create synthetic Studio home");
    let path = home.path().join("state.sqlite3");
    let db = w2g_db::SyncDatabase::open(&path).expect("create synthetic library");
    db.albums
        .upsert_album_entry(None, AlbumEntry::new("Bờ biển", vec!["31000".to_owned()]))
        .expect("seed the scoped route");
    drop(db);
    let runtime = offline_runtime(DesktopRuntime::with_credential_store(
        home.path().to_path_buf(),
        home.path().join("config.toml"),
        path,
        Arc::new(w2g_core::credentials::MemoryCredentialStore::default()),
        Arc::new(|| {}),
        Arc::new(|| {}),
    ));
    cx.update(StudioRoot::init_kit);
    let (root, cx) = cx.add_window_view(|window, cx| StudioRoot::in_kit(runtime, true, window, cx));
    let studio = root
        .read_with(cx, |root, _| StudioRoot::entity(root))
        .expect("mount Studio inside Kit");
    cx.simulate_resize(size(px(960.), px(560.)));
    cx.run_until_parked();
    cx.update(|window, app| {
        studio.update(app, |studio, cx| {
            studio.navigate(StudioRoute::PhotosAlbum("Bờ biển".to_owned()), window, cx);
        });
    });
    cx.run_until_parked();
    let pane = studio.read_with(cx, |studio, _| studio.photos.as_ref().unwrap().clone());
    pane.read_with(cx, |pane, _| {
        assert_eq!(pane.filters.album, "Bờ biển");
        assert_eq!(pane.picker_choices, PickerChoices::Ready);
        assert_eq!(pane.page.as_ref().unwrap().per_page, pane.filters.per_page);
        assert_eq!(
            pane.query_id, 1,
            "one load generation for first scoped navigation"
        );
    });
}

#[cfg(debug_assertions)]
fn check_photos_refresh_interval(
    pane: &Entity<PhotosPane>,
    cx: &mut VisualTestContext,
    clock: &gpui::BackgroundExecutor,
    refresh_key: &gpui::Keystroke,
    mut check: impl FnMut(&mut VisualTestContext, bool),
) {
    let previous = pane.read_with(cx, |pane, _| pane.query_id);
    cx.update(|window, app| window.dispatch_keystroke(refresh_key.clone(), app));
    pane.read_with(cx, |pane, _| {
        assert!(pane.loading);
        assert_eq!(pane.query_id, previous.wrapping_add(1));
    });
    for _ in 0..256 {
        let pending = pane.read_with(cx, |pane, _| pane.loading);
        check(cx, pending);
        assert_eq!(
            cx.debug_bounds("photos-refresh-loading")
                .is_some_and(|bounds| {
                    bounds.size.width > px(0.) && bounds.size.height > px(0.)
                }),
            pending,
            "show a visible progress indicator without replacing the settled count"
        );
        if !pending {
            break;
        }
        assert!(
            clock.tick(),
            "the real Photos refresh must still be runnable"
        );
    }
    pane.read_with(cx, |pane, _| {
        assert!(
            !pane.loading && pane.error.is_none(),
            "sample the entire refresh"
        );
        assert_eq!(pane.query_id, previous.wrapping_add(1));
    });
    cx.run_until_parked();
    check(cx, false);
    assert!(cx.debug_bounds("photos-refresh-loading").is_none());
}

#[cfg(debug_assertions)]
fn photos_refresh_summary(
    cx: &mut VisualTestContext,
) -> Result<String, Box<dyn std::error::Error>> {
    let tree = cx
        .update(|window, app| {
            window.refresh();
            window.draw(app).clear(app);
            window.debug_a11y_tree_json()
        })
        .ok_or("render Photos")?;
    let tree: serde_json::Value = serde_json::from_str(&tree)?;
    let id = format!("{:?}", gpui::ElementId::from("photos-page-summary"));
    let nodes = tree["nodes"]
        .as_object()
        .ok_or("find the accessibility node map")?;
    let label = nodes
        .values()
        .find(|node| node["element_id"] == id && node["aria"]["role"] == "Status")
        .and_then(|node| node["aria"]["label"].as_str())
        .ok_or("announce the rendered photo summary")?;
    if cx.debug_bounds("photos-pending-summary").is_some() {
        return Err("retain the settled summary".into());
    }
    Ok(label.to_owned())
}

#[cfg(debug_assertions)]
#[gpui::test]
fn studio_refresh_keeps_settled_empty_and_populated_photos_visible(cx: &mut TestAppContext) {
    use gpui::{px, size};
    use w2g_studio_core::preferences::{Language, Style};

    let home = tempfile::tempdir().unwrap();
    let db_path = home.path().join("state.sqlite3");
    drop(w2g_db::SyncDatabase::open(&db_path).unwrap());
    let runtime = offline_runtime(DesktopRuntime::with_credential_store(
        home.path().to_path_buf(),
        home.path().join("config.toml"),
        db_path.clone(),
        Arc::new(w2g_core::credentials::MemoryCredentialStore::default()),
        Arc::new(|| {}),
        Arc::new(|| {}),
    ));
    let clock = cx.executor();
    cx.update(|app| {
        let mut style = Style::current(app);
        style.language = Language::En;
        style.reduce_motion = true;
        app.set_global(style);
    });
    let (root, cx) = cx.add_window_view(|window, cx| StudioRoot::in_kit(runtime, true, window, cx));
    cx.simulate_accessibility_activation();
    cx.simulate_keystrokes("4");
    cx.run_until_parked();
    let studio = root
        .read_with(cx, |root, _| StudioRoot::entity(root))
        .unwrap();
    let pane = studio.read_with(cx, |studio, _| studio.photos.as_ref().unwrap().clone());

    let refresh_key = gpui::Keystroke::parse(if cfg!(target_os = "macos") {
        "cmd-r"
    } else {
        "ctrl-r"
    })
    .expect("parse Studio refresh shortcut");
    let sizes = [(960., 560.), (1440., 900.)];
    for (width, height) in sizes {
        cx.simulate_resize(size(px(width), px(height)));
        cx.run_until_parked();
        let settled = note_search_status(cx).expect("render the settled empty Photos view");
        assert_eq!(settled.0, ["No photos yet", "0 photos · Page 1 of 1"]);
        let gallery = cx.debug_bounds("photos-gallery").unwrap();
        let footer = cx.debug_bounds("photos-pagination").unwrap();
        check_photos_refresh_interval(&pane, cx, &clock, &refresh_key, |cx, pending| {
            let labels = note_search_status(cx).expect("keep the settled empty Photos view");
            assert_eq!(labels.0[0], "No photos yet");
            assert_eq!(
                labels.0[1],
                if pending {
                    "0 photos · Page 1 of 1 · Loading photos…"
                } else {
                    "0 photos · Page 1 of 1"
                }
            );
            assert_eq!(cx.debug_bounds("photos-gallery"), Some(gallery));
            assert_eq!(cx.debug_bounds("photos-pagination"), Some(footer));
        });
    }

    let key = photo_key(&make_cleanup_fixture(&db_path).expect("seed one real photo"));
    pane.update(cx, |pane, _| {
        let image = image::RgbaImage::from_pixel(32, 32, image::Rgba([60, 90, 130, 255]));
        pane.thumbnails.insert(
            key.clone(),
            Ok(Arc::new(RenderImage::new([image::Frame::new(image)]))),
        );
    });
    let token = w2g_db::db_version_token(&db_path);
    check_photos_refresh_interval(&pane, cx, &clock, &refresh_key, |cx, pending| {
        if pending {
            let labels = note_search_status(cx)
                .expect("the previous empty page remains until the new DB read settles");
            assert_eq!(
                labels.0,
                ["No photos yet", "0 photos · Page 1 of 1 · Loading photos…"]
            );
        } else {
            assert_eq!(
                photos_refresh_summary(cx).expect("retain the rendered page summary"),
                "1 photo · Page 1 of 1"
            );
            assert!(cx.debug_bounds("photos-media-0").is_some());
        }
    });
    click_cleanup_control(cx, "photos-select-0").expect("select the real fixture tile");

    for (width, height) in sizes {
        cx.simulate_resize(size(px(width), px(height)));
        cx.run_until_parked();
        assert_eq!(
            photos_refresh_summary(cx).expect("retain the rendered page summary"),
            "1 photo · Page 1 of 1"
        );
        let media = cx.debug_bounds("photos-media-0").unwrap();
        let footer = cx.debug_bounds("photos-pagination").unwrap();
        check_photos_refresh_interval(&pane, cx, &clock, &refresh_key, |cx, pending| {
            assert_eq!(
                photos_refresh_summary(cx).expect("retain the rendered page summary"),
                if pending {
                    "1 photo · Page 1 of 1 · Loading photos…"
                } else {
                    "1 photo · Page 1 of 1"
                }
            );
            assert_eq!(cx.debug_bounds("photos-media-0"), Some(media));
            assert_eq!(cx.debug_bounds("photos-pagination"), Some(footer));
            pane.read_with(cx, |pane, _| {
                assert_eq!(pane.page_items().first().map(photo_key), Some(key.clone()));
                assert!(pane.selection.selected.contains_key(&key));
                assert!(pane.thumbnails.get(&key).is_some_and(Result::is_ok));
            });
        });
    }
    assert_eq!(w2g_db::db_version_token(&db_path), token);
}

#[cfg(debug_assertions)]
fn populate_grid(
    pane: &mut PhotosPane,
    fixture: &PhotoItem,
) -> Result<(), std::num::TryFromIntError> {
    use image::{Frame, Rgba, RgbaImage};

    let per_page = pane.filters.per_page;
    // The actual test window renders a normal page with in-memory pixels
    // instead of asking the CDN to resolve any of the synthetic item keys.
    let items: Vec<_> = [(120, 180), (150, 200), (180, 120)]
        .into_iter()
        .cycle()
        .take(usize::try_from(per_page)?)
        .enumerate()
        .map(|(i, (width, height))| {
            let mut photo = fixture.clone();
            photo.pid = format!("fixture-{i}");
            photo.filename = Some(format!("Ảnh mùa đông 微博精选 {i}.jpg"));
            photo.album_name = Some("Mùa thu Hà Nội 微博精选".to_owned());
            photo.width = Some(i64::from(width));
            photo.height = Some(i64::from(height));
            let image = RgbaImage::from_pixel(width, height, Rgba([60, 90, 130, 255]));
            pane.thumbnails.insert(
                photo_key(&photo),
                Ok(Arc::new(RenderImage::new([Frame::new(image)]))),
            );
            photo
        })
        .collect();
    pane.page = Some(PhotosPage {
        items,
        total: per_page * 3,
        page: 1,
        per_page,
        pages: 3,
    });
    Ok(())
}

#[cfg(debug_assertions)]
fn check_grid_position(
    cx: &mut VisualTestContext,
    select: gpui::Point<gpui::Pixels>,
) -> Option<()> {
    let before = cx.debug_bounds("photos-media-0")?;
    for id in ["photos-album", "photos-account"] {
        let trigger = cx.debug_bounds(id)?;
        cx.simulate_click(trigger.center(), gpui::Modifiers::default());
        cx.run_until_parked();
        let picker = cx.debug_bounds("photos-picker-all")?;
        assert!(picker.top() >= trigger.bottom() || picker.bottom() <= trigger.top());
        assert!(picker.left() < trigger.right() && picker.right() >= trigger.left());
        assert_eq!(cx.debug_bounds("photos-media-0"), Some(before));
        cx.simulate_keystrokes("escape");
        cx.run_until_parked();
        assert!(cx.debug_bounds("photos-picker-all").is_none());
    }
    assert!(cx.debug_bounds("photos-selection-actions").is_none());
    cx.simulate_click(select, gpui::Modifiers::default());
    cx.run_until_parked();
    assert!(cx.debug_bounds("photos-selection-actions").is_some());
    assert_eq!(cx.debug_bounds("photos-media-0"), Some(before));
    Some(())
}

#[cfg(debug_assertions)]
#[gpui::test]
fn studio_photo_grid_renders_square_media_and_first_row_actions(cx: &mut TestAppContext) {
    use gpui::{Decorations, Tiling, px, size};

    let temp = tempfile::tempdir().unwrap();
    let db_path = temp.path().join("empty.sqlite3");
    drop(w2g_db::SyncDatabase::open(&db_path).unwrap());
    let fixture =
        make_cleanup_fixture(&temp.path().join("fixture.sqlite3")).expect("seed the grid photo");
    let runtime = offline_runtime(DesktopRuntime::with_credential_store(
        temp.path().to_path_buf(),
        temp.path().join("config.toml"),
        db_path,
        Arc::new(w2g_core::credentials::MemoryCredentialStore::default()),
        Arc::new(|| {}),
        Arc::new(|| {}),
    ));
    let platform = cx.clone();
    let (root, cx) = cx.add_window_view(|window, cx| StudioRoot::in_kit(runtime, true, window, cx));
    let studio = root
        .read_with(cx, |root, _| StudioRoot::entity(root))
        .expect("Kit hosts the typed Studio view");
    let handle = cx.update(|window, app| {
        studio.update(app, |studio, cx| {
            studio.navigate(StudioRoute::Workspace(Workspace::Photos), window, cx);
        });
        window.window_handle()
    });
    cx.run_until_parked();
    let pane = studio.read_with(cx, |studio, cx| {
        assert!(studio.dashboard.read(cx).has_loaded_state());
        studio.photos.as_ref().unwrap().clone()
    });
    let four = ("photos-media-3", "photos-select-3");
    let five = ("photos-media-4", "photos-select-4");
    let six = ("photos-media-5", "photos-select-5");
    let seven = ("photos-media-6", "photos-select-6");
    for (width, height, client, compact, (last_tile, last_select)) in [
        (960., 560., false, true, four),
        (1024., 768., false, true, five),
        (1100., 660., false, true, four),
        (1280., 720., false, false, five),
        (1440., 900., false, false, six),
        (1600., 900., false, false, seven),
        (960., 560., true, true, four),
    ] {
        cx.simulate_resize(size(px(width), px(height)));
        platform.simulate_window_decorations_change(
            handle,
            if client {
                Decorations::Client {
                    tiling: Tiling::default(),
                }
            } else {
                Decorations::Server
            },
        );
        cx.run_until_parked();
        pane.update(cx, |pane, cx| {
            assert!(!pane.loading && pane.error.is_none());
            populate_grid(pane, &fixture).expect("valid fixture page size");
            cx.notify();
        });
        cx.run_until_parked();
        let mut bounds = |id| {
            cx.debug_bounds(id)
                .unwrap_or_else(|| panic!("{width}x{height}: missing rendered {id}"))
        };
        let first = bounds("photos-media-0");
        let last = bounds(last_tile);
        let select = bounds(last_select);
        let body = bounds("photos-body");
        let gallery = bounds("photos-gallery");
        let footer = bounds("photos-pagination");
        let (actual_viewport, scale) =
            cx.update(|window, _| (window.viewport_size(), window.scale_factor()));
        assert_eq!(actual_viewport, size(px(width), px(height)));
        assert!(
            cx.debug_bounds("photos-status").is_some() && cx.debug_bounds("photos-sort").is_some(),
            "unified status and sort pickers should stay visible at {width}x{height}, scale {scale}"
        );
        assert_eq!(first.size.width, first.size.height);
        assert_eq!(first.size, last.size);
        assert_eq!(first.origin.y, last.origin.y);
        assert!(first.origin.x < last.origin.x && last.right() <= body.right());
        assert!(
            select.origin.y >= last.bottom(),
            "{width}x{height}, scale {scale}: Select {select:?} overlaps square media {last:?}"
        );
        assert!(
            select.bottom() <= body.bottom() && select.bottom() <= gallery.bottom(),
            "{width}x{height}, scale {scale}, client {client}, compact {compact}: Select {select:?} is clipped; media {last:?}, gallery {gallery:?}, body {body:?}, footer {footer:?}"
        );
        assert!(
            select.origin.x >= last.origin.x && select.right() <= last.right(),
            "{width}x{height}, scale {scale}: Select {select:?} extends outside its card width {last:?}"
        );
        assert!(footer.origin.y >= body.bottom());
        // Kit's client border is one pixel plus its 20px Linux shadow.
        let frame_bottom = if client {
            if cfg!(target_os = "linux") { 21. } else { 1. }
        } else {
            0.
        };
        assert_eq!(footer.bottom(), px(height - 12. - frame_bottom));
        check_grid_position(cx, select.center())
            .expect("open and close both filters before selecting a photo");
        pane.update(cx, |pane, cx| {
            assert_eq!(pane.selection.selected.len(), 1);
            pane.selection.clear();
            cx.notify();
        });
    }
}

#[cfg(debug_assertions)]
#[gpui::test]
fn photos_gallery_fills_viewport_height_without_bottom_void(cx: &mut TestAppContext) {
    use gpui::{px, size};

    let temp = tempfile::tempdir().unwrap();
    let db_path = temp.path().join("empty.sqlite3");
    drop(w2g_db::SyncDatabase::open(&db_path).unwrap());
    let fixture =
        make_cleanup_fixture(&temp.path().join("fixture.sqlite3")).expect("seed the grid photo");
    let runtime = offline_runtime(DesktopRuntime::with_credential_store(
        temp.path().to_path_buf(),
        temp.path().join("config.toml"),
        db_path,
        Arc::new(w2g_core::credentials::MemoryCredentialStore::default()),
        Arc::new(|| {}),
        Arc::new(|| {}),
    ));
    let (root, cx) = cx.add_window_view(|window, cx| StudioRoot::in_kit(runtime, true, window, cx));
    let studio = root
        .read_with(cx, |root, _| StudioRoot::entity(root))
        .expect("Kit hosts the typed Studio view");
    cx.update(|window, app| {
        studio.update(app, |studio, cx| {
            studio.navigate(StudioRoute::Workspace(Workspace::Photos), window, cx);
        });
    });
    cx.run_until_parked();
    let pane = studio.read_with(cx, |studio, _| studio.photos.as_ref().unwrap().clone());
    for (width, height) in [
        (960., 560.),
        (1024., 768.),
        (1100., 720.),
        (1280., 720.),
        (1440., 900.),
        (1600., 900.),
        (1920., 1080.),
    ] {
        cx.simulate_resize(size(px(width), px(height)));
        cx.run_until_parked();
        let (count, query) = pane.update(cx, |pane, cx| {
            populate_grid(pane, &fixture).expect("valid fixture page size");
            cx.notify();
            (pane.page_items().len(), pane.query_id)
        });
        settle_gallery_layout(cx);
        let body = cx.debug_bounds("photos-body").expect("photos body");
        let gallery = cx.debug_bounds("photos-gallery").expect("photos gallery");
        let last_tile = cx
            .debug_bounds("photos-tile-last")
            .expect("last photo tile");
        let (_, _, _, compact) = gallery_metrics(width, height);
        let container_bottom = if compact {
            body.bottom()
        } else {
            gallery.bottom()
        };
        let slack = container_bottom - last_tile.bottom();
        if compact {
            assert!(
                slack <= px(12.),
                "{width}x{height}: gallery {gallery:?}, body {body:?}, last_tile {last_tile:?}, slack {slack:?} (per_page={count})"
            );
        } else {
            assert!(
                last_tile.bottom() <= gallery.bottom(),
                "{width}x{height}: last tile {last_tile:?} overflows gallery {gallery:?} (per_page={count})"
            );
            assert!(
                slack <= px(64.),
                "{width}x{height}: gallery {gallery:?}, last_tile {last_tile:?}, slack {slack:?} (per_page={count})"
            );
            let viewport_height = cx.update(|window, _| content_viewport(window).height);
            pane.read_with(cx, |pane, _| {
                assert_eq!(
                    pane.wide_gallery_chrome
                        .map(|chrome| viewport_height - chrome),
                    Some(gallery.size.height),
                    "{width}x{height}: fit the rendered gallery instead of estimated chrome"
                );
                assert_eq!(
                    pane.query_id, query,
                    "fitting chrome must not query another page"
                );
                assert_eq!(pane.page_items().len(), count);
                assert_eq!(
                    pane.gallery_scroll.max_offset().y,
                    px(0.),
                    "{width}x{height}: wide gallery should fit without vertical scroll"
                );
            });
        }
    }
    check_photo_notice(cx, &pane, &fixture);
    assert!(
        check_mixed_notice_scrolling(cx, &studio, &pane, &fixture).is_some(),
        "both notices and the compact viewport must be rendered"
    );
}

#[cfg(debug_assertions)]
fn settle_gallery_layout(cx: &mut VisualTestContext) {
    // TestWindow has no platform frame loop. A resize can already have
    // queued a sample before populated results mounted their selection bar.
    for _ in 0..2 {
        cx.run_until_parked();
        cx.update(|window, app| {
            window.simulate_next_frame(app);
        });
    }
    cx.run_until_parked();
}

#[cfg(debug_assertions)]
fn check_photo_notice(cx: &mut VisualTestContext, pane: &Entity<PhotosPane>, fixture: &PhotoItem) {
    use gpui::{px, size};

    cx.simulate_resize(size(px(1440.), px(900.)));
    cx.run_until_parked();
    let populated = pane.update(cx, |pane, cx| {
        let result = populate_grid(pane, fixture);
        cx.notify();
        result
    });
    assert!(populated.is_ok(), "{populated:?}");
    settle_gallery_layout(cx);
    let geometry = |cx: &mut VisualTestContext| {
        ["photos-gallery", "photos-body", "photos-tile-last"].map(|name| cx.debug_bounds(name))
    };
    let before = geometry(cx);
    assert!(before.iter().all(Option::is_some));
    pane.update(cx, |_, cx| {
        cx.emit(NoticeEvent::Show(
            NoticeSource::Photos,
            NoticeLevel::Warning,
            "Ảnh chưa được chuyển vì thao tác dọn dẹp cần kiểm tra lại. "
                .repeat(8)
                .into(),
        ));
    });
    cx.run_until_parked();
    let notice = cx.debug_bounds("studio-notice-photos");
    assert!(notice.is_some_and(|notice| notice.size.height > px(80.)));
    assert_eq!(
        geometry(cx),
        before,
        "the wrapped toast must not move the gallery"
    );
    assert_eq!(
        pane.read_with(cx, |pane, _| pane.gallery_scroll.max_offset().y),
        px(0.)
    );

    let dismiss = cx.debug_bounds("dismiss-studio-notice-photos");
    assert!(dismiss.is_some());
    if let Some(dismiss) = dismiss {
        cx.simulate_click(dismiss.center(), gpui::Modifiers::default());
        cx.run_until_parked();
    }
    assert!(cx.debug_bounds("studio-notice-photos").is_none());
    assert_eq!(geometry(cx), before);

    check_gallery_page_reset_when_scrolled(cx, pane);
    check_photo_pager_with_notice(cx, pane, fixture);
}

#[cfg(debug_assertions)]
fn check_gallery_page_reset_when_scrolled(cx: &mut VisualTestContext, pane: &Entity<PhotosPane>) {
    use gpui::{point, px};

    // Add another set of rendered tiles with distinct keys and existing
    // in-memory thumbnails. The overflow must come from content, not a toast.
    pane.update(cx, |pane, cx| {
        add_fixture_overflow(pane);
        cx.notify();
    });
    cx.run_until_parked();
    let max_scroll = pane.read_with(cx, |pane, _| pane.gallery_scroll.max_offset().y);
    assert!(
        max_scroll > px(0.),
        "extra rendered rows must overflow the gallery"
    );
    pane.update(cx, |pane, cx| {
        pane.gallery_scroll
            .set_offset(point(px(0.), -max_scroll.min(px(120.))));
        cx.notify();
    });
    cx.run_until_parked();
    pane.update_in(cx, |pane, window, cx| {
        assert!(
            pane.gallery_scroll.offset().y < px(0.),
            "a painted frame must be scrolled"
        );
        pane.set_page_for_test(2, window, cx);
        assert_eq!(pane.filters.page, 2);
        assert_eq!(pane.gallery_scroll.offset().y, px(0.));
    });
}

#[cfg(debug_assertions)]
fn add_fixture_overflow(pane: &mut PhotosPane) {
    if let Some(page) = &mut pane.page {
        let first_rows = page.items.clone();
        for mut photo in first_rows {
            let thumbnail = pane.thumbnails.get(&photo_key(&photo)).cloned();
            photo.pid += "-overflow";
            if let Some(thumbnail) = thumbnail {
                pane.thumbnails.insert(photo_key(&photo), thumbnail);
            }
            page.items.push(photo);
        }
    }
}

#[cfg(debug_assertions)]
fn check_photo_pager_with_notice(
    cx: &mut VisualTestContext,
    pane: &Entity<PhotosPane>,
    fixture: &PhotoItem,
) {
    use gpui::{px, size};

    cx.simulate_resize(size(px(960.), px(560.)));
    cx.update(|window, app| {
        let mut style = Style::current(app);
        style.size = 18;
        style.reduce_motion = true;
        theme::update(app, style, window.appearance());
    });
    cx.run_until_parked();
    let populated = pane.update_in(cx, |pane, window, cx| {
        pane.filters.page = 1;
        let result = populate_grid(pane, fixture);
        pane.jump
            .update(cx, |jump, cx| jump.set_value("2", window, cx));
        cx.emit(NoticeEvent::Show(
            NoticeSource::Photos,
            NoticeLevel::Success,
            "Photos checked and updated.".into(),
        ));
        cx.notify();
        result
    });
    assert!(populated.is_ok(), "{populated:?}");
    cx.run_until_parked();
    let notice = cx.debug_bounds("studio-notice-photos");
    let pager = cx.debug_bounds("photos-pagination");
    assert!(
        notice
            .zip(pager)
            .is_some_and(|(n, p)| n.bottom() < p.origin.y)
    );
    let before = pane.read_with(cx, |pane, cx| {
        assert_eq!(pane.filters.page, 1);
        assert_eq!(pane.jump.read(cx).value(), "2");
        pane.query_id
    });
    let go = cx.debug_bounds("photos-page-go");
    assert!(go.is_some());
    if let Some(go) = go {
        cx.simulate_click(go.center(), gpui::Modifiers::default());
        cx.run_until_parked();
    }
    // The empty SQLite fixture can clamp a settled page 2 back to 1,
    // but the clickable Go button must still dispatch a new page query.
    assert_ne!(pane.read_with(cx, |pane, _| pane.query_id), before);
    assert!(cx.debug_bounds("studio-notice-photos").is_some());
}

#[cfg(debug_assertions)]
fn check_mixed_notice_scrolling(
    cx: &mut VisualTestContext,
    studio: &Entity<StudioRoot>,
    pane: &Entity<PhotosPane>,
    fixture: &PhotoItem,
) -> Option<()> {
    use gpui::px;

    // The compact pager check leaves its photo notice showing at 960×560.
    // Emit an older Sync result, then replace the photo result with a
    // longer one so the scrollable receipt and an older dismissal coexist.
    let (dashboard, notices) = studio.read_with(cx, |studio, _| {
        (studio.dashboard.clone(), studio.notices.clone())
    });
    dashboard.update(cx, |_, cx| {
        cx.emit(NoticeEvent::Show(
            NoticeSource::Sync,
            NoticeLevel::Success,
            "Global Sync fixture finished.".into(),
        ));
    });
    let body = pane.update(cx, |pane, cx| {
        pane.filters.page = 1;
        populate_grid(pane, fixture).ok()?;
        add_fixture_overflow(pane);
        cx.emit(NoticeEvent::Show(
            NoticeSource::Photos,
            NoticeLevel::Warning,
            "Photo review found an item that needs a closer look before changing the library. "
                .repeat(24)
                .into(),
        ));
        cx.notify();
        Some(pane.body_scroll.clone())
    })?;
    settle_gallery_layout(cx);
    let scroll = notices.read_with(cx, |notices, _| {
        notices.test_message_scroll(NoticeSource::Photos)
    })?;
    let position = cx.debug_bounds("studio-notice-message-photos")?.center();
    cx.simulate_mouse_move(position, None, gpui::Modifiers::none());
    settle_gallery_layout(cx);
    let position = cx.debug_bounds("studio-notice-message-photos")?.center();
    let max_scroll = scroll.max_offset().y;
    assert!(max_scroll > px(0.), "the full receipt exceeds its viewport");
    assert_eq!(scroll.offset().y, px(0.));
    assert!(body.max_offset().y > px(0.), "Photos can also scroll");
    let old_body_offset = body.offset();
    cx.simulate_event(gpui::ScrollEvent {
        position,
        delta: gpui::ScrollDelta::Pixels(gpui::point(px(0.), -max_scroll)),
        modifiers: gpui::Modifiers::none(),
        touch_phase: gpui::TouchPhase::Moved,
        source: gpui::ScrollSource::Pointer,
    });
    settle_gallery_layout(cx);
    assert_eq!(
        scroll.offset().y,
        -max_scroll,
        "the final line is reachable"
    );
    assert_eq!(
        body.offset(),
        old_body_offset,
        "Photos did not take the wheel"
    );

    let dismiss = cx.debug_bounds("dismiss-studio-notice-sync")?.center();
    assert!(cx.update(|window, _| window.fully_visible_bounds().contains(&dismiss)));
    cx.simulate_click(dismiss, gpui::Modifiers::none());
    settle_gallery_layout(cx);
    assert!(cx.debug_bounds("studio-notice-sync").is_none());
    assert!(cx.debug_bounds("studio-notice-photos").is_some());
    Some(())
}

#[cfg(debug_assertions)]
#[gpui::test]
fn selected_restore_notice_distinguishes_request_acceptance_from_photo_confirmation(
    cx: &mut TestAppContext,
) {
    use gpui::{px, size};
    use w2g_studio_core::{
        locale,
        preferences::{Language, Style},
        theme,
    };

    let _locale = locale::lock_component_locale_for_test();
    let temp = tempfile::tempdir().expect("create an isolated Studio home");
    let db_path = temp.path().join("state.sqlite3");
    w2g_db::SyncDatabase::open(&db_path)
        .expect("create an empty photo catalog")
        .close();
    let version = w2g_db::db_version_token(&db_path);
    let runtime = offline_runtime(DesktopRuntime::with_credential_store(
        temp.path().to_path_buf(),
        temp.path().join("config.toml"),
        db_path.clone(),
        Arc::new(w2g_core::credentials::MemoryCredentialStore::default()),
        Arc::new(|| {}),
        Arc::new(|| {}),
    ));
    cx.update(|app| {
        let mut style = Style::current(app);
        style.language = Language::En;
        app.set_global(style);
    });
    let (root, cx) = cx.add_window_view(|window, cx| StudioRoot::in_kit(runtime, true, window, cx));
    cx.simulate_resize(size(px(960.), px(560.)));
    cx.simulate_accessibility_activation();
    let studio = root
        .read_with(cx, |root, _| StudioRoot::entity(root))
        .expect("mount Studio inside Kit");
    cx.run_until_parked();
    cx.simulate_keystrokes("ctrl-j");
    cx.run_until_parked();
    click_cleanup_control(cx, "activity-route-Open trash").expect("open Trash from Activity");
    let pane = studio.read_with(cx, |studio, _| {
        assert_eq!(studio.page, Workspace::Photos);
        assert!(!studio.activity_open);
        studio.photos.clone().expect("open the Photos trash view")
    });
    pane.read_with(cx, |pane, _| assert_eq!(pane.filters.status, "trashed"));

    for (action, accepted_entries, english, vietnamese) in [
        (
            PhotoActionKind::Restore,
            2,
            "Google Photos accepted restore batches without confirming individual photos. Selected entries: 2 in accepted batches; 1 skipped; 1 failed.",
            "Google Photos đã tiếp nhận yêu cầu khôi phục theo lô nhưng chưa xác nhận từng ảnh. Trong các mục đã chọn: 2 thuộc lô đã tiếp nhận, 1 bị bỏ qua, 1 gặp lỗi.",
        ),
        (
            PhotoActionKind::Restore,
            0,
            "No restore request was confirmed. 1 skipped, 1 failed.",
            "Chưa có yêu cầu khôi phục nào được xác nhận. Bỏ qua 1, lỗi 1.",
        ),
        (
            PhotoActionKind::Archive,
            1,
            "Archive: 1 applied, 1 skipped, 1 failed",
            "Lưu trữ: đã áp dụng 1, bỏ qua 1, lỗi 1",
        ),
    ] {
        let summary = synthetic_restore_summary(action, accepted_entries);
        pane.update_in(cx, |pane, window, cx| {
            pane.run_action_for_test(action, window, cx, move |_, _| Ok(summary));
        });
        cx.run_until_parked();
        for (language, expected) in [(Language::En, english), (Language::Vi, vietnamese)] {
            let tree = cx
                .update(|window, app| {
                    let mut style = Style::current(app);
                    style.language = language;
                    theme::update(app, style, window.appearance());
                    window.refresh();
                    window.draw(app).clear(app);
                    window.debug_a11y_tree_json()
                })
                .expect("capture the same retained Photos receipt after changing language");
            assert!(cx.debug_bounds("studio-notice-message-photos").is_some());
            assert!(
                tree.contains(&format!("{expected} • Synthetic batch failure")),
                "{tree}"
            );
        }
    }

    assert_eq!(w2g_db::db_version_token(&db_path), version);
}

#[cfg(debug_assertions)]
fn synthetic_restore_summary(
    action: PhotoActionKind,
    accepted_entries: usize,
) -> PhotoActionSummary {
    use w2g_sync::maint::photo_actions::PhotoActionItemResult;

    let items = [
        ("local-1", PhotoActionOutcome::Applied, None),
        ("local-2", PhotoActionOutcome::Applied, None),
        (
            "skipped",
            PhotoActionOutcome::Skipped,
            Some("Synthetic skip"),
        ),
        (
            "failed",
            PhotoActionOutcome::Failed,
            Some("Synthetic batch failure"),
        ),
    ]
    .into_iter()
    .enumerate()
    .filter(|(offset, (_, outcome, _))| {
        *offset < accepted_entries || *outcome != PhotoActionOutcome::Applied
    })
    .map(|(_, (pid, outcome, reason))| PhotoActionItemResult {
        uid: Some("fixture-account".to_owned()),
        pid: Some(pid.to_owned()),
        post_id: None,
        album: None,
        previous_status: None,
        status: None,
        dedup_key: (outcome == PhotoActionOutcome::Applied)
            .then(|| "fixture-shared-remote-key".to_owned()),
        outcome,
        reason: reason.map(str::to_owned),
    })
    .collect::<Vec<_>>();
    PhotoActionSummary {
        action,
        dry_run: false,
        note: None,
        requested: items.len(),
        eligible: items.len() - 1,
        applied: accepted_entries,
        skipped: 1,
        failed: 1,
        items,
    }
}

// --- Photos picker / view StudioRoot tests ---

mod scope_picker_tests {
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
        let (root, cx) =
            cx.add_window_view(|window, cx| StudioRoot::in_kit(runtime, true, window, cx));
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

    fn query(
        pane: &Entity<PhotosPane>,
        cx: &mut VisualTestContext,
        picker: Picker,
    ) -> SharedString {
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
        cx.simulate_keystrokes("4");
        studio.read_with(cx, |studio, _| {
            assert_eq!(studio.page, Workspace::Photos);
        });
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
        let (note, scope) = pane.read_with(cx, |pane, app| {
            (
                gpui::Focusable::focus_handle(pane.note.read(app), app),
                pane.pickers.scopes[0].clone(),
            )
        });
        assert!(cx.update(|window, app| scope.contains_focused(window, app)));
        cx.update(|window, app| {
            pane.update(app, |pane, cx| pane.focus_search_for_test(window, cx));
            // GPUI dispatches the stock control's blur on the next focused frame.
            window.draw(app).clear(app);
        });
        cx.run_until_parked();
        assert!(cx.update(|window, _| note.is_focused(window)));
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

        cx.update(|window, app| {
            pane.update(app, |pane, cx| pane.focus_search_for_test(window, cx));
        });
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
        assert!(failed.contains("Không tải được lựa chọn."));
        assert!(!failed.contains("Could not load local choices."));
    }
}
