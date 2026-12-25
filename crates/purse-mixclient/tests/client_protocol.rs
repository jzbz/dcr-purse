// Copyright (c) 2026 The dcr-purse developers
// Copyright (c) 2024-2026 The Decred developers
// Use of this source code is governed by an ISC license that can be found in
// the LICENSE file.

//! Protocol engine tests porting `dcrd/mixing@v0.7.5/mixclient/client_test.go`
//! (`TestHonest`, `TestCTDisruption`, `TestCTLength`, `TestSRDisruption`,
//! `TestDCDisruption`) plus Phase 11 P2 tests for CM bad-signature blame,
//! ADR-0010 non-solving FP wait, alternate session formation, PR expiry, and
//! clean shutdown.

#![allow(
    clippy::arithmetic_side_effects,
    clippy::indexing_slicing,
    reason = "test harness: small fixed counts and deterministic slice indexing"
)]

use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::thread;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use crossbeam_channel::{Receiver, Sender, unbounded};
use dcroxide_chaincfg::{Params, testnet3_params};
use dcroxide_chainhash::Hash;
use dcroxide_dcrec::secp256k1::PrivateKey;
use dcroxide_mixing::{
    MixBlockChain, PR_FLAG_CAN_SOLVE_ROOTS, PoolMessage, SCRIPT_CLASS_P2PKH_V0, sign_message,
};
use dcroxide_txscript::SIG_HASH_ALL;
use dcroxide_txscript::sign::{SignatureType, signature_script};
use dcroxide_txscript::stdaddr;
use dcroxide_wire::{MsgMixPairReq, MsgTx, OutPoint, TxOut, TxSerializeType};
use purse_ctx::Ctx;
use purse_mixclient::coinjoin::p2pkh_script;
use purse_mixclient::{
    Client, ClientError, CoinJoin, MSIZE, MixPool, MixWallet, PAIRING_VERSION_TESTNET,
    TestHookContext, TestHookFn, TestHooks, generate_secp256k1_from_reader,
    validate_merged_coinjoin,
};

const TEST_STARTING_HEIGHT: u32 = 100;
const INPUT_VALUE: i64 = 1 << 22;
const MIX_VALUE: i64 = 1 << 20;

fn now_unix_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs()
}

struct OsRng;
impl std::io::Read for OsRng {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        getrandom::fill(buf).map_err(|e| std::io::Error::other(e.to_string()))?;
        Ok(buf.len())
    }
}

#[derive(Clone)]
struct TestBlockchain {
    params: Params,
    published_txs: Arc<Mutex<HashMap<Hash, MsgTx>>>,
}

impl TestBlockchain {
    fn new() -> Self {
        Self {
            params: testnet3_params(),
            published_txs: Arc::new(Mutex::new(HashMap::new())),
        }
    }

    fn published(&self) -> HashMap<Hash, MsgTx> {
        self.published_txs
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }
}

impl MixBlockChain for TestBlockchain {
    fn current_tip(&self) -> (Hash, i64) {
        (Hash([100; 32]), i64::from(TEST_STARTING_HEIGHT))
    }

    fn chain_params(&self) -> &Params {
        &self.params
    }
}

struct TestWallet {
    bc: TestBlockchain,
    mixpool: MixPool<TestBlockchain>,
    keys: Mutex<HashMap<[u8; 20], PrivateKey>>,
}

impl TestWallet {
    fn new(bc: TestBlockchain) -> Arc<Self> {
        let mixpool = MixPool::new(bc.clone());
        Arc::new(Self {
            bc,
            mixpool,
            keys: Mutex::new(HashMap::new()),
        })
    }

    fn gen_func(self: &Arc<Self>) -> purse_mixclient::GenFunc {
        let w = Arc::clone(self);
        Box::new(move |mcount: u32| {
            let mut out = Vec::with_capacity(mcount as usize);
            let mut rng = OsRng;
            for _ in 0..mcount {
                let (pub_k, priv_k) =
                    generate_secp256k1_from_reader(&mut rng).map_err(|e| e.to_string())?;
                let h160 = stdaddr::hash160(&pub_k.serialize_compressed());
                w.keys
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner)
                    .insert(h160, priv_k);
                out.push(h160);
            }
            Ok(out)
        })
    }

    fn output_script(&self) -> Vec<u8> {
        let mut rng = OsRng;
        let (pub_k, priv_k) = generate_secp256k1_from_reader(&mut rng).expect("gen key");
        let h160 = stdaddr::hash160(&pub_k.serialize_compressed());
        self.keys
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .insert(h160, priv_k);
        p2pkh_script(&h160)
    }

    fn priv_for_pk_script(&self, pk_script: &[u8]) -> PrivateKey {
        let mut h160 = [0u8; 20];
        h160.copy_from_slice(&pk_script[3..23]);
        self.keys
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .get(&h160)
            .expect("key for pk_script")
            .clone()
    }
}

impl MixWallet for TestWallet {
    type Chain = TestBlockchain;

    fn best_block(&self) -> (u32, Hash) {
        (TEST_STARTING_HEIGHT, Hash([100; 32]))
    }

    fn mixpool(&self) -> &MixPool<Self::Chain> {
        &self.mixpool
    }

    fn submit_mix_message(&self, _ctx: &Ctx, msg: &PoolMessage) -> Result<(), String> {
        self.mixpool
            .accept_message(msg, 0)
            .map(|_| ())
            .map_err(|e| e.to_string())
    }

    fn sign_input(&self, tx: &mut MsgTx, index: usize, prev_script: &[u8]) -> Result<(), String> {
        let priv_key = self.priv_for_pk_script(prev_script);
        let sig_script = signature_script(
            tx,
            index,
            prev_script,
            SIG_HASH_ALL,
            &*priv_key.serialize(),
            SignatureType::EcdsaSecp256k1,
            true,
        )
        .map_err(|e| e.to_string())?;
        tx.tx_in[index].signature_script = sig_script;
        Ok(())
    }

