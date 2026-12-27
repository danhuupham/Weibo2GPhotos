use std::time::Instant;

use w2g_gphotos::error::google_http_status;
use w2g_gphotos::uploader::{LibraryUploadRequest, UploadItem, UploadResult};
use w2g_media::phash_index::Reservation;

use super::persist::finish_commit_batch;
use super::prepare::internal_album_input;
use super::{
    BatchCommitter, BatchUploadStage, CommitAlbumBatchInput, InternalBatchInput,
    InternalCommitOutput, PreparedFullUpload, collect_upload_items, exclude_checkpointed_trash,
    filter_already_trashed_matched,
};
use crate::commit::attach::{
    log_album_attach_pending, log_attach_pending, maybe_auto_split_album, upload_item_years,
};
use crate::commit::lifecycle::{
    AlbumGroup, LibraryCommitOutcome, attach_album, merge_upload_result, resolve_pending_recovery,
    upload_to_library_with_checkpoints,
};
use crate::commit::records::partition_results;
use crate::commit::recovery::recover_attach_pending_404;
use crate::error::SyncError;
use crate::models::{CandidateResult, SyncStats};

/// Attach items a grouped library upload already committed. Confirmed keys
/// were checkpointed before preattach/attach by the shared lifecycle, so no
/// duplicate checkpoint is needed here.
fn attach_preuploaded_batch(
    committer: &BatchCommitter<'_>,
    input: &InternalBatchInput<'_>,
    upload_items: &[UploadItem],
    library_res: &UploadResult,
) -> Result<UploadResult, SyncError> {
    maybe_auto_split_album(
        committer,
        input.album_name,
        &upload_item_years(upload_items),
    )
    .and_then(|()| {
        attach_album(
            committer,
            input.album_name,
            input.batch_num,
            upload_items,
            library_res,
        )
        .map_err(|err| input.attach_error(committer, upload_items, library_res, err))
    })
    .inspect_err(|err| {
        log_album_attach_pending(
            input.results,
            library_res,
            input.album_name,
            &err.to_string(),
        );
    })
}

/// Attach recovered and newly committed items together, in original order.
fn full_upload_batch(
    committer: &BatchCommitter<'_>,
    input: &InternalBatchInput<'_>,
    matched: &mut Vec<CandidateResult>,
    non_upload: &mut Vec<CandidateResult>,
    reservations: &mut [Reservation],
    upload_items: &[UploadItem],
) -> Result<UploadResult, SyncError> {
    let group = AlbumGroup::new(input.album_name, input.fallback_uid, matched);
    let (
        LibraryCommitOutcome {
            result: mut recovered,
            mut trashed_filenames,
        },
        needs,
    ) = resolve_pending_recovery(committer, &group, upload_items)?;
    let has_recovered = !recovered.media_keys.is_empty();
    if !needs.is_empty() {
        let outcome = upload_to_library_with_checkpoints(
            committer.db,
            committer.gp_client,
            &[group],
            LibraryUploadRequest {
                items: &needs,
                threads: input.threads.max(1),
                max_upload_attempts: 2,
                batch: input.batch_num,
                force_upload: input.force_upload,
                stop_event: committer.stop_event,
                staged: input.staged,
            },
        )?;
        trashed_filenames.extend(outcome.trashed_filenames);
        merge_upload_result(&mut recovered, outcome.result);
    }
    exclude_checkpointed_trash(matched, reservations, &trashed_filenames);
    match attach_album(
        committer,
        input.album_name,
        input.batch_num,
        upload_items,
        &recovered,
    ) {
        Ok(res) => Ok(res),
        Err(err) if google_http_status(&err) == Some(404) && has_recovered => {
            recover_attach_pending_404(
                committer,
                input,
                matched,
                non_upload,
                reservations,
                upload_items,
                &needs,
                &recovered,
            )
        }
        Err(err) => {
            log_attach_pending(&recovered, input.album_name, &err.to_string());
            Err(input.attach_error(committer, upload_items, &recovered, err))
        }
    }
}

fn upload_or_attach_batch_items(
    committer: &BatchCommitter<'_>,
    input: &InternalBatchInput<'_>,
    matched: &mut Vec<CandidateResult>,
    non_upload: &mut Vec<CandidateResult>,
    reservations: &mut [Reservation],
    upload_items: &[UploadItem],
    stage: BatchUploadStage<'_>,
    split_before_upload: bool,
) -> Result<UploadResult, SyncError> {
    if upload_items.is_empty() {
        return Ok(UploadResult::default());
    }
    match stage {
        BatchUploadStage::Preattached(res) => Ok(res),
        BatchUploadStage::PreattachFailed(err) => Err(err),
        BatchUploadStage::Preuploaded(library_res) => {
            attach_preuploaded_batch(committer, input, upload_items, library_res)
        }
        BatchUploadStage::FullUpload => {
            if split_before_upload {
                maybe_auto_split_album(
                    committer,
                    input.album_name,
                    &upload_item_years(upload_items),
                )?;
            }
            full_upload_batch(
                committer,
                input,
                matched,
                non_upload,
                reservations,
                upload_items,
            )
        }
    }
}

pub(super) fn commit_batch_internal(
    committer: &BatchCommitter<'_>,
    input: &InternalBatchInput<'_>,
    stage: BatchUploadStage<'_>,
    stats: &mut SyncStats,
    reservations: &mut [Reservation],
) -> Result<InternalCommitOutput, SyncError> {
    let phase_last = Instant::now();
    let (mut matched, mut non_upload) = partition_results(input.results);
    // Preattached results may already exclude a concurrently trashed item
    // (its key was settled trashed before preattach); filtering here moves
    // it to `non_upload` so it settles trashed instead of a false failure.
    if matches!(
        stage,
        BatchUploadStage::FullUpload
            | BatchUploadStage::Preuploaded(_)
            | BatchUploadStage::Preattached(_)
    ) {
        filter_already_trashed_matched(
            committer.db,
            input.album_name,
            &mut matched,
            &mut non_upload,
            reservations,
        )?;
    }
    let upload_items = collect_upload_items(&matched);
    let upload_res = upload_or_attach_batch_items(
        committer,
        input,
        &mut matched,
        &mut non_upload,
        reservations,
        &upload_items,
        stage,
        true,
    )?;
    let upload_attach_ms = phase_last.elapsed().as_millis() as i64;

    finish_commit_batch(
        committer,
        input,
        &matched,
        &non_upload,
        &upload_res,
        upload_attach_ms,
        stats,
        reservations,
    )
}

/// Run the upload/attach RPC phase for a prepared batch on a Phase A worker
/// (the pre-upload `maybe_auto_split_album` already ran in preparation).
pub(crate) fn run_prepared_album_batch(
    committer: &BatchCommitter<'_>,
    input: &CommitAlbumBatchInput<'_>,
    prep: &mut PreparedFullUpload,
    reservations: &mut [Reservation],
) -> Result<(UploadResult, i64), SyncError> {
    let internal = internal_album_input(input);
    let started = Instant::now();
    let res = upload_or_attach_batch_items(
        committer,
        &internal,
        &mut prep.matched,
        &mut prep.non_upload,
        reservations,
        &prep.upload_items,
        BatchUploadStage::FullUpload,
        false,
    )?;
    Ok((res, started.elapsed().as_millis() as i64))
}
