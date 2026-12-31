//! Top-level window policy. Internal pane dividers and typography are independent.
use std::cell::Cell;
use std::rc::Rc;

use gpui::{App, Bounds, Context, Pixels, Size, Window, WindowBounds, point, px, size};
use gpui_component::Root;
use w2g_studio_core::preferences::{Style, WindowSizeAvailability, WindowSizePreset};

#[cfg(windows)]
use super::native_handle;

fn logical(preset: WindowSizePreset) -> Size<Pixels> {
    let (width, height) = preset.dimensions();
    size(px(f32::from(width)), px(f32::from(height)))
}

// Before a native frame exists, or when the compositor doesn't expose one,
// reserve a modest border/caption allowance rather than treating the work
// area as client space. Windows refines this with the actual frame after map.
const FRAME_ALLOWANCE: Size<Pixels> = size(px(16.), px(48.));
// Internal screen-fit fallback, not a selectable or persisted preset.
const SCREEN_FALLBACK: Size<Pixels> = size(px(960.), px(560.));

fn client_budget(work: Size<Pixels>, frame: Size<Pixels>) -> Size<Pixels> {
    size(
        (work.width - frame.width).floor().max(px(1.)),
        (work.height - frame.height).floor().max(px(1.)),
    )
}

// Subtract the physical frame before dividing by DPI. Dividing the outer
// and frame extents independently can floor an exact-fit budget to e.g. 959.
#[cfg(any(windows, test))]
fn from_physical(work: i32, frame: i32, dpi: u32) -> Pixels {
    let usable = i64::from(work) - i64::from(frame);
    px((usable.saturating_mul(96) / i64::from(dpi.max(1))).max(1) as f32)
}

fn fitted(preferred: WindowSizePreset, budget: Option<Size<Pixels>>) -> Size<Pixels> {
    let Some(budget) = budget else {
        return SCREEN_FALLBACK;
    };
    let candidates: &[WindowSizePreset] = match preferred {
        WindowSizePreset::Standard => &[WindowSizePreset::Standard],
        WindowSizePreset::Large => &[WindowSizePreset::Large, WindowSizePreset::Standard],
        WindowSizePreset::ExtraLarge => &[
            WindowSizePreset::ExtraLarge,
            WindowSizePreset::Large,
            WindowSizePreset::Standard,
        ],
    };
    let availability = WindowSizeAvailability::from_client_budget(Some(budget));
    candidates
        .iter()
        .copied()
        .find(|&candidate| availability.fits(candidate))
        .map(logical)
        // A system-only temporary fallback. Never write this back or install
        // a bigger native minimum; fit each axis on exceptionally small screens.
        .unwrap_or_else(|| SCREEN_FALLBACK.min(&budget))
}

pub(super) fn startup_bounds(
    work: Option<Bounds<Pixels>>,
    preferred: WindowSizePreset,
) -> WindowBounds {
    let requested = fitted(
        preferred,
        work.map(|bounds| client_budget(bounds.size, FRAME_ALLOWANCE)),
    );
    WindowBounds::Windowed(work.map_or_else(
        || Bounds::new(point(px(0.), px(0.)), requested),
        |work| Bounds::centered_at(work.center(), requested),
    ))
}

#[derive(Clone, Copy, PartialEq)]
struct Layout {
    preferred: WindowSizePreset,
    work: Option<Bounds<Pixels>>,
    // The estimated budget may preserve best-effort auto-sizing, but only
    // verified normal-frame measurements are allowed to advertise exact fit.
    budget: Option<Size<Pixels>>,
    availability: WindowSizeAvailability,
    scale: f32,
}

#[cfg(all(test, feature = "gpui-ui-test"))]
struct TestWorkArea(Bounds<Pixels>);

#[cfg(all(test, feature = "gpui-ui-test"))]
impl gpui::Global for TestWorkArea {}

// GPUI 0.3 reports monitor/configuration changes but not the Win32 broadcast
// for a taskbar/work-area-only update. Coalesce those in the shell and then
// use this same UI-thread observer rather than polling or touching its HWND
// on the message-pump thread.
#[cfg(any(windows, all(test, feature = "gpui-ui-test")))]
struct WorkAreaChanged;
#[cfg(any(windows, all(test, feature = "gpui-ui-test")))]
impl gpui::Global for WorkAreaChanged {}

#[cfg(any(windows, all(test, feature = "gpui-ui-test")))]
pub(super) fn notify_work_area_changed(cx: &mut App) {
    cx.set_global(WorkAreaChanged);
}

impl Layout {
    fn read(window: &Window, cx: &App) -> Self {
        let preferred = cx
            .try_global::<Style>()
            .map_or_else(WindowSizePreset::default, |style| style.window_size);
        #[cfg(windows)]
        if !window.is_fullscreen()
            && !window.is_maximized()
            && let Some(metrics) =
                native_handle(window).and_then(w2g_platform::win32::studio_window_metrics)
        {
            let scale = metrics.dpi as f32 / 96.;
            // The same GetMonitorInfo call already identified the current
            // work rectangle. Don't enumerate every display on each WM_MOVE.
            let logical = |n: i32| px(n as f32 / scale);
            let work = Some(Bounds::new(
                point(logical(metrics.work_left), logical(metrics.work_top)),
                size(logical(metrics.work_width), logical(metrics.work_height)),
            ));
            let budget = Some(size(
                from_physical(metrics.work_width, metrics.frame_width, metrics.dpi),
                from_physical(metrics.work_height, metrics.frame_height, metrics.dpi),
            ));
            return Self {
                preferred,
                work,
                scale,
                budget,
                availability: WindowSizeAvailability::from_client_budget(budget),
            };
        }
        // GPUI's current Linux display backends expose screen bounds rather
        // than measured usable monitor area. Windows fallback lacks the
        // normal frame measurement. Keep best-effort fitting, but never turn
        // an estimated budget into a confirmed dropdown choice.
        let work = window.display(cx).map(|display| display.visible_bounds());
        #[cfg(all(test, feature = "gpui-ui-test"))]
        let measured = cx.try_global::<TestWorkArea>().map(|area| area.0);
        #[cfg(all(test, feature = "gpui-ui-test"))]
        let work = measured.or(work);
        #[cfg(all(test, feature = "gpui-ui-test"))]
        let availability = if window.is_fullscreen() || window.is_maximized() {
            WindowSizeAvailability::Unknown
        } else {
            WindowSizeAvailability::from_client_budget(
                measured.map(|area| client_budget(area.size, FRAME_ALLOWANCE)),
            )
        };
        #[cfg(not(all(test, feature = "gpui-ui-test")))]
        let availability = WindowSizeAvailability::Unknown;
        Self {
            preferred,
            work,
            scale: window.scale_factor(),
            budget: work.map(|a| client_budget(a.size, FRAME_ALLOWANCE)),
            availability,
        }
    }
}