    fn publish_transaction(&self, _ctx: &Ctx, tx: &MsgTx) -> Result<(), String> {
        self.bc
            .published_txs
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .insert(tx.tx_hash(), tx.clone());
        Ok(())
    }
}

struct TestClientHarness {
    client: Arc<Client<TestWallet>>,
    waiting_rx: Receiver<()>,
    tick_tx: Sender<u64>,
}

impl TestClientHarness {
    fn new(wallet: Arc<TestWallet>, mut hooks: TestHooks) -> Self {
        let (waiting_tx, waiting_rx) = unbounded();
        let (tick_tx, tick_rx) = unbounded();
        hooks.test_waiting = Some(waiting_tx);
        hooks.test_tick = Some(tick_rx);
        hooks.zero_jitter = true;
        if hooks.stage_timeout_override.is_none() {
            hooks.stage_timeout_override = Some(Duration::from_secs(2));
        }
        let client = Client::new(wallet);
        client.set_test_hooks(hooks);
        Self {
            client,
            waiting_rx,
            tick_tx,
        }
    }

    fn tick(&self, epoch_unix: u64) -> bool {
        if self
            .waiting_rx
            .recv_timeout(Duration::from_secs(10))
            .is_err()
        {
            return false;
        }
        self.tick_tx.send(epoch_unix).is_ok()
    }
}

fn make_coinjoins(w: &Arc<TestWallet>, mcounts: &[u32], value_mult: i64) -> Vec<CoinJoin> {
    let mut input_tx = MsgTx {
        ser_type: TxSerializeType::Full,
        version: 1,
        tx_in: Vec::new(),
        tx_out: Vec::new(),
        lock_time: 0,
        expiry: 0,
    };
    for _ in mcounts {
        input_tx.tx_out.push(TxOut {
            value: INPUT_VALUE * value_mult,
            version: 0,
            pk_script: w.output_script(),
        });
    }
    let tx_hash = input_tx.tx_hash();
    let mut cjs = Vec::with_capacity(mcounts.len());
    for (i, &mc) in mcounts.iter().enumerate() {
        let mut cj = CoinJoin::new(w.gen_func(), None, MIX_VALUE, TEST_STARTING_HEIGHT + 10, mc);
        let pk_script = &input_tx.tx_out[i].pk_script;
        let priv_key = w.priv_for_pk_script(pk_script);
        cj.add_input(
            OutPoint {
                hash: tx_hash,
                index: i as u32,
                tree: 0,
            },
            input_tx.tx_out[i].value,
            pk_script,
            &priv_key,
        )
        .expect("add_input");
        cjs.push(cj);
    }
    cjs
}

#[test]
fn test_honest() {
    let bc = TestBlockchain::new();
    let w = TestWallet::new(bc.clone());
    let before_run: TestHookFn = Arc::new(|hctx: &mut TestHookContext<'_>| {
        let now = Instant::now();
        hctx.deadlines.recv_ke = now + Duration::from_secs(5);
        hctx.deadlines.recv_ct = now + Duration::from_secs(10);
        hctx.deadlines.recv_sr = now + Duration::from_secs(15);
        hctx.deadlines.recv_dc = now + Duration::from_secs(20);
        hctx.deadlines.recv_dcrs = now + Duration::from_millis(400);
        hctx.deadlines.recv_cm = now + Duration::from_secs(25);
    });
    let h = TestClientHarness::new(
        Arc::clone(&w),
        TestHooks {
            before_run: Some(before_run),
            ..TestHooks::default()
        },
    );

    let cjs = make_coinjoins(&w, &[1, 2, 3, 4], 4);

    let (ctx, cancel) = Ctx::background().with_cancel();
    let client_run = Arc::clone(&h.client);
    let ctx_run = ctx.clone();
    let run_handle = thread::spawn(move || client_run.run(&ctx_run));

    // Tick 1: finish initial waitForEpoch.
    assert!(h.tick(now_unix_secs()));
    // Tick 2: finish warming delay so Dicemix callers can proceed.
    assert!(h.tick(now_unix_secs()));

    // Spawn 4 concurrent Dicemix callers.
    let mut handles = Vec::new();
    for mut cj in cjs {
        let c = Arc::clone(&h.client);
        let dctx = ctx.clone();
        handles.push(thread::spawn(move || {
            let res = c.dicemix(&dctx, &mut cj);
            (res, cj)
        }));
    }

    // Wait briefly for all 4 PRs to land in mixpool, then fire epoch tick 3.
    let deadline = Instant::now() + Duration::from_secs(5);
    while w.mixpool.mix_prs().len() < 4 && Instant::now() < deadline {
        thread::sleep(Duration::from_millis(10));
    }
    assert_eq!(w.mixpool.mix_prs().len(), 4);
    assert!(h.tick(now_unix_secs()));

    let mut finished_cjs = Vec::new();
    for jh in handles {
        let (res, cj) = jh.join().expect("dicemix thread panicked");
        res.expect("honest dicemix must succeed");
        finished_cjs.push(cj);
    }

    cancel.cancel();
    let _ = run_handle.join().expect("run thread");

    let published = bc.published();
    assert_eq!(published.len(), 1, "exactly one coinjoin must be published");
    let (pub_hash, pub_tx) = published.into_iter().next().unwrap();
    assert_eq!(pub_tx.tx_in.len(), 4);
    assert_eq!(pub_tx.tx_out.len(), 10);

    // OQ4 (a) verification: EVERY local CoinJoin must hold the exact same
    // fully signed merged transaction and its own mixed_indices!
    let expected_mcounts = [1usize, 2, 3, 4];
    for (i, cj) in finished_cjs.iter().enumerate() {
        assert_eq!(cj.tx_hash(), pub_hash, "peer {i} tx_hash mismatch");
        assert_eq!(
            cj.mixed_indices().len(),
            expected_mcounts[i],
            "peer {i} mixed_indices count"
        );
        for (in_idx, tx_in) in cj.tx().tx_in.iter().enumerate() {
            assert!(
                !tx_in.signature_script.is_empty(),
                "peer {i} input {in_idx} must be signed (OQ4)"
            );
        }
    }
}

