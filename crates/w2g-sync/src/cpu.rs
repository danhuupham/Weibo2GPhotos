//! CPU concurrency throttling and worker thread priority hook.

use std::sync::{Condvar, Mutex, OnceLock};

use w2g_core::{lock_mutex, wait_condvar};

type ThreadPriorityHook = fn();

static THREAD_PRIORITY_HOOK: OnceLock<ThreadPriorityHook> = OnceLock::new();

/// Install an OS-specific callback (such as Windows below-normal priority + `EcoQoS`)
/// invoked by [`lower_current_thread_priority`] on background sync worker threads.
///
/// Subsequent calls after the first installation are ignored.
pub fn install_thread_priority_hook(hook: ThreadPriorityHook) {
    let _ = THREAD_PRIORITY_HOOK.set(hook);
}

/// Invoke the installed OS thread-priority/power-throttling hook on the calling worker thread, if any.
pub fn lower_current_thread_priority() {
    if let Some(hook) = THREAD_PRIORITY_HOOK.get() {
        hook();
    }
}

/// Default CPU-heavy concurrency cap (`available_parallelism / 8`, clamped to `2..=3`).
///
/// With `YuNet` inference offloaded to Windows `DirectML` GPU, CPU workers handle lightweight
/// JPEG decoding, resizing, and pHash computation; keeping 2–3 workers bounds background CPU.
#[must_use]
pub fn default_cpu_permits() -> usize {
    let cores = std::thread::available_parallelism().map_or(4, usize::from);
    (cores / 8).clamp(2, 3)
}

/// Resolve configured `[runtime].cpu_threads` (`0` = automatic [`default_cpu_permits`]).
#[must_use]
pub fn resolve_cpu_permits(configured: usize) -> usize {
    if configured == 0 {
        default_cpu_permits()
    } else {
        configured
    }
}

/// Counting semaphore bounding concurrent CPU-heavy operations (JPEG decode, `YuNet` ONNX, pHash).
#[derive(Debug)]
pub struct CpuLimiter {
    available: Mutex<usize>,
    cv: Condvar,
}

impl Default for CpuLimiter {
    fn default() -> Self {
        Self::new(default_cpu_permits())
    }
}

impl CpuLimiter {
    /// Construct a limiter allowing at most `permits.max(1)` simultaneous active permits.
    #[must_use]
    pub fn new(permits: usize) -> Self {
        Self {
            available: Mutex::new(permits.max(1)),
            cv: Condvar::new(),
        }
    }

    /// Block until a CPU permit becomes available and return an RAII guard releasing it on drop.
    #[must_use]
    pub fn acquire(&self) -> CpuPermit<'_> {
        let mut guard = lock_mutex(&self.available);
        while *guard == 0 {
            guard = wait_condvar(&self.cv, guard);
        }
        *guard -= 1;
        CpuPermit { limiter: self }
    }
}

/// RAII guard returned by [`CpuLimiter::acquire`].
#[derive(Debug)]
pub struct CpuPermit<'a> {
    limiter: &'a CpuLimiter,
}

impl Drop for CpuPermit<'_> {
    fn drop(&mut self) {
        if let Ok(mut guard) = self.limiter.available.lock() {
            *guard += 1;
            self.limiter.cv.notify_one();
        }
    }
}
