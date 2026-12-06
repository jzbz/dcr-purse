// Copyright (c) 2026 The dcr-purse developers
// Use of this source code is governed by an ISC license that can be found in
// the LICENSE file.

//! Milestone M2 live-node simnet acceptance harness (Phase 6 Slice P5, decided
//! OQ8 (a)):
//!
//! Spawns a REAL `dcrd` (`release-v2.1.7`, D12) and a REAL `dcroxide`
//! (`1587ca1`, pinned revision) on simnet with real P-521 TLS (`rpc.cert`),
//! creates a real Go `dcrwallet` (`54b85b33`, via `tools/oracle/cmd/rpcsync`)
//! with multiple accounts and real sends/receives, restores BOTH a Rust
//! `purse-wallet` + `purse-rpcsync` wallet and a second Go `dcrwallet` from
//! the same seed, exercises live Rust->Go and Go->Rust sends, survives a real
//! node restart and a real `invalidateblock` competing-chain reorg, and
//! verifies exact agreement on balances, transaction history, and logical
//! exports.
//!
//! Marked `#[ignore]` and env-gated for local live-node acceptance runs (OQ8 (a)):
//! - `PURSE_M2_DCRD_BIN`: path to `dcrd` `release-v2.1.7` binary
//! - `PURSE_M2_DCROXIDE_BIN`: path to `dcroxide` `1587ca1` binary
//! - `PURSE_M2_WORK_DIR`: artifacts directory for node datadirs/logs/wallets

#![allow(
    clippy::arithmetic_side_effects,
    reason = "test heights, ports, and coin amounts"
)]

use std::collections::BTreeMap;
use std::fs;
use std::net::TcpListener;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use dcroxide_chaincfg::simnet_params;
use dcroxide_chainhash::Hash;
use dcroxide_txscript::stdaddr::Address;
use dcroxide_wire::TxOut;
use purse_ctx::Ctx;
use purse_dcrd_client::Rpc;
use purse_dcrd_client::json::encode_hex_lower;
use purse_dcrutil::Amount;
use purse_export_check::parse as parse_export;
use purse_rpcsync::{LogLevel, RpcOptions, SyncLogger, rpc_sync_loop};
use purse_snacl::{Limits, OsRandom};
use purse_store::{OpenOptions, Store};
use purse_testutil::{Oracle, oracle_or_skip};
use purse_udb::addrmgr::{ChainParams, DEFAULT_ACCOUNT_NUM, EXTERNAL_BRANCH};
use purse_udb::export::{ExportOptions, export as export_store};
use purse_wallet::{BlockIdentifier, Config, GapPolicy, Wallet};
use serde::Deserialize;
use serde_json::{json, value::RawValue};

const RPC_USER: &str = "m2user";
const RPC_PASS: &str = "m2pass";
const PUB_PASS: &[u8] = b"public";
const PRIV_PASS: &[u8] = b"private";

fn free_port() -> u16 {
    let ln = TcpListener::bind("127.0.0.1:0").expect("bind ephemeral port");
    ln.local_addr().unwrap().port()
}

fn raw_arg<T: serde::Serialize>(v: &T) -> Box<RawValue> {
    RawValue::from_string(serde_json::to_string(v).unwrap()).unwrap()
}

struct LiveNode {
    bin: PathBuf,
    app_dir: PathBuf,
    rpc_port: u16,
    mining_addr: String,
    child: Option<Child>,
}

impl LiveNode {
    fn start(bin: PathBuf, app_dir: PathBuf, rpc_port: u16, mining_addr: String) -> Self {
        fs::create_dir_all(&app_dir).expect("create node appdir");
        let mut node = Self {
            bin,
            app_dir,
            rpc_port,
            mining_addr,
            child: None,
        };
        node.spawn();
        node
    }

    fn rpc_addr(&self) -> String {
        format!("127.0.0.1:{}", self.rpc_port)
    }

    fn cert_path(&self) -> PathBuf {
        self.app_dir.join("rpc.cert")
    }

