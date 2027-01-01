//! Typed DTOs and backend error definitions for Desktop Studio UI and loopback IPC.

mod errors;
mod jobs;
mod library;
mod settings;

pub use crate::services::sino_vietnamese::{
    HanMode, HanTokenEntry, HanTranscriptResult, ParseHanModeError, ReverseHanResult,
    ReverseTokenEntry, SinoLookupReq, SinoLookupRespDto,
};
use serde::{Deserialize, Serialize};
pub use w2g_core::config_profiles::{
    AlbumOverrides, DEFAULT_WATCH_INTERVAL_MINUTES, DiscoveryConfig, FavoritesConfig,
    RuntimeConfig, ScheduledCleanup, ScreeningConfig, SearchTrashConfig,
};
pub use w2g_core::credentials::CredentialSource;

pub use errors::{ActionRespDto, BackendError, BackendErrorKind};
pub use jobs::{
    ActiveJobDto, JobKind, JobOutcomeCounts, JobOutcomeDetails, JobOutcomeKind, JobOutcomeText,
    JobPhase, JobProgressDto, JobStartReq, JobText, LastJobOutcomeDto, SyncStartReq, SyncStopReq,
    interpolate_message,
};
pub use library::{
    AlbumConfigDto, AlbumDeleteReq, AlbumUpsertReq, ConfigViewDto, FindUidErrorDto, FindUidReq,
    FindUidRespDto, FindUidUserDto,
};
pub use settings::{
    AuthStatusDto, CleanupScheduleChange, CleanupScheduleSnapshot, CleanupScopeDto,
    ConnectionStatus, CredentialsUpdateReq, CredentialsUpdateResp, GeneralSettings,
    GeneralUpdateReq, LiveWatchState, LiveWatchStatusDto, ScheduleDto, ScheduleUpdateReq,
    WatchSyncSnapshot,
};

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AppStateDto {
    pub active_job: Option<ActiveJobDto>,
    #[serde(default)]
    pub maintenance_job: Option<ActiveJobDto>,
    /// Every accepted Studio worker, oldest first. The legacy pair remains available via IPC.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub active_jobs: Vec<ActiveJobDto>,
    pub last_outcome: Option<LastJobOutcomeDto>,
    pub external_lock_holder: Option<String>,
    /// Authoritative local admission snapshot. Absent only in older IPC responses.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sync_start_blocked: Option<bool>,
    pub db_exists: bool,
    pub db_path: String,
    pub config_path: String,
    pub config_error: Option<String>,
    pub auth: AuthStatusDto,
    pub schedule: ScheduleDto,
    #[serde(default)]
    pub live_watch: LiveWatchStatusDto,
    pub album_count: usize,
    #[serde(default)]
    pub rev: u64,
    #[serde(default)]
    pub db_version: String,
}

impl AppStateDto {
    /// Check backend admission state, including the exact maintenance lane.
    /// Older responses have no lane information, so conservatively block a live reset.
    #[must_use]
    pub fn can_start_sync(&self) -> bool {
        self.external_lock_holder.is_none()
            && !self.sync_start_blocked.unwrap_or_else(|| {
                self.activity_jobs().any(|job| {
                    matches!(job.kind, JobKind::Sync | JobKind::Vacuum)
                        || (job.kind == JobKind::ResetAccount && !job.dry_run)
                        || job.kind.requires_guarded_run_lock(job.dry_run)
                })
            })
    }

    /// Iterate all active workers, including the legacy pair when reading an older snapshot.
    pub fn activity_jobs(&self) -> impl Iterator<Item = &ActiveJobDto> {
        let legacy = self.active_jobs.is_empty();
        let active = self.active_job.as_ref().filter(|_| legacy);
        let maintenance = self
            .maintenance_job
            .as_ref()
            .filter(|job| legacy && active.is_none_or(|previous| previous.id != job.id));
        self.active_jobs.iter().chain(active).chain(maintenance)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn job_identifiers_round_trip() {
        for kind in [
            JobKind::Sync,
            JobKind::SetCovers,
            JobKind::SetSortOrder,
            JobKind::SearchAndTrash,
            JobKind::SearchAndArchive,
            JobKind::ArchiveToTrash,
            JobKind::RestoreTrash,
            JobKind::CheckDb,
            JobKind::Vacuum,
            JobKind::ResetAccount,
            JobKind::AlbumRepair,
        ] {
            assert_eq!(
                JobKind::from_canonical(kind.as_str()),
                Some(kind),
                "{kind:?}"
            );
        }
        for outcome in [
            JobOutcomeKind::Completed,
            JobOutcomeKind::CompletedWithPhotoFailures,
            JobOutcomeKind::NoMatches,
            JobOutcomeKind::Cancelled,
            JobOutcomeKind::Interrupted,
            JobOutcomeKind::LoginRequired,
            JobOutcomeKind::MissingSource,
            JobOutcomeKind::NoEligibleSource,
            JobOutcomeKind::RateLimited,
            JobOutcomeKind::ScanIncomplete,
            JobOutcomeKind::ApplyIncomplete,
            JobOutcomeKind::Failed,
        ] {
            assert_eq!(
                JobOutcomeKind::from_canonical(outcome.as_str()),
                Some(outcome),
                "{outcome:?}"
            );
        }
        assert_eq!(JobKind::from_canonical("future_kind"), None);
        assert_eq!(JobOutcomeKind::from_canonical("future_outcome"), None);
    }
}
