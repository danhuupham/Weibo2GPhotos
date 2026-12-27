//! Developer-only launch path without IPC, tray, scheduler, watcher or OS keyring.
use std::{cell::Cell, error::Error, rc::Rc};

use gpui::{AppContext as _, Bounds, QuitMode, WindowBounds, px, size};
use jiff::Timestamp;
use w2g_db::{
    ReadOnlyDb,
    demo::{self, Scenario},
};

use super::types::{
    AuthStatusDto, ConnectionStatus, CredentialSource, LiveWatchState, LiveWatchStatusDto,
};
use super::{gpui_ui::StudioRoot, runtime::DesktopRuntime, shell::window::window_options};
mod active_close;
mod artwork;
pub use active_close::run_active_vacuum_close_fixture;
pub(super) use artwork::Artwork;

const SCHEDULES: &str = r#"
[desktop]
close_to_tray = false
auto_sync_enabled = true
auto_sync_times = ["08:30", "21:00"]
auto_trash_enabled = true
auto_trash_times = ["03:00"]
live_watch_enabled = true
live_watch_interval_minutes = 30

[search_trash.keywords]
poster = "all"
"#;

pub(super) fn auth_status(scenario: Scenario) -> AuthStatusDto {
    let (weibo, google) = match scenario {
        Scenario::Empty => (ConnectionStatus::Visitor, ConnectionStatus::Missing),
        Scenario::Errors => (ConnectionStatus::LoginRequired, ConnectionStatus::Expired),
        _ => (ConnectionStatus::Configured, ConnectionStatus::Configured),
    };
    let source = if scenario == Scenario::Empty {
        CredentialSource::Unset
    } else {
        CredentialSource::Explicit
    };
    AuthStatusDto {
        weibo_status: weibo,
        weibo_ok: scenario != Scenario::Errors,
        weibo_personal: scenario != Scenario::Empty,
        weibo_source: source,
        gp_auth_status: google,
        gp_auth_ok: google == ConnectionStatus::Configured,
        gp_auth_source: source,
        ..Default::default()
    }
}

pub(super) fn watch_status(scenario: Scenario) -> LiveWatchStatusDto {
    if scenario == Scenario::Empty {
        return LiveWatchStatusDto::default();
    }
    LiveWatchStatusDto {
        enabled: true,
        interval_minutes: 30,
        state: if scenario == Scenario::Errors {
            LiveWatchState::AuthExpired
        } else {
            LiveWatchState::Watching
        },
        last_new_posts: 2,
        total_new_posts: 17,
        ..Default::default()
    }
}

/// Check shaping in a native Studio window without any database or accounts.
/// An expected scale requires native observation and an explicit window Close.
pub fn check_typography(family: String, expected_scale: Option<f32>) -> Result<(), Box<dyn Error>> {
    super::gpui_ui::check_native_typography(family, expected_scale)
}

/// Launch the real GPUI workspaces in a private, disposable app home.
pub fn run(scenario: Scenario, viewport: (f32, f32), check: bool) -> Result<(), Box<dyn Error>> {
    let home = tempfile::Builder::new().prefix("w2g-demo-").tempdir()?;
    let path = home.path().join("demo.sqlite3");
    demo::create(&path, scenario, Timestamp::now())?;
    if scenario != Scenario::Empty {
        std::fs::write(home.path().join("config.toml"), SCHEDULES)?;
    }
    let runtime = DesktopRuntime::demo(home.path(), scenario);
    let state = runtime.app_state_sync();
    if let Some(error) = state.config_error {
        return Err(error.into());
    }
    if check {
        let db = ReadOnlyDb::open(&path)?;
        let totals = db.query_overview_summary()?;
        let (albums, per_album) = scenario.dimensions();
        if totals.albums_total != i64::from(albums)
            || totals.photos_total != i64::from(albums * per_album)
            || totals.posts_total * 5 != totals.photos_total
            || state.album_count != usize::try_from(albums)?
        {
            return Err("Demo library counts did not match the requested scenario".into());
        }
        db.query_failures()?;
        if albums > 0
            && !db
                .query_upload_series(3, None)?
                .uploads_per_day
                .iter()
                .any(|b| b.count > 0)
        {
            return Err("Demo library has no recent uploads".into());
        }
    } else {
        open(runtime.clone(), scenario, viewport)?;
    }
    runtime.shutdown_blocking();
    drop(runtime);
    home.close()?;
    Ok(())
}

fn open(
    runtime: DesktopRuntime,
    scenario: Scenario,
    viewport: (f32, f32),
) -> Result<(), Box<dyn Error>> {
    open_named(
        runtime,
        format!("Weibo2GPhotos Studio · Offline demo · {scenario:?}"),
        viewport,
    )
}

