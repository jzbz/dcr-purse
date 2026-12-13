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

#[test]
fn mix_account_falls_back_inline_when_threads_refused() {
    use std::sync::Arc;

    use dcroxide_chaincfg::simnet_params;
    use dcroxide_chainhash::Hash;
    use dcroxide_gcs::{FilterV2, blockcf2};
    use dcroxide_wire::{
        BlockHeader, MAX_BLOCK_HEADER_PAYLOAD, MsgTx, OutPoint, TxIn, TxOut, TxSerializeType,
    };
    use purse_chain::{BlockNode, SidechainForest};
    use purse_ctx::Ctx;
    use purse_udb::addrmgr::DEFAULT_ACCOUNT_NUM;
    use purse_wallet::GapPolicy;

    if std::env::var_os(CHILD).is_some() {
        assert!(
            std::thread::Builder::new().spawn(|| ()).is_err(),
            "the thread limit is not in effect"
        );
        let params = simnet_params();
        let mut cfg = support::basic_config();
        cfg.mixing_enabled = true;
        let w = Arc::new(support::test_wallet(params.clone(), cfg, None));
        let bg = Ctx::background();
        w.unlock(PRIV_PASS, None).expect("unlock");

        let addr = w
            .new_external_address(&bg, DEFAULT_ACCOUNT_NUM, GapPolicy::Wrap)
            .expect("external addr")
            .address()
            .clone();
        let (_, pk_script) = addr.payment_script();
        let fund_tx = MsgTx {
            ser_type: TxSerializeType::Full,
            version: 1,
            tx_in: vec![TxIn {
                previous_out_point: OutPoint {
                    hash: Hash::from([0x55u8; 32]),
                    index: 0,
                    tree: 0,
                },
                sequence: u32::MAX,
                value_in: 30_000_000,
                block_height: 0,
                block_index: 0,
                signature_script: Vec::new(),
            }],
            tx_out: vec![
                TxOut {
                    value: 10_000_000,
                    version: 0,
                    pk_script: pk_script.clone(),
                },
                TxOut {
                    value: 10_000_000,
                    version: 0,
                    pk_script,
                },
            ],
            lock_time: 1,
            expiry: 0,
        };

        let bits = params.pow_limit_bits;
        let empty_cf = FilterV2::new(blockcf2::B, blockcf2::M, [0u8; 16], &[]).expect("cf");
        let mut h1 = BlockHeader::from_bytes(&[0u8; MAX_BLOCK_HEADER_PAYLOAD])
            .expect("hdr")
            .0;
        h1.version = 1;
        h1.vote_bits = 1;
        h1.prev_block = params.genesis_block.header.block_hash();
        h1.height = 1;
        h1.timestamp = params.genesis_block.header.timestamp.saturating_add(60);
        h1.bits = bits;
        h1.nonce = 1;

        let mut h2 = BlockHeader::from_bytes(&[0u8; MAX_BLOCK_HEADER_PAYLOAD])
            .expect("hdr")
            .0;
        h2.version = 1;
        h2.vote_bits = 1;
        h2.prev_block = h1.block_hash();
        h2.height = 2;
        h2.timestamp = h1.timestamp.saturating_add(60);
        h2.bits = bits;
        h2.nonce = 2;

        let mut forest = SidechainForest::new();
        forest.add_block_node(BlockNode::new(
            h1,
            Some(empty_cf.clone()),
            Some(vec![fund_tx]),
        ));
        forest.add_block_node(BlockNode::new(h2, Some(empty_cf), Some(Vec::new())));
        let best = w.evaluate_best_chain(&mut forest).expect("eval");
        w.chain_switch(&bg, &mut forest, &best)
            .expect("connect funding blocks");

        // Use a pre-canceled Ctx so mix_output returns promptly after inline fallback
        // without touching the network, while exercising the per-output spawn path.
        let (canceled_ctx, cancel) = bg.with_cancel();
        cancel.cancel();
        let res = w.mix_account(&canceled_ctx, DEFAULT_ACCOUNT_NUM, DEFAULT_ACCOUNT_NUM, 0);
        assert!(
            res.is_err(),
            "expected mix_account to return error from inline mix_output under canceled ctx, not panic"
        );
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
            "mix_account_falls_back_inline_when_threads_refused",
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
