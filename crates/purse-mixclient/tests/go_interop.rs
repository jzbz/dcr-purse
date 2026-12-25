// Copyright (c) 2026 The dcr-purse developers
// Use of this source code is governed by an ISC license that can be found in
// the LICENSE file.

//! Phase 11 Slice P5 cross-language StakeShuffle interop tests running Rust
//! [`purse_mixclient::Client`] peers directly against genuine upstream Go
//! `dcrd/mixing@v0.7.5/mixclient` peers (`tools/oracle/cmd/mixinterop`) over a
//! wire-encoded (`MIX_VERSION`) shared mixpool bridge:
//! - Honest 4-peer CoinJoin (2 Go + 2 Rust; Rust solves FP via `purse-mixsolver`)
//! - Rust CT disruption -> Go + Rust blame and 4-peer recovery
//! - Rust SR disruption -> Go + Rust blame and 4-peer recovery
//! - Rust DC disruption -> Go + Rust blame and 4-peer recovery
//! - Rust CM bad-signature disruption -> Go + Rust blame and 4-peer recovery
//! - Go peer CT disruption -> Rust + Go blame and 4-peer recovery.

#![allow(
    clippy::arithmetic_side_effects,
    clippy::indexing_slicing,
    reason = "test harness: small fixed counts and deterministic slice indexing"
)]

use std::collections::{HashMap, HashSet};
use std::io::{BufRead, BufReader, Write};
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::{Arc, Mutex, PoisonError};
use std::thread;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use crossbeam_channel::{Receiver, Sender, unbounded};
use dcroxide_chaincfg::{Params, testnet3_params};
use dcroxide_chainhash::Hash;
use dcroxide_dcrec::secp256k1::PrivateKey;
use dcroxide_mixing::{MixBlockChain, PoolMessage};
use dcroxide_txscript::SIG_HASH_ALL;
use dcroxide_txscript::sign::{SignatureType, signature_script};
use dcroxide_txscript::stdaddr;
use dcroxide_wire::{MIX_VERSION, Message, MsgTx, OutPoint, TxOut, decode_message_payload};
use purse_ctx::Ctx;
use purse_mixclient::coinjoin::p2pkh_script;
use purse_mixclient::{
    Client, CoinJoin, MixPool, MixWallet, TestHookContext, TestHookFn, TestHooks,
    generate_secp256k1_from_reader, validate_merged_coinjoin,
};
use purse_testutil::serde_json::{self, Value, json};
use purse_testutil::{hex, oracle_bin_or_skip, unhex};

const START_HEIGHT: u32 = 100;
const MIX_VALUE: i64 = 1 << 20;
// Gives Go's slower sntrup blame recomputation comfortable headroom before
// Rust's Run-1 KE deadline on contended CI runners.
const STAGE_TIMEOUT_MS: u64 = 1500;

// Serialize cross-language Go+Rust interop sessions within this test binary
// so 6 concurrent 5-peer Go/Rust sessions do not contend for 2-4 CI vCPUs.
static INTEROP_LOCK: Mutex<()> = Mutex::new(());

/// Seconds between Go's zero time (`0001-01-01 00:00:00 UTC`) and the Unix
/// epoch (`1970-01-01 00:00:00 UTC`). Go's `time.Time.Truncate(d)` and Rust's
/// `go_truncate_unix_secs` both truncate relative to Go's zero time.
const GO_ZERO_TO_UNIX_SECS: u64 = 62_135_596_800;

/// Choose a minute-aligned epoch duration `d` such that Go's
/// `time.Unix(now, 0).UTC().Truncate(d)` (and Rust's matching truncation)
/// satisfies all Go `mixpool` rules:
/// 1. `epoch % 60 == 0` (`mixpool` rejects non-minute-aligned KE epochs),
/// 2. `now - epoch <= 600 s` (well inside `lateKEDuration = 20 m`), and
/// 3. `(epoch + d) - now >= 300 s` (at least 5 minutes before Go's session
///    context deadline `nextEpoch`).
fn safe_epoch_dur_secs(now: u64) -> u64 {
    for d in (600u64..=7200).step_by(60) {
        let age = (now + GO_ZERO_TO_UNIX_SECS) % d;
        if age <= 600 && d - age >= 300 {
            return d;
        }
    }
    // Fallback for any timestamp avoiding every divisor in 10..=120 min:
    // `d = ((now + GO_ZERO_TO_UNIX_SECS) / 60) * 60` gives `age = now % 60 < 60s`.
    ((now + GO_ZERO_TO_UNIX_SECS) / 60).max(10) * 60
}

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

