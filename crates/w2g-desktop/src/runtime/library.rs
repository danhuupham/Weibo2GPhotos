use super::{DesktopRuntime, PreviewFaceFilter};
use crate::config_service::AlbumSave;
use crate::services::sino_vietnamese::{HanMode, han_to_sino_vietnamese, sino_vietnamese_to_han};
use crate::types::{
    AlbumDeleteReq, AlbumUpsertReq, BackendError, ConfigViewDto, FindUidErrorDto, FindUidReq,
    FindUidRespDto, FindUidUserDto, SinoLookupReq, SinoLookupRespDto,
};
use std::path::Path;
use std::sync::Arc;
use w2g_core::config::Settings;
use w2g_core::pacing::sleep_with_stop;
use w2g_core::paths::YUNET_DEFAULT_REL_PATH;
use w2g_core::shutdown::StopEvent;
use w2g_gphotos::rpc::client::GPhotosClient;
use w2g_platform::lock::{GPHOTOS_MAINT_RESOURCE, ProcessLock, resolve_gphotos_maint_lock_path};
use w2g_sync::maint::MaintError;
use w2g_sync::maint::photo_actions::{
    PhotoActionKind, PhotoActionSummary, PhotoCleanupPreview, PhotoTargetSpec,
    apply_photo_action_pass_with_sleep, apply_photo_cleanup_preview,
};
use w2g_sync::sync_run::FaceFilterError;
use w2g_weibo::client::WeiboClient;
use w2g_weibo::find_uid::{FindUidRequest, lookup_find_uid};

/// Maximum number of search results returned by desktop find-uid.
const MAX_FIND_UID_LIMIT: usize = 50;

impl DesktopRuntime {
    /// List selectable portrait inference adapters. Discovery can initialize GPU
    /// drivers; call off the Studio UI thread. A successful explicit refresh
    /// also lets later jobs retry their saved accelerator preference.
    ///
    /// # Errors
    /// Returns a diagnostic if the runtime cannot enumerate adapters.
    pub fn inference_adapters(
        &self,
        refresh_detector: bool,
    ) -> Result<Vec<(String, String)>, String> {
        if self.is_demo() {
            return Ok(Vec::new());
        }
        self.inner
            .jobs
            .discover_face_inference_adapters(refresh_detector, || {
                w2g_sync::sync_run::inference_adapters().map_err(|error| error.to_string())
            })
    }

    /// Use the shared detector without loading credentials or downloading a model while browsing.
    pub fn preview_face_filter(&self) -> Result<Option<PreviewFaceFilter>, w2g_sync::SyncError> {
        let mut model = self.inner.app_home.clone();
        model.extend(Path::new(YUNET_DEFAULT_REL_PATH));
        if !model.is_file() {
            return Ok(None);
        }
        let (doc, error) = self.inner.config.load_cached();
        if error.is_some() {
            return Ok(None);
        }
        let settings = Settings {
            yunet_model_path: model,
            screening: doc.screening,
            runtime: doc.runtime,
            ..Settings::default()
        };
        let detector = self
            .inner
            .jobs
            .get_or_build_face_filter(&settings, |_, _| {
                Err(FaceFilterError::DownloadFailed(
                    "preview requires a local model".to_owned(),
                ))
            })?;
        Ok(detector.map(|detector| (detector, settings.screening)))
    }

    /// Read the cached [`ConfigViewDto`] synchronously.
    #[must_use]
    pub fn get_config_sync(&self) -> ConfigViewDto {
        self.inner.config.build_config_view()
    }

    /// Create or update one configured album entry in `state.sqlite3` and notify UI subscribers.
    pub fn upsert_album_sync(&self, req: AlbumUpsertReq) -> Result<ConfigViewDto, BackendError> {
        self.save_album_sync(req, AlbumSave::Upsert)
    }

    /// Create a new local album profile without replacing another profile or binding.
    pub fn create_album_sync(&self, req: AlbumUpsertReq) -> Result<ConfigViewDto, BackendError> {
        self.save_album_sync(req, AlbumSave::Create)
    }

    fn save_album_sync(
        &self,
        req: AlbumUpsertReq,
        mode: AlbumSave,
    ) -> Result<ConfigViewDto, BackendError> {
        let view = self.inner.config.save_album(req, mode)?;
        self.inner.watcher.notify_config_changed();
        (self.inner.notify_ui)();
        Ok(view)
    }