fn run_disruption_test(
    misbehaving_id: Arc<Mutex<Option<[u8; 33]>>>,
    make_hooks: impl Fn() -> TestHooks,
) {
    let bc = TestBlockchain::new();
    let w = TestWallet::new(bc.clone());

    let before_run: TestHookFn = Arc::new(|hctx: &mut TestHookContext<'_>| {
        // Match Go `client_test.go:274`: ensure recv_ke is comfortably ahead
        // of now so both independent clients exchange KEs before timing out,
        // while keeping CT timeout tight (2s) for pool-rejected CT length tests.
        let now = Instant::now();
        hctx.deadlines.recv_ke = now + Duration::from_secs(3);
        hctx.deadlines.recv_ct = now + Duration::from_secs(2);
        hctx.deadlines.recv_sr = now + Duration::from_secs(6);
        hctx.deadlines.recv_dc = now + Duration::from_secs(8);
        hctx.deadlines.recv_dcrs = now + Duration::from_millis(1_500);
        hctx.deadlines.recv_cm = now + Duration::from_secs(10);
    });

    let mut hooks1 = make_hooks();
    hooks1.before_run = Some(Arc::clone(&before_run));
    let mut hooks2 = make_hooks();
    hooks2.before_run = Some(before_run);

    let h1 = TestClientHarness::new(Arc::clone(&w), hooks1);
    let h2 = TestClientHarness::new(Arc::clone(&w), hooks2);

    let mut cjs = make_coinjoins(&w, &[1, 1, 1, 1, 1], 1);
    let cjs_right = cjs.split_off(2);
    let cjs_left = cjs;

    let (ctx, cancel) = Ctx::background().with_cancel();
    let c1_run = Arc::clone(&h1.client);
    let c2_run = Arc::clone(&h2.client);
    let ctx1 = ctx.clone();
    let ctx2 = ctx.clone();
    let r1 = thread::spawn(move || c1_run.run(&ctx1));
    let r2 = thread::spawn(move || c2_run.run(&ctx2));

    let tick_both = |t: u64| {
        assert!(h1.tick(t));
        assert!(h2.tick(t));
    };
    tick_both(now_unix_secs());
    tick_both(now_unix_secs());

    let mut handles = Vec::new();
    for mut cj in cjs_left {
        let c = Arc::clone(&h1.client);
        let dctx = ctx.clone();
        handles.push(thread::spawn(move || (c.dicemix(&dctx, &mut cj), cj)));
    }
    for mut cj in cjs_right {
        let c = Arc::clone(&h2.client);
        let dctx = ctx.clone();
        handles.push(thread::spawn(move || (c.dicemix(&dctx, &mut cj), cj)));
    }

    // Wait for all 5 PRs to enter the shared mixpool.
    let deadline = Instant::now() + Duration::from_secs(5);
    while w.mixpool.mix_prs().len() < 5 && Instant::now() < deadline {
        thread::sleep(Duration::from_millis(10));
    }
    assert_eq!(w.mixpool.mix_prs().len(), 5);

    // Fire the epoch tick 1 second before the next 3-minute wall-clock boundary
    // to regression-test that simulated `test_tick` sessions receive the full
    // epoch budget rather than aborting reruns at the wall-clock boundary.
    let near_epoch_end = (now_unix_secs() / 180) * 180 + 179;
    tick_both(near_epoch_end);

    let mut blamed_ids = Vec::new();
    let mut ok_count = 0usize;
    for jh in handles {
        let (res, _cj) = jh.join().expect("dicemix thread");
        match res {
            Ok(()) => ok_count += 1,
            Err(ClientError::BlamedInTest(id)) => blamed_ids.push(id),
            Err(e) => panic!("unexpected dicemix error: {e:?}"),
        }
    }

    cancel.cancel();
    let _ = r1.join();
    let _ = r2.join();

    assert_eq!(ok_count, 4, "4 honest peers must complete the mix");
    assert_eq!(
        blamed_ids.len(),
        1,
        "exactly 1 misbehaving peer must be blamed"
    );
    let expected = misbehaving_id
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .expect("disruption hook must have fired");
    assert_eq!(blamed_ids[0], expected, "blamed wrong peer identity");

    let published = bc.published();
    assert_eq!(published.len(), 1, "exactly one 4-peer coinjoin published");
    let tx = published.values().next().unwrap();
    assert_eq!(tx.tx_in.len(), 4);
    assert_eq!(tx.tx_out.len(), 4);
}

#[test]
fn test_ct_disruption() {
    let misbehaving_id: Arc<Mutex<Option<[u8; 33]>>> = Arc::new(Mutex::new(None));
    let id_clone = Arc::clone(&misbehaving_id);
    run_disruption_test(misbehaving_id, move || {
        let id_ref = Arc::clone(&id_clone);
        let hook: TestHookFn = Arc::new(move |hctx: &mut TestHookContext<'_>| {
            if hctx.peer_vk != Some(0) {
                return;
            }
            let mut g = id_ref.lock().unwrap_or_else(PoisonError::into_inner);
            if g.is_some() {
                return;
            }
            *g = hctx.peer_id;
            if let Some(ct) = hctx.ct.as_deref_mut() {
                ct.ciphertexts[1][0] ^= 1;
            }
        });
        TestHooks {
            before_ct: Some(hook),
            ..TestHooks::default()
        }
    });
}