fn encode_pool_msg(msg: &PoolMessage) -> (&'static str, String) {
    let wire_msg = match msg {
        PoolMessage::PR(m) => Message::MixPairReq(m.clone()),
        PoolMessage::KE(m) => Message::MixKeyExchange(m.clone()),
        PoolMessage::CT(m) => Message::MixCiphertexts(m.clone()),
        PoolMessage::SR(m) => Message::MixSlotReserve(m.clone()),
        PoolMessage::FP(m) => Message::MixFactoredPoly(m.clone()),
        PoolMessage::DC(m) => Message::MixDCNet(m.clone()),
        PoolMessage::CM(m) => Message::MixConfirm(m.clone()),
        PoolMessage::RS(m) => Message::MixSecrets(m.clone()),
    };
    let cmd = wire_msg.command();
    let payload = wire_msg
        .encode_payload(MIX_VERSION)
        .expect("encode mix payload");
    (cmd, hex(&payload))
}

fn decode_pool_msg(cmd: &str, hex_str: &str) -> PoolMessage {
    let raw = unhex(hex_str);
    let wire_msg = decode_message_payload(cmd, &raw, MIX_VERSION)
        .unwrap_or_else(|e| panic!("decode {cmd}: {e}"));
    match wire_msg {
        Message::MixPairReq(m) => PoolMessage::PR(m),
        Message::MixKeyExchange(m) => PoolMessage::KE(m),
        Message::MixCiphertexts(m) => PoolMessage::CT(m),
        Message::MixSlotReserve(m) => PoolMessage::SR(m),
        Message::MixFactoredPoly(m) => PoolMessage::FP(m),
        Message::MixDCNet(m) => PoolMessage::DC(m),
        Message::MixConfirm(m) => PoolMessage::CM(m),
        Message::MixSecrets(m) => PoolMessage::RS(m),
        other => panic!("unexpected wire message from Go: {}", other.command()),
    }
}

#[derive(Clone)]
struct InteropChain {
    params: Params,
}

impl MixBlockChain for InteropChain {
    fn current_tip(&self) -> (Hash, i64) {
        let mut h = [0u8; 32];
        h[0] = START_HEIGHT as u8;
        (Hash(h), i64::from(START_HEIGHT))
    }

    fn chain_params(&self) -> &Params {
        &self.params
    }
}

struct GoBridge {
    stdin: Arc<Mutex<ChildStdin>>,
    child: Child,
    waiting_rx: Receiver<()>,
    peer_done_rx: Receiver<(usize, Result<String, String>)>,
    published_txs: Arc<Mutex<HashMap<Hash, MsgTx>>>,
    go_input_scripts: HashMap<(Hash, u32), Vec<u8>>,
    reader_handle: Option<thread::JoinHandle<()>>,
}

impl GoBridge {
    fn send_json(stdin: &Mutex<ChildStdin>, v: &Value) {
        let mut w = stdin.lock().unwrap_or_else(PoisonError::into_inner);
        let line = serde_json::to_string(v).expect("serialize json");
        let _ = writeln!(w, "{line}");
        let _ = w.flush();
    }

    #[allow(clippy::too_many_arguments)]
    fn spawn_with_config(
        bin: &std::path::Path,
        rust_pool: MixPool<InteropChain>,
        go_mcounts: &[u32],
        mix_value: i64,
        with_change: bool,
        corrupt_go_ct: bool,
        epoch_dur_secs: u64,
        published_txs: Arc<Mutex<HashMap<Hash, MsgTx>>>,
    ) -> Self {
        let mut child = Command::new(bin)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::inherit())
            .spawn()
            .expect("spawn mixinterop Go binary");
        let stdin = Arc::new(Mutex::new(child.stdin.take().expect("stdin")));
        let stdout = child.stdout.take().expect("stdout");

        Self::send_json(
            &stdin,
            &json!({
                "type": "start",
                "start_height": START_HEIGHT,
                "mix_value": mix_value,
                "mcounts": go_mcounts,
                "with_change": with_change,
                "corrupt_go_ct": corrupt_go_ct,
                "stage_timeout_ms": STAGE_TIMEOUT_MS,
                "epoch_dur_secs": epoch_dur_secs,
            }),
        );

        let mut reader = BufReader::new(stdout);
        let mut ready_line = String::new();
        reader.read_line(&mut ready_line).expect("read ready");
        let ready: Value = serde_json::from_str(&ready_line).expect("parse ready json");
        assert_eq!(
            ready["type"].as_str(),
            Some("ready"),
            "expected ready: {ready}"
        );

