//! GPUI native window host and platform lifecycle for Desktop Studio.

use std::cell::{Cell, RefCell};
use std::path::Path;
use std::rc::Rc;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU8, Ordering};

use gpui::{App, AppContext, Entity, QuitMode, TitlebarOptions, Window, WindowOptions};
use gpui_component::Root;
use jiff::{Timestamp, civil::Date, tz::TimeZone};
use rand::Rng;
use w2g_core::datetime::local_time_zone;
use w2g_core::logging::{log_error, log_info};

use crate::{agent::AgentClose, root::StudioRoot};
use w2g_desktop::ipc::{
    app_lock_path_for_db, format_app_holder_metadata, probe_or_wait_starting_app, send_app_show,
};
use w2g_desktop::ipc_server::IpcServer;
use w2g_desktop::runtime::DesktopRuntime;
use w2g_platform::lock::{LockError, ProcessLock};

#[cfg(windows)]
use super::tray::{TrayAction, TrayController};
#[cfg(windows)]
use crate::root::{observe_tray_language, tray_language};

const WINDOW_TITLE: &str = "Weibo2GPhotos Studio";
mod presets;
pub(crate) use presets::observe_presets;
use presets::startup_bounds;

fn generate_session_token() -> String {
    use std::fmt::Write as _;
    let mut bytes = [0u8; 24];
    rand::rng().fill_bytes(&mut bytes);
    let mut token = String::with_capacity(bytes.len() * 2);
    for byte in bytes {
        let _ = write!(token, "{byte:02x}");
    }
    token
}

fn claim_app_lock(db_path: &Path, minimized: bool) -> Result<Option<ProcessLock>, LockError> {
    let path = app_lock_path_for_db(db_path);
    #[cfg(windows)]
    let mut lock = ProcessLock::new(&path);
    #[cfg(unix)]
    let mut lock = ProcessLock::new_private_app_lock(&path);
    match lock.acquire_with_metadata("starting") {
        Ok(()) => Ok(Some(lock)),
        Err(err @ LockError::Contended(_)) => {
            if let Some(ep) = probe_or_wait_starting_app(&path) {
                if !minimized {
                    let _ = send_app_show(&ep);
                }
                Ok(None)
            } else {
                Err(err)
            }
        }
        Err(err) => Err(err),
    }
}

const RUNTIME_CHANGED: u8 = 1;
const SCHEDULE_DAY_CHANGED: u8 = 2;

#[derive(Clone)]
struct ShellSignals {
    wake: async_channel::Sender<()>,
    pending: Arc<AtomicU8>,
    show: Arc<AtomicBool>,
    #[cfg(windows)]
    work_area_changed: Arc<AtomicBool>,
}

impl ShellSignals {
    fn notify_kind(&self, kind: u8) {
        // Coalesce wakeups without discarding either kind of notification.
        self.pending.fetch_or(kind, Ordering::Release);
        let _ = self.wake.try_send(());
    }

    fn notify(&self) {
        self.notify_kind(RUNTIME_CHANGED);
    }

    fn request_show(&self) {
        self.show.store(true, Ordering::Release);
        self.notify();
    }

    fn take_pending(&self) -> u8 {
        self.pending.swap(0, Ordering::AcqRel)
    }
}

// The existing shell heartbeat runs four times a second. Resolve the system
// time zone at most once per UTC minute; a daily boundary needs only a repaint.
struct LocalDay {
    minute: i64,
    date: Date,
}

impl LocalDay {
    fn new(now: Timestamp, zone: &TimeZone) -> Self {
        Self {
            minute: now.as_second().div_euclid(60),
            date: zone.to_datetime(now).date(),
        }
    }

    fn changed(&mut self, now: Timestamp, zone: impl FnOnce() -> TimeZone) -> bool {
        let minute = now.as_second().div_euclid(60);
        if self.minute == minute {
            return false;
        }
        self.minute = minute;
        let date = zone().to_datetime(now).date();
        std::mem::replace(&mut self.date, date) != date
    }
}

#[cfg(all(feature = "gpui-ui-test", debug_assertions))]
#[doc(hidden)]
#[must_use]
pub fn window_options(cx: &App, minimized: bool) -> WindowOptions {
    window_options_inner(cx, minimized)
}

