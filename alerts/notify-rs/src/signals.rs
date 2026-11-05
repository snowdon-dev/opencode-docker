//! SIGINT/SIGTERM handling for the long-running consume command.
//!
//! Only `consume` installs handlers: on a signal it must stop reading,
//! release its SSH session and reconnect loop cleanly, which requires the
//! flag set here plus interrupted syscalls. The queue commands (`enqueue`,
//! `close`, `serve`) terminate directly, and a signal during their short
//! lifetime loses at most one message that is still pending in the queue.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, OnceLock};

use signal_hook::flag;

static INTERRUPTED: OnceLock<Arc<AtomicBool>> = OnceLock::new();
static INSTALLED: OnceLock<()> = OnceLock::new();

/// True after SIGINT or SIGTERM has been seen; false before any handler is
/// installed (so a signal then simply kills the process, as the kernel does
/// by default).
pub fn interrupted() -> bool {
    INTERRUPTED.get().is_some_and(|f| f.load(Ordering::SeqCst))
}

/// Idempotent: repeated calls are no-ops.
pub fn install() {
    if INSTALLED.set(()).is_err() {
        return;
    }
    // signal-hook registers without kernel restart semantics, so a blocked
    // SSH read returns Interrupted and the consumer loop can observe the
    // flag on the next iteration.
    let f = INTERRUPTED.get_or_init(|| Arc::new(AtomicBool::new(false)));
    for sig in [signal_hook::consts::SIGINT, signal_hook::consts::SIGTERM] {
        let _ = flag::register(sig, f.clone());
    }
}