        let mut go_input_scripts = HashMap::new();
        if let Some(map) = ready["scripts"].as_object() {
            for (op_str, script_hex) in map {
                let (h_str, idx_str) = op_str.split_once(':').expect("op format");
                let h: Hash = h_str.parse().expect("hash");
                let idx: u32 = idx_str.parse().expect("index");
                go_input_scripts.insert((h, idx), unhex(script_hex.as_str().unwrap()));
            }
        }

        let (waiting_tx, waiting_rx) = unbounded();
        let (peer_done_tx, peer_done_rx) = unbounded();
        let pub_txs = Arc::clone(&published_txs);

        let reader_handle = thread::spawn(move || {
            let mut line = String::new();
            loop {
                line.clear();
                match reader.read_line(&mut line) {
                    Ok(0) | Err(_) => break,
                    Ok(_) => {}
                }
                let Ok(v) = serde_json::from_str::<Value>(&line) else {
                    continue;
                };
                match v["type"].as_str() {
                    Some("waiting") => {
                        let _ = waiting_tx.send(());
                    }
                    Some("mix_msg") => {
                        let cmd = v["cmd"].as_str().unwrap_or("");
                        let hex_str = v["hex"].as_str().unwrap_or("");
                        let pm = decode_pool_msg(cmd, hex_str);
                        let _ = rust_pool.accept_message(&pm, 1);
                    }
                    Some("publish_tx") => {
                        let tx_hex = v["tx_hex"].as_str().unwrap_or("");
                        let (tx, _) = MsgTx::from_bytes(&unhex(tx_hex)).expect("decode Go tx");
                        pub_txs
                            .lock()
                            .unwrap_or_else(PoisonError::into_inner)
                            .insert(tx.tx_hash(), tx);
                    }
                    Some("peer_done") => {
                        let peer = v["peer"].as_u64().unwrap_or(0) as usize;
                        let err = v["err"].as_str().unwrap_or("");
                        let res = if err.is_empty() {
                            Ok(v["tx_hash"].as_str().unwrap_or("").to_string())
                        } else {
                            Err(err.to_string())
                        };
                        let _ = peer_done_tx.send((peer, res));
                    }
                    _ => {}
                }
            }
        });

        Self {
            stdin,
            child,
            waiting_rx,
            peer_done_rx,
            published_txs,
            go_input_scripts,
            reader_handle: Some(reader_handle),
        }
    }

    fn start_peers(&self) {
        Self::send_json(&self.stdin, &json!({ "type": "start_peers" }));
    }

    fn wait_and_tick(&self, epoch_secs: u64) {
        self.waiting_rx
            .recv_timeout(Duration::from_secs(10))
            .expect("Go waiting timeout");
        Self::send_json(
            &self.stdin,
            &json!({
                "type": "tick",
                "epoch_secs": epoch_secs,
            }),
        );
    }

    fn stop(mut self) {
        Self::send_json(&self.stdin, &json!({ "type": "stop" }));
        let _ = self.child.wait();
        if let Some(h) = self.reader_handle.take() {
            let _ = h.join();
        }
    }
}

struct RustInteropWallet {
    mixpool: MixPool<InteropChain>,
    go_stdin: Arc<Mutex<ChildStdin>>,
    keys_by_script: Mutex<HashMap<Vec<u8>, PrivateKey>>,
    published_txs: Arc<Mutex<HashMap<Hash, MsgTx>>>,
}

impl RustInteropWallet {
    fn new(
        mixpool: MixPool<InteropChain>,
        go_stdin: Arc<Mutex<ChildStdin>>,
        published_txs: Arc<Mutex<HashMap<Hash, MsgTx>>>,
    ) -> Arc<Self> {
        Arc::new(Self {
            mixpool,
            go_stdin,
            keys_by_script: Mutex::new(HashMap::new()),
            published_txs,
        })
    }

    fn new_output_script(&self) -> (Vec<u8>, PrivateKey) {
        let mut rng = OsRng;
        let (_, priv_key) = generate_secp256k1_from_reader(&mut rng).expect("gen key");
        let h160 = stdaddr::hash160(&priv_key.public_key().serialize_compressed());
        let script = p2pkh_script(&h160);
        self.keys_by_script
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .insert(script.clone(), priv_key.clone());
        (script, priv_key)
    }

    fn gen_func(&self) -> purse_mixclient::GenFunc {
        Box::new(|mcount: u32| {
            let mut rng = OsRng;
            let mut out = Vec::with_capacity(mcount as usize);
            for _ in 0..mcount {
                let (_, priv_key) =
                    generate_secp256k1_from_reader(&mut rng).map_err(|e| e.to_string())?;
                out.push(stdaddr::hash160(
                    &priv_key.public_key().serialize_compressed(),
                ));
            }
            Ok(out)
        })
    }
}