#[cfg(not(all(feature = "gpui-ui-test", debug_assertions)))]
pub(crate) fn window_options(cx: &App, minimized: bool) -> WindowOptions {
    window_options_inner(cx, minimized)
}

fn window_options_inner(cx: &App, minimized: bool) -> WindowOptions {
    use std::borrow::Cow;
    use w2g_studio_core::assets::BUNDLED_FONTS;
    let fonts = BUNDLED_FONTS
        .iter()
        .map(|&(_, bytes)| Cow::Borrowed(bytes))
        .collect();
    if let Err(err) = cx.text_system().add_fonts(fonts) {
        log_error(
            "desktop.window",
            Some("studio_fonts_failed"),
            &[],
            &err.to_string(),
        );
    }
    let icon = image::load_from_memory(w2g_studio_core::assets::W2G_LOGO_PNG)
        .ok()
        .map(|logo| Arc::new(logo.to_rgba8()));
    WindowOptions {
        // A display may be smaller than the compact layout at high DPI. A
        // native minimum would defeat the screen-fit fallback. The selected
        // preset, not native drag geometry, controls the requested size.
        is_resizable: false,
        titlebar: Some(TitlebarOptions {
            title: Some(WINDOW_TITLE.into()),
            // Studio draws the Windows caption in its toolbar. Keep the real
            // title for the taskbar, Alt+Tab and accessibility clients.
            appears_transparent: cfg!(windows),
            ..Default::default()
        }),
        app_id: Some("weibo2gphotos-studio".to_owned()),
        focus: !minimized,
        show: !minimized,
        icon,
        ..Default::default()
    }
}

#[cfg(windows)]
fn native_handle(window: &Window) -> Option<isize> {
    use raw_window_handle::{HasWindowHandle, RawWindowHandle};
    match HasWindowHandle::window_handle(window).ok()?.as_raw() {
        RawWindowHandle::Win32(handle) => Some(handle.hwnd.get()),
        _ => None,
    }
}

#[cfg(windows)]
fn set_window_visible(window: &Window, visible: bool) -> bool {
    let Some(hwnd) = native_handle(window) else {
        return false;
    };
    w2g_platform::win32::set_window_visible(hwnd, visible);
    true
}

#[cfg(windows)]
pub(crate) fn request_close(window: &Window) {
    if !native_handle(window).is_some_and(w2g_platform::win32::request_window_close) {
        log_error(
            "desktop.window",
            Some("close_request_failed"),
            &[],
            "Could not queue WM_CLOSE",
        );
    }
}

fn show_window(window: &Window) {
    #[cfg(windows)]
    set_window_visible(window, true);
    window.activate_window();
}

#[cfg(windows)]
fn register_tray_events(signals: ShellSignals) -> std::sync::mpsc::Receiver<muda::MenuId> {
    use muda::MenuEvent;
    use tray_icon::{MouseButton, MouseButtonState, TrayIconEvent};

    let (menu_tx, menu_rx) = std::sync::mpsc::channel();
    let menu_signals = signals.clone();
    MenuEvent::set_event_handler(Some(Arc::new(move |event: MenuEvent| {
        let _ = menu_tx.send(event.id().clone());
        menu_signals.notify();
    })));
    TrayIconEvent::set_event_handler(Some(move |event: TrayIconEvent| {
        if matches!(
            event,
            TrayIconEvent::Click {
                button: MouseButton::Left,
                button_state: MouseButtonState::Up,
                ..
            } | TrayIconEvent::DoubleClick {
                button: MouseButton::Left,
                ..
            }
        ) {
            signals.request_show();
        }
    }));
    menu_rx
}