    /// Remove one configured album entry from `state.sqlite3` and notify UI subscribers.
    pub fn delete_album_sync(&self, req: &AlbumDeleteReq) -> Result<ConfigViewDto, BackendError> {
        let view = self.inner.config.delete_album(&req.name)?;
        self.inner.watcher.notify_config_changed();
        (self.inner.notify_ui)();
        Ok(view)
    }

    /// Execute a manual Google Photos action (`Trash`, `Archive`, `Unarchive`, `Restore`) on selected `(uid, pid)` rows.
    pub fn apply_photo_action_sync(
        &self,
        action: PhotoActionKind,
        targets: Vec<(String, String)>,
        stop_event: Option<&StopEvent>,
    ) -> Result<PhotoActionSummary, BackendError> {
        let _locks = self.acquire_photo_action_locks()?;
        let gp_auth_data =
            crate::app_ops::load_gp_auth_data_with_store(self.inner.credentials.as_ref()).map_err(
                |e| BackendError::internal(format!("Failed to load GP_AUTH_DATA credential: {e}")),
            )?;
        let spec = PhotoTargetSpec {
            targets,
            ..Default::default()
        };
        #[cfg(all(feature = "test-support", debug_assertions))]
        let fixture = self.fixture_gphotos_client(&gp_auth_data);
        #[cfg(not(all(feature = "test-support", debug_assertions)))]
        let fixture: Option<GPhotosClient> = None;
        let summary = apply_photo_action_pass_with_sleep(
            &gp_auth_data,
            &self.inner.db_path,
            fixture.as_ref(),
            action,
            &spec,
            None,
            false,
            stop_event,
            fixture.is_none(),
        )
        .map_err(|err| match err {
            MaintError::InvalidInput(msg) => BackendError::bad_request(msg),
            other => BackendError::unavailable(other.to_string()),
        })?;
        (self.inner.notify_ui)();
        Ok(summary)
    }

    pub fn apply_photo_cleanup_sync(
        &self,
        preview: PhotoCleanupPreview,
        stop_event: Option<&StopEvent>,
    ) -> Result<PhotoActionSummary, BackendError> {
        let _locks = self.acquire_photo_action_locks()?;
        let gp_auth_data =
            crate::app_ops::load_gp_auth_data_with_store(self.inner.credentials.as_ref()).map_err(
                |e| BackendError::internal(format!("Failed to load GP_AUTH_DATA credential: {e}")),
            )?;
        #[cfg(all(feature = "test-support", debug_assertions))]
        let fixture = self.fixture_gphotos_client(&gp_auth_data);
        #[cfg(not(all(feature = "test-support", debug_assertions)))]
        let fixture: Option<GPhotosClient> = None;
        let summary = apply_photo_cleanup_preview(
            &self.inner.db_path,
            &gp_auth_data,
            fixture.as_ref(),
            preview,
            stop_event,
            fixture.is_none(),
        )
        .map_err(|err| match err {
            MaintError::InvalidInput(msg) => BackendError::bad_request(msg),
            MaintError::Validation(msg) => BackendError::conflict(msg),
            other => BackendError::unavailable(other.to_string()),
        })?;
        (self.inner.notify_ui)();
        Ok(summary)
    }

    pub fn retry_failed_sync(&self, failure: &w2g_db::FailureExample) -> Result<(), String> {
        // The disposable library has no sync workers or competing maintenance jobs.
        let _locks = if self.is_demo() {
            None
        } else {
            Some(self.acquire_photo_action_locks().map_err(|e| e.message)?)
        };
        w2g_db::SyncDatabase::open(self.db_path())
            .and_then(|db| db.photos.retry_failed_photo(failure))
            .map_err(|e| e.to_string())?;
        (self.inner.notify_ui)();
        Ok(())
    }

