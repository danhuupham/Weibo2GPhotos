//! Windows session-end (shutdown/logoff) and Studio work-area notifications via a hidden top-level window.
//!
//! Console control handlers never fire for `CTRL_LOGOFF_EVENT`/`CTRL_SHUTDOWN_EVENT`
//! in processes that load `user32`/`gdi32` (this binary does, via winit/tray), so the
//! session-end window messages are the documented path for GUI-class processes.

use std::ffi::c_void;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, OnceLock, mpsc};
use std::thread::{self, JoinHandle, ThreadId};
use std::time::{Duration, Instant};

use windows_sys::Win32::Foundation::{HINSTANCE, HWND};
use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
use windows_sys::Win32::UI::WindowsAndMessaging::{
    CREATESTRUCTW, CreateWindowExW, DefWindowProcW, DestroyWindow, DispatchMessageW, GWLP_USERDATA,
    GetMessageW, GetWindowLongPtrW, MSG, PostMessageW, PostQuitMessage, RegisterClassExW,
    SPI_SETWORKAREA, SetWindowLongPtrW, TranslateMessage, WM_CLOSE, WM_DESTROY, WM_ENDSESSION,
    WM_NCCREATE, WM_NCDESTROY, WM_QUERYENDSESSION, WM_SETTINGCHANGE, WNDCLASSEXW, WS_OVERLAPPED,
};

/// Wide window-class name bytes for `"Weibo2GPhotosSessionEndWindow"` plus NUL.
const CLASS_NAME_BYTES: &[u8] = b"Weibo2GPhotosSessionEndWindow\0";

const fn wide_class_name() -> [u16; 30] {
    let mut out = [0u16; 30];
    let mut index = 0;
    while index < CLASS_NAME_BYTES.len() - 1 {
        out[index] = CLASS_NAME_BYTES[index] as u16;
        index += 1;
    }
    out
}

static CLASS_NAME: [u16; 30] = wide_class_name();

struct SessionState {
    callback: Arc<dyn Fn() + Send + Sync>,
    work_area_changed: Option<Arc<dyn Fn() + Send + Sync>>,
    fired: AtomicBool,
}

impl SessionState {
    /// Run the callback at most once across duplicate session-end messages.
    fn fire_once(&self) {
        if self.fired.swap(true, Ordering::SeqCst) {
            return;
        }
        // Clone first: the callback runs outside this borrow, so reentrant
        // window destruction during it cannot free the executing closure.
        let callback = Arc::clone(&self.callback);
        callback();
    }
}

/// Handle keeping the session-end window and its pump thread alive.
///
/// Dropping the guard posts `WM_CLOSE` to the window and joins the pump thread.
/// The join is bounded and skipped (thread detached) when `PostMessageW` fails,
/// when the guard is dropped from the pump thread itself, or when the deadline
/// passes, so `Drop` cannot hang forever behind a wedged pump thread.
#[must_use = "SessionEndGuard must stay alive for session-end handling to remain installed"]
#[derive(Debug)]
pub struct SessionEndGuard {
    hwnd: isize,
    thread_id: ThreadId,
    handle: Option<JoinHandle<()>>,
}

/// Maximum time `Drop` waits for the pump thread after posting `WM_CLOSE`.
const TEARDOWN_JOIN_TIMEOUT: Duration = Duration::from_secs(5);

impl Drop for SessionEndGuard {
    fn drop(&mut self) {
        let Some(handle) = self.handle.take() else {
            return;
        };
        // SAFETY: `WM_CLOSE` only enqueues a message to our own live window.
        // Posted even on the pump thread so teardown still happens after it returns.
        let posted = unsafe { PostMessageW(self.hwnd as HWND, WM_CLOSE, 0, 0) };
        if posted == 0 || thread::current().id() == self.thread_id {
            return;
        }
        let deadline = Instant::now() + TEARDOWN_JOIN_TIMEOUT;
        while !handle.is_finished() && Instant::now() < deadline {
            thread::sleep(Duration::from_millis(10));
        }
        if handle.is_finished() {
            let _ = handle.join();
        }
        // Otherwise detach silently by dropping the handle: logging here could
        // block on the logger mutex that a wedged pump thread may be holding.
    }
}

