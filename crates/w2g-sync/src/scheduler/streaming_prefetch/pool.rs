use std::collections::VecDeque;
use std::sync::{Arc, Condvar, Mutex};

use w2g_core::{lock_mutex, wait_condvar_timeout};

use super::{
    AlbumChunkMeta, CpuFinalizeJob, CpuJob, CpuPreviewJob, NetHighJob, NetJob, StreamWorkItem,
};
use crate::EXTERNAL_STOP_FALLBACK;
use crate::models::Candidate;
use crate::scheduler::abort::RunAbort;
use crate::scheduler::balancer::AutoBalancer;
use crate::scheduler::state::SyncRunContext;

#[derive(Default)]
struct StreamPoolState {
    net_high_queue: VecDeque<NetHighJob>,
    net_initial_queue: VecDeque<StreamWorkItem>,
    cpu_finalize_queue: VecDeque<CpuFinalizeJob>,
    cpu_preview_queue: VecDeque<CpuPreviewJob>,
    live_in_flight: usize,
    active_net_workers: usize,
    cpu_preview_inflight: usize,
    in_flight_items: usize,
    closed: bool,
    aborted: bool,
}

pub(super) struct StreamPrefetchPool {
    state: Mutex<StreamPoolState>,
    net_cv: Condvar,
    cpu_cv: Condvar,
    feed_cv: Condvar,
    live_cap: usize,
    cpu_preview_cap: usize,
    max_in_flight: usize,
}

impl StreamPrefetchPool {
    pub(super) fn new(live_cap: usize, download_ceiling: usize, max_in_flight: usize) -> Self {
        Self {
            state: Mutex::new(StreamPoolState::default()),
            net_cv: Condvar::new(),
            cpu_cv: Condvar::new(),
            feed_cv: Condvar::new(),
            live_cap: live_cap.max(1),
            cpu_preview_cap: download_ceiling.saturating_mul(2).max(16),
            max_in_flight: max_in_flight.max(1),
        }
    }

    pub(super) fn enqueue_items(&self, album: &Arc<AlbumChunkMeta>, candidates: Vec<Candidate>) {
        let mut guard = lock_mutex(&self.state);
        guard.in_flight_items = guard.in_flight_items.saturating_add(candidates.len());
        for cand in candidates {
            guard.net_initial_queue.push_back(StreamWorkItem {
                album: Arc::clone(album),
                cand,
            });
        }
        drop(guard);
        self.net_cv.notify_all();
    }

    pub(super) fn pop_net_job(&self, balancer: &AutoBalancer, abort: &RunAbort) -> Option<NetJob> {
        let mut guard = lock_mutex(&self.state);
        loop {
            if abort.should_abort() || guard.aborted {
                return None;
            }
            if guard.active_net_workers < balancer.target_download() {
                let live_ok = guard.live_in_flight < self.live_cap;
                if let Some(pos) = guard
                    .net_high_queue
                    .iter()
                    .position(|job| !job.needs_live_gate() || live_ok)
                    && let Some(job) = guard.net_high_queue.remove(pos)
                {
                    let took_live = job.needs_live_gate();
                    if took_live {
                        guard.live_in_flight += 1;
                    }
                    guard.active_net_workers += 1;
                    return Some(NetJob::High(Box::new(job), took_live));
                }
                if !guard.net_initial_queue.is_empty()
                    && guard.cpu_preview_inflight < self.cpu_preview_cap
                    && let Some(item) = guard.net_initial_queue.pop_front()
                {
                    guard.active_net_workers += 1;
                    return Some(NetJob::Initial(Box::new(item)));
                }
            }
            if guard.closed && guard.in_flight_items == 0 {
                return None;
            }
            guard = wait_condvar_timeout(&self.net_cv, guard, EXTERNAL_STOP_FALLBACK).0;
        }
    }

    pub(super) fn pop_cpu_job(&self, abort: &RunAbort) -> Option<CpuJob> {
        let mut guard = lock_mutex(&self.state);
        loop {
            if abort.should_abort() || guard.aborted {
                return None;
            }
            if let Some(job) = guard.cpu_finalize_queue.pop_front() {
                return Some(CpuJob::Finalize(Box::new(job)));
            }
            if let Some(job) = guard.cpu_preview_queue.pop_front() {
                return Some(CpuJob::Preview(Box::new(job)));
            }
            if guard.closed && guard.in_flight_items == 0 {
                return None;
            }
            guard = wait_condvar_timeout(&self.cpu_cv, guard, EXTERNAL_STOP_FALLBACK).0;
        }
    }

