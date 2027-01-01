//! System tray icon rendering, dynamic status badges, and context menu management.

use std::collections::HashMap;
use std::sync::OnceLock;

use image::imageops::FilterType;
use muda::{CheckMenuItem, Menu, MenuId, MenuItem, PredefinedMenuItem};
use tray_icon::{Icon as TrayIconImage, TrayIcon, TrayIconBuilder};

use crate::root::TrayLanguage;
use w2g_desktop::runtime::{TrayStatusSnapshot, TrayVisualState};
use w2g_studio_core::assets::W2G_LOGO_PNG;

const TRAY_ICON_SIZE: u32 = 32;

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

struct TrayText {
    open: &'static str,
    start: &'static str,
    stop: &'static str,
    watch: &'static str,
    login: &'static str,
    quit: &'static str,
    tooltip: &'static str,
}

impl TrayText {
    fn new(language: TrayLanguage, visual: TrayVisualState, any_job_active: bool) -> Self {
        Self {
            open: language.translate("Open Weibo2GPhotos"),
            start: language.translate("Start Sync"),
            stop: language.translate("Stop Sync (Finish Batch)"),
            watch: language.translate("Live Feed Watch"),
            login: language.translate("Launch at Windows Login"),
            quit: language.translate(if any_job_active {
                "Quit Weibo2GPhotos (stops active job)"
            } else {
                "Quit Weibo2GPhotos"
            }),
            tooltip: language.translate(match visual {
                TrayVisualState::Idle => "Weibo2GPhotos Studio - Idle",
                TrayVisualState::Watching => "Weibo2GPhotos Studio - Live Watch Active",
                TrayVisualState::Running => "Weibo2GPhotos Studio - Sync / Job Running",
                TrayVisualState::Stopping => "Weibo2GPhotos Studio - Stopping...",
                TrayVisualState::Error => "Weibo2GPhotos Studio - Last Job / Watch Error",
            }),
        }
    }
}

/// Owns the Windows system tray icon and dynamic `muda` menu items.
pub(crate) struct TrayController {
    tray: TrayIcon,
    actions: HashMap<MenuId, TrayAction>,
    item_open: MenuItem,
    item_start_sync: MenuItem,
    item_stop_graceful: MenuItem,
    item_live_watch: CheckMenuItem,
    item_run_at_login: CheckMenuItem,
    item_quit: MenuItem,
    last_snapshot: TrayStatusSnapshot,
    language: TrayLanguage,
}

fn start_sync_item(text: impl AsRef<str>, snapshot: &TrayStatusSnapshot) -> MenuItem {
    MenuItem::new(text, !snapshot.sync_start_blocked, None)
}

fn update_start_sync_item(item: &MenuItem, snapshot: &TrayStatusSnapshot) {
    item.set_enabled(!snapshot.sync_start_blocked);
}

impl TrayController {
    /// Construct and register the system tray icon and context menu.
    pub(super) fn new(
        initial: &TrayStatusSnapshot,
        language: TrayLanguage,
    ) -> Result<Self, DesktopUiError> {
        let menu = Menu::new();
        let text = TrayText::new(language, initial.visual, initial.any_job_active);
        let item_open = MenuItem::new(text.open, true, None);
        let item_start_sync = start_sync_item(text.start, initial);
        let item_stop_graceful = MenuItem::new(
            text.stop,
            initial.any_job_active && !initial.stop_requested,
            None,
        );
        let item_live_watch =
            CheckMenuItem::new(text.watch, true, initial.live_watch_enabled, None);
        let item_run_at_login = CheckMenuItem::new(text.login, true, initial.run_at_login, None);
        let item_quit = MenuItem::new(text.quit, true, None);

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
            .with_tooltip(text.tooltip)
            .with_icon(icon)
            .with_menu_on_left_click(false)
            .build()?;

        Ok(Self {
            tray,
            actions,
            item_open,
            item_start_sync,
            item_stop_graceful,
            item_live_watch,
            item_run_at_login,
            item_quit,
            last_snapshot: initial.clone(),
            language,
        })
    }

