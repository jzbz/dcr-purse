// Copyright (c) 2026 The dcr-purse developers
// Use of this source code is governed by an ISC license that can be found in
// the LICENSE file.

//! Milestone M2 live-node testnet3 acceptance harness (Phase 6 Slice P6,
//! decided OQ8 (a)):
//!
//! Connects both a Rust `purse-wallet` + `purse-rpcsync` wallet and a Go
//! `dcrwallet` (`54b85b33`, via `tools/oracle/cmd/rpcsync`) to a live synced
//! testnet3 `dcrd` (or `dcroxide`) node over P-521 TLS `wss://`, creates
//! multiple BIP0044 accounts (`default`, `savings`, `checking`) from the same
//! seed, verifies identical testnet3 `Ts...` address derivation across every
//! account, syncs all 2M+ testnet3 headers (validating real checkpoints, PoW,
//! ASERT difficulty transitions, and BLAKE3 fork) and real v2 cfilters,
//! verifies live `NetworkBackend` / capability trait queries, compares
//! account-by-account balances (at `confirms=1` and `confirms=0`), transaction
//! history, and tip state at a common converged tip height, runs an RPC-mode
//! rescan, and compares logical exports (`purse-export 2`, applying ADR-0019
//! FB6 projection for post-genesis birthdays).
//!
//! Marked `#[ignore]` and env-gated for local live-node testnet3 runs:
//! - `PURSE_M2_TESTNET_RPC_ADDR`: e.g. `127.0.0.1:19109`
//! - `PURSE_M2_TESTNET_RPC_USER`: RPC username
//! - `PURSE_M2_TESTNET_RPC_PASS`: RPC password
//! - `PURSE_M2_TESTNET_RPC_CA`: path to node's `rpc.cert` PEM file
//! - `PURSE_M2_TESTNET_WORK_DIR`: artifacts directory for wallet DBs/exports
//! - `PURSE_M2_TESTNET_SEED_HEX` (optional): 64-hex-char 32-byte seed
//! - `PURSE_M2_TESTNET_BIRTH_HEIGHT` (optional): birthday height (`0` = genesis;
//!   default = `tip - 25_000`)

#![allow(
    clippy::arithmetic_side_effects,
    reason = "test heights, counts, and coin amounts"
)]

use std::collections::BTreeMap;
use std::fs;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use dcroxide_chaincfg::testnet3_params;
use dcroxide_chainhash::Hash;
use dcroxide_txscript::stdaddr::Address;
use purse_ctx::Ctx;
use purse_dcrd_client::Rpc;
use purse_dcrd_client::json::encode_hex_lower;
use purse_dcrutil::Amount;
use purse_export_check::parse as parse_export;
use purse_rpcsync::{LogLevel, RpcOptions, SyncLogger, rpc_sync_loop};
use purse_snacl::{Limits, OsRandom};
use purse_store::{BirthState, Hash32, OpenOptions};
use purse_testutil::{Oracle, oracle_or_skip};
use purse_udb::addrmgr::{ChainParams, DEFAULT_ACCOUNT_NUM};
use purse_udb::export::{ExportOptions, export as export_store};
use purse_wallet::{BlockIdentifier, Config, GapPolicy, Wallet};
use serde::Deserialize;
use serde_json::json;

const PUB_PASS: &[u8] = b"public";
const PRIV_PASS: &[u8] = b"private";
const DEFAULT_SEED: [u8; 32] = [
    0x74, 0x33, 0x6d, 0x32, 0x2d, 0x70, 0x75, 0x72, 0x73, 0x65, 0x2d, 0x66, 0x72, 0x65, 0x73, 0x68,
    0x2d, 0x73, 0x65, 0x65, 0x64, 0x2d, 0x76, 0x31, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x01,
];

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

struct CaptureLogger(Arc<Mutex<Vec<String>>>);

impl SyncLogger for CaptureLogger {
    fn log(&self, level: LogLevel, msg: &str) {
        self.0.lock().unwrap().push(format!("[{level:?}] {msg}"));
    }
}