/// Install session-end handling: `callback` runs at most once, on the pump
/// thread, when Windows ends the session (`WM_ENDSESSION` with `wParam != 0`;
/// a canceled shutdown reports `wParam == 0` and does not fire).
///
/// Contract: the callback must not block (Windows waits for the window-procedure
/// response) and must not panic (panicking across `extern "system"` aborts).
/// Keep the returned guard alive for as long as handling is wanted; dropping it
/// removes the window. Returns `None` when the window cannot be created —
/// callers treat that as best-effort absence, never a fatal error.
#[must_use]
pub fn install_session_end_handler(
    callback: Arc<dyn Fn() + Send + Sync>,
) -> Option<SessionEndGuard> {
    install_handler(callback, None)
}

/// Install the same session-end guard with an additional notification when
/// Windows changes the desktop work area (for example, a moved taskbar).
/// Both callbacks run on the pump thread; they must not block, panic, or
/// interact with the Studio UI directly. The work-area callback may run repeatedly.
#[must_use]
pub fn install_studio_session_handler(
    on_end: Arc<dyn Fn() + Send + Sync>,
    on_work_area_changed: Arc<dyn Fn() + Send + Sync>,
) -> Option<SessionEndGuard> {
    install_handler(on_end, Some(on_work_area_changed))
}

fn install_handler(
    callback: Arc<dyn Fn() + Send + Sync>,
    work_area_changed: Option<Arc<dyn Fn() + Send + Sync>>,
) -> Option<SessionEndGuard> {
    let state = SessionState {
        callback,
        work_area_changed,
        fired: AtomicBool::new(false),
    };
    let (tx, rx) = mpsc::channel::<Option<(isize, ThreadId)>>();
    let handle = thread::Builder::new()
        .name("w2g-session-end".to_owned())
        .spawn(move || pump_thread(state, &tx))
        .ok()?;
    if let Ok(Some((hwnd, thread_id))) = rx.recv() {
        Some(SessionEndGuard {
            hwnd,
            thread_id,
            handle: Some(handle),
        })
    } else {
        let _ = handle.join();
        None
    }
}

fn pump_thread(state: SessionState, tx: &mpsc::Sender<Option<(isize, ThreadId)>>) {
    // The pump thread owns the state for the window's whole lifetime: `_state`
    // drops only after the pump exits (window already gone), so creation failure
    // at any point frees it exactly once — no leak, no double free.
    let Some((hwnd, _state)) = create_session_window(state) else {
        let _ = tx.send(None);
        return;
    };
    let _ = tx.send(Some((hwnd as isize, thread::current().id())));
    pump_messages();
    // The loop can also exit via an independently posted `WM_QUIT` or a
    // `GetMessageW` error, neither of which destroys the window. Destroy it on
    // its owning thread so `WM_NCDESTROY` clears userdata before `_state` drops.
    // SAFETY: `hwnd` is this thread's own window; destroying an already
    // destroyed handle simply fails and returns false.
    unsafe { DestroyWindow(hwnd) };
}

fn pump_messages() {
    let mut msg = MSG::default();
    loop {
        // SAFETY: `msg` is valid writable storage for the retrieved message.
        let retrieved = unsafe { GetMessageW(&raw mut msg, std::ptr::null_mut(), 0, 0) };
        if retrieved <= 0 {
            break;
        }
        // SAFETY: `msg` was filled by `GetMessageW` above.
        unsafe { TranslateMessage(&raw const msg) };
        // SAFETY: `msg` was filled by `GetMessageW` above.
        unsafe { DispatchMessageW(&raw const msg) };
    }
}

fn module_instance() -> HINSTANCE {
    // SAFETY: a null module name queries the current process instance; no pointer is dereferenced.
    unsafe { GetModuleHandleW(std::ptr::null()) }
}

fn register_class() -> bool {
    static REGISTERED: OnceLock<bool> = OnceLock::new();
    *REGISTERED.get_or_init(|| {
        let class = WNDCLASSEXW {
            cbSize: size_of::<WNDCLASSEXW>() as u32,
            style: 0,
            lpfnWndProc: Some(session_wnd_proc),
            cbClsExtra: 0,
            cbWndExtra: 0,
            hInstance: module_instance(),
            hIcon: std::ptr::null_mut(),
            hCursor: std::ptr::null_mut(),
            hbrBackground: std::ptr::null_mut(),
            lpszMenuName: std::ptr::null(),
            lpszClassName: CLASS_NAME.as_ptr(),
            hIconSm: std::ptr::null_mut(),
        };
        // SAFETY: `class` outlives the registration call and all fields are valid.
        unsafe { RegisterClassExW(&raw const class) != 0 }
    })
}