impl MixWallet for RustInteropWallet {
    type Chain = InteropChain;

    fn best_block(&self) -> (u32, Hash) {
        let mut h = [0u8; 32];
        h[0] = START_HEIGHT as u8;
        (START_HEIGHT, Hash(h))
    }

    fn mixpool(&self) -> &MixPool<Self::Chain> {
        &self.mixpool
    }

    fn submit_mix_message(&self, _ctx: &Ctx, msg: &PoolMessage) -> Result<(), String> {
        self.mixpool
            .accept_message(msg, 0)
            .map_err(|e| e.to_string())?;
        let (cmd, hex_str) = encode_pool_msg(msg);
        GoBridge::send_json(
            &self.go_stdin,
            &json!({
                "type": "mix_msg",
                "cmd": cmd,
                "hex": hex_str,
            }),
        );
        Ok(())
    }

    fn sign_input(&self, tx: &mut MsgTx, index: usize, prev_script: &[u8]) -> Result<(), String> {
        let priv_key = self
            .keys_by_script
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .get(prev_script)
            .cloned()
            .ok_or_else(|| "missing Rust key for prev_script".to_string())?;
        let sig_script = signature_script(
            tx,
            index,
            prev_script,
            SIG_HASH_ALL,
            &*priv_key.serialize(),
            SignatureType::EcdsaSecp256k1,
            true,
        )
        .map_err(|e| format!("sign_input: {e}"))?;
        tx.tx_in[index].signature_script = sig_script;
        Ok(())
    }

    fn publish_transaction(&self, _ctx: &Ctx, tx: &MsgTx) -> Result<(), String> {
        self.published_txs
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .insert(tx.tx_hash(), tx.clone());
        Ok(())
    }
}

struct InteropOutcome {
    tx: MsgTx,
    go_tx_hashes: Vec<String>,
    rust_tx_hashes: Vec<String>,
}

struct RustPeerSpec {
    mcount: u32,
    input_count: usize,
    with_change: bool,
}

fn run_go_rust_interop(
    go_mcounts: &[u32],
    rust_mcounts: &[u32],
    corrupt_go_ct: bool,
    expected_go_ok: usize,
    expected_rust_ok: usize,
    extra_hooks: impl FnOnce(Sender<()>, Receiver<u64>) -> TestHooks,
) -> Option<InteropOutcome> {
    let rust_specs: Vec<RustPeerSpec> = rust_mcounts
        .iter()
        .map(|&mcount| RustPeerSpec {
            mcount,
            input_count: 1,
            with_change: false,
        })
        .collect();
    run_go_rust_interop_full(
        go_mcounts,
        &rust_specs,
        MIX_VALUE,
        false,
        corrupt_go_ct,
        expected_go_ok,
        expected_rust_ok,
        extra_hooks,
    )
}