    pub(super) fn push_net_high(&self, job: NetHighJob) {
        lock_mutex(&self.state).net_high_queue.push_back(job);
        self.net_cv.notify_one();
    }

    pub(super) fn push_cpu_preview(&self, job: CpuPreviewJob) {
        let mut guard = lock_mutex(&self.state);
        guard.cpu_preview_inflight = guard.cpu_preview_inflight.saturating_add(1);
        guard.cpu_preview_queue.push_back(job);
        drop(guard);
        self.cpu_cv.notify_one();
    }

    pub(super) fn push_cpu_finalize(&self, job: CpuFinalizeJob) {
        lock_mutex(&self.state).cpu_finalize_queue.push_back(job);
        self.cpu_cv.notify_one();
    }

    pub(super) fn finish_net_job(&self, took_live: bool) {
        let mut guard = lock_mutex(&self.state);
        guard.active_net_workers = guard.active_net_workers.saturating_sub(1);
        if took_live {
            guard.live_in_flight = guard.live_in_flight.saturating_sub(1);
        }
        drop(guard);
        self.net_cv.notify_one();
    }

    pub(super) fn finish_cpu_preview(&self) {
        let mut guard = lock_mutex(&self.state);
        guard.cpu_preview_inflight = guard.cpu_preview_inflight.saturating_sub(1);
        drop(guard);
        self.net_cv.notify_one();
    }

    pub(super) fn mark_item_completed(&self, ctx: &SyncRunContext) {
        let (wake_workers, wake_feed, hit_zero) = {
            let mut guard = lock_mutex(&self.state);
            guard.in_flight_items = guard.in_flight_items.saturating_sub(1);
            let zero = guard.in_flight_items == 0;
            (
                guard.closed && zero,
                guard.in_flight_items < self.max_in_flight,
                zero,
            )
        };
        if wake_feed {
            self.feed_cv.notify_all();
        }
        if wake_workers {
            self.net_cv.notify_all();
            self.cpu_cv.notify_all();
        }
        if hit_zero {
            ctx.notify_work_ready();
        }
    }

    pub(super) fn wait_for_feed_room(&self, abort: &RunAbort) -> bool {
        let mut guard = lock_mutex(&self.state);
        while !guard.closed
            && !guard.aborted
            && !abort.should_abort()
            && guard.in_flight_items >= self.max_in_flight
        {
            guard = wait_condvar_timeout(&self.feed_cv, guard, EXTERNAL_STOP_FALLBACK).0;
        }
        !guard.closed && !guard.aborted && !abort.should_abort()
    }

    pub(super) fn in_flight_items(&self) -> usize {
        lock_mutex(&self.state).in_flight_items
    }

    pub(super) fn close_graceful(&self) {
        lock_mutex(&self.state).closed = true;
        self.notify_all();
    }

    pub(super) fn close_on_abort(&self) {
        let mut guard = lock_mutex(&self.state);
        guard.closed = true;
        guard.aborted = true;
        drop(guard);
        self.notify_all();
    }

    pub(super) fn notify_net(&self) {
        let guard = lock_mutex(&self.state);
        drop(guard);
        self.net_cv.notify_all();
    }

    pub(super) fn notify_all(&self) {
        let guard = lock_mutex(&self.state);
        drop(guard);
        self.net_cv.notify_all();
        self.cpu_cv.notify_all();
        self.feed_cv.notify_all();
    }

    pub(super) fn drain_unstarted_items(&self) -> Vec<StreamWorkItem> {
        let mut guard = lock_mutex(&self.state);
        let mut drained = Vec::new();
        drained.extend(guard.net_initial_queue.drain(..));
        drained.extend(guard.net_high_queue.drain(..).map(NetHighJob::into_item));
        drained.extend(guard.cpu_preview_queue.drain(..).map(|j| j.item));
        drained.extend(
            guard
                .cpu_finalize_queue
                .drain(..)
                .map(CpuFinalizeJob::into_item),
        );
        guard.in_flight_items = 0;
        drained
    }
}