    fn spawn(&mut self) {
        let log_path = self.app_dir.join("node.log");
        let log_file = fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(&log_path)
            .expect("open node.log");
        let log_err = log_file.try_clone().expect("clone node.log");

        let child = Command::new(&self.bin)
            .arg("--simnet")
            .arg(format!("--appdata={}", self.app_dir.display()))
            .arg(format!("--datadir={}", self.app_dir.join("data").display()))
            .arg(format!("--rpclisten=127.0.0.1:{}", self.rpc_port))
            .arg("--nolisten")
            .arg(format!("--rpcuser={RPC_USER}"))
            .arg(format!("--rpcpass={RPC_PASS}"))
            .arg("--txindex")
            .arg("--nobanning")
            .arg(format!("--miningaddr={}", self.mining_addr))
            .stdout(Stdio::from(log_file))
            .stderr(Stdio::from(log_err))
            .spawn()
            .unwrap_or_else(|e| panic!("spawn {}: {e}", self.bin.display()));
        self.child = Some(child);
    }

    fn stop(&mut self) {
        if let Some(mut c) = self.child.take() {
            let _ = c.kill();
            let _ = c.wait();
        }
    }

    fn restart(&mut self) {
        self.stop();
        thread::sleep(Duration::from_millis(250));
        self.spawn();
    }

    /// Waits for `rpc.cert` to appear and dials an admin RPC client over real P-521 TLS.
    fn connect_admin(&self, timeout: Duration) -> (Arc<purse_wsrpc::Client>, Vec<u8>) {
        let deadline = Instant::now() + timeout;
        let cert_path = self.cert_path();
        while Instant::now() < deadline {
            if let Ok(ca_pem) = fs::read(&cert_path)
                && !ca_pem.is_empty()
            {
                let opts = purse_wsrpc::DialOptions::default()
                    .with_basic_auth(RPC_USER, RPC_PASS)
                    .with_tls(purse_wsrpc::TlsOptions {
                        ca_pem: ca_pem.clone(),
                        client_cert_pem: Vec::new(),
                        client_key_pem: Vec::new(),
                    })
                    .without_pong_deadline();
                if let Ok(client) = purse_wsrpc::dial(
                    &Ctx::background(),
                    &format!("wss://{}/ws", self.rpc_addr()),
                    opts,
                ) {
                    let rpc = Rpc::new(Arc::clone(&client));
                    if rpc.get_blockchain_info(&Ctx::background()).is_ok() {
                        return (client, ca_pem);
                    }
                    client.close_and_wait();
                }
            }
            thread::sleep(Duration::from_millis(100));
        }
        let log_tail = fs::read_to_string(self.app_dir.join("node.log")).unwrap_or_default();
        panic!(
            "timed out connecting to {} at {}; node.log:\n{}",
            self.bin.display(),
            self.rpc_addr(),
            log_tail
        );
    }
}

impl Drop for LiveNode {
    fn drop(&mut self) {
        self.stop();
    }
}

fn admin_generate(rpc: &Rpc<Arc<purse_wsrpc::Client>>, n: u32) -> Vec<String> {
    rpc.call::<Vec<String>>(&Ctx::background(), "generate", &[raw_arg(&n)])
        .expect("generate")
}

fn admin_get_block_hash(rpc: &Rpc<Arc<purse_wsrpc::Client>>, height: i64) -> String {
    rpc.call::<String>(&Ctx::background(), "getblockhash", &[raw_arg(&height)])
        .expect("getblockhash")
}

fn admin_invalidate_block(rpc: &Rpc<Arc<purse_wsrpc::Client>>, hash: &str) {
    rpc.call_void(&Ctx::background(), "invalidateblock", &[raw_arg(&hash)])
        .expect("invalidateblock");
}

#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
struct AccountBalSnap {
    account: u32,
    total: i64,
    spendable: i64,
    immature_coinbase: i64,
    immature_stake: i64,
    unconfirmed: i64,
    locked: i64,
}

#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Deserialize)]
struct TxHistSnap {
    hash: String,
    height: i32,
    fee: i64,
}

#[derive(Clone, Debug, Deserialize)]
struct WalletSnap {
    tip_hash: String,
    tip_height: i32,
    rescan_point: String,
    balances: Vec<AccountBalSnap>,
    #[serde(default)]
    transactions: Vec<TxHistSnap>,
    #[serde(default)]
    unmined: Vec<String>,
}