fn create_session_window(state: SessionState) -> Option<(HWND, Arc<SessionState>)> {
    if !register_class() {
        return None;
    }
    let state = Arc::new(state);
    let state_ptr = Arc::as_ptr(&state);
    // SAFETY: registered class and instance; `WM_NCCREATE` stores `state_ptr` as
    // userdata borrowed from `state`, which the pump thread keeps alive (returned
    // alongside the HWND) until after the window is destroyed.
    let hwnd = unsafe {
        CreateWindowExW(
            0,
            CLASS_NAME.as_ptr(),
            std::ptr::null(),
            WS_OVERLAPPED,
            0,
            0,
            0,
            0,
            std::ptr::null_mut(),
            std::ptr::null_mut(),
            module_instance(),
            state_ptr.cast::<c_void>(),
        )
    };
    if hwnd.is_null() {
        return None;
    }
    Some((hwnd, state))
}

fn session_state(hwnd: HWND) -> *const SessionState {
    // SAFETY: reading `GWLP_USERDATA` on our own live window.
    unsafe { GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *const SessionState }
}

fn fire_session_callback(hwnd: HWND) {
    let state = session_state(hwnd);
    if state.is_null() {
        return;
    }
    // SAFETY: userdata points at the state owned by this pump thread's `Arc`, which
    // outlives every message dispatched here; `fire_once` clones what it invokes.
    unsafe { (*state).fire_once() }
}

fn notify_work_area_changed(hwnd: HWND) {
    let state = session_state(hwnd);
    if state.is_null() {
        return;
    }
    // SAFETY: userdata is borrowed from the pump thread's live Arc. Clone the
    // callback before invoking it, as it may cause reentrant window destruction.
    let callback = unsafe { (*state).work_area_changed.clone() };
    if let Some(callback) = callback {
        callback();
    }
}

/// Clear the userdata pointer at `WM_NCDESTROY`. Nothing is freed here: the pump
/// thread owns the state via its `Arc` and drops it after the pump loop exits.
fn clear_session_state(hwnd: HWND) {
    if session_state(hwnd).is_null() {
        return;
    }
    // SAFETY: clearing userdata so no later message can dereference the pointer
    // after the pump thread drops its `Arc` at loop exit.
    unsafe { SetWindowLongPtrW(hwnd, GWLP_USERDATA, 0) };
}

