//! System tray icon rendering, dynamic status badges, and context menu management.

use std::collections::HashMap;
use std::sync::OnceLock;

use egui::IconData;
use image::imageops::FilterType;
use muda::{CheckMenuItem, Menu, MenuId, MenuItem, PredefinedMenuItem};
use tray_icon::{Icon as TrayIconImage, TrayIcon, TrayIconBuilder};

use crate::desktop::runtime::{TrayStatusSnapshot, TrayVisualState};
use crate::platform::assets::W2G_LOGO_PNG;

const TRAY_ICON_SIZE: u32 = 32;
const WINDOW_ICON_SIZE: u32 = 64;

/// Errors raised while constructing desktop tray icons or menus.
#[derive(Debug, thiserror::Error)]
pub(crate) enum DesktopUiError {
    #[error("Invalid tray icon RGBA: {0}")]
    TrayIcon(#[from] tray_icon::BadIcon),
    #[error("Failed to populate tray menu: {0}")]
    Menu(#[from] muda::Error),
    #[error("Failed to build system tray icon: {0}")]
    TrayBuild(#[from] tray_icon::Error),
}

/// Actions triggered by selecting an item from the system tray context menu.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum TrayAction {
    Open,
    StartSync,
    StopGraceful,
    ToggleLiveWatch,
    ToggleRunAtLogin,
    Quit,
}

/// Decode `W2G_LOGO_PNG` into a `size x size` RGBA8 pixel buffer preserving aspect ratio.
#[must_use]
pub(crate) fn decode_logo_rgba(size: u32) -> Vec<u8> {
    let Ok(img) = image::load_from_memory(W2G_LOGO_PNG) else {
        return vec![0; (size * size * 4) as usize];
    };
    let fitted = img.resize(size, size, FilterType::Lanczos3).to_rgba8();
    let mut canvas = image::RgbaImage::new(size, size);
    let x = i64::from(size.saturating_sub(fitted.width()) / 2);
    let y = i64::from(size.saturating_sub(fitted.height()) / 2);
    image::imageops::overlay(&mut canvas, &fitted, x, y);
    canvas.into_raw()
}

/// Render a `64x64` RGBA window icon from the embedded application logo.
#[must_use]
pub(crate) fn render_window_rgba() -> Vec<u8> {
    decode_logo_rgba(WINDOW_ICON_SIZE)
}

/// Build the `egui::IconData` window icon from `W2G_LOGO_PNG`.
#[must_use]
pub(crate) fn build_window_icon() -> IconData {
    IconData {
        rgba: render_window_rgba(),
        width: WINDOW_ICON_SIZE,
        height: WINDOW_ICON_SIZE,
    }
}

static TRAY_BASE_RGBA: OnceLock<Vec<u8>> = OnceLock::new();

/// Render a `32x32` RGBA tray icon with an optional bottom-right status badge dot.
#[must_use]
pub(crate) fn render_tray_rgba(state: TrayVisualState) -> Vec<u8> {
    let mut rgba = TRAY_BASE_RGBA
        .get_or_init(|| decode_logo_rgba(TRAY_ICON_SIZE))
        .clone();
    let badge_color: Option<[u8; 3]> = match state {
        TrayVisualState::Idle => None,
        TrayVisualState::Watching => Some([56, 189, 248]),
        TrayVisualState::Running => Some([16, 185, 129]),
        TrayVisualState::Stopping => Some([245, 158, 11]),
        TrayVisualState::Error => Some([239, 68, 68]),
    };

    if let Some([r, g, b]) = badge_color {
        draw_badge_dot(&mut rgba, TRAY_ICON_SIZE, [r, g, b]);
    }
    rgba
}

fn draw_badge_dot(rgba: &mut [u8], size: u32, color: [u8; 3]) {
    let cx = (size as f32) - 6.5;
    let cy = (size as f32) - 6.5;
    let inner_r = 4.2_f32;
    let ring_r = 5.6_f32;

    for y in 0..size {
        for x in 0..size {
            let dx = (x as f32) + 0.5 - cx;
            let dy = (y as f32) + 0.5 - cy;
            let dist = dx.hypot(dy);
            let idx = ((y * size + x) * 4) as usize;
            if dist <= inner_r {
                rgba[idx] = color[0];
                rgba[idx + 1] = color[1];
                rgba[idx + 2] = color[2];
                rgba[idx + 3] = 255;
            } else if dist <= ring_r {
                rgba[idx] = 24;
                rgba[idx + 1] = 24;
                rgba[idx + 2] = 27;
                rgba[idx + 3] = 255;
            }
        }
    }
}

/// Build a `tray_icon::Icon` for the given [`TrayVisualState`].
pub(crate) fn build_tray_icon(state: TrayVisualState) -> Result<TrayIconImage, DesktopUiError> {
    let rgba = render_tray_rgba(state);
    Ok(TrayIconImage::from_rgba(
        rgba,
        TRAY_ICON_SIZE,
        TRAY_ICON_SIZE,
    )?)
}

const fn tooltip_for_state(state: TrayVisualState) -> &'static str {
    match state {
        TrayVisualState::Idle => "Weibo2GPhotos Studio - Idle",
        TrayVisualState::Watching => "Weibo2GPhotos Studio - Live Watch Active",
        TrayVisualState::Running => "Weibo2GPhotos Studio - Sync / Job Running",
        TrayVisualState::Stopping => "Weibo2GPhotos Studio - Stopping...",
        TrayVisualState::Error => "Weibo2GPhotos Studio - Last Job / Watch Error",
    }
}

const fn quit_label(any_job_active: bool) -> &'static str {
    if any_job_active {
        "Quit Weibo2GPhotos (stops active job)"
    } else {
        "Quit Weibo2GPhotos"
    }
}