    pub fn bind_primary_sync(&self, name: &str, num: u32, id: &str) -> Result<(), String> {
        if id.is_empty()
            || id.len() > 512
            || !id
                .bytes()
                .all(|c| c.is_ascii_alphanumeric() || matches!(c, b'-' | b'_'))
        {
            return Err("Paste the album ID only, without the Google Photos URL.".into());
        }
        let _locks = self.acquire_photo_action_locks().map_err(|e| e.message)?;
        let auth = crate::app_ops::load_gp_auth_data_with_store(self.inner.credentials.as_ref())
            .map_err(|e| e.to_string())?;
        #[cfg(not(all(feature = "test-support", debug_assertions)))]
        let client = GPhotosClient::new(&auth, "", "", None);
        #[cfg(all(feature = "test-support", debug_assertions))]
        let client = self.fixture_gphotos.as_ref().map_or_else(
            || GPhotosClient::new(&auth, "", "", None),
            |backend| Ok(GPhotosClient::with_backend(&auth, Arc::clone(backend))),
        );
        let client = client.map_err(|e| e.to_string())?;
        client
            .verify_album_destination(id)
            .map_err(|e| e.to_string())?;
        w2g_db::SyncDatabase::open(self.db_path())
            .and_then(|db| db.albums.bind_empty_primary(num, name, id))
            .map_err(|e| e.to_string())?;
        (self.inner.notify_ui)();
        Ok(())
    }

    fn acquire_photo_action_locks(&self) -> Result<(ProcessLock, ProcessLock), BackendError> {
        self.inner.config.require_live()?;
        // Serialize with sync (DB run lock) and other Google Photos
        // maintenance jobs (maint lock), acquired in db->maint order.
        let mut db_lock = ProcessLock::new(self.inner.config.lock_path_default());
        db_lock
            .acquire()
            .map_err(|e| BackendError::conflict(e.to_string()))?;
        let mut maint_lock = ProcessLock::for_resource(
            resolve_gphotos_maint_lock_path(&self.inner.app_home),
            GPHOTOS_MAINT_RESOURCE,
        );
        maint_lock
            .acquire()
            .map_err(|e| BackendError::conflict(e.to_string()))?;
        Ok((db_lock, maint_lock))
    }

    /// Execute a forward or reverse Sino-Vietnamese dictionary lookup synchronously.
    pub fn lookup_sino_sync(&self, req: &SinoLookupReq) -> Result<SinoLookupRespDto, BackendError> {
        self.inner.config.require_live()?;
        if req.reverse {
            let mode = req.hanmode.unwrap_or(HanMode::Trad);
            let res = sino_vietnamese_to_han(&req.text, mode)
                .map_err(|e| BackendError::unavailable(e.to_string()))?;
            Ok(SinoLookupRespDto::Reverse(res))
        } else {
            let res = han_to_sino_vietnamese(&req.text)
                .map_err(|e| BackendError::unavailable(e.to_string()))?;
            Ok(SinoLookupRespDto::Forward(res))
        }
    }

    /// Search Weibo accounts or inspect UIDs synchronously via [`WeiboClient`].
    pub fn lookup_find_uid_sync(&self, req: &FindUidReq) -> Result<FindUidRespDto, BackendError> {
        self.inner.config.require_live()?;
        let album_map = self.inner.config.uid_to_album_map();
        let client = WeiboClient::builder()
            .app_home(&self.inner.app_home)
            .credential_store(Arc::clone(&self.inner.credentials))
            .stop_event(self.inner.lookup_stop.clone())
            .build()
            .map_err(|e| BackendError::unavailable(e.to_string()))?;

        let find_req = FindUidRequest {
            queries: req.query.clone().into_iter().collect(),
            uids: req.uid.clone().into_iter().collect(),
            limit: req.limit.clamp(1, MAX_FIND_UID_LIMIT),
            org_only: req.org_only,
            post_keywords: Vec::new(),
            post_limit: w2g_weibo::find_uid::DEFAULT_POST_SEARCH_LIMIT,
        };
        let stop = &self.inner.lookup_stop;
        let outcome = lookup_find_uid(&client, &find_req, &mut |d| {
            let _ = sleep_with_stop(d.as_secs_f64(), Some(stop));
        });
        let (found_users, found_errors) = outcome.flat_unique_users(&album_map);

        let users = found_users
            .into_iter()
            .map(|rec| FindUidUserDto {
                uid: rec.uid,
                screen_name: rec.screen_name,
                followers_count: rec.followers_count,
                following: rec.following,
                verification: rec.verification.as_str().to_owned(),
                verified_reason: rec.verified_reason,
                description: rec.description,
                album: rec.album,
            })
            .collect();
        let errors = found_errors
            .into_iter()
            .map(|err| FindUidErrorDto {
                target: err.target,
                error: err.error,
            })
            .collect();

        Ok(FindUidRespDto { users, errors })
    }
}
