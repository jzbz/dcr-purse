// SPDX-License-Identifier: ISC
//! End-to-end integration tests for all 50 Phase 7 slice P4 mutation, signing,
//! sending, import, multisig, treasury, sweep, policy, and deferred stub
//! JSON-RPC handlers in `purse-jsonrpc`.

#![allow(clippy::arithmetic_side_effects)]

use std::io::{Read, Write};
use std::net::{SocketAddr, TcpListener, TcpStream};
use std::path::PathBuf;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use dcroxide_chaincfg::{mainnet_params, simnet_params};
use dcroxide_chainhash::Hash;
use dcroxide_gcs::FilterV2;
use dcroxide_txscript::stdaddr::decode_address;
use dcroxide_wire::{
    BlockHeader, Cursor, MsgBlock, MsgTx, OutPoint, TX_TREE_REGULAR, TxIn, TxOut, TxSerializeType,
};
use purse_ctx::Ctx;
use purse_dcrutil::{Amount, SignatureType, Wif};
use purse_errors::AnyError;
use purse_jsonrpc::{Server, ServerConfig, StaticWalletSource, WalletSource};
use purse_snacl::{Limits, OsRandom};
use purse_store::{Hash32, HeaderBytes, OpenOptions};
use purse_testutil::serde_json::{self, Value};
use purse_udb::txstore::TxRecord;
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
    let dir = PathBuf::from(env!("CARGO_TARGET_TMPDIR"))
        .join(format!("purse-jsonrpc-p4-{tag}-{}-{n}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).expect("create temp test dir");
    dir
}

fn simnet_test_wallet(dir: &std::path::Path, seed_byte: u8) -> Arc<Wallet> {
    let params = simnet_params();
    let db_path = dir.join("wallet.redb");
    let store = OpenOptions::new()
        .create(&db_path)
        .expect("create wallet store");
    let seed = [seed_byte; 32];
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

fn watch_only_simnet_wallet(dir: &std::path::Path, xpub_str: &str) -> Arc<Wallet> {
    let params = simnet_params();
    let db_path = dir.join("watch.redb");
    let store = OpenOptions::new()
        .create(&db_path)
        .expect("create watch store");
    purse_wallet::create_watch_only(
        &store,
        &params,
        xpub_str.as_bytes(),
        PUB_PASS,
        &mut OsRandom,
        &Limits::DEFAULT,
    )
    .expect("create watch-only wallet");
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
    .expect("open watch-only wallet");
    Arc::new(w)
}

fn post_rpc(addr: SocketAddr, method: &str, params_json: &str) -> Value {
    let body = format!(r#"{{"jsonrpc":"1.0","id":1,"method":"{method}","params":{params_json}}}"#);
    let req = format!(
        "POST / HTTP/1.1\r\nHost: {addr}\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n{body}",
        body.len()
    );
    let mut s = TcpStream::connect(addr).expect("connect tcp");
    s.set_read_timeout(Some(Duration::from_secs(10))).unwrap();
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

fn hex_encode(bytes: &[u8]) -> String {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut out = String::with_capacity(bytes.len() * 2);
    for &b in bytes {
        out.push(HEX[(b >> 4) as usize] as char);
        out.push(HEX[(b & 0x0f) as usize] as char);
    }
    out
}

fn hex_decode(s: &str) -> Vec<u8> {
    assert_eq!(s.len() % 2, 0);
    (0..s.len())
        .step_by(2)
        .map(|i| u8::from_str_radix(&s[i..i + 2], 16).unwrap())
        .collect()
}

fn sample_cfilter_bytes() -> Vec<u8> {
    let elem: &[u8] = &[0x76, 0xa9, 0x14, 0x01, 0x02, 0x03];
    FilterV2::new(19, 784_931, [0u8; 16], &[elem])
        .expect("sample filter")
        .bytes()
        .to_vec()
}

/// Recording network backend that accepts all filter loads, publishes, and
/// empty rescans/block fetches.
struct RecordingBackend {
    published: Mutex<Vec<MsgTx>>,
}

impl RecordingBackend {
    fn new() -> Self {
        Self {
            published: Mutex::new(Vec::new()),
        }
    }

    fn published_hashes(&self) -> Vec<Hash> {
        self.published
            .lock()
            .unwrap()
            .iter()
            .map(MsgTx::tx_hash)
            .collect()
    }
}

impl NetworkBackend for RecordingBackend {
    fn blocks(&self, _ctx: &Ctx, _block_hashes: &[Hash]) -> Result<Vec<MsgBlock>, AnyError> {
        Ok(Vec::new())
    }

    fn cfilters_v2(&self, _ctx: &Ctx, block_hashes: &[Hash]) -> Result<Vec<FilterProof>, AnyError> {
        let elem: &[u8] = &[0x76, 0xa9, 0x14, 0x01, 0x02, 0x03];
        let filter = FilterV2::new(19, 784_931, [0u8; 16], &[elem]).expect("filter");
        Ok(block_hashes
            .iter()
            .map(|_| FilterProof {
                filter: filter.clone(),
                proof_index: 0,
                proof: Vec::new(),
            })
            .collect())
    }

    fn publish_transactions(&self, _ctx: &Ctx, txs: &[MsgTx]) -> Result<(), AnyError> {
        self.published.lock().unwrap().extend_from_slice(txs);
        Ok(())
    }

    fn publish_mix_messages(&self, _ctx: &Ctx, _msgs: &[MixMessage]) -> Result<(), AnyError> {
        Ok(())
    }

    fn load_tx_filter(
        &self,
        _ctx: &Ctx,
        _reload: bool,
        _addrs: &[dcroxide_txscript::stdaddr::Address],
        _outpoints: &[OutPoint],
    ) -> Result<(), AnyError> {
        Ok(())
    }

    fn rescan(
        &self,
        _ctx: &Ctx,
        _blocks: &[Hash],
        _save: &mut RescanSave<'_>,
    ) -> Result<(), AnyError> {
        Ok(())
    }

    fn stake_difficulty(&self, _ctx: &Ctx) -> Result<Amount, AnyError> {
        Ok(Amount(200_000_000))
    }

    fn synced(&self, _ctx: &Ctx) -> (bool, i32) {
        (true, 10)
    }

    fn wrap_context(&self, ctx: &Ctx) -> (Ctx, purse_ctx::Cancel) {
        ctx.with_cancel()
    }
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

/// Seed blocks into the wallet's main chain and mine `funding_tx` in the next
/// block (plus one confirmation block on top) so every output paying to wallet
/// addresses is a confirmed spendable UTXO (2 confs).
fn seed_confirmed_funding_tx(
    w: &Wallet,
    outputs: Vec<(dcroxide_txscript::stdaddr::Address, i64)>,
) -> (Hash, Hash) {
    let params = simnet_params();
    let (prev_hash, prev_height) = w.main_chain_tip();
    let h1_num = (prev_height + 1) as u32;
    let h2_num = h1_num + 1;

    let h1 = make_header(
        prev_hash,
        h1_num,
        1_700_000_000 + h1_num * 60,
        params.pow_limit_bits,
    );
    let b1_hash = h1.block_hash();
    let h2 = make_header(
        b1_hash,
        h2_num,
        1_700_000_000 + h2_num * 60,
        params.pow_limit_bits,
    );
    let b2_hash = h2.block_hash();

    let tx = MsgTx {
        ser_type: TxSerializeType::Full,
        version: 1,
        tx_in: vec![TxIn {
            previous_out_point: OutPoint {
                hash: Hash([0x90 + (h1_num as u8); 32]),
                index: h1_num,
                tree: TX_TREE_REGULAR,
            },
            sequence: 0xffff_ffff,
            value_in: outputs.iter().map(|(_, v)| *v).sum::<i64>() + 10_000,
            block_height: 0,
            block_index: 0,
            signature_script: vec![0x51],
        }],
        tx_out: outputs
            .iter()
            .map(|(a, val)| {
                let (ver, script) = a.payment_script();
                TxOut {
                    value: *val,
                    version: ver,
                    pk_script: script,
                }
            })
            .collect(),
        lock_time: h1_num,
        expiry: 0,
    };
    let tx_hash = tx.tx_hash();
    let rec = TxRecord::from_msg_tx(tx, 1_700_000_000 + i64::from(h1_num) * 60).expect("tx record");

    let cfilter = sample_cfilter_bytes();
    w.store()
        .update(|tx_w| -> Result<(), AnyError> {
            let b1_hdr = HeaderBytes(h1.serialize());
            let b2_hdr = HeaderBytes(h2.serialize());
            let b1_32 = Hash32(b1_hash.0);
            let b2_32 = Hash32(b2_hash.0);
            w.tx_store()
                .extend_main_chain(tx_w, &b1_hdr, &b1_32, Some(&cfilter))?;
            w.tx_store()
                .extend_main_chain(tx_w, &b2_hdr, &b2_32, Some(&cfilter))?;
            let block_meta = w.tx_store().get_block_meta_for_hash(tx_w, &b1_32)?;
            w.tx_store().insert_mined_tx(tx_w, &rec, &b1_32)?;
            for (idx, (addr, _)) in outputs.iter().enumerate() {
                let acct = w.manager().addr_account(tx_w, addr)?;
                w.tx_store()
                    .add_credit(tx_w, &rec, Some(&block_meta), idx as u32, false, acct)?;
                let _ = w.manager().mark_used(tx_w, addr);
            }
            Ok(())
        })
        .expect("seed confirmed funding tx");

    (tx_hash, b1_hash)
}

#[test]
fn test_wallet_mutation_import_lock_policy_handlers() {
    let dir = temp_test_dir("mutate");
    let w = simnet_test_wallet(&dir, 0x31);
    let src: Arc<dyn WalletSource> = Arc::new(StaticWalletSource::new(Some(Arc::clone(&w))));
    let lis = bind_ephemeral();
    let srv = Server::start(
        Ctx::background(),
        ServerConfig::new(simnet_params()),
        Arc::clone(&src),
        vec![lis],
    )
    .expect("start server");
    let addr = srv.listen_addrs()[0];

    // createnewaccount: reserved "*" -> -8; locked wallet -> -13
    let (code, _) = err_code(addr, "createnewaccount", r#"["*"]"#);
    assert_eq!(code, -8);
    let (code, _) = err_code(addr, "createnewaccount", r#"["savings"]"#);
    assert_eq!(code, -13);

    // Unlock wallet for account creation, key dump, imports, passphrase tests.
    ok_result(addr, "walletpassphrase", r#"["test-priv-pass", 0]"#);
    assert_eq!(
        ok_result(addr, "createnewaccount", r#"["savings"]"#),
        Value::Null
    );

    // renameaccount: reserved "*" -> -8; missing -> -11; valid -> null
    let (code, _) = err_code(addr, "renameaccount", r#"["savings", "*"]"#);
    assert_eq!(code, -8);
    let (code, _) = err_code(addr, "renameaccount", r#"["no-such-acct", "x"]"#);
    assert_eq!(code, -11);
    assert_eq!(
        ok_result(addr, "renameaccount", r#"["savings", "vault"]"#),
        Value::Null
    );

    // getnewaddress: default, custom account, gap policies, bad gap policy -> -8, missing -> -11
    let a1 = ok_result(addr, "getnewaddress", "[]")
        .as_str()
        .unwrap()
        .to_string();
    assert!(!a1.is_empty());
    let a2 = ok_result(addr, "getnewaddress", r#"["vault", "wrap"]"#)
        .as_str()
        .unwrap()
        .to_string();
    assert!(!a2.is_empty());
    let _ = ok_result(addr, "getnewaddress", r#"["default", "ignore"]"#);
    let (code, _) = err_code(addr, "getnewaddress", r#"["default", "bogus"]"#);
    assert_eq!(code, -8);
    let (code, _) = err_code(addr, "getnewaddress", r#"["missing-acct"]"#);
    assert_eq!(code, -11);

    // getrawchangeaddress
    let chg = ok_result(addr, "getrawchangeaddress", r#"["default"]"#)
        .as_str()
        .unwrap()
        .to_string();
    assert!(!chg.is_empty());
    let (code, _) = err_code(addr, "getrawchangeaddress", r#"["missing-acct"]"#);
    assert_eq!(code, -11);

    // accountsyncaddressindex
    assert_eq!(
        ok_result(addr, "accountsyncaddressindex", r#"["default", 0, 5]"#),
        Value::Null
    );
    let (code, _) = err_code(
        addr,
        "accountsyncaddressindex",
        r#"["default", 0, 2147483648]"#,
    );
    assert_eq!(code, -8);
    let (code, _) = err_code(addr, "accountsyncaddressindex", r#"["missing", 0, 1]"#);
    assert_eq!(code, -11);

    // dumpprivkey (unlocked -> WIF; locked -> -13)
    let wif = ok_result(addr, "dumpprivkey", &format!(r#"["{a1}"]"#))
        .as_str()
        .unwrap()
        .to_string();
    assert!(!wif.is_empty());
    ok_result(addr, "walletlock", "[]");
    let (code, _) = err_code(addr, "dumpprivkey", &format!(r#"["{a1}"]"#));
    assert_eq!(code, -13);
    ok_result(addr, "walletpassphrase", r#"["test-priv-pass", 0]"#);

    // importprivkey: no network with rescan=true -> -9; bad label -> -4; bad WIF -> -5; valid -> null
    let fresh_wif = Wif::new(
        &[0x42u8; 32],
        simnet_params().private_key_id,
        SignatureType::ECDSA_SECP256K1,
    )
    .expect("fresh wif")
    .string();
    let (code, _) = err_code(
        addr,
        "importprivkey",
        &format!(r#"["{}", "imported", true]"#, *fresh_wif),
    );
    assert_eq!(code, -9);
    let (code, _) = err_code(
        addr,
        "importprivkey",
        &format!(r#"["{}", "default", false]"#, *fresh_wif),
    );
    assert_eq!(code, -4);
    let (code, _) = err_code(addr, "importprivkey", r#"["not-a-wif", "imported", false]"#);
    assert_eq!(code, -5);
    assert_eq!(
        ok_result(
            addr,
            "importprivkey",
            &format!(r#"["{}", "imported", false]"#, *fresh_wif),
        ),
        Value::Null
    );
    // Duplicate import is a no-op returning null.
    assert_eq!(
        ok_result(
            addr,
            "importprivkey",
            &format!(r#"["{}", "imported", false]"#, *fresh_wif),
        ),
        Value::Null
    );

    // importscript: empty -> -8; bad hex -> -22; valid -> null; duplicate -> null
    let (code, _) = err_code(addr, "importscript", r#"["", false]"#);
    assert_eq!(code, -8);
    let (code, _) = err_code(addr, "importscript", r#"["zz", false]"#);
    assert_eq!(code, -22);
    assert_eq!(
        ok_result(addr, "importscript", r#"["51", false]"#),
        Value::Null
    );
    assert_eq!(
        ok_result(addr, "importscript", r#"["51", false]"#),
        Value::Null
    );

    // importxpub: export xpub from a second wallet and import as watch-only account
    let dir2 = temp_test_dir("xpub-src");
    let w2 = simnet_test_wallet(&dir2, 0x77);
    let xpub = w2.account_xpub(0).expect("xpub").string();
    assert_eq!(
        ok_result(
            addr,
            "importxpub",
            &format!(r#"["watched-ext", "{}"]"#, *xpub)
        ),
        Value::Null
    );

    // importpubkey on watch-only wallet
    let watch_dir = temp_test_dir("watch");
    let ww = watch_only_simnet_wallet(&watch_dir, &xpub);
    let wsrc = Arc::new(StaticWalletSource::new(Some(Arc::clone(&ww))));
    let wsrv = Server::start(
        Ctx::background(),
        ServerConfig::new(simnet_params()),
        wsrc,
        vec![bind_ephemeral()],
    )
    .expect("start watch server");
    let waddr = wsrv.listen_addrs()[0];
    let pk_hex = hex_encode(
        Wif::new(
            &[0x24u8; 32],
            simnet_params().private_key_id,
            SignatureType::ECDSA_SECP256K1,
        )
        .unwrap()
        .pub_key(),
    );
    let (code, _) = err_code(
        waddr,
        "importpubkey",
        &format!(r#"["{pk_hex}", "default", false]"#),
    );
    assert_eq!(code, -4);
    let (code, _) = err_code(waddr, "importpubkey", r#"["zz", "imported", false]"#);
    assert_eq!(code, -22);
    assert_eq!(
        ok_result(
            waddr,
            "importpubkey",
            &format!(r#"["{pk_hex}", "imported", false]"#)
        ),
        Value::Null
    );
    assert_eq!(
        ok_result(
            waddr,
            "importpubkey",
            &format!(r#"["{pk_hex}", "imported", false]"#)
        ),
        Value::Null
    );
    wsrv.stop();

    // importcfiltersv2: bad hex -> -32602; valid filter after block 1 header -> null
    let (code, _) = err_code(addr, "importcfiltersv2", r#"[1, ["zz"]]"#);
    assert_eq!(code, -32602);
    let decoded_a1 = decode_address(&a1, &simnet_params()).unwrap();
    let (_funding_hash, b1_hash) =
        seed_confirmed_funding_tx(&w, vec![(decoded_a1.clone(), 50_000_000)]);
    let cf_hex = hex_encode(&sample_cfilter_bytes());
    assert_eq!(
        ok_result(addr, "importcfiltersv2", &format!(r#"[1, ["{cf_hex}"]]"#)),
        Value::Null
    );

    // addtransaction + abandontransaction
    let (ver, pk_script) = decoded_a1.payment_script();
    let unmined_tx = MsgTx {
        ser_type: TxSerializeType::Full,
        version: 1,
        tx_in: vec![TxIn {
            previous_out_point: OutPoint {
                hash: Hash([0xaa; 32]),
                index: 0,
                tree: TX_TREE_REGULAR,
            },
            sequence: 0xffff_ffff,
            value_in: 20_000_000,
            block_height: 0,
            block_index: 0,
            signature_script: vec![0x51],
        }],
        tx_out: vec![TxOut {
            value: 19_990_000,
            version: ver,
            pk_script,
        }],
        lock_time: 0,
        expiry: 0,
    };
    let unmined_hex = hex_encode(&unmined_tx.serialize());
    let unmined_hash = unmined_tx.tx_hash().to_string();
    let zero_hash = Hash::default().to_string();
    assert_eq!(
        ok_result(
            addr,
            "addtransaction",
            &format!(r#"["{zero_hash}", "{unmined_hex}"]"#)
        ),
        Value::Null
    );
    let (code, _) = err_code(addr, "abandontransaction", r#"["not-a-hash"]"#);
    assert_eq!(code, -22);
    assert_eq!(
        ok_result(
            addr,
            "abandontransaction",
            &format!(r#"["{unmined_hash}"]"#)
        ),
        Value::Null
    );

    // rescanwallet + discoverusage: no network -> -9; with backend -> null
    let (code, _) = err_code(addr, "rescanwallet", "[0]");
    assert_eq!(code, -9);
    let (code, _) = err_code(addr, "discoverusage", "[]");
    assert_eq!(code, -9);
    let backend = Arc::new(RecordingBackend::new());
    w.set_network_backend(Some(Arc::clone(&backend) as Arc<dyn NetworkBackend>));
    assert_eq!(ok_result(addr, "rescanwallet", "[0]"), Value::Null);
    let (code, _) = err_code(addr, "discoverusage", r#"["bad-hash"]"#);
    assert_eq!(code, -8);
    assert_eq!(
        ok_result(
            addr,
            "discoverusage",
            &format!(r#"["{}", false, 5]"#, b1_hash)
        ),
        Value::Null
    );

    // setaccountpassphrase + lockaccount + unlockaccount
    assert_eq!(
        ok_result(addr, "setaccountpassphrase", r#"["vault", "acct-pass"]"#),
        Value::Null
    );
    assert_eq!(ok_result(addr, "lockaccount", r#"["vault"]"#), Value::Null);
    assert_eq!(
        ok_result(addr, "accountunlocked", r#"["vault"]"#)["unlocked"],
        Value::Bool(false)
    );
    let (code, _) = err_code(addr, "unlockaccount", r#"["vault", "wrong"]"#);
    assert_eq!(code, -14);
    assert_eq!(
        ok_result(addr, "unlockaccount", r#"["vault", "acct-pass"]"#),
        Value::Null
    );
    assert_eq!(
        ok_result(addr, "accountunlocked", r#"["vault"]"#)["unlocked"],
        Value::Bool(true)
    );
    assert_eq!(ok_result(addr, "lockaccount", r#"["*"]"#), Value::Null);
    assert_eq!(
        ok_result(addr, "accountunlocked", r#"["vault"]"#)["unlocked"],
        Value::Bool(false)
    );

    // lockunspent
    let lock_txid = Hash([0x12; 32]).to_string();
    assert_eq!(
        ok_result(
            addr,
            "lockunspent",
            &format!(r#"[false, [{{"txid":"{lock_txid}","vout":0,"tree":0}}]]"#)
        ),
        Value::Bool(true)
    );
    assert_eq!(
        ok_result(addr, "lockunspent", "[true, []]"),
        Value::Bool(true)
    );
    let (code, _) = err_code(
        addr,
        "lockunspent",
        r#"[false, [{"txid":"zz","vout":0,"tree":0}]]"#,
    );
    assert_eq!(code, -22);

    // settxfee
    let (code, _) = err_code(addr, "settxfee", "[-0.001]");
    assert_eq!(code, -8);
    assert_eq!(ok_result(addr, "settxfee", "[0.0002]"), Value::Bool(true));
    assert!((ok_result(addr, "getwalletfee", "[]").as_f64().unwrap() - 0.0002).abs() < 1e-9);

    // setdisapprovepercent (simnet: >100 -> -8, valid -> null; mainnet -> -32600 per OQ7 (a))
    let (code, _) = err_code(addr, "setdisapprovepercent", "[101]");
    assert_eq!(code, -8);
    assert_eq!(ok_result(addr, "setdisapprovepercent", "[25]"), Value::Null);
    assert_eq!(ok_result(addr, "disapprovepercent", "[]"), Value::from(25));

    let main_srv = Server::start(
        Ctx::background(),
        ServerConfig::new(mainnet_params()),
        Arc::new(StaticWalletSource::new(None)),
        vec![bind_ephemeral()],
    )
    .expect("start mainnet server");
    let (code, msg) = err_code(main_srv.listen_addrs()[0], "setdisapprovepercent", "[10]");
    assert_eq!(code, -4);
    assert_eq!(msg, "-32600: Invalid request");
    main_srv.stop();

    // settreasurypolicy + settspendpolicy + setvotechoice
    let pikey_hex = "02".to_string() + &"ab".repeat(32);
    let (code, _) = err_code(addr, "settreasurypolicy", r#"["02ab", "yes"]"#);
    assert_eq!(code, -8);
    let (code, _) = err_code(
        addr,
        "settreasurypolicy",
        &format!(r#"["{pikey_hex}", "maybe"]"#),
    );
    assert_eq!(code, -8);
    assert_eq!(
        ok_result(
            addr,
            "settreasurypolicy",
            &format!(r#"["{pikey_hex}", "yes"]"#)
        ),
        Value::Null
    );
    assert_eq!(
        ok_result(addr, "treasurypolicy", &format!(r#"["{pikey_hex}"]"#))["policy"],
        Value::String("yes".to_string())
    );

    let tspend_hash = Hash([0x55; 32]).to_string();
    let (code, _) = err_code(addr, "settspendpolicy", r#"["1234", "yes"]"#);
    assert_eq!(code, -22);
    let (code, _) = err_code(
        addr,
        "settspendpolicy",
        &format!(r#"["{tspend_hash}", "maybe"]"#),
    );
    assert_eq!(code, -8);
    assert_eq!(
        ok_result(
            addr,
            "settspendpolicy",
            &format!(r#"["{tspend_hash}", "no"]"#)
        ),
        Value::Null
    );
    assert_eq!(
        ok_result(addr, "tspendpolicy", &format!(r#"["{tspend_hash}"]"#))["policy"],
        Value::String("no".to_string())
    );

    let simnet = simnet_params();
    let (_, deployments) = current_agendas(&simnet);
    if let Some(first) = deployments.first() {
        let agenda_id = &first.vote.id;
        let choice_id = &first.vote.choices[0].id;
        assert_eq!(
            ok_result(
                addr,
                "setvotechoice",
                &format!(r#"["{agenda_id}", "{choice_id}"]"#)
            ),
            Value::Null
        );
    }

    // walletpassphrasechange: wrong old -> -14 "incorrect passphrase"; valid -> null
    let (code, msg) = err_code(addr, "walletpassphrasechange", r#"["wrong", "new-priv"]"#);
    assert_eq!(code, -14);
    assert_eq!(msg, "incorrect passphrase");
    assert_eq!(
        ok_result(
            addr,
            "walletpassphrasechange",
            r#"["test-priv-pass", "new-priv"]"#
        ),
        Value::Null
    );
    // Lock, verify old passphrase is now rejected, and unlock with new passphrase.
    ok_result(addr, "walletlock", "[]");
    let (code, _) = err_code(addr, "walletpassphrase", r#"["test-priv-pass", 0]"#);
    assert_eq!(code, -14);
    assert_eq!(
        ok_result(addr, "walletpassphrase", r#"["new-priv", 0]"#),
        Value::Null
    );

    // walletpubpassphrasechange: wrong old -> -14 with raw error text (OQ7 (a)); valid -> null
    let (code, msg) = err_code(
        addr,
        "walletpubpassphrasechange",
        r#"["wrong-pub", "new-pub"]"#,
    );
    assert_eq!(code, -14);
    assert_ne!(msg, "incorrect passphrase", "OQ7 (a) raw error text");
    assert_eq!(
        ok_result(
            addr,
            "walletpubpassphrasechange",
            r#"["public", "new-pub"]"#
        ),
        Value::Null
    );

    srv.stop();
}

#[test]
fn test_tx_sign_send_sweep_consolidate_spendoutputs_handlers() {
    let dir = temp_test_dir("txsend");
    let w = simnet_test_wallet(&dir, 0x42);
    let backend = Arc::new(RecordingBackend::new());
    w.set_network_backend(Some(Arc::clone(&backend) as Arc<dyn NetworkBackend>));
    w.unlock(PRIV_PASS, None).expect("unlock");

    let ctx = Ctx::background();
    let addr0 = w
        .new_external_address(&ctx, 0, GapPolicy::Error)
        .unwrap()
        .address()
        .clone();
    let addr1 = w
        .new_external_address(&ctx, 0, GapPolicy::Error)
        .unwrap()
        .address()
        .clone();
    let addr2 = w
        .new_external_address(&ctx, 0, GapPolicy::Error)
        .unwrap()
        .address()
        .clone();
    let dest_a = w
        .new_external_address(&ctx, 0, GapPolicy::Error)
        .unwrap()
        .address()
        .clone();
    let dest_b = w
        .new_external_address(&ctx, 0, GapPolicy::Error)
        .unwrap()
        .address()
        .clone();

    // Seed 6 confirmed spendable UTXOs (each 5 DCR = 500_000_000 atoms).
    let (funding_hash, _b1_hash) = seed_confirmed_funding_tx(
        &w,
        vec![
            (addr0.clone(), 500_000_000),
            (addr1.clone(), 500_000_000),
            (addr2.clone(), 500_000_000),
            (addr0.clone(), 500_000_000),
            (addr1.clone(), 500_000_000),
            (addr2.clone(), 500_000_000),
        ],
    );

    let src: Arc<dyn WalletSource> = Arc::new(StaticWalletSource::new(Some(Arc::clone(&w))));
    let srv = Server::start(
        Ctx::background(),
        ServerConfig::new(simnet_params()),
        src,
        vec![bind_ephemeral()],
    )
    .expect("start server");
    let addr = srv.listen_addrs()[0];

    // createrawtransaction: OQ8 (a) preserves caller JSON order (put higher-lex addr first!)
    let (first_dest, second_dest) = if dest_a.encode() > dest_b.encode() {
        (dest_a.encode(), dest_b.encode())
    } else {
        (dest_b.encode(), dest_a.encode())
    };
    let raw_unsigned = ok_result(
        addr,
        "createrawtransaction",
        &format!(r#"[[], {{"{first_dest}": 1.0, "{second_dest}": 2.0}}]"#),
    )
    .as_str()
    .unwrap()
    .to_string();
    let decoded_raw = MsgTx::decode(&mut Cursor::new(&hex_decode(&raw_unsigned))).unwrap();
    assert_eq!(decoded_raw.tx_out.len(), 2);
    assert_eq!(decoded_raw.tx_out[0].value, 100_000_000);
    assert_eq!(decoded_raw.tx_out[1].value, 200_000_000);

    // createrawtransaction validation errors
    let (code, _) = err_code(
        addr,
        "createrawtransaction",
        &format!(r#"[[], {{"{first_dest}": 1.0}}, 0, -1]"#),
    );
    assert_eq!(code, -8);
    let (code, _) = err_code(
        addr,
        "createrawtransaction",
        &format!(r#"[[], {{"{first_dest}": 0.0}}]"#),
    );
    assert_eq!(code, -8);

    // fundrawtransaction
    let funded = ok_result(
        addr,
        "fundrawtransaction",
        &format!(r#"["{raw_unsigned}", "default"]"#),
    );
    let funded_hex = funded["hex"].as_str().unwrap().to_string();
    assert!(funded["fee"].as_f64().unwrap() > 0.0);
    // Reject funding a tx that already has inputs
    let (code, _) = err_code(
        addr,
        "fundrawtransaction",
        &format!(r#"["{funded_hex}", "default"]"#),
    );
    assert_eq!(code, -4);

    // createsignature on funded tx input 0
    let (_, prev_pk) = addr0.payment_script();
    let sig_res = ok_result(
        addr,
        "createsignature",
        &format!(
            r#"["{}", 0, 1, "{}", "{funded_hex}"]"#,
            addr0.encode(),
            hex_encode(&prev_pk)
        ),
    );
    assert!(!sig_res["signature"].as_str().unwrap().is_empty());
    assert_eq!(sig_res["publickey"].as_str().unwrap().len(), 66);
    let (code, _) = err_code(
        addr,
        "createsignature",
        &format!(
            r#"["{}", -1, 1, "{}", "{funded_hex}"]"#,
            addr0.encode(),
            hex_encode(&prev_pk)
        ),
    );
    assert_eq!(code, -8);
    let (code, _) = err_code(
        addr,
        "createsignature",
        &format!(
            r#"["{}", 99, 1, "{}", "{funded_hex}"]"#,
            addr0.encode(),
            hex_encode(&prev_pk)
        ),
    );
    assert_eq!(code, -1);

    // signmessage + verifymessage round-trip
    let sig_b64 = ok_result(
        addr,
        "signmessage",
        &format!(r#"["{}", "hello decred"]"#, addr0.encode()),
    )
    .as_str()
    .unwrap()
    .to_string();
    assert_eq!(
        ok_result(
            addr,
            "verifymessage",
            &format!(r#"["{}", "{sig_b64}", "hello decred"]"#, addr0.encode())
        ),
        Value::Bool(true)
    );

    // signrawtransaction: full signing + QK-0201 WIF redaction + invalid flag
    let signed = ok_result(addr, "signrawtransaction", &format!(r#"["{funded_hex}"]"#));
    assert_eq!(signed["complete"], Value::Bool(true));
    let signed_hex = signed["hex"].as_str().unwrap().to_string();

    // QK-0201: supply wrong WIF -> error must redact WIF value, never echo it!
    let wrong_wif = Wif::new(
        &[0x77u8; 32],
        simnet_params().private_key_id,
        SignatureType::ECDSA_SECP256K1,
    )
    .unwrap()
    .string();
    let failed_sign = ok_result(
        addr,
        "signrawtransaction",
        &format!(r#"["{funded_hex}", [], ["{}"]]"#, *wrong_wif),
    );
    assert_eq!(failed_sign["complete"], Value::Bool(false));
    let err_msg = failed_sign["errors"][0]["error"].as_str().unwrap();
    assert!(
        !err_msg.contains(wrong_wif.as_str()),
        "QK-0201 violation: WIF leaked in error: {err_msg}"
    );
    assert!(
        err_msg.contains("[redacted]"),
        "expected [redacted] in error: {err_msg}"
    );

    let (code, _) = err_code(
        addr,
        "signrawtransaction",
        &format!(r#"["{funded_hex}", null, null, "BOGUS"]"#),
    );
    assert_eq!(code, -8);

    // signrawtransactions: send=false vs send=true
    let srt_nosend = ok_result(
        addr,
        "signrawtransactions",
        &format!(r#"[["{funded_hex}"], false]"#),
    );
    assert_eq!(srt_nosend["results"][0]["sent"], Value::Bool(false));
    assert_eq!(
        srt_nosend["results"][0]["signingresult"]["complete"],
        Value::Bool(true)
    );
    let srt_send = ok_result(
        addr,
        "signrawtransactions",
        &format!(r#"[["{funded_hex}"], true]"#),
    );
    assert_eq!(srt_send["results"][0]["sent"], Value::Bool(true));
    assert!(
        !srt_send["results"][0]["txhash"]
            .as_str()
            .unwrap()
            .is_empty()
    );

    // sendrawtransaction
    let sent_hash = ok_result(addr, "sendrawtransaction", &format!(r#"["{signed_hex}"]"#))
        .as_str()
        .unwrap()
        .to_string();
    assert_eq!(sent_hash.len(), 64);

    // sendtoaddress, sendfrom, sendmany
    let (code, _) = err_code(
        addr,
        "sendtoaddress",
        &format!(r#"["{}", 0.1, "comment"]"#, dest_a.encode()),
    );
    assert_eq!(code, -1);
    let (code, _) = err_code(
        addr,
        "sendtoaddress",
        &format!(r#"["{}", -1.0]"#, dest_a.encode()),
    );
    assert_eq!(code, -8);
    let sta_hash = ok_result(
        addr,
        "sendtoaddress",
        &format!(r#"["{}", 0.5]"#, dest_a.encode()),
    )
    .as_str()
    .unwrap()
    .to_string();
    assert_eq!(sta_hash.len(), 64);

    let (code, _) = err_code(
        addr,
        "sendfrom",
        &format!(r#"["default", "{}", 0.5, -1]"#, dest_a.encode()),
    );
    assert_eq!(code, -8);
    let sf_hash = ok_result(
        addr,
        "sendfrom",
        &format!(r#"["default", "{}", 0.5, 1]"#, dest_a.encode()),
    )
    .as_str()
    .unwrap()
    .to_string();
    assert_eq!(sf_hash.len(), 64);

    let sm_hash = ok_result(
        addr,
        "sendmany",
        &format!(r#"["default", {{"{first_dest}": 0.2, "{second_dest}": 0.3}}, 1]"#),
    )
    .as_str()
    .unwrap()
    .to_string();
    assert_eq!(sm_hash.len(), 64);

    // sweepaccount
    let sweep = ok_result(
        addr,
        "sweepaccount",
        &format!(r#"["default", "{}", 1]"#, dest_a.encode()),
    );
    assert!(!sweep["unsignedtransaction"].as_str().unwrap().is_empty());
    assert!(sweep["totalpreviousoutputamount"].as_f64().unwrap() > 0.0);
    assert!(sweep["totaloutputamount"].as_f64().unwrap() > 0.0);

    // spendoutputs (explicit outpoint with exact-fit no-change Q-B7 check!)
    // Seed a dedicated fresh confirmed UTXO so we know its exact outpoint & value.
    let (sp_hash, _) = seed_confirmed_funding_tx(&w, vec![(addr0.clone(), 100_000_000)]);
    let op_str = format!("{sp_hash}:0");
    // Out-of-range index must return error, never panic (Q-B6).
    let (code, _) = err_code(
        addr,
        "spendoutputs",
        &format!(
            r#"["default", ["{sp_hash}:99"], [{{"address":"{}","amount":0.5}}]]"#,
            dest_a.encode()
        ),
    );
    assert_eq!(code, -4);
    // Exact-fit spend (0.9999 DCR from 1.0 DCR -> remaining 10_000 atoms is fee -> NO change output -> Q-B7!)
    let sp_txid = ok_result(
        addr,
        "spendoutputs",
        &format!(
            r#"["default", ["{op_str}"], [{{"address":"{}","amount":0.9999}}]]"#,
            dest_a.encode()
        ),
    )
    .as_str()
    .unwrap()
    .to_string();
    assert_eq!(sp_txid.len(), 64);

    // consolidate (seed 2 fresh confirmed UTXOs and consolidate them)
    let _ = seed_confirmed_funding_tx(
        &w,
        vec![(addr1.clone(), 200_000_000), (addr2.clone(), 200_000_000)],
    );
    let cons_hash = ok_result(addr, "consolidate", r#"[2, "default"]"#)
        .as_str()
        .unwrap()
        .to_string();
    assert_eq!(cons_hash.len(), 64);

    assert!(!backend.published_hashes().is_empty());
    let _ = funding_hash;
    srv.stop();
}

#[test]
fn test_multisig_and_treasury_handlers() {
    let dir = temp_test_dir("multisig-treasury");
    let w = simnet_test_wallet(&dir, 0x53);
    let backend = Arc::new(RecordingBackend::new());
    w.set_network_backend(Some(Arc::clone(&backend) as Arc<dyn NetworkBackend>));
    w.unlock(PRIV_PASS, None).expect("unlock");

    let ctx = Ctx::background();
    let addr0 = w
        .new_external_address(&ctx, 0, GapPolicy::Error)
        .unwrap()
        .address()
        .clone();
    let addr1 = w
        .new_external_address(&ctx, 0, GapPolicy::Error)
        .unwrap()
        .address()
        .clone();
    let _ = seed_confirmed_funding_tx(
        &w,
        vec![
            (addr0.clone(), 500_000_000),
            (addr1.clone(), 500_000_000),
            (addr0.clone(), 500_000_000),
            (addr1.clone(), 500_000_000),
        ],
    );

    let src: Arc<dyn WalletSource> = Arc::new(StaticWalletSource::new(Some(Arc::clone(&w))));
    let srv = Server::start(
        Ctx::background(),
        ServerConfig::new(simnet_params()),
        src,
        vec![bind_ephemeral()],
    )
    .expect("start server");
    let addr = srv.listen_addrs()[0];

    let a0 = addr0.encode();
    let a1 = addr1.encode();

    // createmultisig
    let cm = ok_result(addr, "createmultisig", &format!(r#"[1, ["{a0}", "{a1}"]]"#));
    let p2sh_addr = cm["address"].as_str().unwrap().to_string();
    assert!(!p2sh_addr.is_empty());
    assert!(!cm["redeemScript"].as_str().unwrap().is_empty());

    // addmultisigaddress: bad account -> -4; valid -> {} (OQ7 (a))
    let (code, _) = err_code(
        addr,
        "addmultisigaddress",
        &format!(r#"[1, ["{a0}", "{a1}"], "default"]"#),
    );
    assert_eq!(code, -4);
    let am = ok_result(
        addr,
        "addmultisigaddress",
        &format!(r#"[1, ["{a0}", "{a1}"], "imported"]"#),
    );
    assert_eq!(
        am,
        serde_json::json!({}),
        "OQ7 (a) addmultisigaddress returns {{}}"
    );

    // sendtomultisig: 2026-12-02 owner carry-over guards
    // QK-0505 / QK-0806: negative amount
    let (code, _) = err_code(
        addr,
        "sendtomultisig",
        &format!(r#"["default", -1.0, ["{a0}", "{a1}"], 1]"#),
    );
    assert_eq!(code, -8);
    // QK-0808: amount > MAX_AMOUNT (21M DCR)
    let (code, _) = err_code(
        addr,
        "sendtomultisig",
        &format!(r#"["default", 21000001.0, ["{a0}", "{a1}"], 1]"#),
    );
    assert_eq!(code, -8);
    // QK-0807: nrequired outside 1..=16 (including 257 which would truncate to 1 as int8!)
    for bad_nreq in [0, -1, 17, 257] {
        let (code, _) = err_code(
            addr,
            "sendtomultisig",
            &format!(r#"["default", 1.0, ["{a0}", "{a1}"], {bad_nreq}]"#),
        );
        assert_eq!(code, -8, "nrequired={bad_nreq} must be rejected");
    }
    // QK-0807: >16 pubkeys
    let seventeen_keys = vec![format!(r#""{a0}""#); 17].join(",");
    let (code, _) = err_code(
        addr,
        "sendtomultisig",
        &format!(r#"["default", 1.0, [{seventeen_keys}], 1]"#),
    );
    assert_eq!(code, -8);

    // Valid sendtomultisig (create 2 outputs so redeemmultisigouts can test Q-B5!)
    let ms1 = ok_result(
        addr,
        "sendtomultisig",
        &format!(r#"["default", 1.0, ["{a0}", "{a1}"], 1, 1]"#),
    );
    let ms2 = ok_result(
        addr,
        "sendtomultisig",
        &format!(r#"["default", 1.0, ["{a0}", "{a1}"], 1, 1]"#),
    );
    let ms1_hash = ms1["txhash"].as_str().unwrap().to_string();
    let ms_p2sh = ms1["address"].as_str().unwrap().to_string();
    assert_eq!(ms_p2sh, p2sh_addr);
    assert_eq!(ms2["address"].as_str().unwrap(), p2sh_addr);

    // redeemmultisigout
    let redeemed = ok_result(
        addr,
        "redeemmultisigout",
        &format!(r#"["{ms1_hash}", 0, 0, "{a0}"]"#),
    );
    assert_eq!(redeemed["complete"], Value::Bool(true));
    assert!(!redeemed["hex"].as_str().unwrap().is_empty());

    // redeemmultisigouts: non-P2SH -> -8; number=0 triggers OQ7 (a) Q-B5 off-by-one + zero tail!
    let (code, _) = err_code(addr, "redeemmultisigouts", &format!(r#"["{a0}"]"#));
    assert_eq!(code, -8);
    let rmsos = ok_result(
        addr,
        "redeemmultisigouts",
        &format!(r#"["{ms_p2sh}", "{a0}", 0]"#),
    );
    let results = rmsos["results"].as_array().unwrap();
    assert_eq!(results.len(), 2, "OQ7 (a) pre-allocated len(msos)");
    assert!(!results[0]["hex"].as_str().unwrap().is_empty());
    assert_eq!(
        results[1]["hex"].as_str().unwrap(),
        "",
        "OQ7 (a) Q-B5 zero-valued tail"
    );

    // sendtotreasury: <= 0 -> -8; valid -> txhash
    let (code, _) = err_code(addr, "sendtotreasury", "[0.0]");
    assert_eq!(code, -8);
    let (code, _) = err_code(addr, "sendtotreasury", "[-1.0]");
    assert_eq!(code, -8);
    let tadd_hash = ok_result(addr, "sendtotreasury", "[1.0]")
        .as_str()
        .unwrap()
        .to_string();
    assert_eq!(tadd_hash.len(), 64);

    // sendfromtreasury: import treasury key, verify dust rejection, then valid tspend publish
    let pi_wif = Wif::new(
        &[0x33u8; 32],
        simnet_params().private_key_id,
        SignatureType::ECDSA_SECP256K1,
    )
    .unwrap();
    let pi_pk_hex = hex_encode(pi_wif.pub_key());
    ok_result(
        addr,
        "importprivkey",
        &format!(r#"["{}", "imported", false]"#, *pi_wif.string()),
    );
    // Dust amount rejected
    let (code, _) = err_code(
        addr,
        "sendfromtreasury",
        &format!(r#"["{pi_pk_hex}", {{"{a0}": 0.00000001}}]"#),
    );
    assert_eq!(code, -8);
    // Valid tspend
    let tspend_txid = ok_result(
        addr,
        "sendfromtreasury",
        &format!(r#"["{pi_pk_hex}", {{"{a0}": 1.0}}]"#),
    )
    .as_str()
    .unwrap()
    .to_string();
    assert_eq!(tspend_txid.len(), 64);

    srv.stop();
}

#[test]
fn test_phase9_and_phase11_deferred_stubs_and_dead_names() {
    let dir = temp_test_dir("stubs");
    let w = simnet_test_wallet(&dir, 0x64);
    let src: Arc<dyn WalletSource> = Arc::new(StaticWalletSource::new(Some(Arc::clone(&w))));
    let mut cfg = ServerConfig::new(simnet_params());
    cfg.mixing_enabled = false;
    cfg.vsp_host = String::new();
    let srv = Server::start(
        Ctx::background(),
        cfg,
        Arc::clone(&src),
        vec![bind_ephemeral()],
    )
    .expect("start server");
    let addr = srv.listen_addrs()[0];

    // purchaseticket pre-backend exits: no network -> -9
    let (code, _) = err_code(addr, "purchaseticket", r#"["default"]"#);
    assert_eq!(code, -9);
    let backend = Arc::new(RecordingBackend::new());
    w.set_network_backend(Some(backend));
    // missing account -> -11
    let (code, _) = err_code(addr, "purchaseticket", r#"["no-such"]"#);
    assert_eq!(code, -11);
    // negative minconf -> -8
    let (code, _) = err_code(addr, "purchaseticket", r#"["default", -1]"#);
    assert_eq!(code, -8);
    // valid args on unfunded wallet -> reaches real purchase_tickets (-6 insufficient funds)
    let (code, _) = err_code(addr, "purchaseticket", r#"["default", 1]"#);
    assert_eq!(code, -6);

    // processunmanagedticket pre-backend exits
    let (code, _) = err_code(addr, "processunmanagedticket", r#"[""]"#);
    assert_eq!(code, -8);
    let (code, _) = err_code(addr, "processunmanagedticket", r#"["not-a-hash"]"#);
    assert_eq!(code, -8);
    let good_hash = Hash([0x11; 32]).to_string();
    let (code, _) = err_code(
        addr,
        "processunmanagedticket",
        &format!(r#"["{good_hash}"]"#),
    );
    assert_eq!(code, -8); // vsphost not set

    // mixaccount / mixoutput when mixing disabled -> -4
    let (code, _) = err_code(addr, "mixaccount", "[]");
    assert_eq!(code, -4);
    let (code, _) = err_code(addr, "mixoutput", &format!(r#"["{good_hash}:0"]"#));
    assert_eq!(code, -4);

    // Dead method names still return -32600
    for dead in [
        "dumpwallet",
        "encryptwallet",
        "getwalletinfo",
        "importwallet",
        "listaddressgroupings",
        "move",
        "setaccount",
    ] {
        let (code, _) = err_code(addr, dead, "[]");
        assert_eq!(code, -32600, "dead method {dead} must return -32600");
    }
    srv.stop();

    // Start a second server with mixing_enabled + vsp_host to verify post-validation -28 exits.
    let mut cfg2 = ServerConfig::new(simnet_params());
    cfg2.mixing_enabled = true;
    cfg2.mix_account = "default".to_string();
    cfg2.mix_change_account = "default".to_string();
    cfg2.ticket_split_account = "default".to_string();
    cfg2.vsp_host = "https://vsp.example".to_string();
    let srv2 = Server::start(Ctx::background(), cfg2, src, vec![bind_ephemeral()])
        .expect("start server 2");
    let addr2 = srv2.listen_addrs()[0];

    let (code, msg) = err_code(
        addr2,
        "processunmanagedticket",
        &format!(r#"["{good_hash}"]"#),
    );
    // Live handler now calls Wallet::lookup_vsp -> NotExist (-4 wallet error).
    assert_eq!(code, -4, "unexpected err: {msg}");
    assert!(msg.contains("not found"), "unexpected msg: {msg}");
    // Live handlers now invoke Wallet::mix_account / Wallet::mix_output.
    // This fixture wallet was opened with mixing_enabled = false -> -4 wallet error.
    let (code, msg) = err_code(addr2, "mixaccount", "[]");
    assert_eq!(code, -4, "unexpected err: {msg}");
    assert!(msg.contains("disabled"), "unexpected msg: {msg}");
    let (code, _) = err_code(addr2, "mixoutput", r#"["bad-op"]"#);
    assert_eq!(code, -4);
    let (code, msg) = err_code(addr2, "mixoutput", &format!(r#"["{good_hash}:0"]"#));
    assert_eq!(code, -4, "unexpected err: {msg}");
    assert!(msg.contains("disabled"), "unexpected msg: {msg}");
    srv2.stop();
}

#[test]
fn test_purchaseticket_signed_and_unsigned_jsonrpc() {
    let dir = temp_test_dir("purchaseticket");
    let w = simnet_test_wallet(&dir, 0x65);
    let backend = Arc::new(RecordingBackend::new());
    w.set_network_backend(Some(Arc::clone(&backend) as Arc<dyn NetworkBackend>));
    let src: Arc<dyn WalletSource> = Arc::new(StaticWalletSource::new(Some(Arc::clone(&w))));
    let srv = Server::start(
        Ctx::background(),
        ServerConfig::new(simnet_params()),
        src,
        vec![bind_ephemeral()],
    )
    .expect("start server");
    let addr = srv.listen_addrs()[0];

    // Seed a confirmed UTXO well above simnet minimum stake difficulty (2 DCR).
    let a0 = ok_result(addr, "getnewaddress", "[]")
        .as_str()
        .unwrap()
        .to_string();
    let decoded = decode_address(&a0, &simnet_params()).unwrap();
    seed_confirmed_funding_tx(&w, vec![(decoded, 10_000_000_000)]);

    // 1. Unsigned ticket purchase (`dontsigntx = true`) returns CreateUnsignedTicketResult.
    let unsigned = ok_result(
        addr,
        "purchaseticket",
        r#"["default", 1, 1, 0, null, true]"#,
    );
    let tickets = unsigned["unsignedtickets"]
        .as_array()
        .expect("unsignedtickets array");
    assert_eq!(tickets.len(), 1);
    assert!(!tickets[0].as_str().unwrap().is_empty());
    assert!(!unsigned["splittx"].as_str().unwrap().is_empty());

    // 2. Signed ticket purchase rejects while wallet is locked (-13), then
    // publishes split + ticket once unlocked and returns [ticket_hash].
    let (code, _) = err_code(addr, "purchaseticket", r#"["default", 1, 1]"#);
    assert_eq!(code, -13);
    w.unlock(PRIV_PASS, None).expect("unlock wallet");
    let signed = ok_result(addr, "purchaseticket", r#"["default", 1, 1]"#);
    let hashes = signed.as_array().expect("ticket hashes array");
    assert_eq!(hashes.len(), 1);
    assert_eq!(hashes[0].as_str().unwrap().len(), 64);
    assert!(
        backend.published_hashes().len() >= 2,
        "expected split + ticket published"
    );

    srv.stop();
}

#[test]
fn test_mixing_jsonrpc_live_mixaccount_mixoutput_and_getcoinjoins() {
    let dir = temp_test_dir("mixing_live");
    let store = Arc::new(
        purse_store::OpenOptions::new()
            .create(&dir.join("wallet.redb"))
            .expect("create store"),
    );
    let params = simnet_params();
    purse_wallet::create(
        &store,
        &params,
        PUB_PASS,
        PRIV_PASS,
        Some(&[0x66; 32]),
        &mut purse_snacl::OsRandom,
        &purse_snacl::Limits::DEFAULT,
    )
    .expect("create wallet");
    let wcfg = purse_wallet::Config {
        gap_limit: 20,
        relay_fee: Amount(10_000),
        mixing_enabled: true,
        mix_split_limit: 4,
        ..purse_wallet::Config::default()
    };
    let w = Arc::new(
        Wallet::open(
            store,
            params.clone(),
            PUB_PASS,
            wcfg,
            Box::new(purse_snacl::OsRandom),
            purse_snacl::Limits::DEFAULT,
        )
        .expect("open wallet"),
    );
    w.unlock(PRIV_PASS, None).expect("unlock");
    w.store()
        .update(|tx| w.manager().new_account(tx, b"mixed"))
        .expect("create mixed acct");
    let backend = Arc::new(RecordingBackend::new());
    w.set_network_backend(Some(Arc::clone(&backend) as Arc<dyn NetworkBackend>));

    let src: Arc<dyn WalletSource> = Arc::new(StaticWalletSource::new(Some(Arc::clone(&w))));
    let mut cfg = ServerConfig::new(params);
    cfg.mixing_enabled = true;
    cfg.mix_account = "mixed".to_string();
    cfg.mix_branch = 0;
    cfg.mix_change_account = "default".to_string();
    cfg.ticket_split_account = "mixed".to_string();
    let srv =
        Server::start(Ctx::background(), cfg, src, vec![bind_ephemeral()]).expect("start server");
    let addr = srv.listen_addrs()[0];

    // 1. mixaccount on empty wallet succeeds with JSON null.
    let res = ok_result(addr, "mixaccount", "[]");
    assert!(res.is_null(), "expected null from mixaccount, got {res}");

    // 2. getcoinjoinsbyacct returns empty JSON object.
    let cj_map = ok_result(addr, "getcoinjoinsbyacct", "[]");
    assert_eq!(cj_map.as_object().expect("object").len(), 0);

    // 3. mixoutput with unknown outpoint reaches Wallet::mix_output -> -4.
    let missing_hash = "11".repeat(32);
    let (code, msg) = err_code(addr, "mixoutput", &format!(r#"["{missing_hash}:0"]"#));
    assert_eq!(code, -4, "expected -4 for missing outpoint, got {msg}");

    // 4. purchaseticket with mixing_enabled reaches mixed_split -> dicemix
    //    ("mixing client is not running") rather than the old Phase 11 stub.
    let a0 = ok_result(addr, "getnewaddress", "[]")
        .as_str()
        .unwrap()
        .to_string();
    let decoded = decode_address(&a0, &simnet_params()).unwrap();
    seed_confirmed_funding_tx(&w, vec![(decoded, 10_000_000_000)]);
    let (code, msg) = err_code(addr, "purchaseticket", r#"["default", 1, 1]"#);
    assert_eq!(code, -4, "expected -4 from dicemix, got {msg}");
    assert!(
        msg.contains("mixing client is not running"),
        "expected live dicemix error, got: {msg}"
    );

    srv.stop();
}

#[test]
fn purchaseticket_preserves_64bit_numtickets_without_i32_truncation() {
    let dir = temp_test_dir("purchaseticket_i64");
    let w = simnet_test_wallet(&dir, 0x67);
    let backend = Arc::new(RecordingBackend::new());
    w.set_network_backend(Some(Arc::clone(&backend) as Arc<dyn NetworkBackend>));
    let src: Arc<dyn WalletSource> = Arc::new(StaticWalletSource::new(Some(Arc::clone(&w))));
    let srv = Server::start(
        Ctx::background(),
        ServerConfig::new(simnet_params()),
        src,
        vec![bind_ephemeral()],
    )
    .expect("start server");
    let addr = srv.listen_addrs()[0];

    let a0 = ok_result(addr, "getnewaddress", "[]")
        .as_str()
        .unwrap()
        .to_string();
    let decoded = decode_address(&a0, &simnet_params()).unwrap();
    seed_confirmed_funding_tx(&w, vec![(decoded, 10_000_000_000)]);

    // -4294967294 == -(2^32) + 2: truncating via `as i32` wraps it to +2,
    // whereas Go keeps 64-bit int and clamps any numtickets <= 1 to 1.
    let unsigned = ok_result(
        addr,
        "purchaseticket",
        r#"["default", 1, -4294967294, 0, null, true]"#,
    );
    let tickets = unsigned["unsignedtickets"]
        .as_array()
        .expect("unsignedtickets array");
    assert_eq!(
        tickets.len(),
        1,
        "negative 64-bit numtickets (-4294967294) must clamp to 1 instead of wrapping to 2"
    );

    srv.stop();
}

#[test]
fn settreasurypolicy_and_settspendpolicy_forward_verbatim_to_vsp() {
    use std::io::{BufRead, BufReader};
    use std::sync::Mutex;
    use std::sync::atomic::AtomicBool;
    use std::thread;

    use dcroxide_tlscrypto::sign::KEY_PROVIDER;
    use purse_udb::vsp::{VspTicket, set_vsp_ticket};
    use purse_wallet::{VspClientConfig, VspPolicy};
    use rustls::SignatureScheme;
    use rustls::pki_types::{PrivateKeyDer, PrivatePkcs8KeyDer};

    fn b64_encode(input: &[u8]) -> String {
        const TABLE: &[u8; 64] =
            b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
        let mut out = String::with_capacity(input.len().div_ceil(3) * 4);
        for chunk in input.chunks(3) {
            let b0 = u32::from(chunk[0]);
            let b1 = if chunk.len() > 1 {
                u32::from(chunk[1])
            } else {
                0
            };
            let b2 = if chunk.len() > 2 {
                u32::from(chunk[2])
            } else {
                0
            };
            let n = (b0 << 16) | (b1 << 8) | b2;
            out.push(TABLE[((n >> 18) & 0x3f) as usize] as char);
            out.push(TABLE[((n >> 12) & 0x3f) as usize] as char);
            if chunk.len() > 1 {
                out.push(TABLE[((n >> 6) & 0x3f) as usize] as char);
            } else {
                out.push('=');
            }
            if chunk.len() > 2 {
                out.push(TABLE[(n & 0x3f) as usize] as char);
            } else {
                out.push('=');
            }
        }
        out
    }

    // Build deterministic Ed25519 keypair for mock VSP response signing.
    const PKCS8_PREFIX: [u8; 16] = [
        0x30, 0x2e, 0x02, 0x01, 0x00, 0x30, 0x05, 0x06, 0x03, 0x2b, 0x65, 0x70, 0x04, 0x22, 0x04,
        0x20,
    ];
    let mut der = Vec::with_capacity(48);
    der.extend_from_slice(&PKCS8_PREFIX);
    der.extend_from_slice(&[0x19u8; 32]);
    let signing_key = KEY_PROVIDER
        .load_private_key(PrivateKeyDer::Pkcs8(PrivatePkcs8KeyDer::from(der)))
        .expect("load Ed25519 key");
    let spki = signing_key.public_key().expect("SPKI");
    let pub_key_b64 = b64_encode(&spki.as_ref()[spki.as_ref().len() - 32..]);

    let captured_setvotechoices: Arc<Mutex<Vec<Value>>> = Arc::new(Mutex::new(Vec::new()));
    let captured_bg = Arc::clone(&captured_setvotechoices);
    let stop = Arc::new(AtomicBool::new(false));
    let stop_bg = Arc::clone(&stop);

    let vsp_listener = TcpListener::bind("127.0.0.1:0").expect("bind mock VSP");
    let vsp_addr = vsp_listener.local_addr().unwrap();
    vsp_listener.set_nonblocking(true).unwrap();

    let vsp_handle = thread::spawn(move || {
        while !stop_bg.load(Ordering::Acquire) {
            let Ok((mut s, _)) = vsp_listener.accept() else {
                thread::sleep(Duration::from_millis(5));
                continue;
            };
            let _ = s.set_nonblocking(false);
            let _ = s.set_read_timeout(Some(Duration::from_secs(2)));
            let mut reader = BufReader::new(s.try_clone().unwrap());
            let mut req_line = String::new();
            if reader.read_line(&mut req_line).is_err() || req_line.is_empty() {
                continue;
            }
            let path = req_line.split_whitespace().nth(1).unwrap_or("").to_string();
            let mut content_len = 0usize;
            loop {
                let mut line = String::new();
                if reader.read_line(&mut line).is_err() || line == "\r\n" || line.is_empty() {
                    break;
                }
                if let Some((k, v)) = line.split_once(':')
                    && k.eq_ignore_ascii_case("content-length")
                {
                    content_len = v.trim().parse().unwrap_or(0);
                }
            }
            let mut body = vec![0u8; content_len];
            let _ = reader.read_exact(&mut body);

            let resp_body = match path.as_str() {
                "/api/v3/vspinfo" => r#"{"apiversions":[3],"timestamp":1700000000,"feepercentage":2.5,"network":"simnet"}"#.to_string(),
                "/api/v3/ticketstatus" => format!(
                    r#"{{"timestamp":1700000001,"ticketconfirmed":true,"feetxstatus":"confirmed","feetxhash":"","votechoices":{{}},"tspendpolicy":{{}},"treasurypolicy":{{}},"request":"{}"}}"#,
                    b64_encode(&body)
                ),
                "/api/v3/setvotechoices" => {
                    let parsed: Value = serde_json::from_slice(&body).unwrap();
                    captured_bg.lock().unwrap().push(parsed);
                    format!(
                        r#"{{"timestamp":1700000002,"request":"{}"}}"#,
                        b64_encode(&body)
                    )
                }
                _ => r#"{"code":1,"message":"not found"}"#.to_string(),
            };
            let signer = signing_key
                .choose_scheme(&[SignatureScheme::ED25519])
                .expect("ed25519 signer");
            let sig = b64_encode(&signer.sign(resp_body.as_bytes()).expect("sign"));
            let http_resp = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nVSP-Server-Signature: {sig}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{resp_body}",
                resp_body.len()
            );
            let _ = s.write_all(http_resp.as_bytes());
            let _ = s.flush();
        }
    });

    let dir = temp_test_dir("vsp_policy_verbatim");
    let w = simnet_test_wallet(&dir, 0x68);
    let backend = Arc::new(RecordingBackend::new());
    w.set_network_backend(Some(Arc::clone(&backend) as Arc<dyn NetworkBackend>));
    w.unlock(PRIV_PASS, None).expect("unlock");

    // Seed a real ticket via purchaseticket so w.new_vsp_ticket(ticket_hash) succeeds.
    let src: Arc<dyn WalletSource> = Arc::new(StaticWalletSource::new(Some(Arc::clone(&w))));
    let srv = Server::start(
        Ctx::background(),
        ServerConfig::new(simnet_params()),
        src,
        vec![bind_ephemeral()],
    )
    .expect("start server");
    let addr = srv.listen_addrs()[0];

    let a0 = ok_result(addr, "getnewaddress", "[]")
        .as_str()
        .unwrap()
        .to_string();
    let decoded = decode_address(&a0, &simnet_params()).unwrap();
    seed_confirmed_funding_tx(&w, vec![(decoded, 10_000_000_000)]);

    let ticket_hash_hex = ok_result(addr, "purchaseticket", r#"["default", 1, 1]"#)[0]
        .as_str()
        .unwrap()
        .to_string();
    let ticket_hash: Hash = ticket_hash_hex.parse().expect("parse ticket hash");
    let vsp_url = format!("http://{vsp_addr}");

    // Register VSP client on wallet and associate the ticket with this VSP host.
    let _vsp = w
        .vsp(VspClientConfig {
            url: vsp_url.clone(),
            pub_key: pub_key_b64,
            policy: VspPolicy {
                max_fee: Amount(20_000_000),
                fee_acct: 0,
                change_acct: 0,
            },
        })
        .expect("register vsp");
    w.store()
        .update(|dbtx| -> Result<(), purse_errors::AnyError> {
            set_vsp_ticket(
                dbtx,
                &Hash32(ticket_hash.0),
                &VspTicket {
                    fee_hash: Hash32([0u8; 32]),
                    fee_tx_status: 3, // confirmed
                    vsp_host_id: 0,
                    host: vsp_url.as_bytes().to_vec(),
                    pub_key: Vec::new(),
                },
            )?;
            Ok(())
        })
        .expect("store vsp ticket");

    let upper_key = format!("02{}", "AB".repeat(32));
    let upper_tspend = "CD".repeat(32);

    ok_result(
        addr,
        "settreasurypolicy",
        &format!(r#"["{upper_key}", "", "{ticket_hash_hex}"]"#),
    );
    ok_result(
        addr,
        "settspendpolicy",
        &format!(r#"["{upper_tspend}", "invalid", "{ticket_hash_hex}"]"#),
    );

    srv.stop();
    stop.store(true, Ordering::Release);
    vsp_handle.join().unwrap();

    let calls = captured_setvotechoices.lock().unwrap();
    assert_eq!(
        calls.len(),
        2,
        "expected 2 setvotechoices VSP calls, got {calls:?}"
    );
    assert_eq!(
        calls[0]["treasurypolicy"][&upper_key],
        Value::from(""),
        "settreasurypolicy must forward uppercase key and empty policy verbatim; got {}",
        calls[0]
    );
    assert_eq!(
        calls[1]["tspendpolicy"][&upper_tspend],
        Value::from("invalid"),
        "settspendpolicy must forward uppercase hash and 'invalid' policy verbatim; got {}",
        calls[1]
    );
}