#[cfg(windows)]
fn handle_tray_action(
    action: TrayAction,
    cx: &gpui::AsyncApp,
    runtime: &DesktopRuntime,
    signals: &ShellSignals,
) {
    use w2g_desktop::types::{SyncStartReq, SyncStopReq};

    match action {
        TrayAction::Open => signals.request_show(),
        TrayAction::Quit => runtime.request_quit(),
        op => {
            let runtime = runtime.clone();
            cx.background_executor()
                .spawn(async move {
                    let result = match op {
                        TrayAction::StartSync => {
                            if runtime.sync_start_blocked() {
                                return;
                            }
                            runtime
                                .start_sync_sync(&SyncStartReq::default())
                                .map(|_| ())
                                .map_err(|err| err.message)
                        }
                        TrayAction::StopGraceful => runtime
                            .stop_sync_sync(&SyncStopReq {
                                force: false,
                                job_id: None,
                            })
                            .map(|_| ())
                            .map_err(|err| err.message),
                        TrayAction::ToggleLiveWatch => runtime
                            .toggle_live_watch()
                            .map(|_| ())
                            .map_err(|err| err.to_string()),
                        TrayAction::ToggleRunAtLogin => runtime
                            .toggle_run_at_login()
                            .map(|_| ())
                            .map_err(|err| err.to_string()),
                        TrayAction::Open | TrayAction::Quit => Ok(()),
                    };
                    if let Err(err) = result {
                        log_error("desktop.window", Some("tray_action_failed"), &[], &err);
                    }
                })
                .detach();
        }
    }
}

struct NativeLaunch {
    runtime: DesktopRuntime,
    lock: Rc<RefCell<ProcessLock>>,
    token: String,
    port: u16,
    minimized: bool,
    signals: ShellSignals,
    wake: async_channel::Receiver<()>,
}

impl NativeLaunch {
    fn run(self) -> bool {
        let started = Rc::new(Cell::new(false));
        let window_started = Rc::clone(&started);
        let install_preferences = StudioRoot::load_preferences(&self.runtime);
        gpui_platform::application()
            .with_assets(w2g_studio_core::icons::StudioAssets)
            .with_quit_mode(QuitMode::LastWindowClosed)
            .run(move |cx: &mut App| {
                StudioRoot::init_kit(cx);
                install_preferences(cx);
                let mut options = window_options(cx, self.minimized);
                options.window_bounds = Some(startup_bounds(
                    cx.primary_display().map(|display| display.visible_bounds()),
                    w2g_studio_core::preferences::Style::current(cx).window_size,
                ));
                let runtime = self.runtime.clone();
                let initially_visible = !self.minimized;
                let opening = cx.open_window(options, move |window, cx| {
                    cx.new(|cx| {
                        observe_presets(window, cx, true);
                        StudioRoot::in_kit(runtime, initially_visible, window, cx)
                    })
                });
                cx.spawn(async move |cx| {
                    let opening = opening
                        .await
                        .map_err(|err| err.to_string())
                        .and_then(|window| {
                            let studio = window
                                .update(cx, |root, _, _| StudioRoot::entity(root))
                                .map_err(|err| err.to_string())?
                                .ok_or("Studio window is missing its Studio view")?;
                            Ok((window, studio))
                        });
                    let (window, studio) = match opening {
                        Ok(opened) => opened,
                        Err(err) => {
                            log_error("desktop.window", Some("window_open_failed"), &[], &err);
                            cx.update(|app| app.quit());
                            return;
                        }
                    };
                    let published = self
                        .lock
                        .borrow_mut()
                        .publish_app_endpoint(&format_app_holder_metadata(self.port, &self.token));
                    if let Err(err) = published {
                        log_error(
                            "desktop.window",
                            Some("ipc_publish_failed"),
                            &[],
                            &err.to_string(),
                        );
                        cx.update(|app| app.quit());
                        return;
                    }
                    window_started.set(true);
                    #[cfg(windows)]
                    w2g_desktop::updates::native::start_recovery_cleanup(
                        self.runtime.db_path(),
                        &self.token,
                    );
                    log_info(
                        "desktop.window",
                        Some("desktop_started"),
                        &[],
                        &format!("Desktop Studio IPC listening on 127.0.0.1:{}", self.port),
                    );
                    self.runtime.start_scheduler();
                    self.run_events(window, studio, cx).await;
                })
                .detach();
            });
        started.get()
    }

    fn start_progress_wake(&self, cx: &gpui::AsyncApp) -> gpui::Task<()> {
        let exec = cx.background_executor().clone();
        let timer = exec.clone();
        let runtime = self.runtime.clone();
        let signals = self.signals.clone();
        exec.spawn(async move {
            let mut current = (runtime.state_revision(), runtime.sync_start_blocked());
            let mut day = LocalDay::new(Timestamp::now(), &local_time_zone());
            while !signals.wake.is_closed() {
                timer.timer(std::time::Duration::from_millis(250)).await;
                let next = (runtime.state_revision(), runtime.sync_start_blocked());
                if next != current {
                    current = next;
                    signals.notify();
                }
                if day.changed(Timestamp::now(), local_time_zone) {
                    signals.notify_kind(SCHEDULE_DAY_CHANGED);
                }
            }
        })
    }

