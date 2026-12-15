//! Bounded worker-pool helper for Google Photos caption and favorite metadata calls.

use std::ops::ControlFlow;
use std::sync::Mutex;

use w2g_core::lock_mutex;

use crate::error::RpcError;
use crate::pool::run_indexed_pool;

/// Cap concurrent per-account Google Photos metadata RPCs to avoid Spanner 409 lock contention.
pub const MAX_METADATA_WORKERS: usize = 3;

/// Run `action` over `items` with at most `min(MAX_METADATA_WORKERS, workers, items.len())` threads,
/// returning results in item order and aborting unstarted tasks on first error.
pub fn run_parallel<Item, Out, F>(
    items: &[Item],
    workers: usize,
    action: F,
) -> Result<Vec<Out>, RpcError>
where
    Item: Sync,
    Out: Send,
    F: Fn(&Item) -> Result<Out, RpcError> + Sync,
{
    if items.is_empty() {
        return Ok(Vec::new());
    }
    let pool_size = MAX_METADATA_WORKERS.min(workers).min(items.len());
    if pool_size <= 1 {
        return items.iter().map(&action).collect();
    }

    let results: Mutex<Vec<Option<Out>>> = Mutex::new((0..items.len()).map(|_| None).collect());
    let first_error: Mutex<Option<RpcError>> = Mutex::new(None);

    run_indexed_pool(
        items,
        pool_size,
        || false,
        |idx, item| match action(item) {
            Ok(val) => {
                lock_mutex(&results)[idx] = Some(val);
                ControlFlow::Continue(())
            }
            Err(err) => {
                let mut slot = lock_mutex(&first_error);
                if slot.is_none() {
                    *slot = Some(err);
                }
                ControlFlow::Break(())
            }
        },
    );

    let first_err = std::mem::take(&mut *lock_mutex(&first_error));
    if let Some(err) = first_err {
        return Err(err);
    }

    Ok(std::mem::take(&mut *lock_mutex(&results))
        .into_iter()
        .flatten()
        .collect())
}
