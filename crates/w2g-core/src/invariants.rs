//! Fatal-invariant helpers for mutex locking, condvar waits, and compile-time regexes.

use std::sync::{Condvar, Mutex, MutexGuard, WaitTimeoutResult};
use std::time::Duration;

use regex::{Regex, RegexSet};

/// Acquire a [`Mutex`], panicking if a previous holder panicked while mutating state.
#[expect(
    clippy::expect_used,
    reason = "poisoned mutex is fatal per rust-best-practices"
)]
pub fn lock_mutex<T: ?Sized>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().expect("mutex poisoned")
}

/// Block on a [`Condvar`] until notified, panicking if the underlying mutex is poisoned.
#[expect(
    clippy::expect_used,
    reason = "poisoned mutex is fatal per rust-best-practices"
)]
pub fn wait_condvar<'a, T>(cv: &Condvar, guard: MutexGuard<'a, T>) -> MutexGuard<'a, T> {
    cv.wait(guard).expect("condvar mutex poisoned")
}

/// Block on a [`Condvar`] until notified or `dur` elapses, panicking if the mutex is poisoned.
#[expect(
    clippy::expect_used,
    reason = "poisoned mutex is fatal per rust-best-practices"
)]
pub fn wait_condvar_timeout<'a, T>(
    cv: &Condvar,
    guard: MutexGuard<'a, T>,
    dur: Duration,
) -> (MutexGuard<'a, T>, WaitTimeoutResult) {
    cv.wait_timeout(guard, dur).expect("condvar mutex poisoned")
}

/// Block on a [`Condvar`] while `condition` returns `true`, panicking if the mutex is poisoned.
#[expect(
    clippy::expect_used,
    reason = "poisoned mutex is fatal per rust-best-practices"
)]
pub fn wait_condvar_while<'a, T, F>(
    cv: &Condvar,
    guard: MutexGuard<'a, T>,
    condition: F,
) -> MutexGuard<'a, T>
where
    F: FnMut(&mut T) -> bool,
{
    cv.wait_while(guard, condition)
        .expect("condvar mutex poisoned")
}

/// Compile a static regex literal (typically inside [`std::sync::LazyLock`]).
#[must_use]
#[expect(
    clippy::disallowed_methods,
    reason = "central compile-time regex helper"
)]
#[expect(
    clippy::expect_used,
    reason = "compile-time constant regex literal must be valid"
)]
pub fn compile_regex(pattern: &'static str) -> Regex {
    Regex::new(pattern).expect("static regex pattern must compile")
}

/// Compile a static set of regex literals (typically inside [`std::sync::LazyLock`]).
#[must_use]
#[expect(
    clippy::disallowed_methods,
    reason = "central compile-time regex set helper"
)]
#[expect(
    clippy::expect_used,
    reason = "compile-time constant regex set literals must be valid"
)]
pub fn compile_regex_set<I, S>(patterns: I) -> RegexSet
where
    I: IntoIterator<Item = S>,
    S: AsRef<str>,
{
    RegexSet::new(patterns).expect("static regex set patterns must compile")
}