/// Owns the Windows system tray icon and dynamic `muda` menu items.
pub(crate) struct TrayController {
    tray: TrayIcon,
    actions: HashMap<MenuId, TrayAction>,
    item_start_sync: MenuItem,
    item_stop_graceful: MenuItem,
    item_live_watch: CheckMenuItem,
    item_run_at_login: CheckMenuItem,
    item_quit: MenuItem,
    last_snapshot: TrayStatusSnapshot,
}

impl TrayController {
    /// Construct and register the system tray icon and context menu.
    pub(crate) fn new(initial: &TrayStatusSnapshot) -> Result<Self, DesktopUiError> {
        let menu = Menu::new();
        let item_open = MenuItem::new("Open Weibo2GPhotos", true, None);
        let item_start_sync = MenuItem::new("Start Sync", !initial.sync_active, None);
        let item_stop_graceful = MenuItem::new(
            "Stop Sync (Finish Batch)",
            initial.any_job_active && !initial.stop_requested,
            None,
        );
        let item_live_watch =
            CheckMenuItem::new("Live Feed Watch", true, initial.live_watch_enabled, None);
        let item_run_at_login =
            CheckMenuItem::new("Launch at Windows Login", true, initial.run_at_login, None);
        let item_quit = MenuItem::new(quit_label(initial.any_job_active), true, None);

        let sep1 = PredefinedMenuItem::separator();
        let sep2 = PredefinedMenuItem::separator();
        let sep3 = PredefinedMenuItem::separator();

        menu.append_items(&[
            &item_open,
            &sep1,
            &item_start_sync,
            &item_stop_graceful,
            &sep2,
            &item_live_watch,
            &item_run_at_login,
            &sep3,
            &item_quit,
        ])?;

        let mut actions = HashMap::new();
        actions.insert(item_open.id().clone(), TrayAction::Open);
        actions.insert(item_start_sync.id().clone(), TrayAction::StartSync);
        actions.insert(item_stop_graceful.id().clone(), TrayAction::StopGraceful);
        actions.insert(item_live_watch.id().clone(), TrayAction::ToggleLiveWatch);
        actions.insert(item_run_at_login.id().clone(), TrayAction::ToggleRunAtLogin);
        actions.insert(item_quit.id().clone(), TrayAction::Quit);

        let icon = build_tray_icon(initial.visual)?;
        let tray = TrayIconBuilder::new()
            .with_menu(Box::new(menu))
            .with_tooltip(tooltip_for_state(initial.visual))
            .with_icon(icon)
            .with_menu_on_left_click(false)
            .build()?;

        Ok(Self {
            tray,
            actions,
            item_start_sync,
            item_stop_graceful,
            item_live_watch,
            item_run_at_login,
            item_quit,
            last_snapshot: initial.clone(),
        })
    }

