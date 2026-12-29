//! Run-plan decisions checked against durable SQLite state and actual offline engine side effects.

#[cfg(test)]
mod tests {
    use std::collections::HashSet;
    use std::fs;
    use std::path::Path;
    use std::sync::Arc;
    use std::sync::atomic::Ordering;
    use std::time::Duration;

    use tempfile::TempDir;
    use w2g_core::config::{LoadSettingsArgs, load_sync_policy_settings, resolve_albums};
    use w2g_core::config_profiles::AlbumEntry;
    use w2g_core::models::PhotoStatus;
    use w2g_core::shutdown::GracefulShutdown;
    use w2g_db::{
        PendingAttempts, PendingAttemptsByUid, PendingPhoto, PhotoRecord, PostRecord, SyncDatabase,
    };
    use w2g_sync::error::SyncError;
    use w2g_sync::models::SyncStats;
    use w2g_sync::run_plan::{
        BindingStatus, PlanDecision, PlanOperation, PlanOrigin, PlanReason, PlannedAction,
        PlannedAlbum, SyncRunPlan, inspect_sync_plan, inspect_sync_plan_with_options,
    };
    use w2g_sync::sync_run::{SyncDeps, SyncRunOptions, run_sync_with_deps_options};

    use crate::support::{MockMedia, MockRpcBackend, MockWeibo, make_patterned_jpeg};

    const POLICY: &str = "[screening]\nmode = 'all_photos'\n[metadata]\nmode = 'preserve'\n";
    const SHARED: &str = "Shared";
    const SHARED_ID: &str = "remote-primary-01";
    const PEER: &str = "Peer";
    const PEER_ID: &str = "remote-primary-02";

    fn fixture() -> (TempDir, Arc<SyncDatabase>) {
        let dir = TempDir::new().unwrap();
        fs::write(dir.path().join("config.toml"), POLICY).unwrap();
        let db = SyncDatabase::open(dir.path().join("state.sqlite3")).unwrap();
        for (name, uids, id) in [
            (SHARED, &["101", "202"][..], SHARED_ID),
            (PEER, &["303"][..], PEER_ID),
        ] {
            let entry = AlbumEntry::new(name, uids.iter().map(|uid| (*uid).to_owned()).collect());
            db.albums.upsert_album_entry(None, entry).unwrap();
            db.albums.set_album_id(name, id).unwrap();
        }
        (dir, Arc::new(db))
    }

    fn select(album: Option<&str>, uids: Option<&str>) -> LoadSettingsArgs {
        LoadSettingsArgs {
            album: album.map(str::to_owned),
            uids: uids.map(str::to_owned),
            ..Default::default()
        }
    }

    fn inspect(home: &Path, args: &LoadSettingsArgs) -> SyncRunPlan {
        inspect_sync_plan(args, home, PlanOrigin::Cli).unwrap()
    }

    fn seed(db: &SyncDatabase, media: &MockMedia, uid: &str, pid: &str, color: u8) {
        let mut post = PostRecord::new(pid);
        post.content = Some("Synthetic caption".to_owned());
        db.discovery
            .record_discovery_page(
                uid,
                &[pid.to_owned()],
                &[PendingPhoto::new(pid, pid, None, 1, 1)],
                None,
                true,
                &[post],
            )
            .unwrap();
        media.originals.lock().unwrap().insert(
            format!("https://wx1.sinaimg.cn/large/{pid}.jpg"),
            Ok(Some(make_patterned_jpeg(160, 160, color))),
        );
    }

    fn execute(
        home: &Path,
        args: &LoadSettingsArgs,
        db: &Arc<SyncDatabase>,
        media: &Arc<MockMedia>,
        backend: &Arc<MockRpcBackend>,
    ) -> Result<SyncStats, SyncError> {
        execute_with_options(home, args, db, media, backend, SyncRunOptions::default())
    }

    fn execute_with_options(
        home: &Path,
        args: &LoadSettingsArgs,
        db: &Arc<SyncDatabase>,
        media: &Arc<MockMedia>,
        backend: &Arc<MockRpcBackend>,
        options: SyncRunOptions,
    ) -> Result<SyncStats, SyncError> {
        execute_with_weibo(
            home,
            args,
            db,
            media,
            backend,
            options,
            Arc::new(MockWeibo::default()),
        )
    }

    fn execute_with_weibo(
        home: &Path,
        args: &LoadSettingsArgs,
        db: &Arc<SyncDatabase>,
        media: &Arc<MockMedia>,
        backend: &Arc<MockRpcBackend>,
        options: SyncRunOptions,
        weibo: Arc<MockWeibo>,
    ) -> Result<SyncStats, SyncError> {
        let roster = db.albums.list_configured_albums().unwrap();
        let mut settings = load_sync_policy_settings(args, home, &roster).unwrap();
        settings.discovery.wall_page_delay = 0.0;
        run_sync_with_deps_options(
            &settings,
            SyncDeps {
                db: Arc::clone(db),
                weibo,
                gp_client: MockRpcBackend::client(Arc::clone(backend)),
                media: Arc::<MockMedia>::clone(media),
                face_filter: None,
                shutdown: Arc::new(GracefulShutdown::new()),
                report_interval_secs: None,
                batch_progress: None,
                activity: None,
            },
            Some(1),
            true,
            options,
        )
    }

    fn assert_action(
        album: &PlannedAlbum,
        operation: PlanOperation,
        requested: bool,
        decision: PlanDecision,
        reason: PlanReason,
    ) {
        let matching = album
            .actions
            .iter()
            .filter(|action| action.operation == operation)
            .collect::<Vec<_>>();
        assert_eq!(
            matching,
            [&PlannedAction {
                operation,
                requested,
                decision,
                reason
            }]
        );
    }

    include!("sync_run_plan/selection_and_binding.inc.rs");
    include!("sync_run_plan/watch_scope_and_rebinding.inc.rs");
    include!("sync_run_plan/window_and_history.inc.rs");
}
