// Copyright (c) 2013-2014 The btcsuite developers
// Copyright (c) 2016-2021 The Decred developers
// Copyright (c) 2026 The dcr-purse developers
// Use of this source code is governed by an ISC license that can be found in
// the LICENSE file.

//! Process signal handling and graceful shutdown coordinator (`signal.go`,
//! `signal_unix.go`, Phase 8 OQ2 (a), OQ5 (a)).

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread;

use crossbeam_channel::{Sender, bounded};
use purse_ctx::{Cancel, Ctx};
use purse_logging::SubsystemLogger;

/// Cause of a shutdown request routed through [`ShutdownController`].
#[derive(Debug, Clone)]
enum Trigger {
    /// An OS signal (`"interrupt"`, `"terminated"`, `"hangup"`).
    Signal(&'static str),
    /// An internal shutdown request (JSON-RPC `stop` or `--piperx` EOF).
    Internal,
}

/// Process-wide graceful shutdown coordinator.
///
/// Cancels its root [`Ctx`] on the first OS signal or internal shutdown
/// request, restores terminal echo immediately (OQ5 (a)), and logs subsequent
/// triggers as `"Shutdown signaled.  Already shutting down..."`.
#[derive(Clone)]
pub(crate) struct ShutdownController {
    ctx: Ctx,
    trigger_tx: Sender<Trigger>,
    requested: Arc<AtomicBool>,
}

impl ShutdownController {
    /// Creates a shutdown coordinator and installs OS signal handlers.
    pub(crate) fn install(log: SubsystemLogger) -> Self {
        let (ctx, cancel) = Ctx::background().with_cancel();
        let (trigger_tx, trigger_rx) = bounded::<Trigger>(8);
        let requested = Arc::new(AtomicBool::new(false));

        let requested_loop = Arc::clone(&requested);
        let _ = thread::Builder::new()
            .name("shutdown-listener".to_string())
            .spawn(move || {
                run_shutdown_loop(trigger_rx, cancel, requested_loop, &log);
            });

        install_os_signals(trigger_tx.clone());

        Self {
            ctx,
            trigger_tx,
            requested,
        }
    }

    /// Returns the root daemon context canceled on shutdown.
    pub(crate) fn ctx(&self) -> Ctx {
        self.ctx.clone()
    }

    /// Requests graceful shutdown from an internal subsystem (JSON-RPC `stop`
    /// or `--piperx` EOF).
    pub(crate) fn request_shutdown(&self) {
        let _ = self.trigger_tx.try_send(Trigger::Internal);
    }

    /// Returns `true` once shutdown has been triggered.
    pub(crate) fn is_requested(&self) -> bool {
        self.requested.load(Ordering::SeqCst)
    }

    /// Releases any held Windows console close/logoff/shutdown event after
    /// teardown completes. No-op on Unix.
    pub(crate) fn notify_teardown_complete() {
        #[cfg(windows)]
        dcroxide_winsvc::shutdown_complete();
    }
}

fn run_shutdown_loop(
    rx: crossbeam_channel::Receiver<Trigger>,
    cancel: Cancel,
    requested: Arc<AtomicBool>,
    log: &SubsystemLogger,
) {
    let Ok(first) = rx.recv() else {
        return;
    };
    requested.store(true, Ordering::SeqCst);
    // Always restore terminal echo before printing shutdown logs or exiting
    // (OQ5 (a)), even if a prompt thread is still blocked on stdin.
    purse_prompt::restore_terminal_echo();

    match first {
        Trigger::Signal(name) => log.info(&format!("Received signal ({name}).  Shutting down...")),
        Trigger::Internal => log.info("Shutdown requested.  Shutting down..."),
    }
    cancel.cancel();

    while rx.recv().is_ok() {
        log.info("Shutdown signaled.  Already shutting down...");
    }
}

#[cfg(unix)]
fn install_os_signals(trigger_tx: Sender<Trigger>) {
    use signal_hook::consts::signal::{SIGHUP, SIGINT, SIGTERM};
    use signal_hook::iterator::Signals;

    if let Ok(mut signals) = Signals::new([SIGINT, SIGTERM, SIGHUP]) {
        let _ = thread::Builder::new()
            .name("unix-signals".to_string())
            .spawn(move || {
                for sig in signals.forever() {
                    let name = match sig {
                        SIGINT => "interrupt",
                        SIGTERM => "terminated",
                        SIGHUP => "hangup",
                        _ => "signal",
                    };
                    let _ = trigger_tx.try_send(Trigger::Signal(name));
                }
            });
    }
}

#[cfg(windows)]
fn install_os_signals(trigger_tx: Sender<Trigger>) {
    let tx_ctrlc = trigger_tx.clone();
    let _ = ctrlc::set_handler(move || {
        let _ = tx_ctrlc.try_send(Trigger::Signal("interrupt"));
    });

    // Install dcroxide-winsvc console control handler AFTER ctrlc so
    // CTRL_CLOSE / CTRL_LOGOFF / CTRL_SHUTDOWN hold the process until
    // ShutdownController::notify_teardown_complete() runs.
    let tx_term = trigger_tx;
    let _ = dcroxide_winsvc::install_console_handler(Box::new(move || {
        let _ = tx_term.try_send(Trigger::Signal("terminated"));
    }));
}

#[cfg(not(any(unix, windows)))]
fn install_os_signals(_trigger_tx: Sender<Trigger>) {}