#[test]
fn test_ct_length_too_few() {
    let misbehaving_id: Arc<Mutex<Option<[u8; 33]>>> = Arc::new(Mutex::new(None));
    let id_clone = Arc::clone(&misbehaving_id);
    run_disruption_test(misbehaving_id, move || {
        let id_ref = Arc::clone(&id_clone);
        let hook: TestHookFn = Arc::new(move |hctx: &mut TestHookContext<'_>| {
            if hctx.peer_vk != Some(0) {
                return;
            }
            let mut g = id_ref.lock().unwrap_or_else(PoisonError::into_inner);
            if g.is_some() {
                return;
            }
            *g = hctx.peer_id;
            if let Some(ct) = hctx.ct.as_deref_mut() {
                ct.ciphertexts.pop();
            }
        });
        TestHooks {
            before_ct: Some(hook),
            ..TestHooks::default()
        }
    });
}

#[test]
fn test_ct_length_too_many() {
    let misbehaving_id: Arc<Mutex<Option<[u8; 33]>>> = Arc::new(Mutex::new(None));
    let id_clone = Arc::clone(&misbehaving_id);
    run_disruption_test(misbehaving_id, move || {
        let id_ref = Arc::clone(&id_clone);
        let hook: TestHookFn = Arc::new(move |hctx: &mut TestHookContext<'_>| {
            if hctx.peer_vk != Some(0) {
                return;
            }
            let mut g = id_ref.lock().unwrap_or_else(PoisonError::into_inner);
            if g.is_some() {
                return;
            }
            *g = hctx.peer_id;
            if let Some(ct) = hctx.ct.as_deref_mut() {
                let first = ct.ciphertexts[0];
                ct.ciphertexts.push(first);
            }
        });
        TestHooks {
            before_ct: Some(hook),
            ..TestHooks::default()
        }
    });
}

#[test]
fn test_sr_disruption() {
    let misbehaving_id: Arc<Mutex<Option<[u8; 33]>>> = Arc::new(Mutex::new(None));
    let id_clone = Arc::clone(&misbehaving_id);
    run_disruption_test(misbehaving_id, move || {
        let id_ref = Arc::clone(&id_clone);
        let hook: TestHookFn = Arc::new(move |hctx: &mut TestHookContext<'_>| {
            if hctx.peer_vk != Some(0) {
                return;
            }
            let mut g = id_ref.lock().unwrap_or_else(PoisonError::into_inner);
            if g.is_some() {
                return;
            }
            *g = hctx.peer_id;
            if let Some(sr) = hctx.sr.as_deref_mut() {
                sr.dc_mix[0][1][0] ^= 1;
            }
        });
        TestHooks {
            before_sr: Some(hook),
            ..TestHooks::default()
        }
    });
}

#[test]
fn test_dc_disruption() {
    let misbehaving_id: Arc<Mutex<Option<[u8; 33]>>> = Arc::new(Mutex::new(None));
    let id_clone = Arc::clone(&misbehaving_id);
    run_disruption_test(misbehaving_id, move || {
        let id_ref = Arc::clone(&id_clone);
        let hook: TestHookFn = Arc::new(move |hctx: &mut TestHookContext<'_>| {
            if hctx.peer_vk != Some(0) {
                return;
            }
            let mut g = id_ref.lock().unwrap_or_else(PoisonError::into_inner);
            if g.is_some() {
                return;
            }
            *g = hctx.peer_id;
            if let Some(dc) = hctx.dc.as_deref_mut() {
                dc.dc_net[0][1][0] ^= 1;
            }
        });
        TestHooks {
            before_dc: Some(hook),
            ..TestHooks::default()
        }
    });
}

#[test]
fn test_cm_bad_signature_blames_and_recovers() {
    let misbehaving_id: Arc<Mutex<Option<[u8; 33]>>> = Arc::new(Mutex::new(None));
    let id_clone = Arc::clone(&misbehaving_id);
    run_disruption_test(misbehaving_id, move || {
        let id_ref = Arc::clone(&id_clone);
        let hook: TestHookFn = Arc::new(move |hctx: &mut TestHookContext<'_>| {
            if hctx.peer_vk != Some(0) {
                return;
            }
            let mut g = id_ref.lock().unwrap_or_else(PoisonError::into_inner);
            if g.is_some() {
                return;
            }
            *g = hctx.peer_id;
            if let Some(cm) = hctx.cm.as_deref_mut() {
                for tx_in in &mut cm.mix.tx_in {
                    if !tx_in.signature_script.is_empty() {
                        tx_in.signature_script = vec![0x00];
                    }
                }
            }
        });
        TestHooks {
            before_cm: Some(hook),
            ..TestHooks::default()
        }
    });
}