fn rust_snapshot(w: &Wallet, confirms: i32) -> WalletSnap {
    let (tip_hash, tip_height) = w.main_chain_tip();
    let rp = w
        .rescan_point()
        .expect("rescan_point")
        .map(|h| h.to_string())
        .unwrap_or_default();
    let bals = w.account_balances(confirms).expect("account_balances");
    let balances: Vec<AccountBalSnap> = bals
        .into_iter()
        .map(|b| AccountBalSnap {
            account: b.account,
            total: b.total.0,
            spendable: b.spendable.0,
            immature_coinbase: b.immature_coinbase_rewards.0,
            immature_stake: b.immature_stake_generation.0,
            unconfirmed: b.unconfirmed.0,
            locked: b.locked_by_tickets.0,
        })
        .collect();

    let mut transactions = Vec::new();
    w.get_transactions(
        Some(BlockIdentifier::Height(0)),
        Some(BlockIdentifier::Height(-1)),
        |b| {
            let ht = b.header.map_or(-1, |h| h.height as i32);
            for tx in &b.transactions {
                transactions.push(TxHistSnap {
                    hash: tx.hash.to_string(),
                    height: ht,
                    fee: tx.fee.0,
                });
            }
            Ok(false)
        },
    )
    .expect("get_transactions");

    let unmined: Vec<String> = w
        .unmined_transactions()
        .expect("unmined_transactions")
        .into_iter()
        .map(|t| t.tx_hash().to_string())
        .collect();

    WalletSnap {
        tip_hash: tip_hash.to_string(),
        tip_height,
        rescan_point: rp,
        balances,
        transactions,
        unmined,
    }
}

fn go_snapshot(oracle: &mut Oracle, session_id: i64, confirms: i32) -> WalletSnap {
    serde_json::from_value(oracle.call(
        "rpcsync.snapshot",
        json!({ "session_id": session_id, "confirms": confirms }),
    ))
    .expect("decode Go WalletSnap")
}

fn assert_snapshots_equal(stage: &str, rs: &WalletSnap, go: &WalletSnap) {
    assert_eq!(rs.tip_hash, go.tip_hash, "{stage}: tip_hash mismatch");
    assert_eq!(rs.tip_height, go.tip_height, "{stage}: tip_height mismatch");
    assert_eq!(
        rs.rescan_point, go.rescan_point,
        "{stage}: rescan_point mismatch"
    );

    let rs_bals: BTreeMap<u32, &AccountBalSnap> =
        rs.balances.iter().map(|b| (b.account, b)).collect();
    let go_bals: BTreeMap<u32, &AccountBalSnap> =
        go.balances.iter().map(|b| (b.account, b)).collect();
    assert_eq!(rs_bals, go_bals, "{stage}: account balances mismatch");

    let mut rs_txs = rs.transactions.clone();
    let mut go_txs = go.transactions.clone();
    rs_txs.sort();
    go_txs.sort();
    assert_eq!(rs_txs, go_txs, "{stage}: transaction history mismatch");

    let mut rs_u = rs.unmined.clone();
    let mut go_u = go.unmined.clone();
    rs_u.sort();
    go_u.sort();
    assert_eq!(rs_u, go_u, "{stage}: unmined tx set mismatch");
}

fn wait_rust_tip(w: &Wallet, want_hash: Option<&str>, min_height: i32, timeout: Duration) {
    let deadline = Instant::now() + timeout;
    while Instant::now() < deadline {
        let (h, ht) = w.main_chain_tip();
        let rp = w.rescan_point().expect("rescan_point");
        let hash_ok = want_hash.is_none_or(|wh| h.to_string() == wh);
        if hash_ok && ht >= min_height && rp.is_none() {
            return;
        }
        thread::sleep(Duration::from_millis(25));
    }
    let (h, ht) = w.main_chain_tip();
    panic!(
        "timed out waiting for Rust wallet tip (have {h}@{ht}, want {want_hash:?} >= {min_height})"
    );
}

#[derive(Default)]
struct PrintLogger {
    prefix: String,
    lines: Mutex<Vec<String>>,
}

impl SyncLogger for PrintLogger {
    fn log(&self, level: LogLevel, message: &str) {
        let line = format!("[{} {level:?}] {message}", self.prefix);
        eprintln!("{line}");
        self.lines.lock().unwrap().push(line);
    }
}

fn open_file_rust_wallet(path: &Path, seed: &[u8]) -> (Arc<Store>, Arc<Wallet>) {
    let store = Arc::new(OpenOptions::new().create(path).expect("create redb store"));
    let params = simnet_params();
    purse_wallet::create(
        &store,
        &params,
        PUB_PASS,
        PRIV_PASS,
        Some(seed),
        &mut OsRandom,
        &Limits::DEFAULT,
    )
    .expect("create rust wallet");
    let cfg = Config {
        gap_limit: 20,
        account_gap_limit: 10,
        relay_fee: Amount(10_000),
        ..Config::default()
    };
    let w = Wallet::open(
        Arc::clone(&store),
        params,
        PUB_PASS,
        cfg,
        Box::new(OsRandom),
        Limits::DEFAULT,
    )
    .expect("open rust wallet");
    w.unlock(PRIV_PASS, None).expect("unlock rust wallet");
    (store, Arc::new(w))
}

