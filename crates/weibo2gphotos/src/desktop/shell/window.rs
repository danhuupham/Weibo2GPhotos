//! GPUI native window host and platform lifecycle for Desktop Studio.

use std::cell::{Cell, RefCell};
use std::io::Read;
use std::path::Path;
use std::rc::Rc;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use gpui::{
    App, AppContext, Bounds, Context, Entity, Pixels, QuitMode, Size, TitlebarOptions, Window,
    WindowBounds, WindowOptions, px, size,
};
use gpui_component::Root;
use rand::Rng;
use serde::{Deserialize, Serialize};
use w2g_core::logging::{log_error, log_info, log_warn};
use w2g_core::paths::write_json_atomic;

use crate::desktop::gpui_ui::StudioRoot;
use crate::desktop::ipc::{
    app_lock_path_for_db, format_app_holder_metadata, probe_or_wait_starting_app, send_app_show,
};
use crate::desktop::ipc_server::IpcServer;
use crate::desktop::runtime::DesktopRuntime;
use crate::platform::lock::{LockError, ProcessLock};

#[cfg(windows)]
use super::tray::{TrayAction, TrayController};
#[cfg(windows)]
use crate::desktop::gpui_ui::{observe_tray_language, tray_language};

const WINDOW_TITLE: &str = "Weibo2GPhotos Studio";
const MIN_WINDOW_SIZE: Size<Pixels> = size(px(960.), px(560.));
const DEFAULT_WINDOW_SIZE: Size<Pixels> = size(px(1600.), px(900.));
const MAX_WINDOW_DIMENSION: f32 = 8192.;

#[derive(Clone, Copy, Debug, Deserialize, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
struct RememberedSize {
    width: f32,
    height: f32,
}

impl RememberedSize {
    fn validated(self) -> Option<Self> {
        ((f32::from(MIN_WINDOW_SIZE.width)..=MAX_WINDOW_DIMENSION).contains(&self.width)
            && (f32::from(MIN_WINDOW_SIZE.height)..=MAX_WINDOW_DIMENSION).contains(&self.height))
        .then_some(self)
    }

    fn read(path: &Path) -> Option<Self> {
        const MAX_BYTES: usize = 256;
        let mut bytes = Vec::new();
        std::fs::File::open(path)
            .ok()?
            .take(MAX_BYTES as u64 + 1)
            .read_to_end(&mut bytes)
            .ok()?;
        if bytes.len() > MAX_BYTES {
            return None;
        }
        serde_json::from_slice::<Self>(&bytes).ok()?.validated()
    }

    fn from_bounds(bounds: WindowBounds) -> Option<Self> {
        let WindowBounds::Windowed(bounds) = bounds else {
            return None;
        };
        Self {
            width: f32::from(bounds.size.width),
            height: f32::from(bounds.size.height),
        }
        .validated()
    }

    fn save(path: &Path, latest: Option<Self>) {
        if let Some(size) = latest
            && let Err(error) = write_json_atomic(path, &size)
        {
            log_warn(
                "desktop.window",
                Some("studio_window_size_failed"),
                &[],
                &error.to_string(),
            );
        }
    }
}

fn startup_bounds(
    work_area: Option<Bounds<Pixels>>,
    saved: Option<RememberedSize>,
) -> WindowBounds {
    let requested = saved.map(|saved| size(px(saved.width), px(saved.height)));
    let Some(area) = work_area else {
        // No display geometry is available. Start compact unless the user
        // has a remembered size.
        return WindowBounds::Windowed(Bounds::new(
            gpui::point(px(0.), px(0.)),
            requested.unwrap_or(MIN_WINDOW_SIZE),
        ));
    };

    // GPUI gives us the usable display area in logical pixels. Keep room
    // around the initial window when the minimum permits, rather than
    // asking for a full-work-area client before platform decorations.
    let preferred = area
        .size
        .map(|extent| (extent * 0.8).floor())
        .max(&MIN_WINDOW_SIZE)
        .min(&DEFAULT_WINDOW_SIZE)
        .min(&area.size);
    let requested = requested.map_or(preferred, |requested| {
        // Retain a remembered axis if it doesn't consume the work area.
        // Recover only the saturated/oversized axes on a smaller display.
        size(
            if requested.width < area.size.width {
                requested.width
            } else {
                preferred.width
            },
            if requested.height < area.size.height {
                requested.height
            } else {
                preferred.height
            },
        )
    });
    WindowBounds::Windowed(Bounds::centered_at(area.center(), requested))
}

