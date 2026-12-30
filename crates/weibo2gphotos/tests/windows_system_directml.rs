//! Reuse the media crate's pinned offline vectors under the modern host's
//! actual DirectML link configuration, not the SDK import used by default.
#![cfg(windows)]

extern crate w2g_platform as _;

#[path = "../../w2g-media/tests/it/main.rs"]
mod media_vectors;