#[allow(clippy::too_many_arguments)]
fn run_go_rust_interop_full(
    go_mcounts: &[u32],
    rust_specs: &[RustPeerSpec],
    mix_value: i64,
    go_with_change: bool,
    corrupt_go_ct: bool,
    expected_go_ok: usize,
    expected_rust_ok: usize,
    extra_hooks: impl FnOnce(Sender<()>, Receiver<u64>) -> TestHooks,
) -> Option<InteropOutcome> {
    let _serial = INTEROP_LOCK.lock().unwrap_or_else(PoisonError::into_inner);
    let bin = oracle_bin_or_skip("mixinterop")?;

    let chain = InteropChain {
        params: testnet3_params(),
    };
    let rust_pool = MixPool::new(chain);
    let published_txs = Arc::new(Mutex::new(HashMap::new()));

    let epoch_dur_secs = safe_epoch_dur_secs(now_unix_secs());
    let bridge = GoBridge::spawn_with_config(
        &bin,
        rust_pool.clone(),
        go_mcounts,
        mix_value,
        go_with_change,
        corrupt_go_ct,
        epoch_dur_secs,
        Arc::clone(&published_txs),
    );
    let rust_wallet = RustInteropWallet::new(
        rust_pool.clone(),
        Arc::clone(&bridge.stdin),
        Arc::clone(&published_txs),
    );

    let (rust_wait_tx, rust_wait_rx) = unbounded();
    let (rust_tick_tx, rust_tick_rx) = unbounded();
    let mut hooks = extra_hooks(rust_wait_tx, rust_tick_rx);
    hooks.epoch_override = Some(Duration::from_secs(epoch_dur_secs));

    let rust_client = Client::new(Arc::clone(&rust_wallet));
    rust_client.set_test_hooks(hooks);

    // Build Rust CoinJoins and track their input scripts for merged verification.
    let mut input_tx = MsgTx {
        version: 1,
        ..MsgTx::default()
    };
    let mut rust_peer_inputs: Vec<Vec<(usize, PrivateKey)>> = Vec::with_capacity(rust_specs.len());
    let mut rust_peer_changes: Vec<Option<TxOut>> = Vec::with_capacity(rust_specs.len());
    for (p_idx, spec) in rust_specs.iter().enumerate() {
        let change = if spec.with_change {
            let (ch_script, _) = rust_wallet.new_output_script();
            Some(TxOut {
                value: 250_053_139 + (p_idx as i64) * 10_000,
                version: 0,
                pk_script: ch_script,
            })
        } else {
            None
        };
        let change_val = change.as_ref().map_or(0, |c| c.value);
        let total_needed = mix_value * i64::from(spec.mcount) + change_val + 100_000;
        let n_in = spec.input_count.max(1);
        let base_val = total_needed / (n_in as i64);
        let rem_val = total_needed - base_val * (n_in as i64);
        let mut inputs = Vec::with_capacity(n_in);
        for k in 0..n_in {
            let (script, priv_key) = rust_wallet.new_output_script();
            let out_idx = input_tx.tx_out.len();
            let val = if k == 0 { base_val + rem_val } else { base_val };
            input_tx.tx_out.push(TxOut {
                value: val,
                version: 0,
                pk_script: script,
            });
            inputs.push((out_idx, priv_key));
        }
        rust_peer_inputs.push(inputs);
        rust_peer_changes.push(change);
    }
    let rust_in_hash = input_tx.tx_hash();
    let mut all_scripts: HashMap<(Hash, u32), Vec<u8>> = bridge.go_input_scripts.clone();
    let mut rust_cjs = Vec::with_capacity(rust_specs.len());
    for (i, spec) in rust_specs.iter().enumerate() {
        let mut cj = CoinJoin::new(
            rust_wallet.gen_func(),
            rust_peer_changes[i].clone(),
            mix_value,
            START_HEIGHT + 10,
            spec.mcount,
        );
        for (out_idx, priv_key) in &rust_peer_inputs[i] {
            let op = OutPoint {
                hash: rust_in_hash,
                index: *out_idx as u32,
                tree: 0,
            };
            let out = &input_tx.tx_out[*out_idx];
            cj.add_input(op, out.value, &out.pk_script, priv_key)
                .expect("Rust add_input");
            all_scripts.insert((op.hash, op.index), out.pk_script.clone());
        }
        rust_cjs.push(cj);
    }

    let (ctx, cancel) = Ctx::background().with_cancel();
    let rc_run = Arc::clone(&rust_client);
    let run_ctx = ctx.clone();
    let rust_run_handle = thread::spawn(move || rc_run.run(&run_ctx));

    // Synchronize Tick 1 (initial epoch) and Tick 2 (warming) across BOTH Go and Rust.
    let t0 = now_unix_secs();
    for _ in 0..2 {
        rust_wait_rx
            .recv_timeout(Duration::from_secs(10))
            .expect("Rust warming wait");
        rust_tick_tx.send(t0).expect("Rust tick");
        bridge.wait_and_tick(t0);
    }

    // Launch all Go peers and all Rust peers concurrently.
    bridge.start_peers();
    let (rust_done_tx, rust_done_rx) = unbounded();
    let mut rust_peer_handles = Vec::new();
    for (idx, mut cj) in rust_cjs.into_iter().enumerate() {
        let c = Arc::clone(&rust_client);
        let dctx = ctx.clone();
        let done_tx = rust_done_tx.clone();
        rust_peer_handles.push(thread::spawn(move || {
            let res = c.dicemix(&dctx, &mut cj).map(|()| cj.tx_hash().to_string());
            let _ = done_tx.send((idx, res));
        }));
    }

    // Wait until all Go + Rust PRs have landed in the Rust mixpool, plus a brief
    // grace for Go's stdin reader to accept the last Rust PR.
    let total_peers = go_mcounts.len() + rust_specs.len();
    let pr_deadline = Instant::now() + Duration::from_secs(10);
    while rust_pool.mix_prs().len() < total_peers && Instant::now() < pr_deadline {
        thread::sleep(Duration::from_millis(10));
    }
    assert_eq!(
        rust_pool.mix_prs().len(),
        total_peers,
        "all {total_peers} Go+Rust PRs must be pooled before epoch tick"
    );
    let all_prs = rust_pool.mix_prs();
    thread::sleep(Duration::from_millis(100));

    // Fire Tick 3 simultaneously to Go and Rust to start the cross-language session!
    let epoch = now_unix_secs();
    rust_wait_rx
        .recv_timeout(Duration::from_secs(10))
        .expect("Rust session wait");
    bridge
        .waiting_rx
        .recv_timeout(Duration::from_secs(10))
        .expect("Go session wait");
    rust_tick_tx.send(epoch).expect("Rust session tick");
    GoBridge::send_json(
        &bridge.stdin,
        &json!({ "type": "tick", "epoch_secs": epoch }),
    );

    // Collect completions from the expected honest Go and Rust peers (and record
    // any blamed peer exits cleanly).
    let deadline = Instant::now() + Duration::from_secs(90);
    let mut go_tx_hashes = Vec::new();
    let mut rust_tx_hashes = Vec::new();
    let mut go_blamed = 0usize;
    let mut rust_blamed = 0usize;
    let max_go_blamed = go_mcounts.len().saturating_sub(expected_go_ok);
    let max_rust_blamed = rust_specs.len().saturating_sub(expected_rust_ok);

    while (go_tx_hashes.len() < expected_go_ok || rust_tx_hashes.len() < expected_rust_ok)
        && Instant::now() < deadline
    {
        if go_tx_hashes.len() < expected_go_ok
            && let Ok((peer, res)) = bridge.peer_done_rx.recv_timeout(Duration::from_millis(25))
        {
            match res {
                Ok(h) => go_tx_hashes.push(h),
                Err(e) if go_blamed < max_go_blamed && e.contains("blame") => {
                    go_blamed += 1;
                }
                Err(e) => panic!("unexpected Go peer {peer} failure: {e}"),
            }
        }
        if rust_tx_hashes.len() < expected_rust_ok
            && let Ok((peer, res)) = rust_done_rx.recv_timeout(Duration::from_millis(25))
        {
            match res {
                Ok(h) => rust_tx_hashes.push(h),
                Err(e) if rust_blamed < max_rust_blamed && e.to_string().contains("blame") => {
                    rust_blamed += 1;
                }
                Err(e) => panic!("unexpected Rust peer {peer} failure: {e}"),
            }
        }
    }

    assert_eq!(
        go_tx_hashes.len(),
        expected_go_ok,
        "timed out waiting for {expected_go_ok} honest Go peers (got {go_tx_hashes:?})"
    );
    assert_eq!(
        rust_tx_hashes.len(),
        expected_rust_ok,
        "timed out waiting for {expected_rust_ok} honest Rust peers (got {rust_tx_hashes:?})"
    );

    // Cleanly stop both Rust and Go clients.
    cancel.cancel();
    for h in rust_peer_handles {
        let _ = h.join();
    }
    let _ = rust_run_handle.join().expect("Rust run join");
    let published = bridge
        .published_txs
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .clone();
    bridge.stop();

    assert_eq!(
        published.len(),
        1,
        "exactly 1 merged CoinJoin tx must be published (got {})",
        published.len()
    );
    let (pub_hash, pub_tx) = published.into_iter().next().unwrap();
    let pub_hash_str = pub_hash.to_string();

    let all_hashes: HashSet<&str> = go_tx_hashes
        .iter()
        .chain(rust_tx_hashes.iter())
        .map(String::as_str)
        .collect();
    assert_eq!(
        all_hashes.len(),
        1,
        "all Go and Rust honest peers must agree on the exact same tx hash: go={go_tx_hashes:?} rust={rust_tx_hashes:?}"
    );
    assert_eq!(
        *all_hashes.iter().next().unwrap(),
        pub_hash_str,
        "peer tx hash must match published tx hash"
    );

    // Verify EVERY input's ECDSA secp256k1 signature (both Go AND Rust inputs!)
    // using validate_merged_coinjoin.
    let expected_rust_inputs: usize = if expected_rust_ok == rust_specs.len() {
        rust_specs.iter().map(|s| s.input_count.max(1)).sum()
    } else {
        expected_rust_ok
    };
    let expected_inputs = expected_go_ok + expected_rust_inputs;
    assert_eq!(pub_tx.tx_in.len(), expected_inputs);
    for ti in &pub_tx.tx_in {
        let op = ti.previous_out_point;
        assert!(
            all_scripts.contains_key(&(op.hash, op.index)),
            "unexpected input outpoint {op}"
        );
    }
    validate_merged_coinjoin(&pub_tx, &all_prs)
        .expect("merged Go+Rust CoinJoin signatures must verify across all inputs");

    Some(InteropOutcome {
        tx: pub_tx,
        go_tx_hashes,
        rust_tx_hashes,
    })
}

