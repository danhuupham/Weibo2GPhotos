//! Windows background-worker thread priority and `EcoQoS` power-throttling integration.

/// Lower the current OS thread's scheduling priority (`THREAD_PRIORITY_LOWEST`) and enable
/// Windows `EcoQoS` power throttling so background screening/upload workers stay quiet and leave
/// full headroom for interactive desktop apps.
#[cfg(windows)]
pub fn lower_current_thread_priority() {
    use windows_sys::Win32::System::Threading::{
        GetCurrentThread, SetThreadInformation, SetThreadPriority,
        THREAD_POWER_THROTTLING_CURRENT_VERSION, THREAD_POWER_THROTTLING_EXECUTION_SPEED,
        THREAD_POWER_THROTTLING_STATE, THREAD_PRIORITY_LOWEST, ThreadPowerThrottling,
    };
    // SAFETY: `GetCurrentThread` returns a valid pseudo-handle for the calling thread.
    let current_thread = unsafe { GetCurrentThread() };
    // SAFETY: `current_thread` is the calling thread pseudo-handle and `THREAD_PRIORITY_LOWEST`
    // is a valid Win32 thread priority constant.
    let _ = unsafe { SetThreadPriority(current_thread, THREAD_PRIORITY_LOWEST) };

    let throttling = THREAD_POWER_THROTTLING_STATE {
        Version: THREAD_POWER_THROTTLING_CURRENT_VERSION,
        ControlMask: THREAD_POWER_THROTTLING_EXECUTION_SPEED,
        StateMask: THREAD_POWER_THROTTLING_EXECUTION_SPEED,
    };
    // SAFETY: `current_thread` is the calling thread pseudo-handle and `throttling` points to a
    // valid `THREAD_POWER_THROTTLING_STATE` initialized for `ThreadPowerThrottling` with exact byte size.
    let _ = unsafe {
        SetThreadInformation(
            current_thread,
            ThreadPowerThrottling,
            std::ptr::from_ref(&throttling).cast::<std::ffi::c_void>(),
            size_of::<THREAD_POWER_THROTTLING_STATE>() as u32,
        )
    };
}

/// Non-Windows workers use the operating system's default scheduling priority.
#[cfg(not(windows))]
pub const fn lower_current_thread_priority() {}

/// Register [`lower_current_thread_priority`] as the worker-thread hook in [`w2g_sync::cpu`].
pub fn install_sync_thread_priority_hook() {
    w2g_sync::cpu::install_thread_priority_hook(lower_current_thread_priority);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lower_current_thread_priority_executes_safely_on_worker_thread() {
        let handle = std::thread::spawn(|| {
            install_sync_thread_priority_hook();
            lower_current_thread_priority();
        });
        assert!(handle.join().is_ok());
    }
}