#[derive(Default)]
pub(in crate::desktop) struct SizeObservation {
    latest: Cell<Option<RememberedSize>>,
    pending: Cell<bool>,
}

impl SizeObservation {
    fn open_studio(
        self: Rc<Self>,
        runtime: DesktopRuntime,
        initially_visible: bool,
        window: &mut Window,
        cx: &mut Context<'_, Root>,
    ) -> Root {
        Rc::clone(&self).observe(window, cx);
        let root = StudioRoot::in_kit(runtime, initially_visible, window, cx);
        if let Some(studio) = StudioRoot::entity(&root) {
            studio.update(cx, |studio, _| studio.observe_window_size(self));
        }
        root
    }

    fn schedule(self: &Rc<Self>, window: &Window) {
        if self.pending.replace(true) {
            return;
        }
        // X11 reports geometry and maximized/fullscreen state in separate events.
        // Sample current bounds and state together after the queued events, not in ConfigureNotify.
        let observed = Rc::clone(self);
        window.on_next_frame(move |window, _| observed.sample(window));
    }

    fn normal_size(window: &Window) -> Option<RememberedSize> {
        if window.is_visible() && !window.is_maximized() && !window.is_fullscreen() {
            RememberedSize::from_bounds(window.window_bounds())
        } else {
            None
        }
    }

    fn sample(&self, window: &Window) {
        self.pending.set(false);
        if let Some(normal) = Self::normal_size(window) {
            self.latest.set(Some(normal));
        }
    }

    // Closing can discard the scheduled frame. Keep the same native-state
    // checks, without waiting for a frame that may never arrive.
    pub(in crate::desktop) fn capture_pending(&self, window: &Window) {
        if self.pending.get()
            && let Some(normal) = Self::normal_size(window)
        {
            self.latest.set(Some(normal));
        }
    }

    pub(in crate::desktop) fn capture_before_hide(
        &self,
        window: &Window,
        hide: impl FnOnce(&Window) -> bool,
    ) -> bool {
        // The native hide itself can change visibility. Commit this sample
        // only when the hide succeeds; a refused close still waits for a frame.
        let normal = self
            .pending
            .get()
            .then(|| Self::normal_size(window))
            .flatten();
        let hidden = hide(window);
        if hidden && let Some(normal) = normal {
            self.latest.set(Some(normal));
        }
        hidden
    }

    fn observe(self: Rc<Self>, window: &mut Window, cx: &Context<'_, Root>) {
        let quitting = Rc::clone(&self);
        let handle = window.window_handle();
        // Explicit Quit (tray/IPC/session end) may bypass the close guard.
        // GPUI invokes app-quit callbacks before dropping remaining windows.
        App::on_app_quit(cx, move |app| {
            let _ = handle.update(app, |_, window, _| quitting.capture_pending(window));
            std::future::ready(())
        })
        .detach();
        let resizing = Rc::clone(&self);
        cx.observe_window_bounds(window, move |_, window, _| resizing.schedule(window))
            .detach();
        // On restore, native visibility can be reported after resize.
        cx.observe_window_visibility(window, move |_, visibility, window, _| {
            if visibility.is_visible() {
                self.schedule(window);
            }
        })
        .detach();
    }
}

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

#[derive(Clone)]
struct ShellSignals {
    wake: async_channel::Sender<()>,
    show: Arc<AtomicBool>,
}

impl ShellSignals {
    fn notify(&self) {
        // One pending wake is enough: the runtime owns the state and quit flag.
        let _ = self.wake.try_send(());
    }

    fn request_show(&self) {
        self.show.store(true, Ordering::Release);
        self.notify();
    }
}

