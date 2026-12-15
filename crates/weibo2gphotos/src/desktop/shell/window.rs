//! Native pure-Rust `eframe` (`glow`) Desktop Studio window, tray pump, and loopback IPC host.

use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, OnceLock, mpsc};

use egui::{ViewportBuilder, ViewportCommand};
use muda::{MenuEvent, MenuId};
use rand::Rng;
use tray_icon::{MouseButton, MouseButtonState, TrayIconEvent};
use w2g_core::logging::{log_error, log_info};
use w2g_core::paths::resolve_path_from_root;

use crate::desktop::ipc::{
    app_lock_path_for_db, format_app_holder_metadata, probe_or_wait_starting_app, send_app_show,
};
use crate::desktop::ipc_server::IpcServer;
use crate::desktop::runtime::DesktopRuntime;
use crate::desktop::shell::tray::{TrayAction, TrayController, build_window_icon};
use crate::desktop::ui::StudioUiApp;
use crate::desktop::ui::fonts::install_windows_fonts;
use crate::desktop::ui::theme::configure_studio_style;
use crate::platform::lock::ProcessLock;
use crate::platform::session::install_session_end_handler;

const WINDOW_TITLE: &str = "Weibo2GPhotos Studio";
pub(crate) const INITIAL_SIZE: [f32; 2] = [1600.0, 900.0];
const MIN_WIDTH: f32 = 960.0;
const MIN_HEIGHT: f32 = 560.0;

#[derive(Debug)]
enum ShellSignal {
    StateChanged,
    ShowWindow,
    TrayMenu(MenuId),
    TrayClick,
}

/// Thread-safe bridge allowing background threads and tray handlers to wake `eframe`.
#[derive(Default)]
struct WakeBridge {
    ctx: OnceLock<egui::Context>,
}

impl WakeBridge {
    fn attach(&self, ctx: egui::Context) {
        let _ = self.ctx.set(ctx);
    }

    fn wake(&self) {
        if let Some(ctx) = self.ctx.get() {
            ctx.request_repaint();
        }
    }
}

fn generate_csrf_token() -> String {
    let mut bytes = [0u8; 24];
    rand::rng().fill_bytes(&mut bytes);
    let mut out = String::with_capacity(bytes.len() * 2);
    for b in bytes {
        use std::fmt::Write as _;
        let _ = write!(out, "{b:02x}");
    }
    out
}

fn register_tray_handlers(tx: mpsc::Sender<ShellSignal>, wake: Arc<WakeBridge>) {
    let menu_tx = tx.clone();
    let menu_wake = Arc::clone(&wake);
    MenuEvent::set_event_handler(Some(Arc::new(move |event: MenuEvent| {
        let _ = menu_tx.send(ShellSignal::TrayMenu(event.id().clone()));
        menu_wake.wake();
    })));
    TrayIconEvent::set_event_handler(Some(move |event: TrayIconEvent| {
        let should_open = matches!(
            event,
            TrayIconEvent::Click {
                button: MouseButton::Left,
                button_state: MouseButtonState::Up,
                ..
            } | TrayIconEvent::DoubleClick {
                button: MouseButton::Left,
                ..
            }
        );
        if should_open {
            let _ = tx.send(ShellSignal::TrayClick);
            wake.wake();
        }
    }));
}

struct ResolvedAppLaunch {
    home: PathBuf,
    config: PathBuf,
    db: PathBuf,
    lock: ProcessLock,
}