#[test]
fn test_non_solving_peer_waits_for_fp() {
    let bc = TestBlockchain::new();
    let w = TestWallet::new(bc.clone());

    let before_run: TestHookFn = Arc::new(|hctx: &mut TestHookContext<'_>| {
        let now = Instant::now();
        hctx.deadlines.recv_ke = now + Duration::from_secs(5);
        hctx.deadlines.recv_ct = now + Duration::from_secs(10);
        hctx.deadlines.recv_sr = now + Duration::from_secs(15);
        hctx.deadlines.recv_dc = now + Duration::from_secs(20);
        hctx.deadlines.recv_dcrs = now + Duration::from_millis(1_500);
        hctx.deadlines.recv_cm = now + Duration::from_secs(25);
    });

    // Client 1: solver disabled (exercises ADR-0010 Open point 5 FP wait).
    let h_nonsolver = TestClientHarness::new(
        Arc::clone(&w),
        TestHooks {
            before_run: Some(Arc::clone(&before_run)),
            disable_solver: true,
            ..TestHooks::default()
        },
    );
    // Client 2: normal native solver enabled.
    let h_solver = TestClientHarness::new(
        Arc::clone(&w),
        TestHooks {
            before_run: Some(before_run),
            disable_solver: false,
            ..TestHooks::default()
        },
    );

    let mut cjs = make_coinjoins(&w, &[1, 2, 1, 1], 2);
    let cjs_solver = cjs.split_off(2);
    let cjs_nonsolver = cjs;

    let (ctx, cancel) = Ctx::background().with_cancel();
    let r1 = {
        let c = Arc::clone(&h_nonsolver.client);
        let ctx = ctx.clone();
        thread::spawn(move || c.run(&ctx))
    };
    let r2 = {
        let c = Arc::clone(&h_solver.client);
        let ctx = ctx.clone();
        thread::spawn(move || c.run(&ctx))
    };

    assert!(h_nonsolver.tick(now_unix_secs()));
    assert!(h_solver.tick(now_unix_secs()));
    assert!(h_nonsolver.tick(now_unix_secs()));
    assert!(h_solver.tick(now_unix_secs()));

    let mut handles = Vec::new();
    for mut cj in cjs_nonsolver {
        let c = Arc::clone(&h_nonsolver.client);
        let dctx = ctx.clone();
        handles.push(thread::spawn(move || c.dicemix(&dctx, &mut cj)));
    }
    for mut cj in cjs_solver {
        let c = Arc::clone(&h_solver.client);
        let dctx = ctx.clone();
        handles.push(thread::spawn(move || c.dicemix(&dctx, &mut cj)));
    }

    let deadline = Instant::now() + Duration::from_secs(5);
    while w.mixpool.mix_prs().len() < 4 && Instant::now() < deadline {
        thread::sleep(Duration::from_millis(10));
    }
    assert_eq!(w.mixpool.mix_prs().len(), 4);

    // Verify 2 PRs have PRFlagCanSolveRoots unset and 2 have it set.
    let prs = w.mixpool.mix_prs();
    let solver_prs = prs
        .iter()
        .filter(|p| (p.flags & PR_FLAG_CAN_SOLVE_ROOTS) != 0)
        .count();
    assert_eq!(solver_prs, 2);

    assert!(h_nonsolver.tick(now_unix_secs()));
    assert!(h_solver.tick(now_unix_secs()));

    for jh in handles {
        jh.join()
            .expect("dicemix thread")
            .expect("mixed solver + non-solver session must succeed");
    }

    cancel.cancel();
    let _ = r1.join();
    let _ = r2.join();

    let published = bc.published();
    assert_eq!(published.len(), 1);
    let tx = published.values().next().unwrap();
    assert_eq!(tx.tx_out.len(), 5);
    validate_merged_coinjoin(tx, &prs).expect("valid merged coinjoin");
}

#[test]
fn test_alternate_session_drops_unresponsive_peer() {
    let bc = TestBlockchain::new();
    let w = TestWallet::new(bc.clone());

    let fast_first_run = Arc::new(AtomicBool::new(true));
    let flag = Arc::clone(&fast_first_run);
    let before_run: TestHookFn = Arc::new(move |hctx: &mut TestHookContext<'_>| {
        let now = Instant::now();
        if flag.swap(false, Ordering::AcqRel) {
            // Short recv_ke on run 0 so the missing unresponsive peer times out quickly.
            hctx.deadlines.recv_ke = now + Duration::from_millis(150);
        } else {
            hctx.deadlines.recv_ke = now + Duration::from_secs(5);
            hctx.deadlines.recv_ct = now + Duration::from_secs(10);
            hctx.deadlines.recv_sr = now + Duration::from_secs(15);
            hctx.deadlines.recv_dc = now + Duration::from_secs(20);
            hctx.deadlines.recv_dcrs = now + Duration::from_millis(500);
            hctx.deadlines.recv_cm = now + Duration::from_secs(25);
        }
    });

    let h = TestClientHarness::new(
        Arc::clone(&w),
        TestHooks {
            before_run: Some(before_run),
            stage_timeout_override: Some(Duration::from_millis(300)),
            ..TestHooks::default()
        },
    );

    // Inject 1 unresponsive remote PR directly into the mixpool (it will never send a KE).
    let mut rng = OsRng;
    let (rem_id_pub, rem_id_priv) = generate_secp256k1_from_reader(&mut rng).unwrap();
    let rem_utxo_script = w.output_script();
    let rem_utxo_priv = w.priv_for_pk_script(&rem_utxo_script);
    let mut rem_cj = CoinJoin::new(
        Box::new(|_| Ok(vec![[0u8; MSIZE]])),
        None,
        MIX_VALUE,
        TEST_STARTING_HEIGHT + 10,
        1,
    );
    rem_cj
        .add_input(
            OutPoint {
                hash: Hash([0xee; 32]),
                index: 99,
                tree: 0,
            },
            INPUT_VALUE,
            &rem_utxo_script,
            &rem_utxo_priv,
        )
        .unwrap();
    let mut rem_pr = MsgMixPairReq {
        signature: [0u8; 64],
        identity: rem_id_pub.serialize_compressed(),
        expiry: TEST_STARTING_HEIGHT + 10,
        mix_amount: MIX_VALUE,
        script_class: SCRIPT_CLASS_P2PKH_V0.to_string(),
        tx_version: 1,
        lock_time: 0,
        message_count: 1,
        input_value: rem_cj.input_value(),
        utxos: rem_cj.pr_utxos().to_vec(),
        change: None,
        flags: PR_FLAG_CAN_SOLVE_ROOTS,
        pairing_flags: PAIRING_VERSION_TESTNET,
    };
    sign_message(&mut rem_pr, &rem_id_priv).unwrap();
    w.mixpool
        .accept_message(&PoolMessage::PR(rem_pr), 99)
        .expect("accept unresponsive remote PR");

    let cjs = make_coinjoins(&w, &[1, 1, 1, 1], 1);

    let (ctx, cancel) = Ctx::background().with_cancel();
    let r = {
        let c = Arc::clone(&h.client);
        let ctx = ctx.clone();
        thread::spawn(move || c.run(&ctx))
    };

    assert!(h.tick(now_unix_secs()));
    assert!(h.tick(now_unix_secs()));

    let mut handles = Vec::new();
    for mut cj in cjs {
        let c = Arc::clone(&h.client);
        let dctx = ctx.clone();
        handles.push(thread::spawn(move || c.dicemix(&dctx, &mut cj)));
    }

    let deadline = Instant::now() + Duration::from_secs(5);
    while w.mixpool.mix_prs().len() < 5 && Instant::now() < deadline {
        thread::sleep(Duration::from_millis(10));
    }
    assert_eq!(w.mixpool.mix_prs().len(), 5);

    assert!(h.tick(now_unix_secs()));

    for jh in handles {
        jh.join()
            .expect("dicemix thread")
            .expect("alternate session must succeed after dropping unresponsive PR");
    }

    cancel.cancel();
    let _ = r.join();

    let published = bc.published();
    assert_eq!(published.len(), 1);
    let tx = published.values().next().unwrap();
    assert_eq!(tx.tx_in.len(), 4);
    assert_eq!(tx.tx_out.len(), 4);
}

