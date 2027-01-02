//! Standalone GPUI UI tests for `PhotosPane`.

use super::*;
use crate::loupe::CoverPickResult;
use crate::test_support::photo_control_bounds;
use crate::thumbnails::{MAX_THUMB_CACHE, THUMB_WORKERS};
use gpui::{AppContext as _, Context, Entity, TestAppContext, Window};
use std::time::Duration;
use w2g_db::queries::{PhotoDetail, PhotoItem};
use w2g_studio_core::locale::tr;
use w2g_sync::maint::photo_actions::PhotoActionKind;

fn mount_photos(
    cx: &mut TestAppContext,
    build: impl FnOnce(&mut Window, &mut Context<'_, PhotosPane>) -> PhotosPane,
) -> Result<(Entity<PhotosPane>, &mut gpui::VisualTestContext), String> {
    let (root, cx) = cx.add_window_view(|window, cx| {
        let pane = cx.new(|cx| {
            let mut pane = build(window, cx);
            if pane.query_id == 0 {
                pane.refresh(window, cx);
            }
            pane
        });
        gpui_component::Root::new(pane, window, cx)
    });
    let pane = root
        .read_with(cx, |root, _| root.view().clone().downcast::<PhotosPane>())
        .map_err(|error| format!("Kit Root did not contain Photos: {error:?}"))?;
    Ok((pane, cx))
}

mod feed;
mod gallery_aspect;
mod gif;
mod motion;

include!("ui_tests/loading_and_search.inc.rs");

include!("ui_tests/filtered_cleanup.inc.rs");

include!("ui_tests/selection_actions.inc.rs");

include!("ui_tests/localized_tiles.inc.rs");
