//! Decoupled streaming prefetch (`w2g-prefetch`) feeding byte-bounded
//! [`ReadyPool`](crate::scheduler::ready_pool::ReadyPool) with
//! per-item screening, lock-free uncontested admission, and dynamic
//! [`AutoBalancer`](crate::scheduler::balancer::AutoBalancer) gating.
//!
//! Key items: `streaming_prefetch_worker`, `NetHighJob`, `CpuFinalizeJob`.

mod admission;
mod cpu_worker;
mod feeder;
mod net_worker;
mod pool;

use std::sync::Arc;

use w2g_media::aspect_ratio::AspectRatioFilter;
use w2g_media::face_filter::FacePolicy;
use w2g_media::gif_filter::GifFilter;
use w2g_media::phash_index::AlbumHashIndex;

use crate::models::Candidate;
use crate::screen::candidate::{
    MediaByteFetch, PreparedCandidateMeta, PreviewMatch, ScreenedOriginal,
};

pub(crate) use feeder::streaming_prefetch_worker;

struct AlbumChunkMeta {
    album_idx: usize,
    album_num: u32,
    album_name: String,
    uids: Vec<String>,
    hash_index: Option<AlbumHashIndex>,
    aspect_ratio_filter: AspectRatioFilter,
    gif_filter: GifFilter,
    face_policy: FacePolicy,
}

impl AlbumChunkMeta {
    fn fallback_uid(&self) -> &str {
        self.uids.first().map_or("", String::as_str)
    }
}

struct StreamWorkItem {
    album: Arc<AlbumChunkMeta>,
    cand: Candidate,
}

enum NetHighJob {
    FetchMatchedLarge {
        item: StreamWorkItem,
        meta: PreparedCandidateMeta,
        preview_matched: Option<PreviewMatch>,
        bytes_downloaded: u64,
    },
    FetchLiveOnly {
        item: StreamWorkItem,
        meta: PreparedCandidateMeta,
        original: ScreenedOriginal,
        bytes_downloaded: u64,
    },
}

impl NetHighJob {
    const fn needs_live_gate(&self) -> bool {
        matches!(self, Self::FetchLiveOnly { .. })
    }

    fn into_item(self) -> StreamWorkItem {
        match self {
            Self::FetchMatchedLarge { item, .. } | Self::FetchLiveOnly { item, .. } => item,
        }
    }
}

enum NetJob {
    Initial(Box<StreamWorkItem>),
    High(Box<NetHighJob>, bool),
}

struct CpuPreviewJob {
    item: StreamWorkItem,
    meta: PreparedCandidateMeta,
    preview_bytes: Vec<u8>,
    bytes_downloaded: u64,
}

enum CpuFinalizeJob {
    ScreenOriginal {
        item: StreamWorkItem,
        meta: PreparedCandidateMeta,
        large_res: MediaByteFetch,
        preview_matched: Option<PreviewMatch>,
        bytes_downloaded: u64,
    },
    AlreadyScreened {
        item: StreamWorkItem,
        meta: PreparedCandidateMeta,
        original: ScreenedOriginal,
        prefetched_live: Option<MediaByteFetch>,
        bytes_downloaded: u64,
    },
}

impl CpuFinalizeJob {
    fn into_item(self) -> StreamWorkItem {
        match self {
            Self::ScreenOriginal { item, .. } | Self::AlreadyScreened { item, .. } => item,
        }
    }
}

enum CpuJob {
    Preview(Box<CpuPreviewJob>),
    Finalize(Box<CpuFinalizeJob>),
}