#[test]
fn test_clean_shutdown_returns_err_stopping() {
    let bc = TestBlockchain::new();
    let w = TestWallet::new(bc);
    let h = TestClientHarness::new(Arc::clone(&w), TestHooks::default());

    let mut cjs = make_coinjoins(&w, &[1], 1);
    let mut cj = cjs.pop().unwrap();

    let (run_ctx, run_cancel) = Ctx::background().with_cancel();
    let r = {
        let c = Arc::clone(&h.client);
        let ctx = run_ctx.clone();
        thread::spawn(move || c.run(&ctx))
    };

    assert!(h.tick(now_unix_secs()));
    assert!(h.tick(now_unix_secs()));

    let c_dm = Arc::clone(&h.client);
    let dm_handle = thread::spawn(move || c_dm.dicemix(&Ctx::background(), &mut cj));

    let deadline = Instant::now() + Duration::from_secs(5);
    while w.mixpool.mix_prs().is_empty() && Instant::now() < deadline {
        thread::sleep(Duration::from_millis(10));
    }
    assert_eq!(w.mixpool.mix_prs().len(), 1);

    run_cancel.cancel();
    let run_res = r.join().expect("run thread");
    assert_eq!(run_res, Err(ClientError::Stopping));

    let dm_res = dm_handle.join().expect("dicemix thread");
    assert_eq!(dm_res, Err(ClientError::Stopping));
}

#[test]
fn test_expired_pr_returns_expired_error() {
    let bc = TestBlockchain::new();
    let w = TestWallet::new(bc);
    let h = TestClientHarness::new(Arc::clone(&w), TestHooks::default());

    let mut cjs = make_coinjoins(&w, &[1], 1);
    let mut cj = cjs.pop().unwrap();
    let expiry = cj.pr_expiry();

    let (run_ctx, run_cancel) = Ctx::background().with_cancel();
    let r = {
        let c = Arc::clone(&h.client);
        let ctx = run_ctx.clone();
        thread::spawn(move || c.run(&ctx))
    };

    assert!(h.tick(now_unix_secs()));
    assert!(h.tick(now_unix_secs()));

    let c_dm = Arc::clone(&h.client);
    let dm_handle = thread::spawn(move || c_dm.dicemix(&Ctx::background(), &mut cj));

    let deadline = Instant::now() + Duration::from_secs(5);
    while w.mixpool.mix_prs().is_empty() && Instant::now() < deadline {
        thread::sleep(Duration::from_millis(10));
    }
    assert_eq!(w.mixpool.mix_prs().len(), 1);

    // Advance height to PR expiry and fire epoch tick.
    h.client.expire_messages(expiry);
    assert!(h.tick(now_unix_secs()));

    let dm_res = dm_handle.join().expect("dicemix thread");
    assert!(
        matches!(dm_res, Err(ClientError::ExpiredPR { .. })),
        "expected ExpiredPR, got {dm_res:?}"
    );

    run_cancel.cancel();
    let _ = r.join();
}

