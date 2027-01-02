use super::{DesktopRuntime, RuntimeInner};
use crate::auth_probe::AuthProbe;
use crate::config_service::{ConfigService, RuntimeMode};
use crate::jobs::JobRunner;
use crate::scheduler::ScheduleLoop;
use crate::watcher::LiveWatchLoop;
#[cfg(feature = "demo")]
use std::path::Path;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use w2g_core::credentials::{CredentialStore, default_credential_store};
use w2g_core::logging::{LoggerInitOptions, setup_logging};
use w2g_core::shutdown::StopEvent;
use w2g_platform::SINGLETON_LOG_THREADS;
use w2g_sync::maint::cover_picker::PickerState;

impl DesktopRuntime {
    /// Construct a new runtime rooted at `app_home` using the default OS keyring backend.
    #[must_use]
    pub fn new(
        app_home: PathBuf,
        config_path: PathBuf,
        db_path: PathBuf,
        on_state_change: Arc<dyn Fn() + Send + Sync>,
        on_show_window: Arc<dyn Fn() + Send + Sync>,
    ) -> Self {
        Self::with_credential_store(
            app_home,
            config_path,
            db_path,
            default_credential_store(),
            on_state_change,
            on_show_window,
        )
    }

    /// Construct a new runtime with an explicit [`CredentialStore`] (primarily for isolated tests).
    #[must_use]
    pub fn with_credential_store(
        app_home: PathBuf,
        config_path: PathBuf,
        db_path: PathBuf,
        credentials: Arc<dyn CredentialStore>,
        on_state_change: Arc<dyn Fn() + Send + Sync>,
        on_show_window: Arc<dyn Fn() + Send + Sync>,
    ) -> Self {
        Self::build(
            app_home,
            config_path,
            db_path,
            credentials,
            on_state_change,
            on_show_window,
            RuntimeMode::Live,
        )
    }

    #[cfg(feature = "demo")]
    #[must_use]
    pub fn demo(home: &Path, scenario: w2g_db::demo::Scenario) -> Self {
        Self::build(
            home.to_path_buf(),
            home.join("config.toml"),
            home.join("demo.sqlite3"),
            Arc::new(w2g_core::credentials::MemoryCredentialStore::default()),
            Arc::new(|| {}),
            Arc::new(|| {}),
            RuntimeMode::Demo(scenario),
        )
    }

    #[must_use]
    pub fn is_demo(&self) -> bool {
        !matches!(self.inner.config.mode, RuntimeMode::Live)
    }

    pub(super) fn build(
        app_home: PathBuf,
        config_path: PathBuf,
        db_path: PathBuf,
        credentials: Arc<dyn CredentialStore>,
        on_state_change: Arc<dyn Fn() + Send + Sync>,
        on_show_window: Arc<dyn Fn() + Send + Sync>,
        mode: RuntimeMode,
    ) -> Self {
        if matches!(mode, RuntimeMode::Live) {
            let log_dir = app_home.join("logs");
            let _ = setup_logging(&LoggerInitOptions {
                log_dir: Some(&log_dir),
                job: Some("desktop"),
                enable_stderr: false,
                singleton_threads: Some(SINGLETON_LOG_THREADS),
            });
        }
        let state_rev = Arc::new(AtomicU64::new(1));
        let rev_for_notify = Arc::clone(&state_rev);
        let notify_ui: Arc<dyn Fn() + Send + Sync> = Arc::new(move || {
            rev_for_notify.fetch_add(1, Ordering::Relaxed);
            (on_state_change)();
        });
        let rev_for_progress = Arc::clone(&state_rev);
        let notify_progress: Arc<dyn Fn() + Send + Sync> = Arc::new(move || {
            rev_for_progress.fetch_add(1, Ordering::Relaxed);
        });

        let mut config = ConfigService::with_credential_store(
            app_home.clone(),
            config_path.clone(),
            db_path.clone(),
            Arc::clone(&credentials),
        );
        config.mode = mode;
        let config = Arc::new(config);
        let auth = Arc::new(AuthProbe::with_credential_store(
            app_home.clone(),
            Arc::clone(&credentials),
        ));
        let jobs = JobRunner::new(
            app_home.clone(),
            db_path.clone(),
            Arc::clone(&config),
            Arc::clone(&auth),
            Arc::clone(&notify_ui),
            notify_progress,
        );
        let picker = PickerState::new(db_path.clone());
        let scheduler = ScheduleLoop::new();
        let watcher = LiveWatchLoop::new(app_home.clone(), db_path.clone());

        Self {
            #[cfg(all(feature = "test-support", debug_assertions))]
            fixture_cdn: None,
            #[cfg(all(feature = "test-support", debug_assertions))]
            fixture_gphotos: None,
            #[cfg(all(feature = "test-support", debug_assertions))]
            fixture_first_page: None,
            inner: Arc::new(RuntimeInner {
                app_home,
                config_path,
                db_path,
                credentials,
                picker,
                config,
                auth,
                jobs,
                startup_edit: Mutex::new(()),
                scheduler,
                watcher,
                state_rev,
                observed_sync_start_blocked: AtomicBool::new(false),
                lookup_stop: StopEvent::new(),
                notify_ui,
                on_show_window,
                quit_flag: Arc::new(AtomicBool::new(false)),
                agent_notes_pending: AtomicBool::new(false),
                agent_sessions: crate::opencode::AgentSessions::default(),
            }),
        }
    }
}
