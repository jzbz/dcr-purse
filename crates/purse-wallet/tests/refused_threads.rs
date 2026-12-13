// Copyright (c) 2026 The dcr-purse developers
// Use of this source code is governed by an ISC license that can be found in
// the LICENSE file.

//! Unlock timeouts in a process the operating system refuses every new
//! thread (ADR-0008 item 4), as purse-snacl's `tests/refused_threads.rs`
//! does it: this binary runs itself again under `prlimit --nproc=1`
//! (util-linux), so the kernel answers each thread it asks for with
//! `EAGAIN`.
//!
//! - A timeout that would be armed: the wallet is locked again and the
//!   unlock fails, where Go's runtime would end the process.
//! - A timeout that would be ignored and drained (the wallet already
//!   unlocked without one): the unlock succeeds and the timeout is
//!   dropped, so a send on it fails at once rather than being read.
//!
//! Linux only. The limit does not bind root, so as root the test says so
//! and checks nothing.

#![cfg(target_os = "linux")]

mod support;

use std::process::Command;

use purse_wallet::Timeout;
use support::{PRIV_PASS, simnet_wallet};

/// Set in the environment of the run under the limit.
const CHILD: &str = "PURSE_WALLET_REFUSED_THREADS_CHILD";

/// Whether this process runs as root (effective user ID 0), which
/// `RLIMIT_NPROC` does not bind.
fn is_root() -> bool {
    let status = std::fs::read_to_string("/proc/self/status").expect("read /proc/self/status");
    let uid = status
        .lines()
        .find_map(|l| l.strip_prefix("Uid:"))
        .expect("a Uid line");
    uid.split_whitespace().nth(1) == Some("0")
}

#[test]
fn unlock_timeouts_when_every_thread_is_refused() {
    if std::env::var_os(CHILD).is_some() {
        // libtest runs this test on its main thread when it cannot start
        // one.
        assert!(
            std::thread::Builder::new().spawn(|| ()).is_err(),
            "the thread limit is not in effect"
        );
        let w = simnet_wallet();

        let (tx, timeout) = Timeout::channel();
        let err = w.unlock(PRIV_PASS, Some(timeout)).unwrap_err();
        let text = err.render(purse_errors::DAEMON_SEPARATOR);
        assert!(
            text.starts_with("wallet.Unlock: cannot start the unlock timeout task: "),
            "{text}"
        );
        assert!(w.locked(), "locked again after the refusal");
        assert!(tx.send(()).is_err(), "the timeout was dropped");

        w.unlock(PRIV_PASS, None).expect("unlock without a limit");
        let (tx, timeout) = Timeout::channel();
        w.unlock(PRIV_PASS, Some(timeout))
            .expect("an ignored timeout");
        assert!(w.unlocked());
        assert!(tx.send(()).is_err(), "the ignored timeout was dropped");
        return;
    }
    if is_root() {
        eprintln!("running as root, which the thread limit does not bind: nothing checked");
        return;
    }
    let exe = std::env::current_exe().expect("current_exe");
    let out = Command::new("prlimit")
        .arg("--nproc=1")
        .arg("--")
        .arg(exe)
        .args([
            "--exact",
            "unlock_timeouts_when_every_thread_is_refused",
            "--test-threads=1",
        ])
        .env(CHILD, "1")
        .output()
        .expect("run prlimit (util-linux)");
    let stdout = String::from_utf8_lossy(&out.stdout);
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(
        out.status.success() && stdout.contains("1 passed"),
        "under the thread limit: {}\n{stdout}\n{stderr}",
        out.status
    );
}

#[test]
fn confirmation_notifications_fall_back_inline_when_threads_refused() {
    use dcroxide_chainhash::Hash;
    use purse_ctx::Ctx;
    use purse_wallet::MainTipChangedNotification;

    if std::env::var_os(CHILD).is_some() {
        assert!(
            std::thread::Builder::new().spawn(|| ()).is_err(),
            "the thread limit is not in effect"
        );
        let w = simnet_wallet();
        let ctx = Ctx::background();
        let c1 = w.ntfn_server().confirmation_notifications(ctx.clone());
        let c2 = w.ntfn_server().confirmation_notifications(ctx);

        let h1 = Hash([0x11; 32]);
        let h2 = Hash([0x22; 32]);
        c1.watch(&[h1], 2);
        c2.watch(&[h2], 2);
        // Drain immediate watch batches.
        assert!(c1.try_recv().unwrap().is_some());
        assert!(c2.try_recv().unwrap().is_some());

        // Must fall back to inline sequential evaluation without panicking.
        w.ntfn_server()
            .notify_main_chain_tip_changed(MainTipChangedNotification {
                attached_blocks: Vec::new(),
                detached_blocks: Vec::new(),
                new_height: 1,
            });

        assert!(c1.try_recv().unwrap().is_some());
        assert!(c2.try_recv().unwrap().is_some());
        return;
    }
    if is_root() {
        eprintln!("running as root, which the thread limit does not bind: nothing checked");
        return;
    }
    let exe = std::env::current_exe().expect("current_exe");
    let out = Command::new("prlimit")
        .arg("--nproc=1")
        .arg("--")
        .arg(exe)
        .args([
            "--exact",
            "confirmation_notifications_fall_back_inline_when_threads_refused",
            "--test-threads=1",
        ])
        .env(CHILD, "1")
        .output()
        .expect("run prlimit (util-linux)");
    let stdout = String::from_utf8_lossy(&out.stdout);
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(
        out.status.success() && stdout.contains("1 passed"),
        "under the thread limit: {}\n{stdout}\n{stderr}",
        out.status
    );
}