fn open_named(
    runtime: DesktopRuntime,
    title: String,
    viewport: (f32, f32),
) -> Result<(), Box<dyn Error>> {
    let opened = Rc::new(Cell::new(false));
    let ready = Rc::clone(&opened);
    let install_preferences = StudioRoot::load_preferences(&runtime);
    gpui_platform::application()
        .with_assets(gpui_kit_assets::Assets)
        .with_quit_mode(QuitMode::LastWindowClosed)
        .run(move |cx| {
            StudioRoot::init_kit(cx);
            install_preferences(cx);
            let mut options = window_options(cx, false);
            options.window_bounds = Some(WindowBounds::Windowed(Bounds::centered(
                None,
                size(px(viewport.0), px(viewport.1)),
                cx,
            )));
            if let Some(bar) = &mut options.titlebar {
                bar.title = Some(title.into());
            }
            let window = cx.open_window(options, move |window, cx| {
                cx.new(|cx| StudioRoot::in_kit(runtime, true, window, cx))
            });
            cx.spawn(async move |cx| {
                if window.await.is_ok() {
                    ready.set(true);
                } else {
                    cx.update(|app| app.quit());
                }
            })
            .detach();
        });
    if !opened.get() {
        return Err("Could not open the Studio demo window".into());
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::desktop::types::{
        BackendErrorKind, CredentialsUpdateReq, FindUidReq, JobStartReq, ScheduleUpdateReq,
        SinoLookupReq, SyncStartReq,
    };
    use w2g_sync::maint::photo_actions::PhotoActionKind;

    #[test]
    fn retry_updates_only_the_selected_account_in_the_temporary_library() {
        let dir = tempfile::tempdir().unwrap();
        let runtime = DesktopRuntime::demo(dir.path(), Scenario::Errors);
        demo::create(runtime.db_path(), Scenario::Errors, Timestamp::now()).unwrap();
        let state = runtime.app_state_sync();
        assert_eq!(state.auth.gp_auth_status, ConnectionStatus::Expired);
        assert_eq!(state.live_watch.state, LiveWatchState::AuthExpired);
        let db = ReadOnlyDb::open(runtime.db_path()).unwrap();
        let failures = db.query_failures().unwrap();
        let mut shared = failures
            .classes
            .iter()
            .flat_map(|c| &c.examples)
            .filter(|row| row.pid == "demo-shared");
        let selected = shared.next().unwrap();
        let other = shared.next().unwrap();
        assert_ne!(selected.uid, other.uid);
        runtime.retry_failed_sync(selected).unwrap();
        assert!(runtime.retry_failed_sync(selected).is_err());
        runtime.retry_failed_sync(other).unwrap();
        assert_eq!(
            db.query_failures().unwrap().dead_total,
            failures.dead_total - 2
        );
        runtime.shutdown_blocking();
    }

    #[test]
    fn offline_runtime_blocks_external_actions_before_dispatch() {
        let dir = tempfile::tempdir().unwrap();
        let config = dir.path().join("config.toml");
        std::fs::write(&config, SCHEDULES).unwrap();
        let runtime = DesktopRuntime::demo(dir.path(), Scenario::Normal);
        let state = runtime.app_state_sync();
        assert!(state.config_error.is_none());
        assert!(state.auth.weibo_ok && state.auth.gp_auth_ok);
        assert!(state.schedule.auto_sync_enabled && state.schedule.auto_trash_enabled);
        assert!(state.live_watch.enabled && !state.schedule.run_at_login);
        let requests = [
            runtime
                .start_sync_sync(&SyncStartReq::default())
                .unwrap_err(),
            runtime
                .start_sync_sync(&SyncStartReq {
                    dry_run: true,
                    ..Default::default()
                })
                .unwrap_err(),
            runtime.start_job_sync(JobStartReq::Vacuum).unwrap_err(),
            runtime.trigger_watch_check_sync().unwrap_err(),
            runtime
                .lookup_sino_sync(&SinoLookupReq {
                    text: "山".into(),
                    reverse: false,
                    hanmode: None,
                })
                .unwrap_err(),
            runtime
                .lookup_find_uid_sync(&FindUidReq {
                    query: Some("sample".into()),
                    uid: None,
                    org_only: false,
                    limit: 1,
                })
                .unwrap_err(),
            runtime
                .update_credentials_sync(&CredentialsUpdateReq {
                    weibo_cookie: None,
                    gp_auth_data: None,
                })
                .unwrap_err(),
            runtime
                .apply_photo_action_sync(PhotoActionKind::Trash, vec![], None)
                .unwrap_err(),
            runtime
                .update_schedule_sync(&ScheduleUpdateReq {
                    auto_sync_enabled: false,
                    auto_sync_times: vec![],
                    auto_sync_interval_hours: 0,
                    auto_trash_enabled: false,
                    auto_trash_times: vec![],
                    auto_trash_interval_hours: 0,
                    cleanup_change: None,
                    live_watch_enabled: false,
                    live_watch_interval_minutes: 30,
                    run_at_login: None,
                    close_to_tray: Some(false),
                })
                .unwrap_err(),
        ];
        for error in requests {
            assert_eq!(error.kind, BackendErrorKind::Unavailable);
            assert!(error.message.contains("offline Studio demo"));
        }
        assert_eq!(std::fs::read_to_string(config).unwrap(), SCHEDULES);
        assert!(!runtime.db_path().exists());
        assert!(runtime.app_state_sync().active_job.is_none());
        runtime.shutdown_blocking();
    }
}
