// SPDX-License-Identifier: ISC
//! End-to-end integration tests for all 46 Phase 7 slice P3 read & query
//! JSON-RPC handlers in `purse-jsonrpc`.

#![allow(clippy::arithmetic_side_effects)]

use std::io::{Read, Write};
use std::net::{SocketAddr, TcpListener, TcpStream};
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use dcroxide_chaincfg::simnet_params;
use dcroxide_chainhash::Hash;
use dcroxide_gcs::FilterV2;
use dcroxide_txscript::stdaddr::{Address, new_address_script_hash_v0};
use dcroxide_txscript::stdscript::multi_sig_script_v0;
use dcroxide_wire::{
    BlockHeader, MsgBlock, MsgTx, OutPoint, TX_TREE_REGULAR, TxIn, TxOut, TxSerializeType,
};
use purse_ctx::Ctx;
use purse_dcrutil::Amount;
use purse_jsonrpc::{
    BackendKind, PassthroughCaller, PassthroughError, Server, ServerConfig, SpvPeerInfo,
    StaticWalletSource,
};
use purse_snacl::{Limits, OsRandom};
use purse_store::{Hash32, HeaderBytes, OpenOptions};
use purse_testutil::serde_json::{self, Value};
use purse_udb::treasury::{TREASURY_VOTE_NO, TREASURY_VOTE_YES};
use purse_udb::txstore::TxRecord;
use purse_udb::vsp::{VspTicket, set_vsp_ticket};
use purse_wallet::{
    Config as WalletConfig, FilterProof, GapPolicy, MixMessage, NetworkBackend, RescanSave, Wallet,
    current_agendas,
};

const PUB_PASS: &[u8] = b"public";
const PRIV_PASS: &[u8] = b"test-priv-pass";

fn bind_ephemeral() -> TcpListener {
    TcpListener::bind("127.0.0.1:0").expect("bind 127.0.0.1:0")
}

fn temp_test_dir(tag: &str) -> PathBuf {
    static COUNTER: AtomicUsize = AtomicUsize::new(1);
    let n = COUNTER.fetch_add(1, Ordering::Relaxed);
    let dir = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join(format!(
        "purse-jsonrpc-read-{tag}-{}-{n}",
        std::process::id()
    ));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).expect("create temp test dir");
    dir
}

fn simnet_test_wallet(dir: &std::path::Path) -> Arc<Wallet> {
    let params = simnet_params();
    let db_path = dir.join("wallet.redb");
    let store = OpenOptions::new()
        .create(&db_path)
        .expect("create wallet store");
    let seed = [0x55u8; 32];
    purse_wallet::create(
        &store,
        &params,
        PUB_PASS,
        PRIV_PASS,
        Some(&seed),
        &mut OsRandom,
        &Limits::DEFAULT,
    )
    .expect("create wallet");
    let w = Wallet::open(
        Arc::new(store),
        params,
        PUB_PASS,
        WalletConfig {
            gap_limit: 20,
            account_gap_limit: 10,
            relay_fee: Amount(10_000),
            ..WalletConfig::default()
        },
        Box::new(OsRandom),
        Limits::DEFAULT,
    )
    .expect("open wallet");
    Arc::new(w)
}