fn parse_seed_hex(s: &str) -> [u8; 32] {
    let trimmed = s.trim();
    assert_eq!(
        trimmed.len(),
        64,
        "PURSE_M2_TESTNET_SEED_HEX must be 64 hex chars (32 bytes)"
    );
    let mut out = [0u8; 32];
    for (i, slot) in out.iter_mut().enumerate() {
        *slot = u8::from_str_radix(&trimmed[i * 2..i * 2 + 2], 16).expect("valid seed hex");
    }
    out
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

fn go_wait_tip(
    oracle: &mut Oracle,
    session_id: i64,
    min_height: i32,
    timeout_secs: u64,
) -> (i32, String) {
    let v = oracle.call(
        "rpcsync.wait_tip",
        json!({
            "session_id": session_id,
            "min_height": min_height,
            "timeout_secs": timeout_secs,
        }),
    );
    (
        v["tip_height"].as_i64().unwrap() as i32,
        v["tip_hash"].as_str().unwrap().to_owned(),
    )
}

fn rust_wait_tip(w: &Wallet, min_height: i32, timeout: Duration) -> (i32, Hash) {
    let deadline = Instant::now() + timeout;
    loop {
        let (h, ht) = w.main_chain_tip();
        let rp = w.rescan_point().expect("rescan_point");
        if ht >= min_height && rp.is_none() {
            return (ht, h);
        }
        assert!(
            Instant::now() < deadline,
            "rust wallet timed out waiting for height {min_height} (at {ht}, rescan_point={rp:?})"
        );
        thread::sleep(Duration::from_millis(50));
    }
}

fn rust_wait_synced(w: &Wallet, timeout: Duration) {
    let deadline = Instant::now() + timeout;
    loop {
        if let Ok(nb) = w.network_backend() {
            let (synced, _) = nb.synced(&Ctx::background());
            if synced {
                return;
            }
        }
        assert!(
            Instant::now() < deadline,
            "rust wallet timed out waiting for synced=true"
        );
        thread::sleep(Duration::from_millis(100));
    }
}

/// Projects `[cfilters]` to real `cfilter` records at genesis (`height == 0`)
/// or at/above `birth_height` (ADR-0019 FB6 projection: Rust records
/// `cfmissing` below a post-genesis birthday while Go retains all cfilters).
fn project_cfilters_from_height(
    cfilters: &purse_export_check::Section,
    birth_height: u32,
) -> Vec<Vec<String>> {
    let mut out: Vec<Vec<String>> = cfilters
        .records
        .iter()
        .filter(|rec| {
            let ty = &cfilters.types[rec.ty];
            if ty.name != "cfilter" {
                return false;
            }
            if birth_height == 0 {
                return true;
            }
            ty.field_index("height")
                .and_then(|i| rec.values[i].parse::<u32>().ok())
                .is_none_or(|ht| ht == 0 || ht >= birth_height)
        })
        .map(|rec| rec.values.clone())
        .collect();
    out.sort();
    out
}

/// Projects a `purse-export 2` section by dropping named fields on matching
/// record types (e.g. wall-clock `received:i@` timestamps on `[txs]`, or
/// OQ4 (b) / QK-0253 `extret`/`intret` on `[derived]` `acctprops`).
fn project_section_drop_fields(
    sec: &purse_export_check::Section,
    drop: &[(&str, &str)],
) -> Vec<(String, Vec<(String, String)>)> {
    let mut out: Vec<(String, Vec<(String, String)>)> = sec
        .records
        .iter()
        .map(|rec| {
            let ty = &sec.types[rec.ty];
            let fields = ty
                .fields
                .iter()
                .zip(rec.values.iter())
                .filter(|(f, _)| {
                    !drop
                        .iter()
                        .any(|(tn, fnm)| *tn == ty.name && *fnm == f.name)
                })
                .map(|(f, v)| (f.name.clone(), v.clone()))
                .collect();
            (ty.name.clone(), fields)
        })
        .collect();
    out.sort();
    out
}

#[test]
#[ignore = "live-node Milestone M2 testnet3 acceptance; set PURSE_M2_TESTNET_RPC_* and PURSE_M2_TESTNET_WORK_DIR"]
fn m2_testnet3_account_by_account_with_go() {
    let rpc_addr =
        std::env::var("PURSE_M2_TESTNET_RPC_ADDR").expect("PURSE_M2_TESTNET_RPC_ADDR must be set");
    let rpc_user =
        std::env::var("PURSE_M2_TESTNET_RPC_USER").expect("PURSE_M2_TESTNET_RPC_USER must be set");
    let rpc_pass =
        std::env::var("PURSE_M2_TESTNET_RPC_PASS").expect("PURSE_M2_TESTNET_RPC_PASS must be set");
    let ca_path = PathBuf::from(
        std::env::var("PURSE_M2_TESTNET_RPC_CA").expect("PURSE_M2_TESTNET_RPC_CA must be set"),
    );
    let work_root = PathBuf::from(
        std::env::var("PURSE_M2_TESTNET_WORK_DIR").expect("PURSE_M2_TESTNET_WORK_DIR must be set"),
    );
    let seed = std::env::var("PURSE_M2_TESTNET_SEED_HEX")
        .ok()
        .map(|s| parse_seed_hex(&s))
        .unwrap_or(DEFAULT_SEED);
    let seed_hex = encode_hex_lower(&seed);

    let Some(mut oracle) = oracle_or_skip("rpcsync") else {
        panic!("rpcsync Go oracle is required for m2_testnet3");
    };

    let ca_pem = fs::read(&ca_path).expect("read testnet3 rpc.cert");
    let ca_pem_str = String::from_utf8(ca_pem.clone()).expect("UTF-8 rpc.cert");

    // Probe live testnet3 node directly with purse-wsrpc + purse-dcrd-client.
    let probe_ws = {
        let opts = purse_wsrpc::DialOptions::default()
            .with_basic_auth(&rpc_user, &rpc_pass)
            .with_tls(purse_wsrpc::TlsOptions {
                ca_pem: ca_pem.clone(),
                client_cert_pem: Vec::new(),
                client_key_pem: Vec::new(),
            })
            .without_pong_deadline();
        purse_wsrpc::dial(&Ctx::background(), &format!("wss://{rpc_addr}/ws"), opts)
            .expect("connect probe wsrpc")
    };
    let probe_rpc = Rpc::new(Arc::clone(&probe_ws));
    let net_id = probe_rpc
        .get_current_net(&Ctx::background())
        .expect("getcurrentnet");
    assert_eq!(net_id, testnet3_params().net.0, "node must be on testnet3");
    let info = probe_rpc
        .get_blockchain_info(&Ctx::background())
        .expect("getblockchaininfo");
    assert!(
        !info.initialblockdownload,
        "testnet3 node is still in IBD ({} blocks / {} headers)",
        info.blocks, info.headers
    );
    let node_tip_height = u32::try_from(info.blocks).expect("positive blocks");
    let birth_height: u32 = match std::env::var("PURSE_M2_TESTNET_BIRTH_HEIGHT") {
        Ok(s) => s.parse().expect("PURSE_M2_TESTNET_BIRTH_HEIGHT u32"),
        Err(_) => node_tip_height.saturating_sub(25_000),
    };
    eprintln!(
        "[m2-testnet3] node synced: blocks={} headers={} birth_height={}",
        info.blocks, info.headers, birth_height
    );
    probe_ws.close_and_wait();

    let run_dir = work_root.join(format!("run-h{node_tip_height}-b{birth_height}"));
    if run_dir.exists() {
        fs::remove_dir_all(&run_dir).expect("clean run_dir");
    }
    fs::create_dir_all(&run_dir).expect("create run_dir");

    // 1. Open and sync Go dcrwallet 54b85b33 on testnet3.
    let go_db = run_dir.join("go.db");
    let t_go_start = Instant::now();
    let go_open = oracle.call(
        "rpcsync.open",
        json!({
            "net": "testnet3",
            "seed_hex": seed_hex,
            "db_path": go_db.to_str().unwrap(),
            "pub_pass": "public",
            "priv_pass": "private",
            "rpc_addr": rpc_addr,
            "rpc_user": rpc_user,
            "rpc_pass": rpc_pass,
            "ca_pem": ca_pem_str,
            "insecure": false,
            "birth_height": birth_height,
            "timeout_secs": 3600,
        }),
    );
    let go_id = go_open["session_id"].as_i64().unwrap();
    let go_elapsed = t_go_start.elapsed();
    eprintln!(
        "[m2-testnet3] Go synced in {:.2}s (tip={})",
        go_elapsed.as_secs_f64(),
        go_open["tip_height"]
    );

    // Create two extra accounts on Go (`savings` = 1, `checking` = 2) and derive
    // 5 external addresses per account.
    let go_acct_1 = oracle.call(
        "rpcsync.new_account",
        json!({ "session_id": go_id, "name": "savings" }),
    )["account"]
        .as_u64()
        .unwrap() as u32;
    let go_acct_2 = oracle.call(
        "rpcsync.new_account",
        json!({ "session_id": go_id, "name": "checking" }),
    )["account"]
        .as_u64()
        .unwrap() as u32;
    assert_eq!(go_acct_1, 1);
    assert_eq!(go_acct_2, 2);

    let mut go_addrs: BTreeMap<u32, Vec<String>> = BTreeMap::new();
    for acct in [DEFAULT_ACCOUNT_NUM, 1, 2] {
        let mut list = Vec::new();
        for _ in 0..5 {
            let a = oracle.call(
                "rpcsync.new_address",
                json!({ "session_id": go_id, "account": acct }),
            )["address"]
                .as_str()
                .unwrap()
                .to_owned();
            list.push(a);
        }
        go_addrs.insert(acct, list);
    }

    // 2. Open and sync Rust purse-wallet + purse-rpcsync on testnet3.
    let rust_db = run_dir.join("rust.redb");
    let rust_store = Arc::new(
        OpenOptions::new()
            .create(&rust_db)
            .expect("create rust store"),
    );
    let params = testnet3_params();
    purse_wallet::create(
        &rust_store,
        &params,
        PUB_PASS,
        PRIV_PASS,
        Some(&seed),
        &mut OsRandom,
        &Limits::DEFAULT,
    )
    .expect("create rust wallet");
    let wcfg = Config {
        gap_limit: 20,
        account_gap_limit: 10,
        relay_fee: Amount(10_000),
        ..Config::default()
    };
    let rust_w = Arc::new(
        Wallet::open(
            Arc::clone(&rust_store),
            params.clone(),
            PUB_PASS,
            wcfg,
            Box::new(OsRandom),
            Limits::DEFAULT,
        )
        .expect("open rust wallet"),
    );
    rust_w.unlock(PRIV_PASS, None).expect("unlock rust wallet");
    if birth_height > 0 {
        rust_w
            .set_birth_state(&BirthState {
                hash: Hash32([0; 32]),
                height: birth_height,
                time: 0,
                set_from_height: true,
                set_from_time: false,
            })
            .expect("set rust birth_height");
    }

    let logs = Arc::new(Mutex::new(Vec::new()));
    let rpc_opts = RpcOptions {
        address: rpc_addr.clone(),
        default_port: "19109".to_owned(),
        user: rpc_user.clone(),
        pass: rpc_pass.clone(),
        ca: ca_pem,
        insecure: false,
        ..RpcOptions::default()
    };

    let (loop_ctx, loop_cancel) = Ctx::background().with_cancel();
    let t_rust_start = Instant::now();
    let rw_bg = Arc::clone(&rust_w);
    let logs_bg = Arc::clone(&logs);
    let rust_handle = thread::spawn(move || {
        rpc_sync_loop(
            &loop_ctx,
            rw_bg,
            move || rpc_opts.clone(),
            move |s| {
                s.set_logger(Some(Arc::new(CaptureLogger(Arc::clone(&logs_bg)))));
            },
            Duration::from_millis(100),
            None,
        )
    });

    rust_wait_synced(&rust_w, Duration::from_secs(3600));
    let rust_elapsed = t_rust_start.elapsed();
    let (_, rust_tip_now) = rust_w.main_chain_tip();
    eprintln!(
        "[m2-testnet3] Rust synced in {:.2}s (tip={rust_tip_now})",
        rust_elapsed.as_secs_f64()
    );

    // Create the same two extra accounts on Rust and derive 5 addresses each.
    let rust_acct_1 = rust_w
        .next_account(&Ctx::background(), b"savings")
        .expect("rust next_account savings");
    let rust_acct_2 = rust_w
        .next_account(&Ctx::background(), b"checking")
        .expect("rust next_account checking");
    assert_eq!(rust_acct_1, 1);
    assert_eq!(rust_acct_2, 2);

    let mut rust_parsed_addrs: Vec<Address> = Vec::new();
    for acct in [DEFAULT_ACCOUNT_NUM, 1, 2] {
        let mut list = Vec::new();
        for _ in 0..5 {
            let a = rust_w
                .new_external_address(&Ctx::background(), acct, GapPolicy::Error)
                .expect("rust new_external_address");
            let addr = a.address().clone();
            list.push(addr.encode());
            rust_parsed_addrs.push(addr);
        }
        assert_eq!(
            list, go_addrs[&acct],
            "testnet3 Ts... addresses must match Go on account {acct}"
        );
    }

    // 3. Converge both wallets on the exact same tip height (handles a live
    //    testnet3 block arriving between Go and Rust syncs).
    let go_snap_pre = go_snapshot(&mut oracle, go_id, 1);
    let (_, rust_ht_pre) = rust_w.main_chain_tip();
    let target_tip = go_snap_pre.tip_height.max(rust_ht_pre);
    let (go_ht, _) = go_wait_tip(&mut oracle, go_id, target_tip, 180);
    let (rust_ht, _) = rust_wait_tip(&rust_w, go_ht, Duration::from_secs(180));
    let final_target = go_ht.max(rust_ht);
    let (go_ht, go_hash) = go_wait_tip(&mut oracle, go_id, final_target, 180);
    let (rust_ht, rust_hash) = rust_wait_tip(&rust_w, final_target, Duration::from_secs(180));
    assert_eq!(rust_ht, go_ht, "converged tip height mismatch");
    assert_eq!(
        rust_hash.to_string(),
        go_hash,
        "converged tip hash mismatch"
    );

    // 4. Account-by-account balance & history comparison at confirms=1 and confirms=0.
    for confirms in [1, 0] {
        let g = go_snapshot(&mut oracle, go_id, confirms);
        let r = rust_snapshot(&rust_w, confirms);
        assert_snapshots_equal(&format!("testnet3/conf{confirms}"), &r, &g);
    }

    // 5. Verify live NetworkBackend capability queries against real testnet3 dcrd.
    let nb = rust_w.network_backend().expect("network_backend set");
    let dq = nb
        .deployments_querier()
        .expect("DeploymentsQuerier available");
    let deployments = dq
        .deployments(&Ctx::background())
        .expect("testnet3 deployments");
    assert!(
        deployments.contains_key("blake3pow"),
        "expected blake3pow agenda on live testnet3: {:?}",
        deployments.keys().collect::<Vec<_>>()
    );
    let uaq = nb
        .used_addresses_querier()
        .expect("UsedAddressesQuerier available");
    let used = uaq
        .used_addresses(&Ctx::background(), &rust_parsed_addrs)
        .expect("live testnet3 existsaddresses");
    assert_eq!(used.len(), rust_parsed_addrs.len());

    // 6. Run a live RPC-mode rescan on Rust from max(birth_height, final_target - 2000),
    //    then re-converge tip in case a new live testnet3 block arrived mid-rescan.
    let rescan_start = (final_target - 2_000).max(i32::try_from(birth_height).unwrap_or(0));
    rust_w
        .rescan_from_height(&Ctx::background(), nb.as_ref(), rescan_start)
        .expect("rust live testnet3 RPC rescan");
    let (_, rust_ht_post) = rust_w.main_chain_tip();
    let go_ht_post = go_snapshot(&mut oracle, go_id, 1).tip_height;
    let post_target = rust_ht_post.max(go_ht_post);
    let (go_ht_post, go_hash_post) = go_wait_tip(&mut oracle, go_id, post_target, 180);
    let (rust_ht_post, rust_hash_post) =
        rust_wait_tip(&rust_w, go_ht_post, Duration::from_secs(180));
    assert_eq!(rust_ht_post, go_ht_post, "post-rescan tip height mismatch");
    assert_eq!(
        rust_hash_post.to_string(),
        go_hash_post,
        "post-rescan tip hash mismatch"
    );
    let r_after = rust_snapshot(&rust_w, 1);
    let g_after = go_snapshot(&mut oracle, go_id, 1);
    assert_snapshots_equal("testnet3/after-rescan", &r_after, &g_after);

    // 7. Clean shutdown + logical export (`purse-export 2`) comparison.
    loop_cancel.cancel();
    rust_handle.join().expect("join rust sync loop");

    drop(nb);
    drop(rust_w);
    let chain_params = ChainParams::by_name("testnet3").expect("testnet3 chain params");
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
                    exporter: "m2_testnet3",
                },
            )
        })
        .expect("export rust store");
    let rust_exp_path = run_dir.join("rust.export");
    fs::write(&rust_exp_path, &rust_export_text).expect("write rust.export");

    let go_exp_path = run_dir.join("go.export");
    oracle.call(
        "rpcsync.close",
        json!({
            "session_id": go_id,
            "export_path": go_exp_path.to_str().unwrap(),
        }),
    );

    let go_export_text = fs::read_to_string(&go_exp_path).expect("read go.export");
    let r_exp = parse_export(&rust_export_text).expect("parse rust.export");
    let g_exp = parse_export(&go_export_text).expect("parse go.export");

    // Headers must match row-for-row across all 2M+ real testnet3 headers!
    let r_headers = r_exp.section("headers").expect("rust [headers]");
    let g_headers = g_exp.section("headers").expect("go [headers]");
    assert_eq!(
        r_headers.records.len(),
        g_headers.records.len(),
        "testnet3 [headers] count mismatch"
    );
    assert_eq!(
        r_headers.records, g_headers.records,
        "testnet3 [headers] content mismatch"
    );

    // Cfilters must match byte-for-byte under ADR-0019 FB6 projection (genesis + >= birth_height).
    let r_cf = r_exp.section("cfilters").expect("rust [cfilters]");
    let g_cf = g_exp.section("cfilters").expect("go [cfilters]");
    let g_cf_proj = project_cfilters_from_height(g_cf, birth_height);
    let r_cf_proj = project_cfilters_from_height(r_cf, birth_height);
    assert_eq!(
        r_cf_proj.len(),
        g_cf_proj.len(),
        "testnet3 [cfilters] count mismatch after ADR-0019 FB6 projection (birth_height={birth_height}, raw rust={}, raw go={})",
        r_cf.records.len(),
        g_cf.records.len()
    );
    assert_eq!(
        r_cf_proj, g_cf_proj,
        "testnet3 [cfilters] content mismatch after ADR-0019 FB6 projection"
    );

    // Exact row-for-row match on blocks, credits, and debits.
    for sec in ["blocks", "credits", "debits"] {
        assert_eq!(
            r_exp.section(sec).map(|s| &s.records),
            g_exp.section(sec).map(|s| &s.records),
            "testnet3 export section [{sec}] mismatch"
        );
    }
    // [txs] must match identically modulo the wall-clock `received:i@` timestamp.
    assert_eq!(
        project_section_drop_fields(
            r_exp.section("txs").expect("rust [txs]"),
            &[("tx", "received"), ("utx", "received")],
        ),
        project_section_drop_fields(
            g_exp.section("txs").expect("go [txs]"),
            &[("tx", "received"), ("utx", "received")],
        ),
        "testnet3 export section [txs] mismatch"
    );
    // [derived] must match identically modulo OQ4 (b) / QK-0253 `extret`/`intret`
    // (Rust persists last-returned indices on address issuance; Go does not).
    assert_eq!(
        project_section_drop_fields(
            r_exp.section("derived").expect("rust [derived]"),
            &[("acctprops", "extret"), ("acctprops", "intret")],
        ),
        project_section_drop_fields(
            g_exp.section("derived").expect("go [derived]"),
            &[("acctprops", "extret"), ("acctprops", "intret")],
        ),
        "testnet3 export section [derived] mismatch"
    );

    eprintln!(
        "[m2-testnet3] PASSED: tip={rust_ht_post} ({go_hash_post}), headers={}, cfilters(real={}, total={}), txs={}, balances={:?}, rust={:.2}s vs go={:.2}s",
        r_headers.records.len(),
        r_cf_proj.len(),
        r_cf.records.len(),
        r_after.transactions.len(),
        r_after
            .balances
            .iter()
            .map(|b| (b.account, b.total, b.spendable, b.immature_coinbase))
            .collect::<Vec<_>>(),
        rust_elapsed.as_secs_f64(),
        go_elapsed.as_secs_f64(),
    );
}
