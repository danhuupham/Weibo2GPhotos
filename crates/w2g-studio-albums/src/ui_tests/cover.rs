use crate::cover::ThumbnailSource;
use crate::cover::grid::{
    COVER_PREVIEW_IMAGE_SELECTOR, CoverGrid, MAX_COVER_COLUMNS, MAX_COVER_TILE, MIN_COVER_TILE,
    cell_matches_saved_cover, cover_candidate_preview,
};
use crate::cover_test_support::{click_cover_page, cover_page_button};
use crate::{AlbumsPane, Confirmation, Stage};
use gpui::{Context, ElementId, RenderImage, div, prelude::*, px};
use gpui::{
    KeyDownEvent, KeyUpEvent, Keystroke, Modifiers, MouseButton, Render, TestAppContext,
    VisualTestContext, Window, point, size,
};
use image::{Frame, Rgba, RgbaImage};
use std::path::Path;
use std::sync::Arc;
use w2g_core::config::save_config_doc;
use w2g_core::config_profiles::{AlbumEntry, ConfigDocument};
use w2g_core::credentials::MemoryCredentialStore;
use w2g_db::ReadOnlyDb;
use w2g_db::records::CoverSlotKey;
use w2g_desktop::runtime::DesktopRuntime;
use w2g_studio_core::locale::message;
use w2g_studio_core::theme::paint_scope;
use w2g_sync::maint::cover_picker::{PickerAlbum, PickerCell};

mod motion;

include!("cover/profile_and_feedback.inc.rs");

include!("cover/previews_and_grid.inc.rs");

include!("cover/refresh.inc.rs");

include!("cover/selection_and_paging.inc.rs");

include!("cover/layout_and_binding.inc.rs");