fn post_rpc(addr: SocketAddr, method: &str, params_json: &str) -> Value {
    let body = format!(r#"{{"jsonrpc":"1.0","id":1,"method":"{method}","params":{params_json}}}"#);
    let req = format!(
        "POST / HTTP/1.1\r\nHost: {addr}\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n{body}",
        body.len()
    );
    let mut s = TcpStream::connect(addr).expect("connect tcp");
    s.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
    s.write_all(req.as_bytes()).expect("write http");
    let mut buf = Vec::new();
    let _ = s.read_to_end(&mut buf);
    let raw = String::from_utf8_lossy(&buf);
    let (_, resp_body) = raw.split_once("\r\n\r\n").expect("http response split");
    serde_json::from_str(resp_body.trim())
        .unwrap_or_else(|e| panic!("invalid JSON for {method}: {e}\nbody: {resp_body}"))
}

fn ok_result(addr: SocketAddr, method: &str, params_json: &str) -> Value {
    let v = post_rpc(addr, method, params_json);
    assert!(
        v["error"].is_null(),
        "expected ok for {method}({params_json}), got error: {}",
        v["error"]
    );
    v["result"].clone()
}

fn err_code(addr: SocketAddr, method: &str, params_json: &str) -> (i64, String) {
    let v = post_rpc(addr, method, params_json);
    assert!(
        !v["error"].is_null(),
        "expected error for {method}({params_json}), got result: {}",
        v["result"]
    );
    (
        v["error"]["code"].as_i64().unwrap(),
        v["error"]["message"].as_str().unwrap().to_string(),
    )
}

fn sample_cfilter_bytes() -> Vec<u8> {
    let elem: &[u8] = &[0x76, 0xa9, 0x14, 0x01, 0x02, 0x03];
    FilterV2::new(19, 784_931, [0u8; 16], &[elem])
        .expect("sample filter")
        .bytes()
        .to_vec()
}

fn base64_encode_std(data: &[u8]) -> String {
    const TABLE: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::new();
    let mut i = 0;
    while i + 3 <= data.len() {
        let n = ((data[i] as u32) << 16) | ((data[i + 1] as u32) << 8) | (data[i + 2] as u32);
        out.push(TABLE[((n >> 18) & 63) as usize] as char);
        out.push(TABLE[((n >> 12) & 63) as usize] as char);
        out.push(TABLE[((n >> 6) & 63) as usize] as char);
        out.push(TABLE[(n & 63) as usize] as char);
        i += 3;
    }
    match data.len() - i {
        1 => {
            let n = (data[i] as u32) << 16;
            out.push(TABLE[((n >> 18) & 63) as usize] as char);
            out.push(TABLE[((n >> 12) & 63) as usize] as char);
            out.push('=');
            out.push('=');
        }
        2 => {
            let n = ((data[i] as u32) << 16) | ((data[i + 1] as u32) << 8);
            out.push(TABLE[((n >> 18) & 63) as usize] as char);
            out.push(TABLE[((n >> 12) & 63) as usize] as char);
            out.push(TABLE[((n >> 6) & 63) as usize] as char);
            out.push('=');
        }
        _ => {}
    }
    out
}

fn make_header(prev: Hash, height: u32, timestamp: u32, bits: u32) -> BlockHeader {
    BlockHeader {
        version: 9,
        prev_block: prev,
        merkle_root: Hash::from([height as u8; 32]),
        stake_root: Hash::ZERO,
        vote_bits: 1,
        final_state: [0x11; 6],
        voters: 5,
        fresh_stake: 1,
        revocations: 0,
        pool_size: 100,
        bits,
        sbits: 2_0000_0000,
        height,
        size: 512,
        timestamp,
        nonce: height + 7,
        extra_data: [0x22; 32],
        stake_version: 12,
    }
}

fn make_coinbase(addr: &Address, value: i64, height: u32) -> MsgTx {
    let (_, pk_script) = addr.payment_script();
    MsgTx {
        ser_type: TxSerializeType::Full,
        version: 1,
        tx_in: vec![TxIn {
            previous_out_point: OutPoint {
                hash: Hash::ZERO,
                index: u32::MAX,
                tree: 0,
            },
            sequence: u32::MAX,
            value_in: value,
            block_height: 0,
            block_index: u32::MAX,
            signature_script: height.to_le_bytes().to_vec(),
        }],
        tx_out: vec![
            TxOut {
                value: 0,
                version: 0,
                pk_script: vec![
                    dcroxide_txscript::OP_RETURN,
                    0x0c,
                    0,
                    0,
                    0,
                    0,
                    0,
                    0,
                    0,
                    0,
                    0,
                    0,
                    0,
                    0,
                ],
            },
            TxOut {
                value,
                version: 0,
                pk_script,
            },
        ],
        lock_time: 0,
        expiry: 0,
    }
}

fn make_regular_tx(outputs: Vec<(i64, Vec<u8>)>, nonce: u32) -> MsgTx {
    let total_out: i64 = outputs.iter().map(|(v, _)| *v).sum();
    MsgTx {
        ser_type: TxSerializeType::Full,
        version: 1,
        tx_in: vec![TxIn {
            previous_out_point: OutPoint {
                hash: Hash::from([nonce as u8; 32]),
                index: nonce,
                tree: 0,
            },
            sequence: u32::MAX,
            value_in: total_out + 10_000,
            block_height: 0,
            block_index: 0,
            signature_script: vec![0x51],
        }],
        tx_out: outputs
            .into_iter()
            .map(|(value, pk_script)| TxOut {
                value,
                version: 0,
                pk_script,
            })
            .collect(),
        lock_time: nonce,
        expiry: 0,
    }
}

fn make_coinjoin_tx(addr_savings: &Address, foreign_a: &Address, foreign_b: &Address) -> MsgTx {
    let (_, s0) = addr_savings.payment_script();
    let (_, s1) = foreign_a.payment_script();
    let (_, s2) = foreign_b.payment_script();
    let denom = 1_0000_0000_i64;
    MsgTx {
        ser_type: TxSerializeType::Full,
        version: 1,
        tx_in: (0u32..3)
            .map(|i| TxIn {
                previous_out_point: OutPoint {
                    hash: Hash::from([0x70 + i as u8; 32]),
                    index: i,
                    tree: 0,
                },
                sequence: u32::MAX,
                value_in: denom + 5_000,
                block_height: 1,
                block_index: i,
                signature_script: vec![],
            })
            .collect(),
        tx_out: vec![
            TxOut {
                value: denom,
                version: 0,
                pk_script: s0,
            },
            TxOut {
                value: denom,
                version: 0,
                pk_script: s1,
            },
            TxOut {
                value: denom,
                version: 0,
                pk_script: s2,
            },
        ],
        lock_time: 77,
        expiry: 0,
    }
}

fn make_ticket_tx(vote_addr: &Address, commit_addr: &Address, price: i64, nonce: u32) -> MsgTx {
    let (_, p2pkh) = vote_addr.payment_script();
    let mut sstx_pk = vec![dcroxide_txscript::OP_SSTX];
    sstx_pk.extend_from_slice(&p2pkh);

    let mut commit_data = Vec::with_capacity(30);
    commit_data.extend_from_slice(commit_addr.hash160().expect("p2pkh"));
    commit_data.extend_from_slice(&price.to_le_bytes());
    commit_data.extend_from_slice(&0u16.to_le_bytes());
    let mut commit_script = vec![dcroxide_txscript::OP_RETURN, 30];
    commit_script.extend_from_slice(&commit_data);

    let (_, change_p2pkh) = commit_addr.payment_script();
    let mut change_pk = vec![dcroxide_txscript::OP_SSTXCHANGE];
    change_pk.extend_from_slice(&change_p2pkh);

    MsgTx {
        ser_type: TxSerializeType::Full,
        version: 1,
        tx_in: vec![TxIn {
            previous_out_point: OutPoint {
                hash: Hash::from([0xcd; 32]),
                index: nonce,
                tree: 0,
            },
            sequence: u32::MAX,
            value_in: price + 50_000,
            block_height: 1,
            block_index: 0,
            signature_script: vec![],
        }],
        tx_out: vec![
            TxOut {
                value: price,
                version: 0,
                pk_script: sstx_pk,
            },
            TxOut {
                value: 0,
                version: 0,
                pk_script: commit_script,
            },
            TxOut {
                value: 40_000,
                version: 0,
                pk_script: change_pk,
            },
        ],
        lock_time: 0,
        expiry: 0,
    }
}

/// Minimal mock [`NetworkBackend`] for testing `getblock`, `getblockheader`,
/// `gettxout`, and `syncstatus` in non-passthrough mode.
struct MockBackend {
    blocks_by_hash: std::sync::Mutex<std::collections::HashMap<Hash, MsgBlock>>,
    synced_state: std::sync::Mutex<(bool, i32)>,
}

impl MockBackend {
    fn new(synced: bool, target_height: i32) -> Self {
        Self {
            blocks_by_hash: std::sync::Mutex::new(std::collections::HashMap::new()),
            synced_state: std::sync::Mutex::new((synced, target_height)),
        }
    }

    fn insert_block(&self, blk: MsgBlock) {
        let h = blk.header.block_hash();
        self.blocks_by_hash.lock().unwrap().insert(h, blk);
    }

    fn set_synced(&self, synced: bool, target_height: i32) {
        *self.synced_state.lock().unwrap() = (synced, target_height);
    }
}

impl NetworkBackend for MockBackend {
    fn blocks(
        &self,
        _ctx: &Ctx,
        block_hashes: &[Hash],
    ) -> Result<Vec<MsgBlock>, purse_errors::AnyError> {
        let map = self.blocks_by_hash.lock().unwrap();
        let mut out = Vec::new();
        for h in block_hashes {
            if let Some(b) = map.get(h) {
                out.push(b.clone());
            }
        }
        Ok(out)
    }

    fn cfilters_v2(
        &self,
        _ctx: &Ctx,
        _block_hashes: &[Hash],
    ) -> Result<Vec<FilterProof>, purse_errors::AnyError> {
        Ok(Vec::new())
    }

    fn publish_transactions(
        &self,
        _ctx: &Ctx,
        _txs: &[MsgTx],
    ) -> Result<(), purse_errors::AnyError> {
        Ok(())
    }

    fn publish_mix_messages(
        &self,
        _ctx: &Ctx,
        _msgs: &[MixMessage],
    ) -> Result<(), purse_errors::AnyError> {
        Ok(())
    }

    fn load_tx_filter(
        &self,
        _ctx: &Ctx,
        _reload: bool,
        _addrs: &[Address],
        _outpoints: &[OutPoint],
    ) -> Result<(), purse_errors::AnyError> {
        Ok(())
    }

    fn rescan(
        &self,
        _ctx: &Ctx,
        _blocks: &[Hash],
        _save: &mut RescanSave<'_>,
    ) -> Result<(), purse_errors::AnyError> {
        Ok(())
    }

    fn stake_difficulty(&self, _ctx: &Ctx) -> Result<Amount, purse_errors::AnyError> {
        Ok(Amount(2_0000_0000))
    }

    fn synced(&self, _ctx: &Ctx) -> (bool, i32) {
        *self.synced_state.lock().unwrap()
    }

    fn wrap_context(&self, ctx: &Ctx) -> (Ctx, purse_ctx::Cancel) {
        ctx.with_cancel()
    }
}

/// Mock `dcrd` passthrough caller testing `getinfo`, `getblockheader`,
/// `getblock`, `gettxout`, `getpeerinfo`, `walletinfo` ping, `getstakeinfo`
/// precise (`getrawmempool`), and `gettickets` (`existslivetickets`).
struct MockDcrd {
    ping_ok: bool,
    live_bitset_hex: String,
    mempool_tickets_json: String,
}

impl PassthroughCaller for MockDcrd {
    fn call_raw(
        &self,
        _ctx: &Ctx,
        method: &str,
        _raw_params: &[String],
    ) -> Result<String, PassthroughError> {
        match method {
            "ping" => {
                if self.ping_ok {
                    Ok("null".to_string())
                } else {
                    Err(PassthroughError::Rpc {
                        code: -1,
                        message: "ping failed".to_string(),
                    })
                }
            }
            "getinfo" => Ok(
                r#"{"version":2010700,"protocolversion":12,"blocks":99,"timeoffset":3,"connections":8,"proxy":"127.0.0.1:9050","difficulty":1.5,"testnet":false,"relayfee":0.0001,"errors":"none","txindex":true}"#
                    .to_string(),
            ),
            "getblockheader" => Ok(r#"{"passthrough_header":true}"#.to_string()),
            "getblock" => Ok(r#"{"passthrough_block":true}"#.to_string()),
            "gettxout" => Ok(r#"{"passthrough_txout":true}"#.to_string()),
            "getpeerinfo" => Ok(r#"[{"id":99,"addr":"10.0.0.1:18555"}]"#.to_string()),
            "getrawmempool" => Ok(self.mempool_tickets_json.clone()),
            "existslivetickets" => Ok(format!(r#""{}""#, self.live_bitset_hex)),
            other => Err(PassthroughError::Rpc {
                code: -32601,
                message: format!("unknown mock dcrd method {other}"),
            }),
        }
    }
}

fn connect_block_with_txs(
    w: &Wallet,
    header: &BlockHeader,
    txs: &[&MsgTx],
    received: i64,
    own_tickets: &[Hash],
) {
    let bh = header.block_hash();
    let bh32 = Hash32(bh.0);
    let hbytes = HeaderBytes(header.serialize());
    let cf = sample_cfilter_bytes();
    w.store()
        .update(|tx| -> Result<(), purse_errors::AnyError> {
            w.tx_store()
                .extend_main_chain(tx, &hbytes, &bh32, Some(&cf))?;
            let meta = w.tx_store().get_block_meta_for_hash(tx, &bh32)?;
            for &msg in txs {
                let rec = TxRecord::from_msg_tx(msg.clone(), received)?;
                w.tx_store().insert_mined_tx(tx, &rec, &bh32)?;
                for (vout_idx, out) in msg.tx_out.iter().enumerate() {
                    let (_, addrs) = dcroxide_txscript::stdscript::extract_addrs(
                        out.version,
                        &out.pk_script,
                        w.chain_params(),
                    );
                    if let Some(a) = addrs.first()
                        && let Ok(acct) = w.manager().addr_account(tx, a)
                    {
                        w.tx_store().add_credit(
                            tx,
                            &rec,
                            Some(&meta),
                            vout_idx as u32,
                            false,
                            acct,
                        )?;
                    }
                }
            }
            for th in own_tickets {
                w.tx_store().own_ticket(tx, &Hash32(th.0))?;
            }
            Ok(())
        })
        .expect("connect block with txs");
}

#[test]
fn unloaded_wallet_and_verifymessage_without_wallet() {
    let src = Arc::new(StaticWalletSource::new(None));
    let lis = bind_ephemeral();
    let srv = Server::start(
        Ctx::background(),
        ServerConfig::new(simnet_params()),
        src,
        vec![lis],
    )
    .expect("start server");
    let addr = srv.listen_addrs()[0];

    // Wallet-requiring read methods fail with errUnloadedWallet (-4).
    for (m, p) in [
        ("getbalance", "[]"),
        ("getbestblock", "[]"),
        ("getbestblockhash", "[]"),
        ("getblockcount", "[]"),
        ("getwalletfee", "[]"),
        ("disapprovepercent", "[]"),
        ("listaccounts", "[]"),
        ("listunspent", "[]"),
        ("walletinfo", "[]"),
        ("syncstatus", "[]"),
        ("getstakeinfo", "[]"),
        ("ticketinfo", "[]"),
        ("getvotechoices", "[]"),
        ("treasurypolicy", "[]"),
        ("tspendpolicy", "[]"),
        ("getcoinjoinsbyacct", "[]"),
        ("validatepredcp0005cf", "[]"),
    ] {
        let (code, msg) = err_code(addr, m, p);
        assert_eq!(code, -4, "{m} should fail with -4 when unloaded");
        assert!(msg.contains("wallet has not loaded"), "{m}: {msg}");
    }

    // verifymessage does NOT require a loaded wallet: create a temp wallet to
    // sign a real message, then verify it on the unloaded server!
    let dir = temp_test_dir("verify-unloaded");
    let w = simnet_test_wallet(&dir);
    w.unlock(PRIV_PASS, None).expect("unlock");
    let a = w
        .new_external_address(&Ctx::background(), 0, GapPolicy::Error)
        .expect("new ext addr")
        .address()
        .clone();
    let sig = w.sign_message("hello decred", &a).expect("sign message");
    let sig_b64 = base64_encode_std(&sig);

    let ok = ok_result(
        addr,
        "verifymessage",
        &format!(r#"["{}","{}","hello decred"]"#, a.encode(), sig_b64),
    );
    assert_eq!(ok, Value::Bool(true));

    // Wrong message -> false (not error).
    let bad_msg = ok_result(
        addr,
        "verifymessage",
        &format!(r#"["{}","{}","tampered"]"#, a.encode(), sig_b64),
    );
    assert_eq!(bad_msg, Value::Bool(false));

    // Non-P2PKH (P2SH) address -> -8 InvalidParameter.
    let p2sh = new_address_script_hash_v0(&[0x51], &simnet_params()).expect("p2sh");
    let (code, msg) = err_code(
        addr,
        "verifymessage",
        &format!(r#"["{}","{}","hello decred"]"#, p2sh.encode(), sig_b64),
    );
    assert_eq!(code, -8);
    assert!(msg.contains("secp256k1 pay-to-pubkey-hash"), "{msg}");

    // Invalid base64 -> -4.
    let (code, _) = err_code(
        addr,
        "verifymessage",
        &format!(r#"["{}","!!!notbase64!!!","hello"]"#, a.encode()),
    );
    assert_eq!(code, -4);

    srv.stop();
}

#[test]
fn wallet_read_handlers_full_sweep() {
    let dir = temp_test_dir("wallet-reads");
    let w = simnet_test_wallet(&dir);
    let ctx = Ctx::background();
    let params = simnet_params();

    w.unlock(PRIV_PASS, None).expect("unlock");
    let savings_acct = w.next_account(&ctx, b"savings").expect("create savings");
    assert_eq!(savings_acct, 1);

    // Protect "savings" with a per-account passphrase to test accountunlocked.
    w.set_account_passphrase(savings_acct, b"acct-secret")
        .expect("set account passphrase");

    let addr0 = w
        .new_external_address(&ctx, 0, GapPolicy::Error)
        .expect("addr0")
        .address()
        .clone();
    let addr1 = w
        .new_external_address(&ctx, 0, GapPolicy::Error)
        .expect("addr1")
        .address()
        .clone();
    let savings_addr = w
        .new_external_address(&ctx, savings_acct, GapPolicy::Error)
        .expect("savings addr")
        .address()
        .clone();
    let foreign_a = Address::PubKeyHashEcdsaSecp256k1V0 {
        net_id: params.pub_key_hash_addr_id,
        hash: [0x11; 20],
    };
    let foreign_b = Address::PubKeyHashEcdsaSecp256k1V0 {
        net_id: params.pub_key_hash_addr_id,
        hash: [0x22; 20],
    };

    // Import a 1-of-2 multisig redeem script into the "imported" account.
    let ka0 = w.known_address(&addr0).expect("ka0");
    let ka1 = w.known_address(&addr1).expect("ka1");
    let pk0 = ka0.pub_key().expect("pk0").to_vec();
    let pk1 = ka1.pub_key().expect("pk1").to_vec();
    let ms_script = multi_sig_script_v0(1, &[pk0.as_slice(), pk1.as_slice()]).expect("ms script");
    w.import_script(&ctx, &ms_script).expect("import script");
    let ms_addr = new_address_script_hash_v0(&ms_script, &params).expect("ms addr");

    // Start server before mining to check empty `listunspent` returns JSON `null` (OQ7 (a) / Q-B2).
    let src = Arc::new(StaticWalletSource::new(Some(Arc::clone(&w))));
    let lis = bind_ephemeral();
    let srv = Server::start(
        Ctx::background(),
        ServerConfig::new(params.clone()),
        src,
        vec![lis],
    )
    .expect("start server");
    let srv_addr = srv.listen_addrs()[0];

    let empty_unspent = ok_result(srv_addr, "listunspent", "[]");
    assert!(
        empty_unspent.is_null(),
        "empty listunspent must marshal as JSON null (OQ7 (a) / Q-B2), got: {empty_unspent}"
    );

    // Connect block 1 with:
    // - regular tx paying addr0 twice (2.0 DCR + 3.0 DCR -> reused for auditreuse!) and savings_addr (5.0 DCR)
    // - coinjoin tx paying savings_addr (1.0 DCR) + two foreign outputs (1.0 DCR each)
    let (_, pks0) = addr0.payment_script();
    let (_, pks_sav) = savings_addr.payment_script();
    let (_, pks1) = addr1.payment_script();
    let (_, pks_ms) = ms_addr.payment_script();

    let mined_tx = make_regular_tx(
        vec![
            (2_0000_0000, pks0.clone()),
            (3_0000_0000, pks0.clone()),
            (5_0000_0000, pks_sav.clone()),
            (1_0000_0000, pks_ms.clone()),
        ],
        10,
    );
    let cj_tx = make_coinjoin_tx(&savings_addr, &foreign_a, &foreign_b);
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_secs() as u32;
    let hdr1 = make_header(params.genesis_hash, 1, now - 60, params.pow_limit_bits);
    connect_block_with_txs(&w, &hdr1, &[&mined_tx, &cj_tx], (now - 60) as i64, &[]);

    // Record a multisig output in udb so getmultisigoutinfo succeeds.
    let ms_tx_hash = mined_tx.tx_hash();
    w.store()
        .update(|tx| -> Result<(), purse_errors::AnyError> {
            let rec = TxRecord::from_msg_tx(mined_tx.clone(), (now - 60) as i64)?;
            let bh32 = Hash32(hdr1.block_hash().0);
            let meta = w.tx_store().get_block_meta_for_hash(tx, &bh32)?;
            w.tx_store().add_multisig_out(tx, &rec, Some(&meta), 3)?;
            Ok(())
        })
        .expect("insert multisig out");

    // Add an unmined tx paying addr1 (4.0 DCR) for unconfirmed balance & mempool queries.
    let unmined_tx = make_regular_tx(vec![(4_0000_0000, pks1.clone())], 20);
    w.add_transaction_received(&ctx, &unmined_tx, now as i64)
        .expect("add unmined tx");

    // Lock one outpoint for listlockunspent.
    w.lock_outpoint(&ms_tx_hash, 0);

    // 1. accountaddressindex
    assert_eq!(
        ok_result(srv_addr, "accountaddressindex", r#"["default",0]"#),
        Value::from(2)
    );
    assert_eq!(
        ok_result(srv_addr, "accountaddressindex", r#"["default",1]"#),
        Value::from(0)
    );
    assert_eq!(
        err_code(srv_addr, "accountaddressindex", r#"["default",9]"#).0,
        -8
    );
    assert_eq!(
        err_code(srv_addr, "accountaddressindex", r#"["missing",0]"#).0,
        -11
    );

    // 2. accountunlocked
    let au_def = ok_result(srv_addr, "accountunlocked", r#"["default"]"#);
    assert_eq!(au_def["encrypted"], Value::Bool(false));
    assert!(au_def.get("unlocked").is_none());
    w.lock_account(savings_acct).expect("lock savings");
    let au_sav_locked = ok_result(srv_addr, "accountunlocked", r#"["savings"]"#);
    assert_eq!(au_sav_locked["encrypted"], Value::Bool(true));
    assert_eq!(au_sav_locked["unlocked"], Value::Bool(false));
    w.unlock_account(savings_acct, b"acct-secret")
        .expect("unlock savings");
    let au_sav_unlocked = ok_result(srv_addr, "accountunlocked", r#"["savings"]"#);
    assert_eq!(au_sav_unlocked["encrypted"], Value::Bool(true));
    assert_eq!(au_sav_unlocked["unlocked"], Value::Bool(true));

    // 3. getaccount & getaccountaddress & getaddressesbyaccount
    assert_eq!(
        ok_result(
            srv_addr,
            "getaccount",
            &format!(r#"["{}"]"#, addr0.encode())
        ),
        Value::from("default")
    );
    assert_eq!(
        ok_result(
            srv_addr,
            "getaccount",
            &format!(r#"["{}"]"#, savings_addr.encode())
        ),
        Value::from("savings")
    );
    assert_eq!(
        err_code(
            srv_addr,
            "getaccount",
            &format!(r#"["{}"]"#, foreign_a.encode())
        )
        .0,
        -4
    );
    let cur_addr = ok_result(srv_addr, "getaccountaddress", r#"["default"]"#);
    assert!(cur_addr.as_str().unwrap().starts_with('S'));

    let def_addrs = ok_result(srv_addr, "getaddressesbyaccount", r#"["default"]"#);
    let def_arr = def_addrs.as_array().unwrap();
    assert_eq!(def_arr.len(), 2);
    assert_eq!(def_arr[0].as_str().unwrap(), addr0.encode());
    assert_eq!(def_arr[1].as_str().unwrap(), addr1.encode());

    let imp_addrs = ok_result(srv_addr, "getaddressesbyaccount", r#"["imported"]"#);
    assert_eq!(imp_addrs.as_array().unwrap().len(), 1);
    assert_eq!(imp_addrs[0].as_str().unwrap(), ms_addr.encode());

    // 4. getmasterpubkey
    let xpub_def = ok_result(srv_addr, "getmasterpubkey", "[]");
    let xpub_sav = ok_result(srv_addr, "getmasterpubkey", r#"["savings"]"#);
    assert!(xpub_def.as_str().unwrap().starts_with("spub"));
    assert!(xpub_sav.as_str().unwrap().starts_with("spub"));
    assert_ne!(xpub_def, xpub_sav);

    // 5. listaccounts (deterministic sorted keys)
    let accts = ok_result(srv_addr, "listaccounts", "[1]");
    let keys: Vec<&str> = accts
        .as_object()
        .unwrap()
        .keys()
        .map(String::as_str)
        .collect();
    let mut sorted_keys = keys.clone();
    sorted_keys.sort_unstable();
    assert_eq!(keys, sorted_keys);
    assert_eq!(accts["default"].as_f64().unwrap(), 5.0);
    assert_eq!(accts["savings"].as_f64().unwrap(), 6.0);

    // 6. validateaddress (invalid, own P2PKH, foreign P2PKH, imported P2SH multisig)
    let va_inv = ok_result(srv_addr, "validateaddress", r#"["not-an-address"]"#);
    assert_eq!(va_inv["isvalid"], Value::Bool(false));
    assert_eq!(va_inv["script"], Value::from("nonstandard"));

    let va_mine = ok_result(
        srv_addr,
        "validateaddress",
        &format!(r#"["{}"]"#, addr0.encode()),
    );
    assert_eq!(va_mine["isvalid"], Value::Bool(true));
    assert_eq!(va_mine["ismine"], Value::Bool(true));
    assert_eq!(va_mine["account"], Value::from("default"));
    assert_eq!(va_mine["accountn"], Value::from(0));
    assert_eq!(va_mine["branch"], Value::from(0));
    assert_eq!(va_mine["index"], Value::from(0));
    assert!(va_mine["pubkey"].as_str().unwrap().len() == 66);

    let va_foreign = ok_result(
        srv_addr,
        "validateaddress",
        &format!(r#"["{}"]"#, foreign_a.encode()),
    );
    assert_eq!(va_foreign["isvalid"], Value::Bool(true));
    assert!(va_foreign.get("ismine").is_none());

    let va_ms = ok_result(
        srv_addr,
        "validateaddress",
        &format!(r#"["{}"]"#, ms_addr.encode()),
    );
    assert_eq!(va_ms["isvalid"], Value::Bool(true));
    assert_eq!(va_ms["ismine"], Value::Bool(true));
    assert_eq!(va_ms["isscript"], Value::Bool(true));
    assert_eq!(va_ms["script"], Value::from("multisig"));
    assert_eq!(va_ms["sigsrequired"], Value::from(1));
    assert_eq!(va_ms["addresses"].as_array().unwrap().len(), 2);

    // 7. getbalance & getunconfirmedbalance
    let bal_all = ok_result(srv_addr, "getbalance", r#"["*",1]"#);
    assert_eq!(
        bal_all["blockhash"],
        Value::from(hdr1.block_hash().to_string())
    );
    assert_eq!(bal_all["totalspendable"].as_f64().unwrap(), 12.0);
    assert_eq!(bal_all["totalunconfirmed"].as_f64().unwrap(), 4.0);
    let bal_sav = ok_result(srv_addr, "getbalance", r#"["savings",1]"#);
    assert_eq!(bal_sav["balances"].as_array().unwrap().len(), 1);
    assert_eq!(bal_sav["balances"][0]["spendable"].as_f64().unwrap(), 6.0);
    assert!(bal_sav.get("totalspendable").is_none());
    assert_eq!(err_code(srv_addr, "getbalance", r#"["*",-1]"#).0, -8);

    let unconf_def = ok_result(srv_addr, "getunconfirmedbalance", "[]");
    assert_eq!(unconf_def.as_f64().unwrap(), 4.0);
    let unconf_sav = ok_result(srv_addr, "getunconfirmedbalance", r#"["savings"]"#);
    assert_eq!(unconf_sav.as_f64().unwrap(), 0.0);

    // 8. getreceivedbyaccount (QK-0197 lookup by account_number) & getreceivedbyaddress
    assert_eq!(
        ok_result(srv_addr, "getreceivedbyaccount", r#"["default",1]"#)
            .as_f64()
            .unwrap(),
        5.0
    );
    assert_eq!(
        ok_result(srv_addr, "getreceivedbyaccount", r#"["savings",1]"#)
            .as_f64()
            .unwrap(),
        6.0
    );
    assert_eq!(
        ok_result(srv_addr, "getreceivedbyaccount", r#"["imported",1]"#)
            .as_f64()
            .unwrap(),
        1.0
    );
    assert_eq!(
        ok_result(
            srv_addr,
            "getreceivedbyaddress",
            &format!(r#"["{}",1]"#, addr0.encode())
        )
        .as_f64()
        .unwrap(),
        5.0
    );

    // 9. listreceivedbyaccount & listreceivedbyaddress
    let rba = ok_result(srv_addr, "listreceivedbyaccount", "[1]");
    assert!(rba.as_array().unwrap().len() >= 3);
    let rbaddr = ok_result(srv_addr, "listreceivedbyaddress", "[1]");
    let rbaddr_arr = rbaddr.as_array().unwrap();
    let addr_strs: Vec<&str> = rbaddr_arr
        .iter()
        .map(|x| x["address"].as_str().unwrap())
        .collect();
    let mut sorted_addr_strs = addr_strs.clone();
    sorted_addr_strs.sort_unstable();
    assert_eq!(addr_strs, sorted_addr_strs);

    // 10. listunspent (non-empty) & listlockunspent
    let unspent = ok_result(srv_addr, "listunspent", "[1,9999999]");
    assert!(unspent.as_array().unwrap().len() >= 3);
    let locked = ok_result(srv_addr, "listlockunspent", "[]");
    let locked_arr = locked.as_array().unwrap();
    assert_eq!(locked_arr.len(), 1);
    assert_eq!(locked_arr[0]["txid"], Value::from(ms_tx_hash.to_string()));
    assert_eq!(locked_arr[0]["vout"], Value::from(0));

    // 11. getmultisigoutinfo
    let mso = ok_result(
        srv_addr,
        "getmultisigoutinfo",
        &format!(r#"["{}",3]"#, ms_tx_hash),
    );
    assert_eq!(mso["address"], Value::from(ms_addr.encode()));
    assert_eq!(mso["m"], Value::from(1));
    assert_eq!(mso["n"], Value::from(2));
    assert_eq!(mso["amount"].as_f64().unwrap(), 1.0);
    assert_eq!(mso["spent"], Value::Bool(false));
    assert_eq!(mso["blockheight"], Value::from(1));
    assert_eq!(mso["pubkeys"].as_array().unwrap().len(), 2);

    // 12. gettransaction (OQ7 (a) Q11: type == "", walletconflicts == [])
    let gt = ok_result(
        srv_addr,
        "gettransaction",
        &format!(r#"["{}"]"#, ms_tx_hash),
    );
    assert_eq!(gt["txid"], Value::from(ms_tx_hash.to_string()));
    assert_eq!(gt["confirmations"], Value::from(1));
    assert_eq!(gt["type"], Value::from(""));
    assert_eq!(gt["walletconflicts"], Value::Array(vec![]));
    assert!(!gt["details"].as_array().unwrap().is_empty());
    assert_eq!(
        err_code(
            srv_addr,
            "gettransaction",
            r#"["0000000000000000000000000000000000000000000000000000000000000001"]"#
        )
        .0,
        -5
    );

    // 13. listtransactions, listalltransactions, listaddresstransactions, listsinceblock
    let lt = ok_result(srv_addr, "listtransactions", r#"["*",10,0]"#);
    assert!(!lt.as_array().unwrap().is_empty());
    assert_eq!(
        ok_result(srv_addr, "listtransactions", r#"["*",0,0]"#),
        Value::Array(vec![])
    );
    assert_eq!(
        err_code(srv_addr, "listtransactions", r#"["default"]"#).0,
        -4
    );

    let lat = ok_result(srv_addr, "listalltransactions", "[]");
    assert!(!lat.as_array().unwrap().is_empty());
    assert_eq!(
        err_code(srv_addr, "listalltransactions", r#"["default"]"#).0,
        -8
    );

    let laddr = ok_result(
        srv_addr,
        "listaddresstransactions",
        &format!(r#"[["{}"]]"#, addr0.encode()),
    );
    assert!(!laddr.as_array().unwrap().is_empty());
    assert_eq!(
        err_code(
            srv_addr,
            "listaddresstransactions",
            &format!(r#"[["{}"],"default"]"#, addr0.encode())
        )
        .0,
        -8
    );

    let lsb = ok_result(
        srv_addr,
        "listsinceblock",
        &format!(r#"["{}",1]"#, params.genesis_hash),
    );
    assert_eq!(lsb["lastblock"], Value::from(hdr1.block_hash().to_string()));
    assert!(!lsb["transactions"].as_array().unwrap().is_empty());
    assert_eq!(err_code(srv_addr, "listsinceblock", r#"[null,0]"#).0, -8);

    // 14. auditreuse (addr0 received 2 outputs in mined_tx)
    let reuse = ok_result(srv_addr, "auditreuse", "[]");
    let reuse_ops = reuse[&addr0.encode()].as_array().unwrap();
    assert_eq!(reuse_ops.len(), 2);
    let reuse_future = ok_result(srv_addr, "auditreuse", "[10]");
    assert!(reuse_future.as_object().unwrap().is_empty());

    // 15. getcoinjoinsbyacct (savings got 1 coinjoin output)
    let cj = ok_result(srv_addr, "getcoinjoinsbyacct", "[]");
    assert_eq!(cj["savings"], Value::from(1));

    srv.stop();
}

#[test]
fn chain_status_staking_and_policy_read_handlers() {
    let dir = temp_test_dir("chain-stake-reads");
    let w = simnet_test_wallet(&dir);
    let ctx = Ctx::background();
    let params = simnet_params();

    w.unlock(PRIV_PASS, None).expect("unlock");
    let vote_addr = w
        .new_external_address(&ctx, 0, GapPolicy::Error)
        .expect("vote addr")
        .address()
        .clone();
    let commit_addr = w
        .new_external_address(&ctx, 0, GapPolicy::Error)
        .expect("commit addr")
        .address()
        .clone();

    // Connect blocks 1 and 2, with a coinbase + regular tx in block 1 and an
    // immature ticket in block 2 (plus VSP record + agenda choices + treasury/tspend policies).
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_secs() as u32;
    let cb1 = make_coinbase(&commit_addr, 30_0000_0000, 1);
    let (_, pks_commit) = commit_addr.payment_script();
    let reg1 = make_regular_tx(vec![(2_5000_0000, pks_commit)], 31);
    let hdr1 = make_header(params.genesis_hash, 1, now - 120, params.pow_limit_bits);
    connect_block_with_txs(&w, &hdr1, &[&cb1, &reg1], (now - 120) as i64, &[]);

    let ticket_tx = make_ticket_tx(&vote_addr, &commit_addr, 2_0000_0000, 1);
    let ticket_hash = ticket_tx.tx_hash();
    let hdr2 = make_header(hdr1.block_hash(), 2, now - 60, params.pow_limit_bits);
    connect_block_with_txs(&w, &hdr2, &[&ticket_tx], (now - 60) as i64, &[ticket_hash]);

    // Record VSP host for the ticket.
    w.store()
        .update(|tx| -> Result<(), purse_errors::AnyError> {
            let vsp_rec = VspTicket {
                fee_hash: Hash32([0x99; 32]),
                fee_tx_status: 2,
                vsp_host_id: 0,
                host: b"https://vsp.example".to_vec(),
                pub_key: vec![0x02; 33],
            };
            let _ = set_vsp_ticket(tx, &Hash32(ticket_hash.0), &vsp_rec)?;
            Ok(())
        })
        .expect("set vsp ticket");

    // Set treasury key policy, cached tspend + tspend policy, disapprove percent, voting flags.
    let pikey = [0x02u8; 33];
    let pikey_hex = pikey.iter().map(|b| format!("{b:02x}")).collect::<String>();
    w.set_treasury_key_policy(&pikey, TREASURY_VOTE_YES, None)
        .expect("set treasury policy");
    let tspend_tx = MsgTx {
        ser_type: TxSerializeType::Full,
        version: 3,
        tx_in: vec![],
        tx_out: vec![],
        lock_time: 0,
        expiry: 1000,
    };
    let tspend_hash = tspend_tx.tx_hash();
    w.add_tspend(tspend_tx).expect("cache tspend");
    w.set_tspend_policy(&tspend_hash, TREASURY_VOTE_NO, None)
        .expect("set tspend policy");
    w.set_disapprove_percent(42);
    w.set_voting_enabled(true);
    w.set_manual_tickets(true);

    // Attach MockBackend for SPV/local chain tests.
    let backend = Arc::new(MockBackend::new(true, 2));
    backend.insert_block(MsgBlock {
        header: hdr1,
        transactions: vec![cb1.clone(), reg1.clone()],
        stransactions: vec![],
    });
    // Empty-transactions block at hdr2 to test ADR-0012 Rule 2 (Q38) guard!
    backend.insert_block(MsgBlock {
        header: hdr2,
        transactions: vec![],
        stransactions: vec![ticket_tx.clone()],
    });
    w.set_network_backend(Some(Arc::clone(&backend) as Arc<dyn NetworkBackend>));

    let peers = vec![
        SpvPeerInfo {
            id: 2,
            addr: "198.51.100.2:18555".to_string(),
            addr_local: "127.0.0.1:40002".to_string(),
            services: 1,
            version: 11,
            sub_ver: "/dcrd:2.1.7/".to_string(),
            starting_height: 2,
            ban_score: 0,
        },
        SpvPeerInfo {
            id: 1,
            addr: "198.51.100.1:18555".to_string(),
            addr_local: "127.0.0.1:40001".to_string(),
            services: 1,
            version: 11,
            sub_ver: "/dcrd:2.1.7/".to_string(),
            starting_height: 2,
            ban_score: 0,
        },
    ];
    let src = Arc::new(StaticWalletSource::new(Some(Arc::clone(&w))).with_spv_peers(peers));
    let mut cfg = ServerConfig::new(params.clone());
    cfg.vsp_host = "https://vsp.example".to_string();
    let lis = bind_ephemeral();
    let srv = Server::start(Ctx::background(), cfg, src, vec![lis]).expect("start spv server");
    let addr = srv.listen_addrs()[0];

    // 1. getbestblock / getbestblockhash / getblockcount / getblockhash
    let bb = ok_result(addr, "getbestblock", "[]");
    assert_eq!(bb["hash"], Value::from(hdr2.block_hash().to_string()));
    assert_eq!(bb["height"], Value::from(2));
    assert_eq!(
        ok_result(addr, "getbestblockhash", "[]"),
        Value::from(hdr2.block_hash().to_string())
    );
    assert_eq!(ok_result(addr, "getblockcount", "[]"), Value::from(2));
    assert_eq!(
        ok_result(addr, "getblockhash", "[1]"),
        Value::from(hdr1.block_hash().to_string())
    );

    // 2. getblockheader (non-verbose hex + verbose JSON)
    let hdr1_hex = ok_result(
        addr,
        "getblockheader",
        &format!(r#"["{}",false]"#, hdr1.block_hash()),
    );
    assert_eq!(hdr1_hex.as_str().unwrap().len(), 180 * 2);
    let hdr1_v = ok_result(
        addr,
        "getblockheader",
        &format!(r#"["{}",true]"#, hdr1.block_hash()),
    );
    assert_eq!(hdr1_v["height"], Value::from(1));
    assert_eq!(hdr1_v["confirmations"], Value::from(2));
    assert_eq!(
        hdr1_v["nextblockhash"],
        Value::from(hdr2.block_hash().to_string())
    );
    assert_eq!(hdr1_v["difficulty"].as_f64().unwrap(), 1.0);

    // 3. getblock (hex, verbose tx hashes, verbose rawtx, and Q38 empty transactions guard)
    let blk1_hex = ok_result(
        addr,
        "getblock",
        &format!(r#"["{}",false]"#, hdr1.block_hash()),
    );
    assert!(!blk1_hex.as_str().unwrap().is_empty());

    let blk1_v = ok_result(
        addr,
        "getblock",
        &format!(r#"["{}",true,false]"#, hdr1.block_hash()),
    );
    assert_eq!(blk1_v["tx"].as_array().unwrap().len(), 2);
    assert_eq!(blk1_v["tx"][0], Value::from(cb1.tx_hash().to_string()));

    let blk1_vtx = ok_result(
        addr,
        "getblock",
        &format!(r#"["{}",true,true]"#, hdr1.block_hash()),
    );
    let rawtx = blk1_vtx["rawtx"].as_array().unwrap();
    assert_eq!(rawtx.len(), 2);
    // Coinbase vin uses custom marshal_vin ("coinbase", no "txid").
    assert!(rawtx[0]["vin"][0].get("coinbase").is_some());
    assert!(rawtx[0]["vin"][0].get("txid").is_none());
    // Regular tx vin uses standard outpoint shape ("txid", "scriptSig").
    assert!(rawtx[1]["vin"][0].get("txid").is_some());
    assert!(rawtx[1]["vin"][0].get("scriptSig").is_some());

    // Q38: empty blk.transactions returns -32603 instead of panicking.
    let (q38_code, q38_msg) = err_code(
        addr,
        "getblock",
        &format!(r#"["{}",true]"#, hdr2.block_hash()),
    );
    assert_eq!(q38_code, -32603);
    assert!(q38_msg.contains("no regular transactions"), "{q38_msg}");

    // 4. gettxout (unspent mined, missing -> null, invalid tree -> -8)
    let txo = ok_result(
        addr,
        "gettxout",
        &format!(r#"["{}",0,{},true]"#, reg1.tx_hash(), TX_TREE_REGULAR),
    );
    assert_eq!(txo["value"].as_f64().unwrap(), 2.5);
    assert_eq!(txo["confirmations"], Value::from(2));
    assert_eq!(txo["coinbase"], Value::Bool(false));

    let txo_missing = ok_result(
        addr,
        "gettxout",
        &format!(r#"["{}",99,0,true]"#, reg1.tx_hash()),
    );
    assert!(txo_missing.is_null());
    assert_eq!(
        err_code(addr, "gettxout", &format!(r#"["{}",0,5]"#, reg1.tx_hash())).0,
        -8
    );

    // 5. getcfilterv2 & validatepredcp0005cf
    let cf = ok_result(
        addr,
        "getcfilterv2",
        &format!(r#"["{}"]"#, hdr1.block_hash()),
    );
    assert_eq!(cf["blockhash"], Value::from(hdr1.block_hash().to_string()));
    assert!(!cf["filter"].as_str().unwrap().is_empty());
    assert_eq!(cf["key"].as_str().unwrap().len(), 32);
    let (cf_code, cf_msg) = err_code(addr, "validatepredcp0005cf", "[]");
    assert_eq!(cf_code, -4);
    assert!(
        cf_msg.contains("does not have pre-DCP0005 cfilters"),
        "{cf_msg}"
    );

    // 6. getinfo, walletinfo, getwalletfee, disapprovepercent, getpeerinfo
    let gi = ok_result(addr, "getinfo", "[]");
    assert_eq!(gi["blocks"], Value::from(2));
    assert_eq!(gi["paytxfee"].as_f64().unwrap(), 0.0001);
    assert_eq!(gi["testnet"], Value::Bool(false));

    let wi = ok_result(addr, "walletinfo", "[]");
    assert_eq!(wi["daemonconnected"], Value::Bool(true));
    assert_eq!(wi["spv"], Value::Bool(true));
    assert_eq!(wi["unlocked"], Value::Bool(true));
    assert_eq!(wi["voting"], Value::Bool(true));
    assert_eq!(wi["manualtickets"], Value::Bool(true));
    assert_eq!(wi["vsp"], Value::from("https://vsp.example"));
    assert_eq!(wi["txfee"].as_f64().unwrap(), 0.0001);

    assert_eq!(
        ok_result(addr, "getwalletfee", "[]").as_f64().unwrap(),
        0.0001
    );
    assert_eq!(ok_result(addr, "disapprovepercent", "[]"), Value::from(42));

    let pi = ok_result(addr, "getpeerinfo", "[]");
    let pi_arr = pi.as_array().unwrap();
    assert_eq!(pi_arr.len(), 2);
    // Sorted by ID ascending (1 before 2).
    assert_eq!(pi_arr[0]["id"], Value::from(1));
    assert_eq!(pi_arr[1]["id"], Value::from(2));
    assert_eq!(pi_arr[0]["services"], Value::from("00000001"));

    // 7. syncstatus (synced, mid-sync, and Q14 zero-denominator guard!)
    let ss_done = ok_result(addr, "syncstatus", "[]");
    assert_eq!(ss_done["synced"], Value::Bool(true));
    assert_eq!(ss_done["initialblockdownload"], Value::Bool(false));
    assert_eq!(ss_done["headersfetchprogress"].as_f64().unwrap(), 1.0);

    backend.set_synced(false, 4);
    let ss_mid = ok_result(addr, "syncstatus", "[]");
    assert_eq!(ss_mid["synced"], Value::Bool(false));
    assert!((ss_mid["headersfetchprogress"].as_f64().unwrap() - 0.5).abs() < 1e-5);

    // Q14: wallet initial_height is 0; if target_height is 3 but best is 2 -> total=3, ok;
    // even if backend reports weird target_height <= initial_height while blocks_to_fetch > 0
    // (impossible here since best=2 >= initial=0, so check another wallet opened at tip 2 with target=2 -> 1.0).
    let ss_fin = ok_result(addr, "syncstatus", "[]");
    assert!(ss_fin["headersfetchprogress"].as_f64().unwrap().is_finite());

    // 8. getstakeinfo (SPV mode), gettickets (SPV mode), ticketinfo, getvotechoices
    let si = ok_result(addr, "getstakeinfo", "[]");
    assert_eq!(si["blockheight"], Value::from(2));
    assert_eq!(si["immature"], Value::from(1));
    assert_eq!(si["poolsize"], Value::from(100));

    let gt_no_imm = ok_result(addr, "gettickets", "[false]");
    assert_eq!(gt_no_imm["hashes"].as_array().unwrap().len(), 0);
    let gt_with_imm = ok_result(addr, "gettickets", "[true]");
    assert_eq!(
        gt_with_imm["hashes"],
        Value::Array(vec![Value::from(ticket_hash.to_string())])
    );

    let ti = ok_result(addr, "ticketinfo", "[0]");
    let ti_arr = ti.as_array().unwrap();
    assert_eq!(ti_arr.len(), 1);
    assert_eq!(ti_arr[0]["hash"], Value::from(ticket_hash.to_string()));
    assert_eq!(ti_arr[0]["status"], Value::from("immature"));
    assert_eq!(ti_arr[0]["cost"].as_f64().unwrap(), 2.0);
    assert_eq!(ti_arr[0]["votingaddress"], Value::from(vote_addr.encode()));
    assert_eq!(ti_arr[0]["vsphost"], Value::from("https://vsp.example"));
    assert_eq!(ti_arr[0]["blockheight"], Value::from(2));

    let vc = ok_result(addr, "getvotechoices", "[]");
    let (expected_ver, expected_agendas) = current_agendas(&params);
    assert_eq!(vc["version"], Value::from(expected_ver));
    assert_eq!(
        vc["choices"].as_array().unwrap().len(),
        expected_agendas.len()
    );
    let vc_tkt = ok_result(addr, "getvotechoices", &format!(r#"["{}"]"#, ticket_hash));
    assert_eq!(vc_tkt["version"], Value::from(expected_ver));

    // 9. treasurypolicy & tspendpolicy
    let tp_all = ok_result(addr, "treasurypolicy", "[]");
    assert_eq!(tp_all.as_array().unwrap().len(), 1);
    assert_eq!(tp_all[0]["key"], Value::from(pikey_hex.clone()));
    assert_eq!(tp_all[0]["policy"], Value::from("yes"));

    let tp_one = ok_result(addr, "treasurypolicy", &format!(r#"["{}"]"#, pikey_hex));
    assert_eq!(tp_one["policy"], Value::from("yes"));

    let ts_all = ok_result(addr, "tspendpolicy", "[]");
    assert_eq!(ts_all.as_array().unwrap().len(), 1);
    assert_eq!(ts_all[0]["hash"], Value::from(tspend_hash.to_string()));
    assert_eq!(ts_all[0]["policy"], Value::from("no"));

    let ts_one = ok_result(addr, "tspendpolicy", &format!(r#"["{}"]"#, tspend_hash));
    assert_eq!(ts_one["policy"], Value::from("no"));

    srv.stop();

    // 10. Verify DcrdRpc passthrough mode for getinfo, getblockheader, getblock,
    //     gettxout, getpeerinfo, walletinfo (ping ok / fail), getstakeinfo precise,
    //     and BackendKind::Other walletinfo error (-1).
    let dcrd_mock = Arc::new(MockDcrd {
        ping_ok: true,
        live_bitset_hex: "01".to_string(),
        mempool_tickets_json: r#"["aa","bb","cc"]"#.to_string(),
    });
    let rpc_src =
        Arc::new(StaticWalletSource::new(Some(Arc::clone(&w))).with_passthrough(dcrd_mock));
    let lis2 = bind_ephemeral();
    let srv2 = Server::start(
        Ctx::background(),
        ServerConfig::new(params.clone()),
        rpc_src,
        vec![lis2],
    )
    .expect("start rpc passthrough server");
    let addr2 = srv2.listen_addrs()[0];

    let gi2 = ok_result(addr2, "getinfo", "[]");
    assert_eq!(gi2["version"], Value::from(2010700));
    assert_eq!(gi2["protocolversion"], Value::from(12));
    assert_eq!(gi2["connections"], Value::from(8));
    assert_eq!(gi2["proxy"], Value::from("127.0.0.1:9050"));
    assert_eq!(gi2["relayfee"].as_f64().unwrap(), 0.0001);
    assert_eq!(gi2["errors"], Value::from("none"));

    assert_eq!(
        ok_result(
            addr2,
            "getblockheader",
            &format!(r#"["{}"]"#, hdr1.block_hash())
        )["passthrough_header"],
        Value::Bool(true)
    );
    assert_eq!(
        ok_result(addr2, "getblock", &format!(r#"["{}"]"#, hdr1.block_hash()))["passthrough_block"],
        Value::Bool(true)
    );
    assert_eq!(
        ok_result(addr2, "gettxout", &format!(r#"["{}",0,0]"#, reg1.tx_hash()))["passthrough_txout"],
        Value::Bool(true)
    );
    assert_eq!(
        ok_result(addr2, "getpeerinfo", "[]")[0]["id"],
        Value::from(99)
    );
    let wi2 = ok_result(addr2, "walletinfo", "[]");
    assert_eq!(wi2["daemonconnected"], Value::Bool(true));
    assert_eq!(wi2["spv"], Value::Bool(false));

    let si2 = ok_result(addr2, "getstakeinfo", "[]");
    assert_eq!(si2["allmempooltix"], Value::from(3));

    srv2.stop();

    // BackendKind::Other -> walletinfo returns -1 "invalid network backend".
    let other_src = Arc::new(
        StaticWalletSource::new(Some(Arc::clone(&w))).with_backend_kind(BackendKind::Other),
    );
    let lis3 = bind_ephemeral();
    let srv3 = Server::start(
        Ctx::background(),
        ServerConfig::new(params),
        other_src,
        vec![lis3],
    )
    .expect("start other server");
    let (other_code, other_msg) = err_code(srv3.listen_addrs()[0], "walletinfo", "[]");
    assert_eq!(other_code, -1);
    assert_eq!(other_msg, "invalid network backend");
    srv3.stop();
}

#[test]
fn getpeerinfo_dcrdrpc_projects_schema_and_rejects_malformed_json() {
    struct CustomPeerInfoCaller {
        reply: String,
    }

    impl PassthroughCaller for CustomPeerInfoCaller {
        fn call_raw(
            &self,
            _ctx: &Ctx,
            method: &str,
            _params: &[String],
        ) -> Result<String, PassthroughError> {
            assert_eq!(method, "getpeerinfo");
            Ok(self.reply.clone())
        }
    }

    let dir = temp_test_dir("getpeerinfo");
    let w = simnet_test_wallet(&dir);
    let params = simnet_params();

    // 1. Extra dcrd-only fields stripped; omitted addrlocal emitted as "".
    let dcrd_json = r#"[{"id":99,"addr":"10.0.0.1:18555","services":"00000001","version":12,"subver":"/dcrd:2.1.7/","startingheight":42,"banscore":0,"bytessent":1234,"inbound":true,"pingtime":0.005}]"#;
    let src1 = Arc::new(
        StaticWalletSource::new(Some(Arc::clone(&w)))
            .with_backend_kind(BackendKind::DcrdRpc)
            .with_passthrough(Arc::new(CustomPeerInfoCaller {
                reply: dcrd_json.to_string(),
            })),
    );
    let srv1 = Server::start(
        Ctx::background(),
        ServerConfig::new(params.clone()),
        src1,
        vec![bind_ephemeral()],
    )
    .expect("start server 1");
    let res1 = ok_result(srv1.listen_addrs()[0], "getpeerinfo", "[]");
    srv1.stop();

    let arr = res1.as_array().expect("peer array");
    assert_eq!(arr.len(), 1);
    let obj = arr[0].as_object().expect("peer object");
    assert_eq!(
        obj.len(),
        8,
        "expected exactly 8 GetPeerInfoResult keys, got: {obj:?}"
    );
    assert_eq!(obj.get("id"), Some(&Value::from(99)));
    assert_eq!(obj.get("addr"), Some(&Value::from("10.0.0.1:18555")));
    assert_eq!(obj.get("addrlocal"), Some(&Value::from("")));
    assert_eq!(obj.get("services"), Some(&Value::from("00000001")));
    assert_eq!(obj.get("version"), Some(&Value::from(12)));
    assert_eq!(obj.get("subver"), Some(&Value::from("/dcrd:2.1.7/")));
    assert_eq!(obj.get("startingheight"), Some(&Value::from(42)));
    assert_eq!(obj.get("banscore"), Some(&Value::from(0)));
    assert!(!obj.contains_key("bytessent"));
    assert!(!obj.contains_key("inbound"));
    assert!(!obj.contains_key("pingtime"));

    // 2. JSON null from dcrd preserves Go null parity.
    let src2 = Arc::new(
        StaticWalletSource::new(Some(Arc::clone(&w)))
            .with_backend_kind(BackendKind::DcrdRpc)
            .with_passthrough(Arc::new(CustomPeerInfoCaller {
                reply: "null".to_string(),
            })),
    );
    let srv2 = Server::start(
        Ctx::background(),
        ServerConfig::new(params.clone()),
        src2,
        vec![bind_ephemeral()],
    )
    .expect("start server 2");
    let res2 = ok_result(srv2.listen_addrs()[0], "getpeerinfo", "[]");
    srv2.stop();
    assert_eq!(res2, Value::Null);

    // 3. Malformed/non-array JSON from dcrd returns internal error (-32603).
    let src3 = Arc::new(
        StaticWalletSource::new(Some(Arc::clone(&w)))
            .with_backend_kind(BackendKind::DcrdRpc)
            .with_passthrough(Arc::new(CustomPeerInfoCaller {
                reply: r#"{"not":"an-array"}"#.to_string(),
            })),
    );
    let srv3 = Server::start(
        Ctx::background(),
        ServerConfig::new(params),
        src3,
        vec![bind_ephemeral()],
    )
    .expect("start server 3");
    let (code3, _msg3) = err_code(srv3.listen_addrs()[0], "getpeerinfo", "[]");
    srv3.stop();
    assert_eq!(
        code3, -32603,
        "malformed dcrd getpeerinfo JSON must return -32603"
    );
}

#[test]
fn getcfilterv2_fetches_below_birthday_on_demand_and_builds_genesis_offline() {
    let dir = temp_test_dir("getcfilterv2-below-birthday");
    let w = simnet_test_wallet(&dir);
    let params = simnet_params();
    let bits = params.pow_limit_bits;

    let mut prev = params.genesis_block.header;
    let mut headers = Vec::new();
    let mut cfs = Vec::new();
    for h in 1..=5u32 {
        let mut hdr =
            dcroxide_wire::BlockHeader::from_bytes(&[0u8; dcroxide_wire::MAX_BLOCK_HEADER_PAYLOAD])
                .expect("zero header")
                .0;
        hdr.version = 1;
        hdr.vote_bits = 1;
        hdr.prev_block = prev.block_hash();
        hdr.height = h;
        hdr.timestamp = prev.timestamp + 60;
        hdr.bits = bits;
        hdr.nonce = h + 100;
        let marker = [u8::try_from(h).expect("h"); 20];
        let cf = FilterV2::new(
            dcroxide_gcs::blockcf2::B,
            dcroxide_gcs::blockcf2::M,
            dcroxide_gcs::blockcf2::key(&hdr.merkle_root),
            &[&marker[..]],
        )
        .expect("cf with item");
        hdr.stake_root = cf.hash();
        headers.push(hdr);
        cfs.push(cf);
        prev = hdr;
    }

    w.set_birth_state(&purse_store::BirthState {
        hash: Hash32(headers[3].block_hash().0),
        time: i64::from(headers[3].timestamp),
        height: 4,
        set_from_time: false,
        set_from_height: false,
    })
    .expect("set birth");

    w.store()
        .update(|dbtx| -> Result<(), purse_errors::AnyError> {
            for (i, hdr) in headers.iter().enumerate() {
                let bh = hdr.block_hash();
                let cf_opt = if i + 1 >= 4 {
                    Some(cfs[i].bytes())
                } else {
                    None
                };
                w.tx_store().extend_main_chain(
                    dbtx,
                    &HeaderBytes(hdr.serialize()),
                    &Hash32(bh.0),
                    cf_opt,
                )?;
            }
            Ok(())
        })
        .expect("extend chain");

    let b2_hash = headers[1].block_hash();
    let b2_params = format!(r#"["{b2_hash}"]"#);
    let gen_params = format!(r#"["{}"]"#, params.genesis_hash);

    let src = Arc::new(StaticWalletSource::new(Some(Arc::clone(&w))));
    let srv = Server::start(
        Ctx::background(),
        ServerConfig::new(params.clone()),
        src,
        vec![bind_ephemeral()],
    )
    .expect("start rpc server");
    let addr = srv.listen_addrs()[0];

    // 1. Disconnected: below-birthday block 2 fails with NotExist; genesis succeeds offline.
    let (off_code, off_msg) = err_code(addr, "getcfilterv2", &b2_params);
    assert_ne!(off_code, 0, "offline below-birthday getcfilterv2 must fail");
    assert!(
        off_msg.contains("no cfilter saved for block"),
        "expected NotExist message offline, got: {off_msg}"
    );
    let gen_res = ok_result(addr, "getcfilterv2", &gen_params);
    assert_eq!(
        gen_res["blockhash"].as_str(),
        Some(params.genesis_hash.to_string().as_str())
    );

    // 2. Connected: below-birthday block 2 succeeds on demand and is NOT persisted.
    let backend = Arc::new(purse_wallet::ScriptedBackend::new());
    backend.script_cfilters_v2(Ok(vec![FilterProof {
        filter: cfs[1].clone(),
        proof_index: 0,
        proof: Vec::new(),
    }]));
    w.set_network_backend(Some(backend));

    let res = ok_result(addr, "getcfilterv2", &b2_params);
    assert_eq!(
        res["blockhash"].as_str(),
        Some(b2_hash.to_string().as_str())
    );
    let expected_hex: String = cfs[1].bytes().iter().map(|b| format!("{b:02x}")).collect();
    assert_eq!(
        res["filter"].as_str(),
        Some(expected_hex.as_str()),
        "expected exact fetched filter hex in getcfilterv2 response: {res}"
    );
    assert_eq!(
        res["key"].as_str().map(str::len),
        Some(32),
        "expected 16-byte (32 hex char) key in getcfilterv2 response: {res}"
    );
    assert!(
        w.cfilter_v2(&b2_hash)
            .expect_err("below-birthday filter must not be persisted")
            .is_kind(purse_errors::Kind::NotExist)
    );

    srv.stop();
}

#[test]
fn syncstatus_zero_denominator_q14_returns_zero() {
    let params = simnet_params();
    let dir = temp_test_dir("q14");
    let db_path = dir.join("wallet.redb");
    let store = Arc::new(OpenOptions::new().create(&db_path).expect("create store"));
    purse_wallet::create(
        &store,
        &params,
        PUB_PASS,
        PRIV_PASS,
        Some(&[0x77u8; 32]),
        &mut OsRandom,
        &Limits::DEFAULT,
    )
    .expect("create wallet");

    // Extend main chain to height 2 before opening the wallet so
    // `w.initial_height() == 2`.
    let hdr1 = BlockHeader {
        version: 1,
        prev_block: params.genesis_hash,
        merkle_root: Hash([0x11; 32]),
        stake_root: Hash([0x12; 32]),
        vote_bits: 1,
        final_state: [0; 6],
        voters: 0,
        fresh_stake: 0,
        revocations: 0,
        pool_size: 0,
        bits: params.pow_limit_bits,
        sbits: 0,
        height: 1,
        size: 180,
        timestamp: 1_700_000_000,
        nonce: 1,
        extra_data: [0; 32],
        stake_version: 0,
    };
    let hdr2 = BlockHeader {
        prev_block: hdr1.block_hash(),
        height: 2,
        timestamp: 1_700_000_060,
        nonce: 2,
        ..hdr1
    };
    {
        let w_seed = Wallet::open(
            Arc::clone(&store),
            params.clone(),
            PUB_PASS,
            WalletConfig::default(),
            Box::new(OsRandom),
            Limits::DEFAULT,
        )
        .expect("open seed wallet");
        let cf = sample_cfilter_bytes();
        w_seed
            .store()
            .update(|dbtx| {
                for hdr in [&hdr1, &hdr2] {
                    let bh = hdr.block_hash();
                    w_seed.tx_store().extend_main_chain(
                        dbtx,
                        &HeaderBytes(hdr.serialize()),
                        &Hash32(bh.0),
                        Some(&cf),
                    )?;
                }
                Ok::<(), purse_errors::AnyError>(())
            })
            .expect("extend to height 2");
    }

    // Reopen at height 2 -> `initial_height() == 2`, then roll back tip to 1 so
    // `best_height = 1 < target_height = 2` while `target_height - initial_height == 0`.
    let w = Arc::new(
        Wallet::open(
            Arc::clone(&store),
            params.clone(),
            PUB_PASS,
            WalletConfig::default(),
            Box::new(OsRandom),
            Limits::DEFAULT,
        )
        .expect("reopen at height 2"),
    );
    assert_eq!(w.initial_height(), 2);
    w.store()
        .update(|dbtx| w.tx_store().rollback(dbtx, 2).map(|_| ()))
        .expect("rollback block 2");
    assert_eq!(w.main_chain_tip().1, 1);

    let backend = Arc::new(MockBackend::new(false, 2));
    w.set_network_backend(Some(backend));

    let src = Arc::new(StaticWalletSource::new(Some(Arc::clone(&w))));
    let cfg = ServerConfig::new(params);
    let lis = bind_ephemeral();
    let srv = Server::start(Ctx::background(), cfg, src, vec![lis]).expect("start server");
    let addr = srv.listen_addrs()[0];

    let ss = ok_result(addr, "syncstatus", "[]");
    assert_eq!(ss["synced"], Value::Bool(false));
    assert_eq!(
        ss["headersfetchprogress"].as_f64().unwrap(),
        0.0,
        "Q14 zero-denominator branch (target_height == initial_height, best_height < target_height) must return 0.0, got {ss}"
    );
    srv.stop();
}