    async fn run_events(
        self,
        window: gpui::WindowHandle<Root>,
        studio: Entity<StudioRoot>,
        cx: &mut gpui::AsyncApp,
    ) {
        let _progress_wake = self.start_progress_wake(cx);
        #[cfg(windows)]
        let (mut tray, menu_rx, _language_changes) = {
            let menu_rx = register_tray_events(self.signals.clone());
            let signals = self.signals.clone();
            let (language, changes) = cx.update(|app| {
                (
                    tray_language(app),
                    observe_tray_language(app, move || signals.notify()),
                )
            });
            let tray = match TrayController::new(&self.runtime.tray_snapshot(), language) {
                Ok(tray) => Some(tray),
                Err(err) => {
                    log_error(
                        "desktop.window",
                        Some("tray_start_failed"),
                        &[],
                        &err.to_string(),
                    );
                    None
                }
            };
            let runtime = self.runtime.clone();
            let has_tray = tray.is_some();
            let _ = window.update(cx, |_, window, cx| {
                if !has_tray && self.minimized {
                    show_window(window);
                    studio.update(cx, |studio, cx| studio.on_window_shown(window, cx));
                }
                StudioRoot::install_close_guard(&studio, window, cx, move |window| {
                    has_tray && runtime.should_close_to_tray() && set_window_visible(window, false)
                });
            });
            (tray, menu_rx, changes)
        };

        let mut quit_waiting_for_notes = false;
        while self.wake.recv().await.is_ok() {
            let pending = self.signals.take_pending();
            let decision = window.update(cx, |_, window, cx| {
                studio.update(cx, |studio, cx| {
                    let decision = studio.poll_agent_quit(&mut quit_waiting_for_notes, window, cx);
                    if decision == Some(AgentClose::NeedsEditing) {
                        show_window(window);
                        studio.on_window_shown(window, cx);
                    }
                    decision
                })
            });
            match decision {
                Ok(Some(AgentClose::Ready)) => {
                    cx.update(|app| app.quit());
                    return;
                }
                Err(_) => return,
                _ => {}
            }
            #[cfg(windows)]
            if pending & RUNTIME_CHANGED != 0
                && let Some(ref mut tray) = tray
            {
                for menu_id in menu_rx.try_iter() {
                    if let Some(action) = tray.action_for_id(&menu_id) {
                        handle_tray_action(action, cx, &self.runtime, &self.signals);
                    }
                }
                tray.update(
                    &self.runtime.tray_snapshot(),
                    cx.update(|app| tray_language(app)),
                );
            }
            #[cfg(windows)]
            if self.signals.work_area_changed.swap(false, Ordering::AcqRel) {
                cx.update(presets::notify_work_area_changed);
            }
            let show = self.signals.show.swap(false, Ordering::AcqRel);
            if window
                .update(cx, |_, window, cx| {
                    if show {
                        show_window(window);
                        studio.update(cx, |studio, cx| studio.on_window_shown(window, cx));
                    } else if pending & RUNTIME_CHANGED != 0 {
                        studio.update(cx, |studio, cx| studio.on_runtime_changed(window, cx));
                    }
                    if pending & SCHEDULE_DAY_CHANGED != 0 {
                        studio.update(cx, |studio, cx| studio.on_local_day_changed(cx));
                    }
                })
                .is_err()
            {
                return;
            }
        }
    }
}