    /// Resolve a `muda::MenuId` event to a [`TrayAction`].
    #[must_use]
    pub(crate) fn action_for_id(&self, id: &MenuId) -> Option<TrayAction> {
        self.actions.get(id).copied()
    }

    /// Synchronize menu item states, tooltip, and tray icon badge with `snap`.
    pub(super) fn update(&mut self, snap: &TrayStatusSnapshot, language: TrayLanguage) {
        let language_changed = self.language != language;
        if !language_changed && *snap == self.last_snapshot {
            return;
        }
        let text = TrayText::new(language, snap.visual, snap.any_job_active);
        if language_changed {
            self.item_open.set_text(text.open);
            self.item_start_sync.set_text(text.start);
            self.item_stop_graceful.set_text(text.stop);
            self.item_live_watch.set_text(text.watch);
            self.item_run_at_login.set_text(text.login);
        }
        update_start_sync_item(&self.item_start_sync, snap);
        self.item_stop_graceful
            .set_enabled(snap.any_job_active && !snap.stop_requested);
        self.item_live_watch.set_checked(snap.live_watch_enabled);
        self.item_run_at_login.set_checked(snap.run_at_login);
        if language_changed || snap.any_job_active != self.last_snapshot.any_job_active {
            self.item_quit.set_text(text.quit);
        }

        let visual_changed = snap.visual != self.last_snapshot.visual;
        if visual_changed && let Ok(icon) = build_tray_icon(snap.visual) {
            let _ = self.tray.set_icon(Some(icon));
        }
        if language_changed || visual_changed {
            let _ = self.tray.set_tooltip(Some(text.tooltip));
        }
        self.language = language;
        self.last_snapshot = snap.clone();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn start_sync_menu_follows_run_lock_admission_not_sync_job_presence() {
        let mut snapshot = TrayStatusSnapshot {
            visual: TrayVisualState::Running,
            sync_active: false,
            sync_start_blocked: true,
            any_job_active: true,
            gphotos_busy: false,
            stop_requested: false,
            run_at_login: false,
            live_watch_enabled: false,
        };
        // A held Restore or exclusive wipe blocks Start even without a Sync job.
        let item = start_sync_item("Start Sync", &snapshot);
        assert!(!item.is_enabled());
        snapshot.sync_start_blocked = false;
        update_start_sync_item(&item, &snapshot);
        assert!(item.is_enabled(), "lock-free preview/discovery reset");
        snapshot.sync_start_blocked = true;
        update_start_sync_item(&item, &snapshot);
        assert!(!item.is_enabled(), "new lock acquired");
    }

    #[test]
    fn tray_uses_the_selected_catalog_for_every_menu_item_and_status() {
        let en = TrayText::new(TrayLanguage::En, TrayVisualState::Idle, false);
        let vi = TrayText::new(TrayLanguage::Vi, TrayVisualState::Idle, false);
        for (translated, english) in [
            (vi.open, en.open),
            (vi.start, en.start),
            (vi.stop, en.stop),
            (vi.watch, en.watch),
            (vi.login, en.login),
            (vi.quit, en.quit),
        ] {
            assert_ne!(translated, english, "{english}");
        }
        assert_eq!(vi.open, "Mở Weibo2GPhotos");
        for state in [
            TrayVisualState::Idle,
            TrayVisualState::Watching,
            TrayVisualState::Running,
            TrayVisualState::Stopping,
            TrayVisualState::Error,
        ] {
            let active = TrayText::new(TrayLanguage::Vi, state, true);
            let english = TrayText::new(TrayLanguage::En, state, true);
            assert_ne!(active.tooltip, english.tooltip, "{}", english.tooltip);
            assert_ne!(active.quit, english.quit);
            assert_ne!(active.quit, vi.quit);
        }
    }

    #[test]
    fn test_tray_icon_rendering() {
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
