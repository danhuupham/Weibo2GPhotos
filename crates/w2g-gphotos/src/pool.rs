//! Bounded scoped-thread worker pool shared by upload and metadata passes.

use std::ops::ControlFlow;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

/// Run `process(idx, item)` over `items` using at most `workers.max(1).min(items.len())` threads.
///
/// Stops claiming further items when `should_stop()` returns `true` or any worker returns
/// `ControlFlow::Break(())`. Runs inline on the caller thread when `pool_size == 1`.
pub(crate) fn run_indexed_pool<Item: Sync>(
    items: &[Item],
    workers: usize,
    should_stop: impl Fn() -> bool + Sync,
    process: impl Fn(usize, &Item) -> ControlFlow<()> + Sync,
) {
    if items.is_empty() {
        return;
    }
    let pool_size = workers.max(1).min(items.len());
    if pool_size == 1 {
        for (idx, item) in items.iter().enumerate() {
            if should_stop() || process(idx, item).is_break() {
                break;
            }
        }
        return;
    }

    let next_idx = AtomicUsize::new(0);
    let halted = AtomicBool::new(false);
    std::thread::scope(|scope| {
        for _ in 0..pool_size {
            scope.spawn(|| {
                while !halted.load(Ordering::SeqCst) && !should_stop() {
                    let idx = next_idx.fetch_add(1, Ordering::SeqCst);
                    if idx >= items.len() {
                        break;
                    }
                    if process(idx, &items[idx]).is_break() {
                        halted.store(true, Ordering::SeqCst);
                        break;
                    }
                }
            });
        }
    });
}
