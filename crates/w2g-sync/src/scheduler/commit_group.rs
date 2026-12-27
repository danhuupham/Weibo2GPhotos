//! Batch/group settlement and commit orchestration for the prefetch pipeline.

mod prepare;
mod settle;

use w2g_gphotos::uploader::UploadResult;

use crate::commit::batch::PreparedFullUpload;
use crate::error::SyncError;
use crate::scheduler::state::PreparedGroup;

pub(crate) use prepare::prepare_group_phase_a;
pub(super) use prepare::prepare_single_batch_group;
pub use settle::{commit_prepared_batch, commit_prepared_group, discard_prepared_batches};
pub(crate) use settle::{discard_prepared_groups, settle_prepared_group_phase_b};

type PreattachedResults = Vec<Option<Result<UploadResult, SyncError>>>;

/// Outcome of Phase A ([`prepare_group_phase_a`]), settled in group order by
/// [`settle_prepared_group_phase_b`] on the commit thread.
#[derive(Debug)]
pub(crate) enum PhaseAOutcome {
    /// Dry-run single-batch group: Phase B settles it via the legacy `FullUpload` path.
    InlineSingle,
    /// Single-batch group whose upload/attach RPC already ran on a Phase A
    /// worker; Phase B only persists/finalizes in order.
    InlineUploaded {
        prep: PreparedFullUpload,
        upload_res: UploadResult,
        rpc_ms: i64,
    },
    /// Single-batch preparation or worker RPC failed; Phase B finalizes the
    /// failure like the legacy settle error path (or discards when aborted
    /// before any RPC was attempted).
    InlineUploadFailed { err: SyncError, rpc_attempted: bool },
    /// Dry-run or attach-pending group: Phase B settles without a library result.
    InlineGroupSettle,
    /// Stage 2 library commit succeeded; attach may already be done by preattach.
    LibraryCommitted {
        progress_label: String,
        progress_batch_num: usize,
        uploaded_items: usize,
        lib_res: UploadResult,
        preattached: PreattachedResults,
    },
    /// Stage 2 upload failed; Phase B finalizes via `fail_all_group_batches`.
    UploadFailed(SyncError),
    /// Abort was already requested before Phase A started; Phase B discards the
    /// uncommitted group (mirrors the pre-pipeline `should_abort` discard).
    Aborted,
}

/// A [`PreparedGroup`] after Phase A, carried back to the commit thread in sequence order.
#[derive(Debug)]
pub(crate) struct PreparedPhaseA {
    pub seq: u64,
    pub group: PreparedGroup,
    pub outcome: PhaseAOutcome,
}

impl PreparedPhaseA {
    /// Snapshot label for the `pipeline_snapshot` log on the commit thread.
    pub(crate) fn path_label(&self) -> &'static str {
        match &self.outcome {
            PhaseAOutcome::InlineSingle | PhaseAOutcome::InlineUploaded { .. } => "single",
            PhaseAOutcome::InlineGroupSettle => "inline_group",
            PhaseAOutcome::LibraryCommitted { .. } => "parallel",
            PhaseAOutcome::InlineUploadFailed { .. } | PhaseAOutcome::UploadFailed(_) => "failed",
            PhaseAOutcome::Aborted => "aborted",
        }
    }
}