#[test]
fn test_excluded_local_pr_fails_promptly_instead_of_hanging() {
    use dcroxide_mixing::{PoolMessage, SCRIPT_CLASS_P2PKH_V0, sign_message, sort_prs_for_session};
    use dcroxide_wire::{MsgMixCiphertexts, MsgMixKeyExchange, MsgMixPairReq, MsgMixSlotReserve};
    use purse_mixclient::{PAIRING_VERSION_TESTNET, generate_secp256k1_from_reader};

    let bc = TestBlockchain::new();
    let w = TestWallet::new(bc);
    let h = TestClientHarness::new(Arc::clone(&w), TestHooks::default());

    let mut cjs = make_coinjoins(&w, &[1], 1);
    let mut cj = cjs.pop().unwrap();
    let local_utxos = cj.pr_utxos().to_vec();
    let local_mix_val = cj.mix_value();
    let local_input_val = cj.input_value();
    let local_expiry = cj.pr_expiry();

    // Synthesize two historical timed-out SR epochs where all 4 peers sent CT
    // (making them active in the epoch) and peers 1..3 sent SR while peer 0
    // (spending `local_utxos`) timed out before sending SR. `check_prev_epoch`
    // records STRIKE_LIMIT (2) strikes on `local_utxos`.
    let base_epoch = (now_unix_secs() / 180) * 180;
    for round in 0..2u64 {
        let epoch = base_epoch - 360 + round * 180;
        let mut prs = Vec::with_capacity(4);
        let mut keys = Vec::with_capacity(4);
        for peer_i in 0..4usize {
            let mut rng = OsRng;
            let (pk, sk) = generate_secp256k1_from_reader(&mut rng).unwrap();
            let id = pk.serialize_compressed();
            let (utxos, input_val) = if peer_i == 0 {
                (local_utxos.clone(), local_input_val)
            } else {
                let mut extra = make_coinjoins(&w, &[1], 1);
                let ecj = extra.pop().unwrap();
                (ecj.pr_utxos().to_vec(), ecj.input_value())
            };
            let mut pr = MsgMixPairReq {
                signature: [0u8; 64],
                identity: id,
                expiry: local_expiry + 10 + round as u32,
                mix_amount: local_mix_val,
                script_class: SCRIPT_CLASS_P2PKH_V0.to_string(),
                tx_version: 1,
                lock_time: 0,
                message_count: 1,
                input_value: input_val,
                utxos,
                change: None,
                flags: 1,
                pairing_flags: PAIRING_VERSION_TESTNET,
            };
            sign_message(&mut pr, &sk).unwrap();
            w.mixpool
                .accept_message(&PoolMessage::PR(pr.clone()), 1)
                .unwrap();
            prs.push(pr);
            keys.push((id, sk));
        }
        let sid = sort_prs_for_session(&mut prs, epoch);
        let seen_prs: Vec<Hash> = prs.iter().map(|p| p.mix_hash().unwrap()).collect();
        let mut seen_kes = Vec::with_capacity(4);
        for (pos, pr) in prs.iter().enumerate() {
            let (_, sk) = keys.iter().find(|(id, _)| *id == pr.identity).unwrap();
            let mut ke = MsgMixKeyExchange {
                signature: [0u8; 64],
                identity: pr.identity,
                session_id: sid,
                epoch,
                run: 0,
                pos: pos as u32,
                ecdh: pr.identity,
                pqpk: [0u8; 1218],
                commitment: [pos as u8 + 1; 32],
                seen_prs: seen_prs.clone(),
            };
            sign_message(&mut ke, sk).unwrap();
            seen_kes.push(ke.mix_hash().unwrap());
            w.mixpool
                .accept_message(&PoolMessage::KE(Box::new(ke)), 1)
                .unwrap();
        }
        // All 4 peers send CT so all 4 enter `active_in_epoch`.
        let mut seen_cts = Vec::with_capacity(4);
        for pr in &prs {
            let (_, sk) = keys.iter().find(|(id, _)| *id == pr.identity).unwrap();
            let mut ct = MsgMixCiphertexts {
                signature: [0u8; 64],
                identity: pr.identity,
                session_id: sid,
                run: 0,
                ciphertexts: vec![[0u8; 1047]; 4],
                seen_key_exchanges: seen_kes.clone(),
            };
            sign_message(&mut ct, sk).unwrap();
            seen_cts.push(ct.mix_hash().unwrap());
            w.mixpool.accept_message(&PoolMessage::CT(ct), 1).unwrap();
        }
        // Peers 1..3 send SR; peer 0 (holding `local_utxos`) times out -> strike!
        for pr in &prs {
            if pr.identity == keys[0].0 {
                continue;
            }
            let (_, sk) = keys.iter().find(|(id, _)| *id == pr.identity).unwrap();
            let mut sr = MsgMixSlotReserve {
                signature: [0u8; 64],
                identity: pr.identity,
                session_id: sid,
                run: 0,
                dc_mix: vec![vec![vec![1u8; 16]; 4]],
                seen_ciphertexts: seen_cts.clone(),
            };
            sign_message(&mut sr, sk).unwrap();
            w.mixpool.accept_message(&PoolMessage::SR(sr), 1).unwrap();
        }
        w.mixpool.check_prev_epoch(epoch).unwrap();
        // Expire/clear the synthetic PRs so the real local PR with `local_utxos`
        // can be accepted without double-spend expiry conflict.
        w.mixpool.expire_messages(local_expiry + 20);
    }

    let (run_ctx, run_cancel) = Ctx::background().with_cancel();
    let r = {
        let c = Arc::clone(&h.client);
        let ctx = run_ctx.clone();
        thread::spawn(move || c.run(&ctx))
    };

    assert!(h.tick(base_epoch));
    assert!(h.tick(base_epoch));

    let (dm_tx, dm_rx) = unbounded();
    let c_dm = Arc::clone(&h.client);
    let dm_handle = thread::spawn(move || {
        let _ = dm_tx.send(c_dm.dicemix(&Ctx::background(), &mut cj));
    });

    let deadline = Instant::now() + Duration::from_secs(5);
    while w.mixpool.mix_prs().is_empty() && Instant::now() < deadline {
        thread::sleep(Duration::from_millis(10));
    }
    let pooled = w.mixpool.mix_prs();
    assert_eq!(pooled.len(), 1);
    assert!(
        w.mixpool.exclude_prs(&pooled).is_empty(),
        "precondition: local PR must be excluded by observer strikes"
    );

    // Next epoch tick: `exclude_prs` drops the strike-flagged local PR and must
    // fail `dicemix` promptly with `ClientError::ExcludedPR` rather than hanging
    // silently until `pr_expiry`.
    assert!(h.tick(base_epoch + 180));

    let dm_res = dm_rx
        .recv_timeout(Duration::from_secs(5))
        .expect("dicemix must fail promptly instead of hanging");
    assert!(
        matches!(dm_res, Err(ClientError::ExcludedPR { .. })),
        "expected ExcludedPR, got {dm_res:?}"
    );

    run_cancel.cancel();
    let _ = dm_handle.join();
    let _ = r.join();
}

