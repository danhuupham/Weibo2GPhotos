//! Two-stage Ctrl+C / SIGINT OS signal registration bridged to [`GracefulShutdown`].

use std::io::{self, Write};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

use w2g_core::shutdown::{GracefulShutdown, SignalStage};

static ACTIVE_SHUTDOWN: Mutex<Option<Arc<GracefulShutdown>>> = Mutex::new(None);
static HANDLER_REGISTERED: AtomicBool = AtomicBool::new(false);

/// RAII guard unregistering a [`GracefulShutdown`] coordinator from the process signal slot on drop.
#[derive(Debug)]
pub struct SignalGuard {
    target: Arc<GracefulShutdown>,
}

impl Drop for SignalGuard {
    fn drop(&mut self) {
        if let Ok(mut guard) = ACTIVE_SHUTDOWN.lock()
            && guard
                .as_ref()
                .is_some_and(|active| Arc::ptr_eq(active, &self.target))
        {
            *guard = None;
        }
    }
}

/// Handle one OS termination signal on `shutdown`, printing a terminal notice and returning the stage.
pub fn dispatch_signal(shutdown: &GracefulShutdown, sig_name: &str) -> SignalStage {
    let stage = shutdown.record_signal(sig_name);
    let mut stderr = io::stderr().lock();
    match stage {
        SignalStage::Graceful => {
            let _ = writeln!(
                stderr,
                "\n[weibo2gphotos] Graceful shutdown requested ({sig_name}). \
                 Completing in-flight batch processing and saving state before stopping... \
                 (Press Ctrl+C again to abort immediately)"
            );
        }
        SignalStage::Force => {
            let _ = writeln!(
                stderr,
                "\n[weibo2gphotos] Forced abort requested ({sig_name}). Exiting immediately..."
            );
        }
    }
    let _ = stderr.flush();
    stage
}

/// Register `shutdown` as the active process-wide SIGINT/Ctrl+C handler until the guard drops.
#[must_use]
pub fn install_signal_handler(shutdown: &Arc<GracefulShutdown>) -> SignalGuard {
    let mut guard = w2g_core::lock_mutex(&ACTIVE_SHUTDOWN);
    *guard = Some(Arc::clone(shutdown));
    drop(guard);
    if HANDLER_REGISTERED
        .compare_exchange(false, true, Ordering::SeqCst, Ordering::SeqCst)
        .is_ok()
    {
        let _ = ctrlc::set_handler(|| {
            let target = w2g_core::lock_mutex(&ACTIVE_SHUTDOWN).clone();
            if let Some(shutdown) = target
                && dispatch_signal(&shutdown, "SIGINT / Ctrl+C") == SignalStage::Force
            {
                #[expect(
                    clippy::exit,
                    reason = "second Ctrl+C immediately terminates the process with SIGINT code 130"
                )]
                std::process::exit(130);
            }
        });
    }
    SignalGuard {
        target: Arc::clone(shutdown),
    }
}

/// Register a Unix SIGINT/Ctrl+C callback that requests graceful application exit.
#[cfg(unix)]
pub fn install_quit_handler(on_quit: impl Fn() + Send + 'static) -> Result<(), String> {
    ctrlc::set_handler(on_quit).map_err(|err| err.to_string())
}