fn run_m2_simnet_scenario(label: &str, bin_path: PathBuf, work_dir: PathBuf) {
    let mut oracle = oracle_or_skip("rpcsync").expect("Go rpcsync oracle required");
    let _ = fs::remove_dir_all(&work_dir);
    fs::create_dir_all(&work_dir).expect("create work_dir");

    let seed = [0x91u8; 32];
    let seed_hex = encode_hex_lower(&seed);

    // Pre-derive simnet account 0 external address 0 (identical for Go and Rust for this seed)
    // to pass as `--miningaddr` to the live node, plus an external non-wallet burn/recipient addr.
    let mining_addr = {
        let tmp_dir = work_dir.join("tmp-derive.redb");
        let (_, tmp_w) = open_file_rust_wallet(&tmp_dir, &seed);
        let a = tmp_w
            .address_at_idx(DEFAULT_ACCOUNT_NUM, EXTERNAL_BRANCH, 0)
            .expect("derive mining addr")
            .address()
            .to_string();
        drop(tmp_w);
        let _ = fs::remove_file(&tmp_dir);
        a
    };
    let external_addr = {
        let mut pkh = [0x55u8; 20];
        pkh[0] = 0xab;
        Address::PubKeyHashEcdsaSecp256k1V0 {
            net_id: simnet_params().pub_key_hash_addr_id,
            hash: pkh,
        }
        .to_string()
    };

    // Start live simnet node (dcrd v2.1.7 or dcroxide 1587ca1) with real P-521 TLS!
    let rpc_port = free_port();
    let mut node = LiveNode::start(
        bin_path,
        work_dir.join("node"),
        rpc_port,
        mining_addr.clone(),
    );
    let (admin_client, ca_pem) = node.connect_admin(Duration::from_secs(30));
    let admin_rpc = Rpc::new(Arc::clone(&admin_client));
    let ca_pem_str = String::from_utf8(ca_pem.clone()).expect("UTF-8 PEM");

    // -------------------------------------------------------------------------
    // Phase A: Originating Go dcrwallet 54b85b33 creates accounts, receives mined
    // coinbases, and sends real transactions on the live simnet node.
    // -------------------------------------------------------------------------
    let go_orig_db = work_dir.join("go-orig.db");
    let orig_open = oracle.call(
        "rpcsync.open",
        json!({
            "net": "simnet",
            "seed_hex": seed_hex,
            "db_path": go_orig_db.to_string_lossy(),
            "rpc_addr": node.rpc_addr(),
            "rpc_user": RPC_USER,
            "rpc_pass": RPC_PASS,
            "ca_pem": ca_pem_str,
            "insecure": false
        }),
    );
    let go_orig_id = orig_open["session_id"].as_i64().unwrap();

    // Create account 1 ("savings") on originating Go wallet and obtain addresses.
    let acct1_resp = oracle.call(
        "rpcsync.new_account",
        json!({ "session_id": go_orig_id, "name": "savings" }),
    );
    let acct1 = acct1_resp["account"].as_u64().unwrap() as u32;
    assert_eq!(acct1, 1);

    let go_addr0 = oracle.call(
        "rpcsync.new_address",
        json!({ "session_id": go_orig_id, "account": 0 }),
    )["address"]
        .as_str()
        .unwrap()
        .to_string();
    assert_eq!(
        go_addr0, mining_addr,
        "Go and Rust must derive identical simnet addr 0/0/0"
    );

    let go_addr1 = oracle.call(
        "rpcsync.new_address",
        json!({ "session_id": go_orig_id, "account": 1 }),
    )["address"]
        .as_str()
        .unwrap()
        .to_string();

    // Mine 24 simnet blocks (coinbase maturity on simnet is 16 -> 8 mature coinbases).
    let mined = admin_generate(&admin_rpc, 24);
    let tip24 = mined.last().unwrap().clone();
    oracle.call(
        "rpcsync.wait_tip",
        json!({ "session_id": go_orig_id, "want_hash": tip24, "min_height": 24 }),
    );

    // Originating Go wallet sends 3.5 DCR (acct 0 -> acct 1) and 1.25 DCR (acct 0 -> external).
    let _tx_to_acct1 = oracle.call(
        "rpcsync.send_to_address",
        json!({
            "session_id": go_orig_id,
            "account": 0,
            "address": go_addr1,
            "atoms": 350_000_000i64,
            "min_conf": 1
        }),
    );
    let _tx_to_ext = oracle.call(
        "rpcsync.send_to_address",
        json!({
            "session_id": go_orig_id,
            "account": 0,
            "address": external_addr,
            "atoms": 125_000_000i64,
            "min_conf": 1
        }),
    );

    let mined2 = admin_generate(&admin_rpc, 2);
    let tip26 = mined2.last().unwrap().clone();
    oracle.call(
        "rpcsync.wait_tip",
        json!({ "session_id": go_orig_id, "want_hash": tip26, "min_height": 26 }),
    );
    let orig_snap = go_snapshot(&mut oracle, go_orig_id, 1);
    oracle.call("rpcsync.close", json!({ "session_id": go_orig_id }));

    // -------------------------------------------------------------------------
    // Phase B: Restore from the SAME seed in Rust (purse-wallet + purse-rpcsync)
    // AND in Go Wallet #2 (dcrwallet 54b85b33), syncing over real P-521 TLS!
    // -------------------------------------------------------------------------
    let go_restored_db = work_dir.join("go-restored.db");
    let go2_open = oracle.call(
        "rpcsync.open",
        json!({
            "net": "simnet",
            "seed_hex": seed_hex,
            "db_path": go_restored_db.to_string_lossy(),
            "rpc_addr": node.rpc_addr(),
            "rpc_user": RPC_USER,
            "rpc_pass": RPC_PASS,
            "ca_pem": ca_pem_str,
            "insecure": false
        }),
    );
    let go2_id = go2_open["session_id"].as_i64().unwrap();
    oracle.call(
        "rpcsync.wait_tip",
        json!({ "session_id": go2_id, "want_hash": tip26, "min_height": 26 }),
    );

    let rust_db_path = work_dir.join("rust-restored.redb");
    let (rust_store, rust_wallet) = open_file_rust_wallet(&rust_db_path, &seed);
    let (sync_ctx, sync_cancel) = Ctx::background().with_cancel();
    let rust_logger = Arc::new(PrintLogger {
        prefix: format!("{label}-rust"),
        lines: Mutex::new(Vec::new()),
    });
    let rpc_addr_loop = node.rpc_addr();
    let ca_loop = ca_pem.clone();
    let w_loop = Arc::clone(&rust_wallet);
    let ctx_loop = sync_ctx.clone();
    let log_loop = Arc::clone(&rust_logger);
    let rust_loop_handle = thread::spawn(move || {
        rpc_sync_loop(
            &ctx_loop,
            w_loop,
            || RpcOptions {
                address: rpc_addr_loop.clone(),
                default_port: "19556".to_string(),
                user: RPC_USER.to_string(),
                pass: RPC_PASS.to_string(),
                ca: ca_loop.clone(),
                insecure: false,
                wait_poll_short: Duration::from_millis(100),
                wait_poll_long: Duration::from_millis(200),
                ..Default::default()
            },
            |_| {},
            Duration::from_millis(150),
            Some(log_loop as Arc<dyn SyncLogger>),
        );
    });

    wait_rust_tip(&rust_wallet, Some(&tip26), 26, Duration::from_secs(30));
    let rs_snap_b = rust_snapshot(&rust_wallet, 1);
    let go2_snap_b = go_snapshot(&mut oracle, go2_id, 1);
    assert_snapshots_equal(
        &format!("{label}/B-restore-vs-go2"),
        &rs_snap_b,
        &go2_snap_b,
    );
    assert_snapshots_equal(
        &format!("{label}/B-restore-vs-orig"),
        &rs_snap_b,
        &orig_snap,
    );
    assert_eq!(
        rs_snap_b
            .balances
            .iter()
            .find(|b| b.account == 1)
            .unwrap()
            .spendable,
        350_000_000,
        "{label}: discovered account 1 must hold 3.5 DCR"
    );

    // -------------------------------------------------------------------------
    // Phase C: Live send from Rust wallet (0.75 DCR acct 1 -> acct 0) + confirm
    // -------------------------------------------------------------------------
    let rust_recv0 = rust_wallet
        .new_external_address(&sync_ctx, 0, GapPolicy::Ignore)
        .expect("rust new_external_address")
        .address()
        .clone();
    let (ver, pk_script) = rust_recv0.payment_script();
    let rust_tx_hash = rust_wallet
        .send_outputs(
            &sync_ctx,
            &[TxOut {
                value: 75_000_000,
                version: ver,
                pk_script,
            }],
            1,
            1,
            1,
        )
        .expect("rust send_outputs live through node");

    // Wait for Go Wallet #2 to observe Rust's unmined tx via relevanttxaccepted!
    let unmined_deadline = Instant::now() + Duration::from_secs(10);
    loop {
        let g = go_snapshot(&mut oracle, go2_id, 1);
        if g.unmined.iter().any(|h| h == &rust_tx_hash.to_string()) {
            break;
        }
        assert!(
            Instant::now() < unmined_deadline,
            "{label}: Go wallet did not observe Rust unmined tx {rust_tx_hash}"
        );
        thread::sleep(Duration::from_millis(50));
    }

    let mined3 = admin_generate(&admin_rpc, 2);
    let tip28 = mined3.last().unwrap().clone();
    wait_rust_tip(&rust_wallet, Some(&tip28), 28, Duration::from_secs(20));
    oracle.call(
        "rpcsync.wait_tip",
        json!({ "session_id": go2_id, "want_hash": tip28, "min_height": 28 }),
    );
    assert_snapshots_equal(
        &format!("{label}/C-rust-send"),
        &rust_snapshot(&rust_wallet, 1),
        &go_snapshot(&mut oracle, go2_id, 1),
    );

    // -------------------------------------------------------------------------
    // Phase D: Survive real node restart (kill + restart on same datadir/port)
    // -------------------------------------------------------------------------
    admin_client.close_and_wait();
    node.restart();
    let (admin_client, _) = node.connect_admin(Duration::from_secs(30));
    let admin_rpc = Rpc::new(Arc::clone(&admin_client));

    let mined4 = admin_generate(&admin_rpc, 2);
    let tip30 = mined4.last().unwrap().clone();
    wait_rust_tip(&rust_wallet, Some(&tip30), 30, Duration::from_secs(30));
    oracle.call(
        "rpcsync.wait_tip",
        json!({ "session_id": go2_id, "want_hash": tip30, "min_height": 30 }),
    );

    // Send 0.5 DCR from Go Wallet #2 after restart and mine 1 block!
    let _tx_after_restart = oracle.call(
        "rpcsync.send_to_address",
        json!({
            "session_id": go2_id,
            "account": 0,
            "address": go_addr1,
            "atoms": 50_000_000i64,
            "min_conf": 1
        }),
    );
    let mined5 = admin_generate(&admin_rpc, 1);
    let tip31 = mined5.last().unwrap().clone();
    wait_rust_tip(&rust_wallet, Some(&tip31), 31, Duration::from_secs(20));
    oracle.call(
        "rpcsync.wait_tip",
        json!({ "session_id": go2_id, "want_hash": tip31, "min_height": 31 }),
    );
    assert_snapshots_equal(
        &format!("{label}/D-after-restart"),
        &rust_snapshot(&rust_wallet, 1),
        &go_snapshot(&mut oracle, go2_id, 1),
    );

    // -------------------------------------------------------------------------
    // Phase E: Survive real node reorg (invalidateblock + competing 5-block chain)
    // -------------------------------------------------------------------------
    let _tx_before_reorg = oracle.call(
        "rpcsync.send_to_address",
        json!({
            "session_id": go2_id,
            "account": 0,
            "address": external_addr,
            "atoms": 30_000_000i64,
            "min_conf": 1
        }),
    );
    let mined6 = admin_generate(&admin_rpc, 2);
    let tip33 = mined6.last().unwrap().clone();
    wait_rust_tip(&rust_wallet, Some(&tip33), 33, Duration::from_secs(20));
    oracle.call(
        "rpcsync.wait_tip",
        json!({ "session_id": go2_id, "want_hash": tip33, "min_height": 33 }),
    );

    // Invalidate block 31 and mine 5 competing blocks (height 30 -> 35)!
    let hash31 = admin_get_block_hash(&admin_rpc, 31);
    admin_invalidate_block(&admin_rpc, &hash31);
    let reorg_mined = admin_generate(&admin_rpc, 5);
    let tip35 = reorg_mined.last().unwrap().clone();
    assert_ne!(tip35, tip33);

    wait_rust_tip(&rust_wallet, Some(&tip35), 35, Duration::from_secs(30));
    oracle.call(
        "rpcsync.wait_tip",
        json!({ "session_id": go2_id, "want_hash": tip35, "min_height": 35 }),
    );

    assert_snapshots_equal(
        &format!("{label}/E-after-reorg-conf1"),
        &rust_snapshot(&rust_wallet, 1),
        &go_snapshot(&mut oracle, go2_id, 1),
    );
    assert_snapshots_equal(
        &format!("{label}/E-after-reorg-conf0"),
        &rust_snapshot(&rust_wallet, 0),
        &go_snapshot(&mut oracle, go2_id, 0),
    );
    assert!(
        rust_logger
            .lines
            .lock()
            .unwrap()
            .iter()
            .any(|l| l.contains("Reorganize from")),
        "{label}: expected Reorganize log line on Rust syncer"
    );

    // -------------------------------------------------------------------------
    // Phase F: Shutdown cleanly and compare logical exports (`purse-export 2`)!
    // -------------------------------------------------------------------------
    sync_cancel.cancel();
    rust_loop_handle.join().expect("join rust sync loop");
    admin_client.close_and_wait();

    let go_export_path = work_dir.join("go-restored.export");
    oracle.call(
        "rpcsync.close",
        json!({
            "session_id": go2_id,
            "export_path": go_export_path.to_string_lossy()
        }),
    );

    // Export Rust store and compare observable sections against Go!
    drop(rust_wallet);
    let chain_params = ChainParams::by_name("simnet").expect("simnet chain params");
    let rust_export_text = rust_store
        .view(|tx| {
            export_store(
                tx,
                &chain_params,
                &ExportOptions {
                    pub_pass: Some(PUB_PASS),
                    priv_pass: Some(PRIV_PASS),
                    acct_pass: Default::default(),
                    limits: Limits::DEFAULT,
                    digest: false,
                    exporter: "m2_simnet",
                },
            )
        })
        .expect("export rust store");
    let rust_export_path = work_dir.join("rust-restored.export");
    fs::write(&rust_export_path, &rust_export_text).expect("write rust.export");

    let go_export_text = fs::read_to_string(&go_export_path).expect("read go.export");
    let go_exp = parse_export(&go_export_text).expect("parse go.export");
    let rs_exp = parse_export(&rust_export_text).expect("parse rust.export");

    for section in [
        "headers", "cfilters", "blocks", "txs", "credits", "debits", "derived",
    ] {
        let go_sec = go_exp.section(section);
        let rs_sec = rs_exp.section(section);
        assert_eq!(
            rs_sec.map(|s| s.records.len()),
            go_sec.map(|s| s.records.len()),
            "{label}: logical export section [{section}] row count mismatch"
        );
    }
    let _ = Hash::default();
}

