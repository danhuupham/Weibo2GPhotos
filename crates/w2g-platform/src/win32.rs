//! Safe narrow wrappers around Win32 window and foreground-activation FFI calls.

use windows_sys::Win32::Foundation::{HWND, RECT};
use windows_sys::Win32::Graphics::Gdi::{
    GetMonitorInfoW, MONITOR_DEFAULTTONEAREST, MONITORINFO, MonitorFromWindow,
};
use windows_sys::Win32::System::Threading::GetCurrentThreadId;
use windows_sys::Win32::UI::HiDpi::GetDpiForWindow;
use windows_sys::Win32::UI::WindowsAndMessaging::{
    AllowSetForegroundWindow, GetClientRect, GetWindowRect, GetWindowThreadProcessId, IsIconic,
    IsWindow, IsWindowVisible, IsZoomed, PostMessageW, SW_HIDE, SW_RESTORE, SWP_NOACTIVATE,
    SWP_NOZORDER, SetWindowPos, ShowWindow, WM_CLOSE,
};

/// Permit `pid` to bring its window to the foreground (best-effort; failures are benign).
pub fn allow_foreground_window(pid: u32) {
    // SAFETY: `AllowSetForegroundWindow` accepts any Win32 process ID with no pointer arguments;
    // failures are benign and intentionally ignored.
    unsafe {
        let _ = AllowSetForegroundWindow(pid);
    }
}

/// Show (`SW_RESTORE`) or hide (`SW_HIDE`) a live Win32 window identified by its raw `HWND`.
pub fn set_window_visible(hwnd: isize, visible: bool) {
    // SAFETY: Caller supplies a live Win32 `HWND` on the UI thread; `ShowWindow` handles
    // invalid/closed handles safely without dereferencing caller memory.
    unsafe {
        ShowWindow(hwnd as HWND, if visible { SW_RESTORE } else { SW_HIDE });
    }
}

/// Queue a normal close request only for a window owned by the calling UI thread.
#[must_use]
pub fn request_window_close(hwnd: isize) -> bool {
    if window_thread_and_process_id(hwnd).0 != current_thread_id() {
        return false;
    }
    // SAFETY: WM_CLOSE carries no pointers. Posting avoids re-entering the window's close guard.
    unsafe { PostMessageW(hwnd as HWND, WM_CLOSE, 0, 0) != 0 }
}

/// Query `(thread_id, process_id)` owning `hwnd`.
#[must_use]
pub fn window_thread_and_process_id(hwnd: isize) -> (u32, u32) {
    let mut process_id = 0_u32;
    // SAFETY: `GetWindowThreadProcessId` writes a `u32` through the valid local pointer
    // `process_id` and validates `hwnd` inside the kernel.
    let thread_id = unsafe { GetWindowThreadProcessId(hwnd as HWND, &raw mut process_id) };
    (thread_id, process_id)
}

/// Return the calling Win32 thread identifier.
#[must_use]
pub fn current_thread_id() -> u32 {
    // SAFETY: `GetCurrentThreadId` queries the calling thread ID with no pointer arguments.
    unsafe { GetCurrentThreadId() }
}

/// Return `true` while `hwnd` still identifies a live Win32 window.
#[must_use]
pub fn is_valid_window(hwnd: isize) -> bool {
    // SAFETY: `IsWindow` is a read-only validity query and never dereferences an invalid `HWND`.
    unsafe { IsWindow(hwnd as HWND) != 0 }
}

/// All extents are physical pixels from the per-monitor-DPI-aware Studio UI thread.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct WindowMetrics {
    pub work_left: i32,
    pub work_top: i32,
    pub work_width: i32,
    pub work_height: i32,
    pub frame_width: i32,
    pub frame_height: i32,
    pub dpi: u32,
}

struct Geometry {
    outer: RECT,
    work: RECT,
    metrics: WindowMetrics,
}