#[test]
fn test_remove_unresponsive_checks_all_pairings() {
    use dcroxide_mixing::{PoolMessage, SCRIPT_CLASS_P2PKH_V0, sign_message, sort_prs_for_session};
    use dcroxide_wire::{MsgMixKeyExchange, MsgMixPairReq};
    use purse_mixclient::{PAIRING_VERSION_TESTNET, generate_secp256k1_from_reader};

    let bc = TestBlockchain::new();
    let w = TestWallet::new(bc);
    let h = TestClientHarness::new(Arc::clone(&w), TestHooks::default());

    let epoch = (now_unix_secs() / 180) * 180;

    // Pairing A (small denom): 1 PR, 0 KEs (< MIN_PEERS).
    let mut pr_small = {
        let mut rng = OsRng;
        let (pk, sk) = generate_secp256k1_from_reader(&mut rng).unwrap();
        let mut ecj = make_coinjoins(&w, &[1], 1).pop().unwrap();
        let mut pr = MsgMixPairReq {
            signature: [0u8; 64],
            identity: pk.serialize_compressed(),
            expiry: ecj.pr_expiry() + 10,
            mix_amount: 1 << 18,
            script_class: SCRIPT_CLASS_P2PKH_V0.to_string(),
            tx_version: 1,
            lock_time: 0,
            message_count: 1,
            input_value: ecj.input_value(),
            utxos: ecj.pr_utxos().to_vec(),
            change: None,
            flags: 1,
            pairing_flags: PAIRING_VERSION_TESTNET,
        };
        let _ = &mut ecj;
        sign_message(&mut pr, &sk).unwrap();
        pr
    };
    let pr_small_hash = pr_small.mix_hash().unwrap();
    w.mixpool
        .accept_message(&PoolMessage::PR(pr_small.clone()), 1)
        .unwrap();
    let _ = &mut pr_small;

    // Pairing B (1 << 20): 5 PRs where 4 peers send KE at `epoch` and 1 peer is
    // unresponsive (no KE). Even when Pairing A has < MIN_PEERS KEs, warming's
    // `remove_unresponsive_during_epoch` must still prune Pairing B's dead PR!
    let mut prs_b = Vec::with_capacity(5);
    let mut keys_b = Vec::with_capacity(5);
    for _ in 0..5 {
        let mut rng = OsRng;
        let (pk, sk) = generate_secp256k1_from_reader(&mut rng).unwrap();
        let ecj = make_coinjoins(&w, &[1], 1).pop().unwrap();
        let mut pr = MsgMixPairReq {
            signature: [0u8; 64],
            identity: pk.serialize_compressed(),
            expiry: ecj.pr_expiry() + 10,
            mix_amount: 1 << 20,
            script_class: SCRIPT_CLASS_P2PKH_V0.to_string(),
            tx_version: 1,
            lock_time: 0,
            message_count: 1,
            input_value: ecj.input_value(),
            utxos: ecj.pr_utxos().to_vec(),
            change: None,
            flags: 1,
            pairing_flags: PAIRING_VERSION_TESTNET,
        };
        sign_message(&mut pr, &sk).unwrap();
        w.mixpool
            .accept_message(&PoolMessage::PR(pr.clone()), 1)
            .unwrap();
        prs_b.push(pr);
        keys_b.push((pk.serialize_compressed(), sk));
    }
    let unresponsive_hash = prs_b[4].mix_hash().unwrap();
    let mut responsive = prs_b[..4].to_vec();
    let sid_b = sort_prs_for_session(&mut responsive, epoch);
    let seen_b: Vec<Hash> = responsive.iter().map(|p| p.mix_hash().unwrap()).collect();
    for (pos, pr) in responsive.iter().enumerate() {
        let (_, sk) = keys_b.iter().find(|(id, _)| *id == pr.identity).unwrap();
        let mut ke = MsgMixKeyExchange {
            signature: [0u8; 64],
            identity: pr.identity,
            session_id: sid_b,
            epoch,
            run: 0,
            pos: pos as u32,
            ecdh: pr.identity,
            pqpk: [0u8; 1218],
            commitment: [pos as u8 + 1; 32],
            seen_prs: seen_b.clone(),
        };
        sign_message(&mut ke, sk).unwrap();
        w.mixpool
            .accept_message(&PoolMessage::KE(Box::new(ke)), 1)
            .unwrap();
    }

    let (run_ctx, run_cancel) = Ctx::background().with_cancel();
    let r = {
        let c = Arc::clone(&h.client);
        let ctx = run_ctx.clone();
        thread::spawn(move || c.run(&ctx))
    };

    // Tick 1 (first_epoch) + Tick 2 (warming_delay) invokes
    // `remove_unresponsive_during_epoch(&prev_prs, first_epoch)`.
    assert!(h.tick(epoch));
    assert!(h.tick(epoch));
    // Wait until the loop reaches the next epoch wait so warming cleanup finished.
    assert!(h.waiting_rx.recv_timeout(Duration::from_secs(5)).is_ok());

    assert!(
        !w.mixpool.have_message(&unresponsive_hash),
        "unresponsive PR in pairing B must be removed even when pairing A has < MIN_PEERS KEs"
    );
    assert!(
        w.mixpool.have_message(&pr_small_hash),
        "PR in pairing A (< MIN_PEERS KEs) must remain in mixpool"
    );

    run_cancel.cancel();
    let _ = r.join();
}