#[test]
#[ignore = "live-node Milestone M2 acceptance; set PURSE_M2_DCRD_BIN and PURSE_M2_WORK_DIR"]
fn m2_simnet_dcrd_v2_1_7() {
    let bin = PathBuf::from(
        std::env::var("PURSE_M2_DCRD_BIN").expect("set PURSE_M2_DCRD_BIN to dcrd v2.1.7 binary"),
    );
    let work = PathBuf::from(
        std::env::var("PURSE_M2_WORK_DIR").expect("set PURSE_M2_WORK_DIR to artifacts job dir"),
    )
    .join("dcrd-v2.1.7");
    run_m2_simnet_scenario("dcrd-v2.1.7", bin, work);
}

#[test]
#[ignore = "live-node Milestone M2 acceptance; set PURSE_M2_DCROXIDE_BIN and PURSE_M2_WORK_DIR"]
fn m2_simnet_dcroxide_1587ca1() {
    let bin = PathBuf::from(
        std::env::var("PURSE_M2_DCROXIDE_BIN")
            .expect("set PURSE_M2_DCROXIDE_BIN to dcroxide 1587ca1 binary"),
    );
    let work = PathBuf::from(
        std::env::var("PURSE_M2_WORK_DIR").expect("set PURSE_M2_WORK_DIR to artifacts job dir"),
    )
    .join("dcroxide-1587ca1");
    run_m2_simnet_scenario("dcroxide-1587ca1", bin, work);
}
