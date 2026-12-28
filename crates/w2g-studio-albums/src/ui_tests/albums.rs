//! Standalone GPUI UI tests for `AlbumsPane`.

use super::test_window::{TestAlbumWindow, add_album_view, mount_album};
use crate::*;
use gpui::{Entity, Focusable, KeyDownEvent, TestAppContext, VisualTestContext};
use gpui::{prelude::*, px};
use gpui_component::WindowExt as _;
use gpui_component::dialog::DialogEntrance;
use std::sync::Arc;
use w2g_core::config::save_config_doc;
use w2g_core::config_profiles::ConfigDocument;
use w2g_core::credentials::MemoryCredentialStore;
use w2g_studio_core::locale::{message, tr};

include!("albums/profile_review.inc.rs");

include!("albums/preview_and_feedback.inc.rs");

include!("albums/roster_navigation.inc.rs");