fn base_hooks(wait_tx: Sender<()>, tick_rx: Receiver<u64>) -> TestHooks {
    let st = Duration::from_millis(STAGE_TIMEOUT_MS);
    let before_run: TestHookFn = Arc::new(move |hctx: &mut TestHookContext<'_>| {
        let now = Instant::now();
        hctx.deadlines.recv_ke = now + st;
        hctx.deadlines.recv_ct = now + st * 2;
        hctx.deadlines.recv_sr = now + st * 3;
        hctx.deadlines.recv_dc = now + st * 4;
        hctx.deadlines.recv_dcrs = now + st * 4 + Duration::from_millis(400);
        hctx.deadlines.recv_cm = now + st * 5 + Duration::from_millis(400);
    });
    TestHooks {
        test_waiting: Some(wait_tx),
        test_tick: Some(tick_rx),
        before_run: Some(before_run),
        stage_timeout_override: Some(st),
        zero_jitter: true,
        ..TestHooks::default()
    }
}

#[test]
fn safe_epoch_dur_secs_minute_aligned_all_day() {
    let base = 1_796_800_000u64;
    for offset in 0..86_400u64 {
        let now = base + offset;
        let d = safe_epoch_dur_secs(now);
        assert_eq!(d % 60, 0, "duration {d} must be minute-aligned");
        let age = (now + GO_ZERO_TO_UNIX_SECS) % d;
        let epoch = now - age;
        assert_eq!(epoch % 60, 0, "epoch {epoch} must be minute-aligned");
        assert!(now - epoch <= 600, "epoch age {} > 600s", now - epoch);
        assert!(
            (epoch + d) - now >= 300,
            "remaining {} < 300s",
            (epoch + d) - now
        );
    }
    for m in 0..200_000u64 {
        let now = m * 60 + 59;
        let d = safe_epoch_dur_secs(now);
        let age = (now + GO_ZERO_TO_UNIX_SECS) % d;
        let epoch = now - age;
        assert_eq!(epoch % 60, 0);
        assert!(now - epoch <= 600);
        assert!((epoch + d) - now >= 300);
    }
}

