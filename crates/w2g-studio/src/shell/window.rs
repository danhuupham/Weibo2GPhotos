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

use crate::root::StudioRoot;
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
pub(crate) struct SizeObservation {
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
    pub(crate) fn capture_pending(&self, window: &Window) {
        if self.pending.get()
            && let Some(normal) = Self::normal_size(window)
        {
            self.latest.set(Some(normal));
        }
    }

    pub(crate) fn capture_before_hide(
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
    use w2g_studio_core::assets::{DISPLAY_FONT_TTF, MONO_FONT_TTF, UI_FONT_TTF};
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
    let icon = image::load_from_memory(w2g_studio_core::assets::W2G_LOGO_PNG)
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

    let Ok(handle) = HasWindowHandle::window_handle(window) else {
        return false;
    };
    let RawWindowHandle::Win32(handle) = handle.as_raw() else {
        return false;
    };
    w2g_platform::win32::set_window_visible(handle.hwnd.get(), visible);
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
    use w2g_desktop::types::{SyncStartReq, SyncStopReq};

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
        show: Arc::new(AtomicBool::new(false)),
    };
    if let Err(err) = w2g_desktop::app_ops::upgrade_state_for_startup(db_path, app_home) {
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
    let _session_end = w2g_platform::session::install_session_end_handler({
        let runtime = runtime.clone();
        Arc::new(move || runtime.request_quit())
    });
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
mod tests;