fn publish_availability(layout: Layout, cx: &mut App) {
    let next = layout.availability;
    if cx.try_global::<WindowSizeAvailability>().copied() != Some(next) {
        cx.set_global(next);
    }
}

/// On Wayland, the compositor supplies configure sizes (including tiling).
/// Do not overwrite those constraints just because a new frame or scale was
/// reported. Still make a request on an explicit preference change.
#[derive(Clone, Copy, PartialEq)]
enum Reflow {
    MonitorAware,
    CompositorManaged,
}

struct Controller {
    last: Cell<Option<Layout>>,
    reflow: Reflow,
}

impl Controller {
    fn apply(self: &Rc<Self>, window: &mut Window, cx: &mut Context<'_, Root>) {
        if !window.is_visible() {
            return;
        }
        let layout = Layout::read(window, cx);
        publish_availability(layout, cx);
        if window.is_fullscreen() || window.is_maximized() {
            return;
        }
        let previous = self.last.replace(Some(layout));
        if previous == Some(layout)
            || (self.reflow == Reflow::CompositorManaged
                && previous.is_some_and(|old| old.preferred == layout.preferred))
        {
            // In particular, do not override a Wayland tile on configure,
            // scale changes, or a remap with the same preference.
            return;
        }
        let target = fitted(layout.preferred, layout.budget);
        #[cfg(windows)]
        if native_handle(window).is_some() {
            // SetWindowPos can synchronously dispatch window messages. Release
            // the GPUI update borrow first. Discard obsolete work after another
            // preview, monitor change, close, or tray transition.
            let handle = window.window_handle();
            let controller = Rc::clone(self);
            cx.spawn(async move |_, cx| {
                let native = handle
                    .update(cx, |_, window, cx| {
                        (controller.last.get() == Some(layout)
                            && window.is_visible()
                            && !window.is_fullscreen()
                            && !window.is_maximized()
                            && Layout::read(window, cx) == layout)
                            .then(|| native_handle(window))
                            .flatten()
                    })
                    .ok()
                    .flatten();
                if let Some(hwnd) = native {
                    let width = (f32::from(target.width) * layout.scale).round() as i32;
                    let height = (f32::from(target.height) * layout.scale).round() as i32;
                    if !w2g_platform::win32::fit_studio_window(hwnd, width, height) {
                        // The window may have been hidden/moved between observations.
                        // Retry on the next native event, never in a busy loop.
                        controller.last.set(None);
                    }
                }
            })
            .detach();
            return;
        }
        if window.bounds().size != target {
            window.resize(target);
        }
    }
}

pub(crate) fn observe_presets(
    window: &mut Window,
    cx: &mut Context<'_, Root>,
    apply_initial: bool,
) {
    let reflow = if cx.compositor_name() == "Wayland" {
        Reflow::CompositorManaged
    } else {
        Reflow::MonitorAware
    };
    observe_with_reflow(window, cx, apply_initial, reflow);
}

fn observe_with_reflow(
    window: &mut Window,
    cx: &mut Context<'_, Root>,
    apply_initial: bool,
    reflow: Reflow,
) {
    let controller = Rc::new(Controller {
        last: Cell::new(None),
        reflow,
    });
    if apply_initial && reflow == Reflow::MonitorAware {
        controller.apply(window, cx);
    } else {
        // Startup already requested its fitted bounds; if Wayland configured
        // a different tile, accept it. Also honor explicit demo viewports.
        let layout = Layout::read(window, cx);
        publish_availability(layout, cx);
        controller.last.set(Some(layout));
    }
    #[cfg(any(windows, all(test, feature = "gpui-ui-test")))]
    {
        let observer = Rc::clone(&controller);
        cx.observe_global_in::<WorkAreaChanged>(window, move |_, window, cx| {
            observer.apply(window, cx)
        })
        .detach();
    }
    let observer = Rc::clone(&controller);
    cx.observe_global_in::<Style>(window, move |_, window, cx| observer.apply(window, cx))
        .detach();
    let observer = Rc::clone(&controller);
    cx.observe_window_bounds(window, move |_, window, cx| observer.apply(window, cx))
        .detach();
    let observer = Rc::clone(&controller);
    cx.observe_window_display(window, move |_, window, cx| {
        observer.apply(window, cx);
    })
    .detach();
    cx.observe_window_visibility(window, move |_, visibility, window, cx| {
        if visibility.is_visible() {
            controller.apply(window, cx);
        } else if controller.reflow == Reflow::MonitorAware {
            controller.last.set(None);
        }
    })
    .detach();
}

#[cfg(test)]
mod tests;
