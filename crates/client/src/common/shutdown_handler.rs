use std::{
    sync::{Arc, Weak},
    thread,
    time::{Duration, Instant},
};

use ctrlc::CtrlC;
use log::warn;
use parking_lot::{Condvar, Mutex};

use super::ClientTrait;

pub fn run(
    this: Box<dyn ClientTrait>, exit_cond_var: Arc<(Mutex<bool>, Condvar)>,
) -> bool {
    CtrlC::set_handler({
        let e = exit_cond_var.clone();
        move || {
            *e.0.lock() = true;
            e.1.notify_all();
        }
    });

    let mut lock = exit_cond_var.0.lock();
    if !*lock {
        exit_cond_var.1.wait(&mut lock);
    }

    shutdown(this)
}

/// Returns whether the shutdown is considered clean.
pub fn shutdown(this: Box<dyn ClientTrait>) -> bool {
    // Signal metrics reporter threads to stop before dropping components.
    metrics::stop();

    let (ledger_db, maybe_blockgen) =
        this.take_out_components_for_shutdown();
    drop(this);
    if let Some(blockgen) = maybe_blockgen {
        blockgen.stop();
        drop(blockgen);
    }

    // Make sure ledger_db is properly dropped, so rocksdb can be closed
    // cleanly
    check_graceful_shutdown(ledger_db)
}

/// Most Conflux components references block data manager.
/// When block data manager is freed, all background threads must have
/// already stopped.
fn check_graceful_shutdown<T>(blockdata_manager_weak_ptr: Weak<T>) -> bool {
    let sleep_duration = Duration::from_secs(1);
    let warn_timeout = Duration::from_secs(5);
    let max_timeout = Duration::from_secs(1200);
    let instant = Instant::now();
    let mut warned = false;
    while instant.elapsed() < max_timeout {
        if blockdata_manager_weak_ptr.upgrade().is_none() {
            return true;
        }
        if !warned && instant.elapsed() > warn_timeout {
            warned = true;
            warn!("Shutdown is taking longer than expected.");
        }
        thread::sleep(sleep_duration);
    }
    eprintln!("Shutdown timeout reached, exiting uncleanly.");
    false
}