/// Run the graphical host on the main thread; IPC and background work use the existing runtime.
#[must_use]
pub fn run_desktop_app(
    app_home: &Path,
    config_path: &Path,
    db_path: &Path,
    minimized: bool,
) -> i32 {
    let lock = match claim_app_lock(db_path, minimized) {
        Ok(Some(lock)) => Rc::new(RefCell::new(lock)),
        Ok(None) => return 0,
        Err(err) => {
            use std::io::Write as _;
            let _ = writeln!(std::io::stderr().lock(), "Error: {err}");
            return 1;
        }
    };
    let (wake_tx, wake) = async_channel::bounded(1);
    let signals = ShellSignals {
        wake: wake_tx,
        pending: Arc::new(AtomicU8::new(0)),
        show: Arc::new(AtomicBool::new(false)),
        #[cfg(windows)]
        work_area_changed: Arc::new(AtomicBool::new(false)),
    };
    if db_path.is_file()
        && let Err(err) = w2g_db::require_current_schema(db_path, "Desktop Studio")
    {
        log_error(
            "desktop.window",
            Some("state_db_incompatible"),
            &[],
            &err.to_string(),
        );
        return 1;
    }
    let runtime = DesktopRuntime::new(
        app_home.to_path_buf(),
        config_path.to_path_buf(),
        db_path.to_path_buf(),
        Arc::new({
            let signals = signals.clone();
            move || signals.notify()
        }),
        Arc::new({
            let signals = signals.clone();
            move || signals.request_show()
        }),
    );
    let token = generate_session_token();
    let server = match IpcServer::bind(&token, Arc::new(runtime.clone())) {
        Ok(server) => server,
        Err(err) => {
            log_error(
                "desktop.window",
                Some("ipc_start_failed"),
                &[],
                &err.to_string(),
            );
            runtime.shutdown_blocking();
            return 1;
        }
    };
    #[cfg(windows)]
    let _session_end = w2g_platform::session::install_studio_session_handler(
        {
            let runtime = runtime.clone();
            Arc::new(move || runtime.request_quit())
        },
        {
            let signals = signals.clone();
            Arc::new(move || {
                // The existing hidden Windows message pump runs outside GPUI.
                signals.work_area_changed.store(true, Ordering::Release);
                signals.notify();
            })
        },
    );
    #[cfg(unix)]
    if let Err(err) = w2g_platform::signal::install_quit_handler({
        let runtime = runtime.clone();
        move || runtime.request_quit()
    }) {
        log_error("desktop.window", Some("signal_handler_failed"), &[], &err);
    }

    let opened = NativeLaunch {
        runtime: runtime.clone(),
        lock: Rc::clone(&lock),
        port: server.port(),
        token,
        minimized,
        signals,
        wake,
    }
    .run();
    runtime.shutdown_blocking();
    server.shutdown();
    lock.borrow_mut().release();
    i32::from(!opened)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn local_day_wakes_once_at_local_midnight_not_on_other_minute_ticks() {
        let zone = TimeZone::get("Asia/Ho_Chi_Minh").unwrap();
        let stamp = |raw: &str| raw.parse::<Timestamp>().unwrap();
        let mut day = LocalDay::new(stamp("2027-01-01T16:58:00Z"), &zone);
        assert!(!day.changed(stamp("2027-01-01T16:58:30Z"), || panic!(
            "timezone lookup within same minute"
        )));
        assert!(!day.changed(stamp("2027-01-01T16:59:00Z"), || zone.clone()));
        assert!(day.changed(stamp("2027-01-01T17:00:00Z"), || zone.clone()));
        assert!(!day.changed(stamp("2027-01-01T17:01:00Z"), || zone.clone()));
        // A system clock rollback across the same local midnight is a change too.
        assert!(day.changed(stamp("2027-01-01T16:59:00Z"), || zone.clone()));
        // A UTC date change is not a local date change.
        day = LocalDay::new(stamp("2027-01-01T23:59:00Z"), &zone);
        assert!(!day.changed(stamp("2027-01-02T00:00:00Z"), || zone));
    }

    #[test]
    fn calendar_only_wake_does_not_request_runtime_refresh_and_coalesces() {
        let (wake, receiver) = async_channel::bounded(1);
        let signals = ShellSignals {
            wake,
            pending: Arc::new(AtomicU8::new(0)),
            show: Arc::new(AtomicBool::new(false)),
            #[cfg(windows)]
            work_area_changed: Arc::new(AtomicBool::new(false)),
        };
        signals.notify_kind(SCHEDULE_DAY_CHANGED);
        receiver.try_recv().unwrap();
        assert_eq!(signals.take_pending(), SCHEDULE_DAY_CHANGED);

        signals.notify_kind(SCHEDULE_DAY_CHANGED);
        signals.notify();
        receiver.try_recv().unwrap();
        assert_eq!(
            signals.take_pending(),
            SCHEDULE_DAY_CHANGED | RUNTIME_CHANGED
        );
        assert!(receiver.try_recv().is_err());
        assert_eq!(signals.take_pending(), 0);
    }
}
