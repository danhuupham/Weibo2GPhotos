use crate::types::{
    JobKind, JobOutcomeCounts, JobOutcomeDetails, JobOutcomeKind, JobOutcomeText, JobText,
};
use std::io;
use std::path::PathBuf;
use w2g_db::DbError;
use w2g_gphotos::error::{GPhotosError, RpcError, google_http_status};
use w2g_sync::SyncError;
use w2g_sync::maint::MaintError;
use w2g_weibo::cdn::MediaFetchError;

/// Typed errors produced by Desktop Studio background jobs and startup toggling.
#[derive(Debug, thiserror::Error)]
pub enum DesktopJobError {
    #[error("{0}")]
    Settings(String),
    #[error("{0}")]
    Message(String),
    #[error("{summary}")]
    Outcome {
        summary: String,
        local_summary: JobOutcomeText,
        details: JobOutcomeDetails,
    },
    #[error("Database error: {0}")]
    Db(#[from] DbError),
    #[error("Database not found at {}", .0.display())]
    DbNotFound(PathBuf),
    #[error("{0}")]
    Sync(#[from] SyncError),
    #[error("{0}")]
    Maint(#[from] MaintError),
    #[error("Media error: {0}")]
    Media(#[from] MediaFetchError),
    #[error("{0}")]
    MissingArg(&'static str),
    #[error("{0}")]
    DbIntegrityFailed(String),
    #[error("Failed to spawn {kind} thread: {source}")]
    ThreadSpawn {
        kind: &'static str,
        #[source]
        source: io::Error,
    },
    #[error("current_exe failed: {0}")]
    CurrentExe(#[source] io::Error),
    #[error("Failed to update startup setting: {0}")]
    StartupUpdate(#[source] io::Error),
}

// Failure details used by unattended services must not include raw worker errors.
#[derive(Debug)]
pub struct JobFailure {
    pub id: u64,
    pub kind: JobKind,
    pub reason: &'static str,
}

impl DesktopJobError {
    pub(crate) fn outcome(text: JobText, kind: JobOutcomeKind, counts: JobOutcomeCounts) -> Self {
        Self::Outcome {
            summary: text.english(),
            local_summary: JobOutcomeText(Box::new(text)),
            details: JobOutcomeDetails {
                kind,
                counts,
                phase: None,
            },
        }
    }

    pub(super) fn details(&self) -> Option<JobOutcomeDetails> {
        let mut counts = JobOutcomeCounts::default();
        let kind = match self {
            Self::Outcome { details, .. } => return Some(*details),
            Self::Maint(
                MaintError::ScheduledCleanupStoppedBeforeScan
                | MaintError::RestoreStoppedBeforeApply
                | MaintError::StoppedBeforeApply(_),
            ) => JobOutcomeKind::Cancelled,
            Self::Maint(MaintError::RestoreApplyInterrupted { persisted }) => {
                counts.processed = Some(*persisted as u64);
                JobOutcomeKind::ApplyIncomplete
            }
            Self::Maint(MaintError::ApplyIncomplete {
                applied, source, ..
            }) => {
                // Nested passes can report separate confirmed prefixes; those are not a total.
                if !matches!(source.as_ref(), MaintError::ApplyIncomplete { .. }) {
                    counts.processed = Some(*applied as u64);
                }
                JobOutcomeKind::ApplyIncomplete
            }
            Self::Sync(SyncError::Interrupted(_)) => JobOutcomeKind::Interrupted,
            Self::Sync(err) if err.is_login_required() => JobOutcomeKind::LoginRequired,
            _ if self.google_login_required() => JobOutcomeKind::LoginRequired,
            Self::Maint(MaintError::GPhotos(GPhotosError::Rpc(error)))
            | Self::Sync(SyncError::GPhotos(GPhotosError::Rpc(error)))
                if google_http_status(error) == Some(429) =>
            {
                JobOutcomeKind::RateLimited
            }
            _ => return None,
        };
        Some(JobOutcomeDetails {
            kind,
            phase: None,
            counts,
        })
    }

    fn google_login_required(&self) -> bool {
        match self {
            Self::Maint(MaintError::GPhotos(GPhotosError::Rpc(RpcError::InvalidAuthData(_))))
            | Self::Sync(SyncError::GPhotos(GPhotosError::Rpc(RpcError::InvalidAuthData(_)))) => {
                true
            }
            Self::Maint(err) => err.is_google_auth_expired(),
            Self::Sync(err) => err.is_google_auth_expired(),
            _ => false,
        }
    }

    pub(super) fn foreground_reason(&self) -> &'static str {
        match self {
            Self::Sync(SyncError::FaceFilter(_)) => {
                "Could not initialize face screening; check the YuNet model."
            }
            Self::Sync(err) if err.is_login_required() => {
                "Weibo login required; check auth status."
            }
            Self::Maint(MaintError::RestoreApplyInterrupted { .. }) => {
                "Restore did not finish. Review the current Trash before retrying."
            }
            Self::Maint(MaintError::ApplyIncomplete { .. }) => {
                "Some changes may have applied. Review before retrying."
            }
            _ if self.google_login_required() => "Google Photos login required; check auth status.",
            Self::Maint(MaintError::GPhotos(GPhotosError::Rpc(error)))
            | Self::Sync(SyncError::GPhotos(GPhotosError::Rpc(error)))
                if google_http_status(error) == Some(429) =>
            {
                "Rate limit reached. Review before retrying."
            }
            Self::Outcome { details, .. } => match details.kind {
                JobOutcomeKind::MissingSource => "A configured cleanup source is unavailable.",
                JobOutcomeKind::NoEligibleSource => "No eligible cleanup source was checked.",
                JobOutcomeKind::RateLimited => {
                    "Search stopped at its quota; review the scope later."
                }
                JobOutcomeKind::ScanIncomplete => "Cleanup could not finish scanning its sources.",
                JobOutcomeKind::ApplyIncomplete => {
                    "Some changes could not be confirmed. Review before retrying."
                }
                _ => "The background job did not complete.",
            },
            Self::Settings(_) | Self::Sync(SyncError::Config(_)) => "Invalid job configuration.",
            Self::Db(_) | Self::DbNotFound(_) | Self::Sync(SyncError::Db(_)) => {
                "The job could not access its database."
            }
            Self::Sync(SyncError::Interrupted(_)) => "Sync was interrupted.",
            Self::ThreadSpawn { .. } => "Could not start the job worker.",
            _ => "The background job did not complete.",
        }
    }
}

pub(crate) struct JobCompletion {
    pub(super) summary: String,
    pub(super) local_summary: Option<Box<JobText>>,
    pub(super) details: Option<JobOutcomeDetails>,
}

impl JobCompletion {
    pub(crate) fn with_text(text: JobText, kind: JobOutcomeKind, counts: JobOutcomeCounts) -> Self {
        Self::with_local_text(text.english(), text, kind, counts)
    }

    /// Preserve a canonical IPC summary while presenting a more precise local receipt.
    pub(crate) fn with_local_text(
        summary: String,
        text: JobText,
        kind: JobOutcomeKind,
        counts: JobOutcomeCounts,
    ) -> Self {
        Self {
            summary,
            local_summary: Some(Box::new(text)),
            details: Some(JobOutcomeDetails {
                kind,
                counts,
                phase: None,
            }),
        }
    }
}

impl From<JobText> for JobCompletion {
    fn from(text: JobText) -> Self {
        Self {
            summary: text.english(),
            local_summary: Some(Box::new(text)),
            details: None,
        }
    }
}

impl From<String> for JobCompletion {
    fn from(summary: String) -> Self {
        Self {
            summary,
            local_summary: None,
            details: None,
        }
    }
}