fn geometry(hwnd: isize) -> Option<Geometry> {
    // Limit the operation to a window owned by this UI thread, even if a deferred
    // request encounters a stale handle. Iconic/maximized bounds are not normal bounds.
    if window_thread_and_process_id(hwnd).0 != current_thread_id() {
        return None;
    }
    let hwnd = hwnd as HWND;
    let mut outer = RECT::default();
    let mut client = RECT::default();
    let mut monitor = MONITORINFO {
        cbSize: size_of::<MONITORINFO>() as u32,
        ..Default::default()
    };
    // SAFETY: Queries validate the handles; all three output structures are initialized,
    // correctly sized, and live for the calls. No HWND or monitor reference is retained.
    let dpi = unsafe {
        if IsIconic(hwnd) != 0
            || IsZoomed(hwnd) != 0
            || GetWindowRect(hwnd, &raw mut outer) == 0
            || GetClientRect(hwnd, &raw mut client) == 0
            || GetMonitorInfoW(
                MonitorFromWindow(hwnd, MONITOR_DEFAULTTONEAREST),
                &raw mut monitor,
            ) == 0
        {
            return None;
        }
        GetDpiForWindow(hwnd)
    };
    let work = monitor.rcWork;
    let extent = |start: i32, end: i32| end.checked_sub(start).filter(|n| *n > 0);
    let frame = |outer: i32, client: i32| outer.checked_sub(client).filter(|n| *n >= 0);
    let metrics = WindowMetrics {
        work_left: work.left,
        work_top: work.top,
        work_width: extent(work.left, work.right)?,
        work_height: extent(work.top, work.bottom)?,
        frame_width: frame(
            extent(outer.left, outer.right)?,
            extent(client.left, client.right)?,
        )?,
        frame_height: frame(
            extent(outer.top, outer.bottom)?,
            extent(client.top, client.bottom)?,
        )?,
        dpi,
    };
    (dpi != 0).then_some(Geometry {
        outer,
        work,
        metrics,
    })
}

/// Measure the normal window frame and the usable area of its current monitor.
#[must_use]
pub fn studio_window_metrics(hwnd: isize) -> Option<WindowMetrics> {
    geometry(hwnd).map(|g| g.metrics)
}

fn fit_axis(origin: i32, start: i32, end: i32, frame: i32, client: i32) -> Option<(i32, i32)> {
    let span = end.checked_sub(start)?;
    if client <= 0 || frame < 0 || frame >= span {
        return None;
    }
    let extent = client.min(span - frame) + frame;
    Some((origin.clamp(start, end - extent), extent))
}

/// Fit a physical client size to a normal, visible Studio HWND, moving it only as
/// needed to stay inside the work area. Does not show, activate, or raise the window.
/// Call on the owning UI thread outside a GPUI update: Win32 synchronously sends
/// move/resize notifications. Returns true when applied or already in place.
#[must_use]
pub fn fit_studio_window(hwnd: isize, width: i32, height: i32) -> bool {
    let Some(Geometry {
        outer,
        work,
        metrics,
    }) = geometry(hwnd)
    else {
        return false;
    };
    let hwnd = hwnd as HWND;
    // SAFETY: A read-only query on a window belonging to the current UI thread.
    if unsafe { IsWindowVisible(hwnd) } == 0 {
        return false;
    }
    let Some((x, w)) = fit_axis(
        outer.left,
        work.left,
        work.right,
        metrics.frame_width,
        width,
    ) else {
        return false;
    };
    let Some((y, h)) = fit_axis(
        outer.top,
        work.top,
        work.bottom,
        metrics.frame_height,
        height,
    ) else {
        return false;
    };
    if x == outer.left
        && y == outer.top
        && w == outer.right - outer.left
        && h == outer.bottom - outer.top
    {
        return true;
    }
    // SAFETY: The owned window was validated on this UI thread; the dimensions are
    // bounded by rcWork and the null insertion handle is ignored with SWP_NOZORDER.
    unsafe {
        SetWindowPos(
            hwnd,
            std::ptr::null_mut(),
            x,
            y,
            w,
            h,
            SWP_NOACTIVATE | SWP_NOZORDER,
        ) != 0
    }
}

#[cfg(test)]
mod tests {
    use super::fit_axis;

    #[test]
    fn fitting_preserves_position_until_a_frame_edge_would_cross_the_work_area() {
        assert_eq!(fit_axis(100, 30, 1070, 32, 720), Some((100, 752)));
        assert_eq!(fit_axis(500, 30, 1070, 32, 720), Some((318, 752)));
        assert_eq!(fit_axis(-1700, -1600, -100, 16, 1280), Some((-1600, 1296)));
        assert_eq!(fit_axis(-800, -1600, -100, 16, 1280), Some((-1396, 1296)));
    }

    #[test]
    fn fitting_oversized_clients_respects_frame_and_rejects_unusable_rectangles() {
        assert_eq!(fit_axis(80, 20, 420, 30, i32::MAX), Some((20, 400)));
        assert_eq!(fit_axis(80, 20, 420, 400, 100), None);
        assert_eq!(fit_axis(80, 20, 420, 30, 0), None);
        assert_eq!(fit_axis(80, 20, 10, 30, 1), None);
        assert_eq!(fit_axis(80, i32::MIN, i32::MAX, 0, 1), None);
    }
}
