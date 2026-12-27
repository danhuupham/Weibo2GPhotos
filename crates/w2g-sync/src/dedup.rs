//! Unified album-scoped visual deduplication: cross-batch & intra-batch arbitration and retirement.

pub mod arbitrate;
pub mod retire;

pub use arbitrate::{
    AlbumCollisionCtx, CollisionProbe, DisplacementDecision, arbitrate_batch_matches,
    resolve_displaced_photos,
};
pub use retire::{
    IdenticalReplacementInput, TrashTarget, replace_identical_items, retire_displaced_items,
    trash_displaced_targets,
};