    /// Resolve a `muda::MenuId` event to a [`TrayAction`].
    #[must_use]
    pub(crate) fn action_for_id(&self, id: &MenuId) -> Option<TrayAction> {
        self.actions.get(id).copied()
    }

    /// Synchronize menu item states, tooltip, and tray icon badge with `snap`.
    pub(crate) fn update(&mut self, snap: &TrayStatusSnapshot) {
        if *snap == self.last_snapshot {
            return;
        }
        self.item_start_sync.set_enabled(!snap.sync_active);
        self.item_stop_graceful
            .set_enabled(snap.any_job_active && !snap.stop_requested);
        self.item_live_watch.set_checked(snap.live_watch_enabled);
        self.item_run_at_login.set_checked(snap.run_at_login);
        self.item_quit.set_text(quit_label(snap.any_job_active));

        if snap.visual != self.last_snapshot.visual {
            if let Ok(icon) = build_tray_icon(snap.visual) {
                let _ = self.tray.set_icon(Some(icon));
            }
            let _ = self.tray.set_tooltip(Some(tooltip_for_state(snap.visual)));
        }
        self.last_snapshot = snap.clone();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_window_and_tray_icon_rendering() {
        let win_icon = build_window_icon();
        assert_eq!(win_icon.width, WINDOW_ICON_SIZE);
        assert_eq!(win_icon.height, WINDOW_ICON_SIZE);
        assert_eq!(
            win_icon.rgba.len(),
            (WINDOW_ICON_SIZE * WINDOW_ICON_SIZE * 4) as usize
        );

        let idle = render_tray_rgba(TrayVisualState::Idle);
        let watching = render_tray_rgba(TrayVisualState::Watching);
        let running = render_tray_rgba(TrayVisualState::Running);
        let stopping = render_tray_rgba(TrayVisualState::Stopping);
        let error = render_tray_rgba(TrayVisualState::Error);

        let expected_len = (TRAY_ICON_SIZE * TRAY_ICON_SIZE * 4) as usize;
        assert_eq!(idle.len(), expected_len);
        assert_eq!(watching.len(), expected_len);
        assert_eq!(running.len(), expected_len);
        assert_eq!(stopping.len(), expected_len);
        assert_eq!(error.len(), expected_len);

        let dot_idx = ((25 * TRAY_ICON_SIZE + 25) * 4) as usize;
        assert_eq!(&watching[dot_idx..dot_idx + 4], &[56, 189, 248, 255]);
        assert_eq!(&running[dot_idx..dot_idx + 4], &[16, 185, 129, 255]);
        assert_eq!(&stopping[dot_idx..dot_idx + 4], &[245, 158, 11, 255]);
        assert_eq!(&error[dot_idx..dot_idx + 4], &[239, 68, 68, 255]);
        assert_ne!(idle, watching);
        assert_ne!(idle, running);

        assert!(build_tray_icon(TrayVisualState::Idle).is_ok());
        assert!(build_tray_icon(TrayVisualState::Watching).is_ok());
        assert!(build_tray_icon(TrayVisualState::Running).is_ok());
    }
}
