use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Condvar, Mutex};

use w2g_core::{lock_mutex, wait_condvar_timeout};

use crate::EXTERNAL_STOP_FALLBACK;
use crate::scheduler::abort::RunAbort;
use crate::scheduler::balancer::AutoBalancer;
use crate::scheduler::state::SyncRunContext;

#[derive(Default)]
struct UploadSlotState {
    claimed: usize,
}

pub(super) struct UploadSlotGate {
    state: Mutex<UploadSlotState>,
    cv: Condvar,
    claimed_counter: AtomicUsize,
    in_flight_uploads: AtomicUsize,
}

impl UploadSlotGate {
    pub(super) fn new() -> Self {
        Self {
            state: Mutex::new(UploadSlotState::default()),
            cv: Condvar::new(),
            claimed_counter: AtomicUsize::new(0),
            in_flight_uploads: AtomicUsize::new(0),
        }
    }

    pub(super) fn acquire<'a>(
        &'a self,
        balancer: &AutoBalancer,
        abort: &RunAbort,
    ) -> Option<UploadSlotGuard<'a>> {
        let mut guard = lock_mutex(&self.state);
        loop {
            if abort.should_abort() {
                return None;
            }
            if guard.claimed < balancer.target_upload().max(1) {
                guard.claimed += 1;
                self.claimed_counter.store(guard.claimed, Ordering::Release);
                return Some(UploadSlotGuard { gate: self });
            }
            guard = wait_condvar_timeout(&self.cv, guard, EXTERNAL_STOP_FALLBACK).0;
        }
    }

    pub(super) fn enter_in_flight<'a>(
        &'a self,
        ctx: &'a SyncRunContext,
    ) -> InFlightUploadGuard<'a> {
        let now = self.in_flight_uploads.fetch_add(1, Ordering::AcqRel) + 1;
        ctx.set_active_upload_workers(now);
        InFlightUploadGuard { gate: self, ctx }
    }

    pub(super) fn in_flight_count(&self) -> usize {
        self.in_flight_uploads.load(Ordering::Acquire)
    }

    pub(super) fn has_active_workers(&self) -> bool {
        self.claimed_counter.load(Ordering::Acquire) > 0
            || self.in_flight_uploads.load(Ordering::Acquire) > 0
    }

    pub(super) fn notify_all(&self) {
        let guard = lock_mutex(&self.state);
        drop(guard);
        self.cv.notify_all();
    }
}

pub(super) struct UploadSlotGuard<'a> {
    gate: &'a UploadSlotGate,
}

impl Drop for UploadSlotGuard<'_> {
    fn drop(&mut self) {
        let mut guard = lock_mutex(&self.gate.state);
        guard.claimed = guard.claimed.saturating_sub(1);
        self.gate
            .claimed_counter
            .store(guard.claimed, Ordering::Release);
        drop(guard);
        self.gate.cv.notify_one();
    }
}

pub(super) struct InFlightUploadGuard<'a> {
    gate: &'a UploadSlotGate,
    ctx: &'a SyncRunContext,
}

impl Drop for InFlightUploadGuard<'_> {
    fn drop(&mut self) {
        let prev = self.gate.in_flight_uploads.fetch_sub(1, Ordering::AcqRel);
        self.ctx.set_active_upload_workers(prev.saturating_sub(1));
    }
}