/// Window procedure for the hidden session-end window.
///
/// `WM_QUERYENDSESSION` always answers TRUE immediately (never block the pump);
/// only `WM_ENDSESSION` with `wParam != 0` fires, so a canceled shutdown is a no-op.
unsafe extern "system" fn session_wnd_proc(
    hwnd: HWND,
    msg: u32,
    wparam: usize,
    lparam: isize,
) -> isize {
    match msg {
        WM_NCCREATE => {
            // SAFETY: during `WM_NCCREATE`, `lparam` points at the live `CREATESTRUCTW`.
            let state = unsafe {
                (*(lparam as *const CREATESTRUCTW))
                    .lpCreateParams
                    .cast::<SessionState>()
            };
            if state.is_null() {
                return 1;
            }
            // SAFETY: storing the borrowed state pointer (pump thread owns it via `Arc`).
            unsafe { SetWindowLongPtrW(hwnd, GWLP_USERDATA, state as isize) };
            1
        }
        WM_QUERYENDSESSION => 1,
        WM_ENDSESSION => {
            if wparam != 0 {
                fire_session_callback(hwnd);
            }
            0
        }
        WM_SETTINGCHANGE if wparam == SPI_SETWORKAREA as usize => {
            // Windows sets wParam to the SystemParametersInfo action. No
            // lParam/string dereference is needed.
            notify_work_area_changed(hwnd);
            0
        }
        WM_CLOSE => {
            // SAFETY: `hwnd` is our own live window.
            unsafe { DestroyWindow(hwnd) };
            0
        }
        WM_DESTROY => {
            // SAFETY: posting quit only enqueues `WM_QUIT` for this thread's pump.
            unsafe { PostQuitMessage(0) };
            0
        }
        WM_NCDESTROY => {
            clear_session_state(hwnd);
            // SAFETY: chaining final destruction to the default procedure.
            unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) }
        }
        _ => {
            // SAFETY: chaining unhandled messages to the default procedure.
            unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::AtomicUsize;
    use windows_sys::Win32::UI::WindowsAndMessaging::SendMessageW;

    fn counting_callback(counter: Arc<AtomicUsize>) -> Arc<dyn Fn() + Send + Sync> {
        Arc::new(move || {
            counter.fetch_add(1, Ordering::SeqCst);
        })
    }

    #[test]
    fn fire_once_invokes_callback_at_most_once() {
        let count = Arc::new(AtomicUsize::new(0));
        let state = SessionState {
            callback: counting_callback(Arc::clone(&count)),
            work_area_changed: None,
            fired: AtomicBool::new(false),
        };
        state.fire_once();
        state.fire_once();
        assert_eq!(count.load(Ordering::SeqCst), 1);
    }

    #[test]
    fn session_end_messages_fire_callback_once() {
        let count = Arc::new(AtomicUsize::new(0));
        let Some(guard) = install_session_end_handler(counting_callback(Arc::clone(&count))) else {
            return;
        };
        let hwnd = guard.hwnd as HWND;
        // SAFETY: `hwnd` is our live hidden window; SendMessage marshals to its pump thread.
        let queried = unsafe { SendMessageW(hwnd, WM_QUERYENDSESSION, 0, 0) };
        assert_eq!(queried, 1);
        assert_eq!(count.load(Ordering::SeqCst), 0);
        // SAFETY: same live window as above.
        unsafe { SendMessageW(hwnd, WM_ENDSESSION, 0, 0) };
        assert_eq!(count.load(Ordering::SeqCst), 0);
        // SAFETY: same live window as above.
        unsafe { SendMessageW(hwnd, WM_ENDSESSION, 1, 0) };
        assert_eq!(count.load(Ordering::SeqCst), 1);
        // SAFETY: same live window as above.
        unsafe { SendMessageW(hwnd, WM_ENDSESSION, 1, 0) };
        assert_eq!(count.load(Ordering::SeqCst), 1);
    }

    #[test]
    fn work_area_notifications_are_repeatable_and_independent_of_session_end() {
        use windows_sys::Win32::UI::WindowsAndMessaging::SPI_SETBEEP;

        let end_count = Arc::new(AtomicUsize::new(0));
        let work_count = Arc::new(AtomicUsize::new(0));
        let guard = install_studio_session_handler(
            counting_callback(Arc::clone(&end_count)),
            counting_callback(Arc::clone(&work_count)),
        )
        .expect("Studio notification window");
        let hwnd = guard.hwnd as HWND;
        // SAFETY: Each synthetic message is sent only to this test's own
        // hidden HWND, with no pointer data; no global settings change occurs.
        unsafe {
            SendMessageW(hwnd, WM_SETTINGCHANGE, SPI_SETBEEP as usize, 0);
            SendMessageW(hwnd, WM_SETTINGCHANGE, 0, 0);
            SendMessageW(hwnd, WM_QUERYENDSESSION, 0, 0);
            SendMessageW(hwnd, WM_ENDSESSION, 0, 0);
        }
        assert_eq!(work_count.load(Ordering::SeqCst), 0);
        assert_eq!(end_count.load(Ordering::SeqCst), 0);
        // SAFETY: Same test-owned hidden HWND.
        unsafe {
            SendMessageW(hwnd, WM_SETTINGCHANGE, SPI_SETWORKAREA as usize, 0);
        }
        assert_eq!(work_count.load(Ordering::SeqCst), 1);
        assert_eq!(end_count.load(Ordering::SeqCst), 0);
        // SAFETY: Same test-owned hidden HWND.
        unsafe {
            SendMessageW(hwnd, WM_ENDSESSION, 1, 0);
            SendMessageW(hwnd, WM_SETTINGCHANGE, SPI_SETWORKAREA as usize, 0);
            SendMessageW(hwnd, WM_ENDSESSION, 1, 0);
            SendMessageW(hwnd, WM_SETTINGCHANGE, SPI_SETBEEP as usize, 0);
        }
        assert_eq!(work_count.load(Ordering::SeqCst), 2);
        assert_eq!(end_count.load(Ordering::SeqCst), 1);
    }
}