pub(crate) fn window_options(cx: &App, minimized: bool) -> WindowOptions {
    use crate::platform::assets::{DISPLAY_FONT_TTF, MONO_FONT_TTF, UI_FONT_TTF};
    use std::borrow::Cow;
    if let Err(err) = cx.text_system().add_fonts(vec![
        Cow::Borrowed(UI_FONT_TTF),
        Cow::Borrowed(DISPLAY_FONT_TTF),
        Cow::Borrowed(MONO_FONT_TTF),
    ]) {
        log_error(
            "desktop.window",
            Some("studio_fonts_failed"),
            &[],
            &err.to_string(),
        );
    }
    let icon = image::load_from_memory(crate::platform::assets::W2G_LOGO_PNG)
        .ok()
        .map(|logo| Arc::new(logo.to_rgba8()));
    WindowOptions {
        window_min_size: Some(MIN_WINDOW_SIZE),
        titlebar: Some(TitlebarOptions {
            title: Some(WINDOW_TITLE.into()),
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
fn set_window_visible(window: &Window, visible: bool) -> bool {
    use raw_window_handle::{HasWindowHandle, RawWindowHandle};
    use windows_sys::Win32::Foundation::HWND;
    use windows_sys::Win32::UI::WindowsAndMessaging::{SW_HIDE, SW_RESTORE, ShowWindow};

    let Ok(handle) = HasWindowHandle::window_handle(window) else {
        return false;
    };
    let RawWindowHandle::Win32(handle) = handle.as_raw() else {
        return false;
    };
    // SAFETY: GPUI's live window provides this HWND, and the call is on the UI thread.
    unsafe {
        ShowWindow(
            handle.hwnd.get() as HWND,
            if visible { SW_RESTORE } else { SW_HIDE },
        )
    };
    true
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
    use crate::desktop::types::{SyncStartReq, SyncStopReq};

    match action {
        TrayAction::Open => signals.request_show(),
        TrayAction::Quit => runtime.request_quit(),
        op => {
            let runtime = runtime.clone();
            cx.background_executor()
                .spawn(async move {
                    let result = match op {
                        TrayAction::StartSync => runtime
                            .start_sync_sync(&SyncStartReq::default())
                            .map(|_| ())
                            .map_err(|err| err.message),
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
        let size_path = self.runtime.window_size_path();
        let saved_size = RememberedSize::read(&size_path);
        let latest_size = Rc::new(SizeObservation::default());
        let observed_size = Rc::clone(&latest_size);
        gpui_platform::application()
            .with_assets(gpui_kit_assets::Assets)
            .with_quit_mode(QuitMode::LastWindowClosed)
            .run(move |cx: &mut App| {
                StudioRoot::init_kit(cx);
                install_preferences(cx);
                let mut options = window_options(cx, self.minimized);
                options.window_bounds = Some(startup_bounds(
                    cx.primary_display().map(|display| display.visible_bounds()),
                    saved_size,
                ));
                let runtime = self.runtime.clone();
                let initially_visible = !self.minimized;
                let opening = cx.open_window(options, move |window, cx| {
                    cx.new(|cx| observed_size.open_studio(runtime, initially_visible, window, cx))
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
        if started.get() {
            // Only persist the last normal visible size, once the window loop has exited.
            RememberedSize::save(&size_path, latest_size.latest.get());
        }
        started.get()
    }

    fn start_progress_wake(&self, cx: &gpui::AsyncApp) -> gpui::Task<()> {
        let exec = cx.background_executor().clone();
        let timer = exec.clone();
        let runtime = self.runtime.clone();
        let signals = self.signals.clone();
        exec.spawn(async move {
            let mut current = runtime.state_revision();
            while !signals.wake.is_closed() {
                timer.timer(std::time::Duration::from_millis(250)).await;
                let next = runtime.state_revision();
                if next != current {
                    current = next;
                    signals.notify();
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

        while self.wake.recv().await.is_ok() {
            if self.runtime.quit_requested() {
                cx.update(|app| app.quit());
                return;
            }
            #[cfg(windows)]
            if let Some(ref mut tray) = tray {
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
            let show = self.signals.show.swap(false, Ordering::AcqRel);
            if window
                .update(cx, |_, window, cx| {
                    if show {
                        show_window(window);
                        studio.update(cx, |studio, cx| studio.on_window_shown(window, cx));
                    } else {
                        studio.update(cx, |studio, cx| studio.refresh_status(window, cx));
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
pub(crate) fn run_desktop_app(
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
        show: Arc::new(AtomicBool::new(false)),
    };
    if let Err(err) = crate::app_ops::upgrade_state_for_startup(db_path, app_home) {
        log_warn(
            "desktop.window",
            Some("state_db_migrate_failed"),
            &[],
            &err.to_string(),
        );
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
    let _session_end = crate::platform::session::install_session_end_handler({
        let runtime = runtime.clone();
        Arc::new(move || runtime.request_quit())
    });
    #[cfg(unix)]
    if let Err(err) = ctrlc::set_handler({
        let runtime = runtime.clone();
        move || runtime.request_quit()
    }) {
        log_error(
            "desktop.window",
            Some("signal_handler_failed"),
            &[],
            &err.to_string(),
        );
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
    fn size_file_accepts_only_bounded_dimensions_and_no_other_state() {
        let temp = tempfile::tempdir().unwrap();
        let path = temp.path().join("studio-window-size.json");
        assert_eq!(RememberedSize::read(&path), None);
        RememberedSize::save(&path, None);
        assert!(!path.exists());
        for invalid in [
            r#"{"width":959,"height":560}"#,
            r#"{"width":960,"height":559}"#,
            r#"{"width":8193,"height":900}"#,
            r#"{"width":1600,"height":8193}"#,
            r#"{"width":-200,"height":900}"#,
            r#"{"width":1600,"height":900,"album":"synthetic"}"#,
            "{",
        ] {
            std::fs::write(&path, invalid).unwrap();
            assert_eq!(RememberedSize::read(&path), None, "{invalid}");
            RememberedSize::save(&path, None);
            assert_eq!(std::fs::read_to_string(&path).unwrap(), invalid);
        }
        for expected in [
            RememberedSize {
                width: 960.,
                height: 560.,
            },
            RememberedSize {
                width: 8192.,
                height: 8192.,
            },
        ] {
            RememberedSize::save(&path, Some(expected));
            assert_eq!(RememberedSize::read(&path), Some(expected));
        }
        let mut oversized = std::fs::read(&path).unwrap();
        oversized.resize(257, b' ');
        std::fs::write(&path, oversized).unwrap();
        assert_eq!(RememberedSize::read(&path), None);
    }

    #[test]
    fn startup_size_leaves_room_at_fractional_dpi_and_caps_large_displays() {
        // Example physical work area (1920×1040); GPUI already converts it
        // to logical coordinates before Studio chooses initial client bounds.
        for (scale, expected) in [
            (1.25, size(px(1228.), px(665.))),
            (1.5, size(px(1024.), px(560.))),
        ] {
            let area = Bounds::new(
                gpui::point(px(0.), px(0.)),
                size(px(1920. / scale), px(1040. / scale)),
            );
            assert_eq!(
                startup_bounds(Some(area), None),
                WindowBounds::Windowed(Bounds::centered_at(area.center(), expected))
            );
            assert!(expected.width < area.size.width && expected.height < area.size.height);
        }

        let wide = Bounds::new(gpui::point(px(-1700.), px(48.)), size(px(3440.), px(1340.)));
        assert_eq!(
            startup_bounds(Some(wide), None),
            WindowBounds::Windowed(Bounds::centered_at(wide.center(), DEFAULT_WINDOW_SIZE))
        );
    }

    #[test]
    fn startup_size_respects_compact_layout_and_requests_no_more_than_small_work_area() {
        for (available, expected) in [
            (size(px(1080.), px(640.)), MIN_WINDOW_SIZE),
            (size(px(1200.), px(561.)), MIN_WINDOW_SIZE),
            (size(px(800.), px(500.)), size(px(800.), px(500.))),
        ] {
            let area = Bounds::new(gpui::point(px(0.), px(0.)), available);
            // When available is below the native minimum, the layout's
            // existing minimum size may prevent full containment.
            assert_eq!(
                startup_bounds(Some(area), None),
                WindowBounds::Windowed(Bounds::centered_at(area.center(), expected))
            );
        }
        assert_eq!(
            startup_bounds(None, None),
            WindowBounds::Windowed(Bounds::new(gpui::point(px(0.), px(0.)), MIN_WINDOW_SIZE))
        );
    }

    #[test]
    fn startup_size_preserves_valid_saved_axes_and_recovers_saturated_axes() {
        let area = Bounds::new(gpui::point(px(-1540.), px(30.)), size(px(1536.), px(832.)));
        for (saved, expected) in [
            (
                RememberedSize {
                    width: 1300.,
                    height: 760.,
                },
                size(px(1300.), px(760.)),
            ),
            (
                RememberedSize {
                    width: 1535.,
                    height: 760.,
                },
                size(px(1535.), px(760.)),
            ),
            (
                RememberedSize {
                    width: 1536.,
                    height: 760.,
                },
                size(px(1228.), px(760.)),
            ),
            (
                RememberedSize {
                    width: 1537.,
                    height: 760.,
                },
                size(px(1228.), px(760.)),
            ),
            (
                RememberedSize {
                    width: 1600.,
                    height: 760.,
                },
                size(px(1228.), px(760.)),
            ),
            (
                RememberedSize {
                    width: 1300.,
                    height: 832.,
                },
                size(px(1300.), px(665.)),
            ),
            (
                RememberedSize {
                    width: 1600.,
                    height: 900.,
                },
                size(px(1228.), px(665.)),
            ),
        ] {
            assert_eq!(
                startup_bounds(Some(area), Some(saved)),
                WindowBounds::Windowed(Bounds::centered_at(area.center(), expected))
            );
        }
        let saved = RememberedSize {
            width: 1300.,
            height: 760.,
        };
        assert_eq!(
            startup_bounds(None, Some(saved)),
            WindowBounds::Windowed(Bounds::new(
                gpui::point(px(0.), px(0.)),
                size(px(saved.width), px(saved.height))
            ))
        );
    }

    #[test]
    fn maximized_and_fullscreen_bounds_are_not_normal_size() {
        let bounds = Bounds::new(gpui::point(px(500.), px(200.)), size(px(1400.), px(800.)));
        assert_eq!(
            RememberedSize::from_bounds(WindowBounds::Windowed(bounds)),
            Some(RememberedSize {
                width: 1400.,
                height: 800.
            })
        );
        assert_eq!(
            RememberedSize::from_bounds(WindowBounds::Maximized(bounds)),
            None
        );
        assert_eq!(
            RememberedSize::from_bounds(WindowBounds::Fullscreen(bounds)),
            None
        );
    }

    #[cfg(feature = "gpui-ui-test")]
    fn size_fixture_runtime(home: &Path) -> DesktopRuntime {
        use w2g_core::credentials::MemoryCredentialStore;

        DesktopRuntime::with_credential_store(
            home.to_path_buf(),
            home.join("config.toml"),
            home.join("state.sqlite3"),
            Arc::new(MemoryCredentialStore::default()),
            Arc::new(|| {}),
            Arc::new(|| {}),
        )
    }

    #[cfg(feature = "gpui-ui-test")]
    #[gpui::test]
    fn pending_normal_resize_is_saved_when_close_precedes_frame(cx: &mut gpui::TestAppContext) {
        let temp = tempfile::tempdir().unwrap();
        let runtime = size_fixture_runtime(temp.path());
        let path = runtime.window_size_path();
        let latest = Rc::new(SizeObservation::default());
        let observed = Rc::clone(&latest);
        cx.update(StudioRoot::init_kit);
        let (_, cx) =
            cx.add_window_view(|window, cx| observed.open_studio(runtime, true, window, cx));
        let previous = RememberedSize {
            width: 1200.,
            height: 700.,
        };
        cx.simulate_resize(size(px(previous.width), px(previous.height)));
        cx.update(|window, app| {
            assert!(window.simulate_next_frame(app) > 0);
        });
        assert_eq!(latest.latest.get(), Some(previous));

        let final_size = RememberedSize {
            width: 1400.,
            height: 800.,
        };
        cx.simulate_resize(size(px(final_size.width), px(final_size.height)));
        assert!(latest.pending.get(), "the final native resize is queued");
        assert_eq!(latest.latest.get(), Some(previous));
        assert!(!path.exists(), "resize must not write to disk");

        // The close guard runs before the next frame; TestWindow exposes its
        // decision separately from removal. Match the native accepted close.
        assert!(cx.simulate_close());
        cx.update(|window, _| window.remove_window());
        assert!(latest.pending.get(), "close did not need the queued frame");
        RememberedSize::save(&path, latest.latest.get());
        assert_eq!(RememberedSize::read(&path), Some(final_size));
    }

    #[cfg(feature = "gpui-ui-test")]
    #[gpui::test]
    fn pending_normal_resize_is_saved_on_explicit_quit(cx: &mut gpui::TestAppContext) {
        let temp = tempfile::tempdir().unwrap();
        let runtime = size_fixture_runtime(temp.path());
        let path = runtime.window_size_path();
        let latest = Rc::new(SizeObservation::default());
        let observed = Rc::clone(&latest);
        cx.update(StudioRoot::init_kit);
        let (_, visual) =
            cx.add_window_view(|window, cx| observed.open_studio(runtime, true, window, cx));
        let final_size = RememberedSize {
            width: 1300.,
            height: 720.,
        };
        visual.simulate_resize(size(px(final_size.width), px(final_size.height)));
        assert!(latest.pending.get());
        assert_eq!(latest.latest.get(), None);
        cx.update(App::shutdown);
        assert!(latest.pending.get());
        RememberedSize::save(&path, latest.latest.get());
        assert_eq!(RememberedSize::read(&path), Some(final_size));
    }

    #[cfg(feature = "gpui-ui-test")]
    #[gpui::test]
    fn pending_normal_resize_is_retained_before_hiding(cx: &mut gpui::TestAppContext) {
        use gpui::WindowVisibility;

        let temp = tempfile::tempdir().unwrap();
        let runtime = size_fixture_runtime(temp.path());
        let path = runtime.window_size_path();
        let latest = Rc::new(SizeObservation::default());
        let observed = Rc::clone(&latest);
        cx.update(StudioRoot::init_kit);
        let (root, visual) =
            cx.add_window_view(|window, cx| observed.open_studio(runtime, true, window, cx));
        let studio = root.read_with(visual, |root, _| StudioRoot::entity(root).unwrap());
        let normal = RememberedSize {
            width: 1250.,
            height: 730.,
        };
        visual.simulate_resize(size(px(normal.width), px(normal.height)));
        assert!(latest.pending.get());
        assert_eq!(latest.latest.get(), None);

        // The same successful tray-hide guard used on Windows, without
        // touching a real native tray or window.
        visual
            .update(|window, app| StudioRoot::install_close_guard(&studio, window, app, |_| true));
        assert!(!visual.simulate_close());
        assert_eq!(latest.latest.get(), Some(normal));
        assert!(!path.exists());

        visual.simulate_visibility_change(WindowVisibility::Hidden);
        visual.simulate_resize(size(px(1600.), px(900.)));
        assert!(latest.pending.get());
        cx.update(App::shutdown);
        RememberedSize::save(&path, latest.latest.get());
        assert_eq!(RememberedSize::read(&path), Some(normal));
    }

    #[cfg(all(feature = "gpui-ui-test", debug_assertions))]
    #[gpui::test]
    fn pending_normal_resize_is_saved_after_dirty_close_confirmation(
        cx: &mut gpui::TestAppContext,
    ) {
        let temp = tempfile::tempdir().unwrap();
        let runtime = size_fixture_runtime(temp.path());
        let path = runtime.window_size_path();
        let latest = Rc::new(SizeObservation::default());
        let observed = Rc::clone(&latest);
        cx.update(StudioRoot::init_kit);
        let (_, cx) =
            cx.add_window_view(|window, cx| observed.open_studio(runtime, true, window, cx));
        let previous = RememberedSize {
            width: 1440.,
            height: 900.,
        };
        cx.simulate_resize(size(px(previous.width), px(previous.height)));
        cx.update(|window, app| {
            assert!(window.simulate_next_frame(app) > 0);
        });
        cx.simulate_accessibility_activation();
        cx.run_until_parked();
        cx.simulate_keystrokes(if cfg!(target_os = "macos") {
            "cmd-k"
        } else {
            "ctrl-k"
        });
        cx.run_until_parked();
        cx.simulate_input("cleanup mode");
        cx.run_until_parked();
        cx.simulate_keystrokes("enter");
        cx.run_until_parked();
        let times = cx.debug_bounds("timer-1").expect("daily sync times");
        cx.simulate_click(times.center(), gpui::Modifiers::none());
        cx.run_until_parked();
        cx.simulate_keystrokes("ctrl-a");
        cx.simulate_input("12:34");
        let handle = cx.update(|window, _| window.window_handle());
        cx.simulate_resize(size(px(1390.), px(840.)));
        assert!(latest.pending.get());
        assert!(!cx.simulate_close(), "dirty close requires confirmation");
        assert_eq!(
            latest.latest.get(),
            Some(previous),
            "a refused close must not accept the pending sample"
        );
        cx.run_until_parked();
        cx.simulate_keystrokes("tab");

        let final_size = RememberedSize {
            width: 1350.,
            height: 810.,
        };
        cx.simulate_resize(size(px(final_size.width), px(final_size.height)));
        assert!(latest.pending.get());
        assert_eq!(latest.latest.get(), Some(previous));
        let enter = gpui::Keystroke::parse("enter").unwrap();
        cx.simulate_event(gpui::KeyDownEvent {
            keystroke: enter.clone(),
            is_held: false,
            prefer_character_input: false,
        });
        cx.simulate_event(gpui::KeyUpEvent { keystroke: enter });
        assert!(!cx.windows().contains(&handle), "explicit discard closes");
        assert!(latest.pending.get(), "discard did not wait for a frame");
        RememberedSize::save(&path, latest.latest.get());
        assert_eq!(RememberedSize::read(&path), Some(final_size));
        assert!(
            !temp.path().join("config.toml").exists(),
            "discard does not save edits"
        );
    }

    #[cfg(feature = "gpui-ui-test")]
    #[gpui::test]
    fn samples_only_stable_visible_normal_bounds(cx: &mut gpui::TestAppContext) {
        use gpui::WindowVisibility;

        let temp = tempfile::tempdir().unwrap();
        let runtime = size_fixture_runtime(temp.path());
        let path = runtime.window_size_path();
        let latest = Rc::new(SizeObservation::default());
        let observed = Rc::clone(&latest);
        cx.update(StudioRoot::init_kit);
        let (_, cx) =
            cx.add_window_view(|window, cx| observed.open_studio(runtime, false, window, cx));
        let expected = RememberedSize {
            width: 1200.,
            height: 700.,
        };
        cx.simulate_resize(size(px(expected.width), px(expected.height)));
        assert!(latest.pending.get());
        assert_eq!(latest.latest.get(), None);
        cx.update(|window, app| {
            assert!(window.simulate_next_frame(app) > 0);
        });
        cx.run_until_parked();
        assert_eq!(latest.latest.get(), Some(expected));
        assert!(!path.exists(), "resize must not write to disk");

        // Geometry can arrive before the fullscreen state notification.
        cx.simulate_resize(size(px(1500.), px(800.)));
        assert!(latest.pending.get());
        assert_eq!(latest.latest.get(), Some(expected));
        cx.update(|window, _| {
            window.toggle_fullscreen();
            assert!(window.is_fullscreen());
        });
        // A Close before the frame must not retain fullscreen geometry.
        assert!(cx.simulate_close());
        assert_eq!(latest.latest.get(), Some(expected));
        cx.update(|window, app| {
            assert!(window.simulate_next_frame(app) > 0);
            window.toggle_fullscreen();
        });
        cx.run_until_parked();
        assert_eq!(latest.latest.get(), Some(expected));

        cx.simulate_visibility_change(WindowVisibility::Hidden);
        cx.run_until_parked();
        cx.simulate_resize(size(px(1500.), px(800.)));
        cx.update(|window, app| {
            assert!(window.simulate_next_frame(app) > 0);
        });
        cx.run_until_parked();
        assert_eq!(latest.latest.get(), Some(expected));

        RememberedSize::save(&path, latest.latest.get());
        let saved = RememberedSize::read(&path).expect("restore the last visible size");
        assert_eq!(saved, expected);
        cx.update(|_, app| {
            let requested = size(px(expected.width), px(expected.height));
            let display = app
                .primary_display()
                .expect("test display")
                .visible_bounds();
            let restored = startup_bounds(Some(display), Some(saved)).get_bounds();
            assert_eq!(restored.size, requested);
            assert_eq!(restored.center(), display.center());
        });
        assert!(!temp.path().join("studio-preferences.json").exists());

        // Windows can deliver a restored resize before it reports visibility.
        cx.simulate_visibility_change(WindowVisibility::Visible);
        assert!(latest.pending.get());
        cx.update(|window, app| {
            assert!(window.simulate_next_frame(app) > 0);
        });
        assert_eq!(
            latest.latest.get(),
            Some(RememberedSize {
                width: 1500.,
                height: 800.
            })
        );
    }
}