#[test]
fn go_rust_honest_4peer() {
    let Some(res) = run_go_rust_interop(&[1, 2], &[2, 3], false, 2, 2, base_hooks) else {
        return;
    };
    assert_eq!(res.tx.tx_in.len(), 4);
    assert_eq!(res.tx.tx_out.len(), 8, "1+2+2+3 = 8 mixed outputs");
    assert_eq!(res.go_tx_hashes.len(), 2);
    assert_eq!(res.rust_tx_hashes.len(), 2);
}

#[test]
fn go_rust_ct_disruption_blame_and_recovery() {
    let misbehaving = Arc::new(Mutex::new(None::<[u8; 33]>));
    let mis_ref = Arc::clone(&misbehaving);
    let Some(res) = run_go_rust_interop(&[1, 1], &[1, 1, 1], false, 2, 2, move |w, t| {
        let before_ct: TestHookFn = Arc::new(move |hctx: &mut TestHookContext<'_>| {
            let mut m = mis_ref.lock().unwrap();
            if m.is_none() {
                *m = hctx.peer_id;
            }
            if *m == hctx.peer_id
                && let Some(ct) = hctx.ct.as_deref_mut()
            {
                let target = if hctx.peer_vk == Some(0) { 1 } else { 0 };
                if let Some(c) = ct.ciphertexts.get_mut(target) {
                    c[0] ^= 0xff;
                }
            }
        });
        TestHooks {
            before_ct: Some(before_ct),
            ..base_hooks(w, t)
        }
    }) else {
        return;
    };
    assert_eq!(res.tx.tx_in.len(), 4);
    assert_eq!(res.tx.tx_out.len(), 4);
}

