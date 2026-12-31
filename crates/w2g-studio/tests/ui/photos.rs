//! Cross-workspace `StudioRoot` GPUI tests for Photos gallery, pickers, and notices.

use std::sync::Arc;

use gpui::{Entity, RenderImage, SharedString, TestAppContext, VisualTestContext, px, size};
use w2g_db::queries::{PhotoDetail, PhotoItem, PhotosPage};
use w2g_desktop::runtime::DesktopRuntime;
use w2g_studio_core::{
    locale,
    notices::{NoticeEvent, NoticeLevel, NoticeSource},
    preferences::{Language, Style},
    route::{StudioRoute, Workspace},
    theme::{self, language, paint_scope},
};
use w2g_studio_photos::{PhotosPane, test_support::*};
use w2g_sync::maint::photo_actions::{PhotoActionKind, PhotoActionOutcome, PhotoActionSummary};

use w2g_studio::StudioRoot;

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
    let labels = [read_label("photos-state")?, read_label("photos-summary")?];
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
    let bounds = photo_control_bounds(cx, selector).ok_or_else(|| format!("missing {selector}"))?;
    cx.simulate_click(bounds.center(), gpui::Modifiers::default());
    cx.run_until_parked();
    Ok(())
}

include!("photos/refresh.inc.rs");

include!("photos/gallery.inc.rs");

include!("photos/motion.inc.rs");

include!("photos/restore_notice.inc.rs");

mod scope_picker_tests;

include!("photos/feed_anchor.inc.rs");

include!("photos/fullscreen.inc.rs");

mod preview_paint;