fn acquire_single_instance_lock(
    app_home: &Path,
    config_path: &Path,
    db_path: &Path,
    minimized: bool,
) -> Option<ResolvedAppLaunch> {
    let resolved_home = resolve_path_from_root(
        &std::env::current_dir().unwrap_or_else(|_| PathBuf::from(".")),
        app_home,
    );
    if resolved_home.is_dir() {
        let _ = std::env::set_current_dir(&resolved_home);
    }
    let resolved_config = resolve_path_from_root(&resolved_home, config_path);
    let resolved_db = resolve_path_from_root(&resolved_home, db_path);
    let app_lock_path = app_lock_path_for_db(&resolved_db);

    if let Some(ep) = probe_or_wait_starting_app(&app_lock_path) {
        if !minimized {
            let _ = send_app_show(&ep);
        }
        return None;
    }

    let mut app_lock = ProcessLock::new(&app_lock_path);
    if app_lock.acquire_with_metadata("starting").is_err() {
        if let Some(ep) = probe_or_wait_starting_app(&app_lock_path)
            && !minimized
        {
            let _ = send_app_show(&ep);
        }
        return None;
    }

    Some(ResolvedAppLaunch {
        home: resolved_home,
        config: resolved_config,
        db: resolved_db,
        lock: app_lock,
    })
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum WindowVisibility {
    StartHidden,
    Hidden,
    Visible,
}

struct NativeShellApp {
    runtime: DesktopRuntime,
    studio: StudioUiApp,
    shell_rx: mpsc::Receiver<ShellSignal>,
    tray_slot: Option<TrayController>,
    ipc_server_slot: Option<IpcServer>,
    app_lock_slot: Option<ProcessLock>,
    visibility: WindowVisibility,
    allow_quit: bool,
    did_shutdown: bool,
}

impl NativeShellApp {
    fn effective_visible(&self, ctx: &egui::Context) -> bool {
        self.visibility == WindowVisibility::Visible
            && !ctx.input(|i| i.viewport().minimized.unwrap_or(false))
    }

    fn show_and_focus_window(&mut self, ctx: &egui::Context) {
        self.visibility = WindowVisibility::Visible;
        ctx.send_viewport_cmd(ViewportCommand::Visible(true));
        ctx.send_viewport_cmd(ViewportCommand::Minimized(false));
        ctx.send_viewport_cmd(ViewportCommand::Focus);
        ctx.request_repaint();
    }

    fn handle_tray_menu(&mut self, ctx: &egui::Context, id: &MenuId) -> bool {
        let action = self.tray_slot.as_ref().and_then(|t| t.action_for_id(id));
        match action {
            Some(TrayAction::Open) => self.show_and_focus_window(ctx),
            Some(TrayAction::StartSync) => self.studio.trigger_default_sync(),
            Some(TrayAction::StopGraceful) => self.studio.trigger_stop(false),
            Some(TrayAction::ToggleLiveWatch) => self.studio.toggle_live_watch(),
            Some(TrayAction::ToggleRunAtLogin) => self.studio.toggle_run_at_login(),
            Some(TrayAction::Quit) => return true,
            None => {}
        }
        false
    }

    fn shutdown_once(&mut self) {
        if self.did_shutdown {
            return;
        }
        self.did_shutdown = true;
        self.studio.shutdown();
        drop(self.tray_slot.take());
        shutdown_shell_resources(
            &self.runtime,
            self.ipc_server_slot.take(),
            self.app_lock_slot.take(),
        );
    }
}

fn shutdown_shell_resources(
    runtime: &DesktopRuntime,
    ipc_server: Option<IpcServer>,
    app_lock: Option<ProcessLock>,
) {
    runtime.shutdown_blocking();
    if let Some(server) = ipc_server {
        server.shutdown();
    }
    if let Some(mut lock) = app_lock {
        lock.release();
    }
}

impl Drop for NativeShellApp {
    fn drop(&mut self) {
        self.shutdown_once();
    }
}

impl eframe::App for NativeShellApp {
    fn logic(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
        if self.visibility == WindowVisibility::StartHidden {
            self.visibility = WindowVisibility::Hidden;
            ctx.send_viewport_cmd(ViewportCommand::Visible(false));
        }
        self.studio.set_window_visible(self.effective_visible(ctx));

        let mut quit_requested = self.runtime.quit_requested();
        while let Ok(sig) = self.shell_rx.try_recv() {
            match sig {
                ShellSignal::ShowWindow | ShellSignal::TrayClick => {
                    self.show_and_focus_window(ctx);
                }
                ShellSignal::StateChanged => {
                    if let Some(ref mut tray) = self.tray_slot {
                        tray.update(&self.runtime.tray_snapshot());
                    }
                    self.studio.on_runtime_state_changed();
                }
                ShellSignal::TrayMenu(id) => {
                    if self.handle_tray_menu(ctx, &id) {
                        quit_requested = true;
                    }
                }
            }
        }

        if quit_requested {
            self.allow_quit = true;
            drop(self.tray_slot.take());
            ctx.send_viewport_cmd(ViewportCommand::Visible(false));
            ctx.send_viewport_cmd(ViewportCommand::Close);
            ctx.request_repaint();
            return;
        }

        if ctx.input(|i| i.viewport().close_requested()) {
            // When not closing to tray, fall through to `on_exit` -> `shutdown_once`, which
            // gracefully stops worker/runtime. We skip a modal "job active" warning (eframe has
            // no easy close hook): tradeoff is an active job is stopped on close without a prompt.
            if !self.allow_quit && self.runtime.should_close_to_tray() && self.tray_slot.is_some() {
                ctx.send_viewport_cmd(ViewportCommand::CancelClose);
            } else {
                self.allow_quit = true;
                drop(self.tray_slot.take());
            }
            self.visibility = WindowVisibility::Hidden;
            self.studio.set_window_visible(false);
            ctx.send_viewport_cmd(ViewportCommand::Visible(false));
            return;
        }

        self.studio.set_window_visible(self.effective_visible(ctx));
        self.studio.poll_background(ctx);
    }

    fn ui(&mut self, ui: &mut egui::Ui, _frame: &mut eframe::Frame) {
        if self.effective_visible(ui.ctx()) {
            self.studio.render(ui);
        }
    }

    fn on_exit(&mut self, _gl: Option<&eframe::glow::Context>) {
        self.shutdown_once();
    }
}

/// Launch the single-instance Windows native `egui` Desktop Studio + System Tray application.
pub(crate) fn run_desktop_app(
    app_home: &Path,
    config_path: &Path,
    db_path: &Path,
    minimized: bool,
) -> i32 {
    let Some(launch) = acquire_single_instance_lock(app_home, config_path, db_path, minimized)
    else {
        return 0;
    };

    let (shell_tx, shell_rx) = mpsc::channel::<ShellSignal>();
    let wake_bridge = Arc::new(WakeBridge::default());
    register_tray_handlers(shell_tx.clone(), Arc::clone(&wake_bridge));

    let state_tx = shell_tx.clone();
    let state_wake = Arc::clone(&wake_bridge);
    let show_tx = shell_tx;
    let show_wake = Arc::clone(&wake_bridge);

    let runtime = DesktopRuntime::new(
        launch.home,
        launch.config,
        launch.db.clone(),
        Arc::new(move || {
            let _ = state_tx.send(ShellSignal::StateChanged);
            state_wake.wake();
        }),
        Arc::new(move || {
            let _ = show_tx.send(ShellSignal::ShowWindow);
            show_wake.wake();
        }),
    );

    let token = generate_csrf_token();
    let server = match IpcServer::bind(&token, Arc::new(runtime.clone())) {
        Ok(srv) => srv,
        Err(err) => {
            log_error(
                "desktop.window",
                None,
                &[],
                &format!("Failed to start loopback IPC server: {err}"),
            );
            shutdown_shell_resources(&runtime, None, Some(launch.lock));
            return 1;
        }
    };

    // Windows shutdown/logoff: start the same graceful quit the IPC `quit` uses.
    let session_runtime = runtime.clone();
    let _session_guard = install_session_end_handler(Arc::new(move || {
        session_runtime.request_quit();
    }));

    launch_native_eframe(
        &runtime,
        server,
        launch.lock,
        token,
        shell_rx,
        wake_bridge,
        minimized,
    )
}

fn launch_native_eframe(
    runtime: &DesktopRuntime,
    server: IpcServer,
    app_lock: ProcessLock,
    token: String,
    shell_rx: mpsc::Receiver<ShellSignal>,
    wake_bridge: Arc<WakeBridge>,
    minimized: bool,
) -> i32 {
    let viewport = ViewportBuilder::default()
        .with_title(WINDOW_TITLE)
        .with_inner_size(INITIAL_SIZE)
        .with_min_inner_size([MIN_WIDTH, MIN_HEIGHT])
        .with_visible(!minimized)
        .with_icon(Arc::new(build_window_icon()));
    let native_options = eframe::NativeOptions {
        viewport,
        centered: true,
        renderer: eframe::Renderer::Glow,
        ..Default::default()
    };

    let port = server.port();
    let server_slot = Arc::new(Mutex::new(Some(server)));
    let lock_slot = Arc::new(Mutex::new(Some(app_lock)));

    let rt_for_cc = runtime.clone();
    let srv_for_cc = Arc::clone(&server_slot);
    let lock_for_cc = Arc::clone(&lock_slot);

    let run_res = eframe::run_native(
        WINDOW_TITLE,
        native_options,
        Box::new(move |cc| {
            install_windows_fonts(&cc.egui_ctx);
            configure_studio_style(&cc.egui_ctx);
            wake_bridge.attach(cc.egui_ctx.clone());

            let tray_slot = match TrayController::new(&rt_for_cc.tray_snapshot()) {
                Ok(t) => Some(t),
                Err(err) => {
                    log_error("desktop.window", None, &[], &err.to_string());
                    None
                }
            };

            let mut claimed_lock = w2g_core::lock_mutex(&lock_for_cc).take();
            if let Some(ref mut lock) = claimed_lock {
                lock.update_holder(&format_app_holder_metadata(port, &token));
            }
            log_info(
                "desktop.window",
                Some("desktop_started"),
                &[],
                &format!("Desktop Studio IPC listening on 127.0.0.1:{port}"),
            );
            rt_for_cc.start_scheduler();

            let ctx_for_worker = cc.egui_ctx.clone();
            let wake_fn: Arc<dyn Fn() + Send + Sync> =
                Arc::new(move || ctx_for_worker.request_repaint());
            let studio = StudioUiApp::new_with_visibility(rt_for_cc.clone(), &wake_fn, !minimized);
            let visibility = if minimized {
                WindowVisibility::StartHidden
            } else {
                WindowVisibility::Visible
            };

            Ok(Box::new(NativeShellApp {
                runtime: rt_for_cc,
                studio,
                shell_rx,
                tray_slot,
                ipc_server_slot: w2g_core::lock_mutex(&srv_for_cc).take(),
                app_lock_slot: claimed_lock,
                visibility,
                allow_quit: false,
                did_shutdown: false,
            }))
        }),
    );

    if let Err(err) = run_res {
        log_error(
            "desktop.window",
            None,
            &[],
            &format!("Failed to run native eframe Studio window: {err}"),
        );
        shutdown_shell_resources(
            runtime,
            w2g_core::lock_mutex(&server_slot).take(),
            w2g_core::lock_mutex(&lock_slot).take(),
        );
        return 1;
    }

    0
}