#[test]
fn go_rust_sr_disruption_blame_and_recovery() {
    let misbehaving = Arc::new(Mutex::new(None::<[u8; 33]>));
    let mis_ref = Arc::clone(&misbehaving);
    let Some(res) = run_go_rust_interop(&[1, 1], &[1, 1, 1], false, 2, 2, move |w, t| {
        let before_sr: TestHookFn = Arc::new(move |hctx: &mut TestHookContext<'_>| {
            let mut m = mis_ref.lock().unwrap();
            if m.is_none() {
                *m = hctx.peer_id;
            }
            if *m == hctx.peer_id
                && let Some(sr) = hctx.sr.as_deref_mut()
            {
                sr.dc_mix[0][1][0] ^= 1;
            }
        });
        TestHooks {
            before_sr: Some(before_sr),
            ..base_hooks(w, t)
        }
    }) else {
        return;
    };
    assert_eq!(res.tx.tx_in.len(), 4);
    assert_eq!(res.tx.tx_out.len(), 4);
}

#[test]
fn go_rust_dc_disruption_blame_and_recovery() {
    let misbehaving = Arc::new(Mutex::new(None::<[u8; 33]>));
    let mis_ref = Arc::clone(&misbehaving);
    let Some(res) = run_go_rust_interop(&[1, 1], &[1, 1, 1], false, 2, 2, move |w, t| {
        let before_dc: TestHookFn = Arc::new(move |hctx: &mut TestHookContext<'_>| {
            let mut m = mis_ref.lock().unwrap();
            if m.is_none() {
                *m = hctx.peer_id;
            }
            if *m == hctx.peer_id
                && let Some(dc) = hctx.dc.as_deref_mut()
            {
                dc.dc_net[0][1][0] ^= 1;
            }
        });
        TestHooks {
            before_dc: Some(before_dc),
            ..base_hooks(w, t)
        }
    }) else {
        return;
    };
    assert_eq!(res.tx.tx_in.len(), 4);
    assert_eq!(res.tx.tx_out.len(), 4);
}

#[test]
fn go_rust_cm_bad_sig_blame_and_recovery() {
    let misbehaving = Arc::new(Mutex::new(None::<[u8; 33]>));
    let mis_ref = Arc::clone(&misbehaving);
    let Some(res) = run_go_rust_interop(&[1, 1], &[1, 1, 1], false, 2, 2, move |w, t| {
        let before_cm: TestHookFn = Arc::new(move |hctx: &mut TestHookContext<'_>| {
            let mut m = mis_ref.lock().unwrap();
            if m.is_none() {
                *m = hctx.peer_id;
            }
            if *m == hctx.peer_id
                && let Some(cm) = hctx.cm.as_deref_mut()
            {
                for tx_in in &mut cm.mix.tx_in {
                    if !tx_in.signature_script.is_empty() {
                        tx_in.signature_script = vec![0x00];
                    }
                }
            }
        });
        TestHooks {
            before_cm: Some(before_cm),
            ..base_hooks(w, t)
        }
    }) else {
        return;
    };
    assert_eq!(res.tx.tx_in.len(), 4);
    assert_eq!(res.tx.tx_out.len(), 4);
}

#[test]
fn go_rust_go_peer_ct_disruption_blamed_by_rust() {
    let Some(res) = run_go_rust_interop(&[1, 1, 1], &[1, 1], true, 2, 2, base_hooks) else {
        return;
    };
    assert_eq!(res.tx.tx_in.len(), 4);
    assert_eq!(res.tx.tx_out.len(), 4);
}

#[test]
fn go_rust_ticket_split_multi_input_with_change() {
    // Replicates a Testnet3 mixed ticket split: 3 Go peers (1 ticket + change
    // each) + 1 Rust peer with 7 inputs, change, and mcount=1 at 60.10389671 DCR.
    let Some(res) = run_go_rust_interop_full(
        &[1, 1, 1],
        &[RustPeerSpec {
            mcount: 1,
            input_count: 7,
            with_change: true,
        }],
        6_010_389_671,
        true,
        false,
        3,
        1,
        base_hooks,
    ) else {
        return;
    };
    assert_eq!(res.tx.tx_in.len(), 10, "3 Go + 7 Rust inputs");
    assert_eq!(res.tx.tx_out.len(), 8, "4 mixed + 4 change outputs");
}

#[test]
fn go_rust_ticket_split_9_tickets_with_change() {
    // Replicates a manual 9-ticket mixed split (mcount=9, 9 inputs, change)
    // alongside 3 Go peers (mcount=1 + change each).
    let Some(res) = run_go_rust_interop_full(
        &[1, 1, 1],
        &[RustPeerSpec {
            mcount: 9,
            input_count: 9,
            with_change: true,
        }],
        6_010_389_671,
        true,
        false,
        3,
        1,
        base_hooks,
    ) else {
        return;
    };
    assert_eq!(res.tx.tx_in.len(), 12, "3 Go + 9 Rust inputs");
    assert_eq!(res.tx.tx_out.len(), 16, "12 mixed + 4 change outputs");
}
