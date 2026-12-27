//! Safe narrow wrappers around Win32 window and foreground-activation FFI calls.

use windows_sys::Win32::Foundation::HWND;
use windows_sys::Win32::System::Threading::GetCurrentThreadId;
use windows_sys::Win32::UI::WindowsAndMessaging::{
    AllowSetForegroundWindow, GetWindowThreadProcessId, IsWindow, SW_HIDE, SW_RESTORE, ShowWindow,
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
