// Copyright (c) 2026 The dcr-purse developers
// Use of this source code is governed by an ISC license that can be found in
// the LICENSE file.

//! The wallet's legacy multisig and consolidation paths and the multisig
//! helpers (`wallet/createtx.go:542-724`, `:767-920`;
//! `wallet/multisig.go:19-101`; spec 10 §4.11, §4.12, §4.19) against Go's
//! rules, read from the pinned source, over simnet wallets (and simnet
//! wallets given the mainnet, testnet3 and retired testnet2 magics, which
//! is all the two paths read of the network besides `MaxTxSize`).
//!
//! The model of `txToMultisigInternal` is a transliteration over a twin of
//! the random stream: the allowance by magic, `findEligibleOutputsAmount`
//! for the amount plus the allowance on the twin (the wallet's own
//! selection, which the selection tests check against Go), the inputs in
//! that order, the P2SH output, the change rule (estimated against the
//! allowance, added against the fee, no dust test), and change to the
//! account's next internal address. The model of `compressWalletInternal`
//! takes `findEligibleOutputs` at one confirmation in the store's order,
//! stops at the count or at the size limit (100,000 bytes for the mainnet
//! magic), and sets the one output to the inputs less the fee, refusing
//! dust. The wallet's published transaction must carry the model's inputs
//! and outputs in the model's order, and every signature must pass the
//! script check; for multisig the two streams must stand at the same place
//! afterwards. The property tests (`PURSE_WALLET_MULTISIG_SCRIPTS` cases,
//! 12 by default, from `PURSE_TEST_SEED`) run both over random UTXO sets,
//! amounts, keys, fees, counts and change addresses.
//!
//! The targeted tests pin what dcr-purse does where it departs from Go
//! (OQ5 (b): the transaction and its credits recorded before the publish;
//! OQ7 (c): a failure after the publish commits the change row and still
//! returns Go's error; QK-0795: a negative count), that an output of no
//! value is not credited and a negative one is, the gap policies of
//! the two change sources and QK-0808's wrapping sums, and every failure
//! in Go's order with what memory and the store hold afterwards. Go's own
//! state beside dcr-purse's is the operation-script runner's to show; the
//! comments say what Go holds, from reading the pinned source.

#![allow(
    clippy::arithmetic_side_effects,
    reason = "test code: small indexes, counts and amounts"
)]

mod support;

use std::collections::{BTreeMap, HashMap, HashSet};
use std::sync::Arc;

use dcroxide_chaincfg::Params;
use dcroxide_chainhash::Hash;
use dcroxide_crypto::rand::Prng;
use dcroxide_gcs::{FilterV2, blockcf2};
use dcroxide_txscript::SIG_HASH_ALL;
use dcroxide_txscript::stdaddr::{self, Address};
use dcroxide_txscript::stdscript;
use dcroxide_wire::{BlockHeader, CurrencyNet, MsgTx, OutPoint, TxIn, TxOut};
use purse_dcrutil::Amount;
use purse_errors::{AnyError, DAEMON_SEPARATOR, Kind, Op};
use purse_hdkeychain::{ExtendedKey, HARDENED_KEY_START};
use purse_snacl::{Limits, OsRandom};
use purse_store::{Hash32, HeaderBytes, Store};
use purse_testutil::SplitMix64;
use purse_txrules::txsizes::estimate_serialize_size;
use purse_udb::addrmgr::IMPORTED_ADDR_ACCOUNT;
use purse_udb::txstore::{BlockMeta, TxRecord};
use purse_wallet::{
    Config, Ctx, PrevScripts, RecordingSink, ScriptedBackend, ScriptedError, TESTNET2_MAGIC,
    Wallet, multisig_fee_allowance, prng_source, validate_msg_tx,
};
use support::{PRIV_PASS, PUB_PASS, basic_config, memory_store, within_guard};

/// The received time every test passes.
const RECEIVED: i64 = 1_800_000_000;

fn render(err: &AnyError) -> String {
    err.render(DAEMON_SEPARATOR)
}

fn simnet() -> Params {
    dcroxide_chaincfg::simnet_params()
}

/// Simnet's parameters with another network magic: the two paths read
/// the magic (the allowance, the mainnet size limit) and nothing else of
/// the network but `MaxTxSize`.
fn simnet_with_net(net: CurrencyNet) -> Params {
    let mut p = simnet();
    p.net = net;
    p
}

fn script_of(addr: &Address) -> Vec<u8> {
    addr.payment_script().1
}

fn out(value: i64, pk_script: Vec<u8>) -> TxOut {
    TxOut {
        value,
        version: 0,
        pk_script,
    }
}

fn key(o: &OutPoint) -> (Hash, u32) {
    (o.hash, o.index)
}

fn account_key(seed: u8, account: u32) -> ExtendedKey {
    ExtendedKey::new_master(&[seed; 32], &simnet())
        .and_then(|k| k.child(HARDENED_KEY_START + 44))
        .and_then(|k| k.child(HARDENED_KEY_START + 1))
        .and_then(|k| k.child(HARDENED_KEY_START + account))
        .expect("account key")
}

/// A compressed public key no wallet of these tests holds.
fn foreign_pub_key(i: u32) -> Vec<u8> {
    account_key(9, 0)
        .child(0)
        .and_then(|k| k.child(i))
        .expect("child")
        .serialized_pub_key()
        .to_vec()
}

fn dummy_in() -> TxIn {
    TxIn {
        previous_out_point: OutPoint {
            hash: Hash([0x11; 32]),
            index: 0,
            tree: 0,
        },
        sequence: u32::MAX,
        value_in: 0,
        block_height: 0,
        block_index: u32::MAX,
        signature_script: Vec::new(),
    }
}

fn strip(tx: &MsgTx) -> MsgTx {
    let mut t = tx.clone();
    for i in &mut t.tx_in {
        i.signature_script.clear();
    }
    t
}

/// A simnet wallet (or one with another magic) with a second BIP0044
/// account, each external branch recorded through child 7 and no
/// internal row, unlocked, with the scripted backend installed.
struct Fx {
    store: Arc<Store>,
    w: Wallet,
    params: Params,
    backend: Arc<ScriptedBackend>,
    second: u32,
    tip: i32,
    prev: Hash,
    nonce: u32,
    next_ext: HashMap<u32, u32>,
}

fn open(store: &Arc<Store>, params: &Params, cfg: Config) -> Wallet {
    Wallet::open(
        Arc::clone(store),
        params.clone(),
        PUB_PASS,
        cfg,
        Box::new(OsRandom),
        Limits::DEFAULT,
    )
    .expect("open")
}

impl Fx {
    fn new(seed: u8) -> Fx {
        Fx::with(simnet(), seed, basic_config())
    }

    fn with(params: Params, seed: u8, cfg: Config) -> Fx {
        let store = Arc::new(memory_store());
        purse_wallet::create(
            &store,
            &params,
            PUB_PASS,
            PRIV_PASS,
            Some(&[seed; 32]),
            &mut OsRandom,
            &Limits::DEFAULT,
        )
        .expect("create");
        let w = open(&store, &params, cfg);
        w.unlock(PRIV_PASS, None).expect("unlock");
        let second = store
            .update(|tx| -> Result<_, AnyError> {
                let m = w.manager();
                let second = m.new_account(tx, b"second")?;
                for acct in [0, second] {
                    m.sync_account_to_addr_index(tx, acct, 7, 0)?;
                }
                Ok(second)
            })
            .expect("accounts");
        drop(w);
        Fx::finish(store, params, cfg, second, true)
    }

    /// A watching-only wallet of `account_key(seed, 0)`'s public key.
    fn watching(seed: u8) -> Fx {
        let params = simnet();
        let store = Arc::new(memory_store());
        purse_wallet::create_watch_only(
            &store,
            &params,
            account_key(seed, 0).neuter().string().as_bytes(),
            PUB_PASS,
            &mut OsRandom,
            &Limits::DEFAULT,
        )
        .expect("create");
        let w = open(&store, &params, basic_config());
        store
            .update(|tx| w.manager().sync_account_to_addr_index(tx, 0, 7, 0))
            .expect("rows");
        drop(w);
        Fx::finish(store, params, basic_config(), 0, false)
    }

    fn finish(store: Arc<Store>, params: Params, cfg: Config, second: u32, unlock: bool) -> Fx {
        let w = open(&store, &params, cfg);
        if unlock {
            w.unlock(PRIV_PASS, None).expect("unlock");
        }
        let backend = Arc::new(ScriptedBackend::new());
        w.set_network_backend(Some(backend.clone()));
        let genesis = params.genesis_hash;
        Fx {
            store,
            w,
            params,
            backend,
            second,
            tip: 0,
            prev: genesis,
            nonce: 0,
            next_ext: HashMap::new(),
        }
    }

    fn addr(&self, acct: u32, branch: u32, child: u32) -> Address {
        self.w
            .address_at_idx(acct, branch, child)
            .expect("address")
            .address()
            .clone()
    }

    fn pub_key(&self, acct: u32, child: u32) -> Vec<u8> {
        self.w
            .address_at_idx(acct, 0, child)
            .expect("address")
            .pub_key()
            .to_vec()
    }

    /// The next of an account's first eight external addresses, in turn.
    fn pay(&mut self, acct: u32) -> Vec<u8> {
        let n = self.next_ext.entry(acct).or_insert(0);
        let child = *n % 8;
        *n += 1;
        script_of(&self.addr(acct, 0, child))
    }

    fn foreign_in(&mut self) -> TxIn {
        self.nonce += 1;
        let mut h = [0xeeu8; 32];
        h[..4].copy_from_slice(&self.nonce.to_le_bytes());
        TxIn {
            previous_out_point: OutPoint {
                hash: Hash(h),
                index: 0,
                tree: 0,
            },
            sequence: u32::MAX,
            value_in: 0,
            block_height: 0,
            block_index: 0,
            signature_script: Vec::new(),
        }
    }

    /// Records an unmined transaction from a foreign input paying `acct`
    /// each amount, through the unmined record path.
    fn fund_unmined(&mut self, acct: u32, amounts: &[i64]) -> Hash {
        let tx_in = vec![self.foreign_in()];
        let tx_out = amounts.iter().map(|&a| out(a, self.pay(acct))).collect();
        let msg = MsgTx {
            tx_in,
            tx_out,
            ..MsgTx::default()
        };
        self.w
            .add_transaction_received(&Ctx::background(), &msg, RECEIVED)
            .expect("fund");
        msg.tx_hash()
    }

    /// Mines, in a new block on the main chain, a transaction from a
    /// foreign input paying `acct` each amount, each output credited.
    fn fund_mined(&mut self, acct: u32, amounts: &[i64]) -> Hash {
        let tx_in = vec![self.foreign_in()];
        let tx_out: Vec<TxOut> = amounts.iter().map(|&a| out(a, self.pay(acct))).collect();
        self.mine(
            MsgTx {
                tx_in,
                tx_out,
                ..MsgTx::default()
            },
            acct,
        )
    }

    fn mine(&mut self, msg: MsgTx, acct: u32) -> Hash {
        let hash = msg.tx_hash();
        let n = u32::try_from(msg.tx_out.len()).unwrap();
        let rec = TxRecord::from_msg_tx(msg, RECEIVED).expect("record");
        let empty = FilterV2::from_bytes(blockcf2::B, blockcf2::M, &[]).expect("filter");
        let height = self.tip + 1;
        let h = BlockHeader {
            version: 0,
            prev_block: self.prev,
            merkle_root: Hash::ZERO,
            stake_root: Hash::ZERO,
            vote_bits: 1,
            final_state: [0; 6],
            voters: 0,
            fresh_stake: 0,
            revocations: 0,
            pool_size: 0,
            bits: 0,
            sbits: 0,
            height: u32::try_from(height).unwrap(),
            size: 0,
            timestamp: 1_700_000_000 + u32::try_from(height).unwrap(),
            nonce: 0,
            extra_data: [0; 32],
            stake_version: 0,
        };
        let bh = h.block_hash();
        let bytes = HeaderBytes(h.serialize());
        let bh32 = Hash32(bh.0);
        let meta = BlockMeta::from_header(&bh32, &bytes);
        self.w
            .store()
            .update(|tx| -> Result<(), AnyError> {
                let ts = self.w.tx_store();
                ts.extend_main_chain(tx, &bytes, &bh32, Some(empty.bytes()))?;
                ts.insert_mined_tx(tx, &rec, &bh32)?;
                for i in 0..n {
                    ts.add_credit(tx, &rec, Some(&meta), i, false, acct)?;
                }
                Ok(())
            })
            .expect("mine");
        self.tip = height;
        self.prev = bh;
        hash
    }

    /// An empty block on the main chain, confirming what is mined.
    fn empty_block(&mut self) {
        self.nonce += 1;
        let mut root = [0x5au8; 32];
        root[..4].copy_from_slice(&self.nonce.to_le_bytes());
        let empty = FilterV2::from_bytes(blockcf2::B, blockcf2::M, &[]).expect("filter");
        let height = self.tip + 1;
        let h = BlockHeader {
            version: 0,
            prev_block: self.prev,
            merkle_root: Hash(root),
            stake_root: Hash::ZERO,
            vote_bits: 1,
            final_state: [0; 6],
            voters: 0,
            fresh_stake: 0,
            revocations: 0,
            pool_size: 0,
            bits: 0,
            sbits: 0,
            height: u32::try_from(height).unwrap(),
            size: 0,
            timestamp: 1_700_000_000 + u32::try_from(height).unwrap(),
            nonce: 0,
            extra_data: [0; 32],
            stake_version: 0,
        };
        let bh = h.block_hash();
        let bytes = HeaderBytes(h.serialize());
        let bh32 = Hash32(bh.0);
        self.w
            .store()
            .update(|tx| {
                self.w
                    .tx_store()
                    .extend_main_chain(tx, &bytes, &bh32, Some(empty.bytes()))
            })
            .expect("block");
        self.tip = height;
        self.prev = bh;
    }

    /// Every unspent output, (hash, index) and amount, in the store's
    /// order.
    fn unspent(&self) -> Vec<((Hash, u32), i64)> {
        self.store
            .view(|tx| {
                let mut r = tx;
                self.w.tx_store().unspent_outputs(&mut r)
            })
            .expect("unspent")
            .iter()
            .map(|c| (key(&c.outpoint), c.amount))
            .collect()
    }

    fn unspent_keys(&self) -> HashSet<(Hash, u32)> {
        self.unspent().into_iter().map(|(k, _)| k).collect()
    }

    fn recorded(&self, hash: &Hash) -> Option<i32> {
        match self.store.view(|tx| {
            let mut r = tx;
            self.w.tx_store().tx_details(&mut r, &Hash32(hash.0))
        }) {
            Ok(d) => Some(d.height()),
            Err(err) if err.is_kind(Kind::NotExist) => None,
            Err(err) => panic!("details: {}", render(&err)),
        }
    }

    /// Whether the address manager records `addr` (a row).
    fn has_row(&self, addr: &Address) -> bool {
        self.store
            .view(|tx| {
                let mut r = tx;
                self.w.manager().address(&mut r, addr)
            })
            .is_ok()
    }

    /// The internal branch's next child in memory.
    fn next_internal(&self, acct: u32) -> u32 {
        self.w.bip0044_branch_next_indexes(acct).expect("indexes").1
    }

    fn internal_cursor(&self, acct: u32) -> u32 {
        self.w.address_buffer_state(acct).expect("buffers")[1].cursor
    }

    fn last_used_internal(&self, acct: u32) -> u32 {
        self.store
            .view(|tx| {
                let mut r = tx;
                self.w.manager().account_properties(&mut r, acct)
            })
            .expect("properties")
            .last_used_internal_index
    }

    fn published(&self) -> Vec<MsgTx> {
        self.backend.published().into_iter().flatten().collect()
    }

    fn locked_any(&self) -> bool {
        let held = self.w.hold_outpoints();
        let all = self.unspent();
        all.iter().any(|((h, i), _)| held.contains(h, *i))
    }
}

/// The arguments of `txToMultisig`.
#[derive(Clone, Debug)]
struct MsReq {
    account: u32,
    amount: i64,
    pubkeys: Vec<Vec<u8>>,
    n_required: i8,
    min_conf: i32,
}

/// A model error: the kind and the text after the operation.
#[derive(Debug, PartialEq, Eq)]
enum ModelErr {
    Kind(Kind),
    Text(String),
}

fn matches_model(err: &AnyError, want: &ModelErr) -> bool {
    match want {
        ModelErr::Kind(k) => err.is_kind(*k),
        ModelErr::Text(t) => render(err).ends_with(t.as_str()),
    }
}

/// Go's `txToMultisigInternal` up to the signing, from the wallet's state
/// now, drawing from `twin`: the unsigned transaction it builds.
fn model_multisig(f: &Fx, req: &MsReq, twin: &mut Prng) -> Result<MsgTx, ModelErr> {
    // The magics as Go spells them (`wallet/createtx.go:584-594`).
    let allowance = match f.params.net.0 {
        0xd9b4_00f9 | 0x48e7_a065 | 0xb194_aa75 => 50_000_000,
        _ => 30_000,
    };
    let required = req.amount.wrapping_add(allowance);
    let eligible = {
        let held = f.w.hold_outpoints();
        f.store.view(|tx| {
            let mut r = tx;
            f.w.find_eligible_outputs_amount(
                &mut r,
                &held,
                req.account,
                req.min_conf,
                Amount(required),
                f.tip,
                Amount(0),
                0,
                &mut prng_source(twin),
            )
        })
    };
    let eligible = match eligible {
        Ok(e) => e,
        Err(err) if err.is_kind(Kind::InsufficientBalance) => {
            return Err(ModelErr::Kind(Kind::InsufficientBalance));
        }
        Err(err) => panic!("selection: {}", render(&err)),
    };
    if eligible.is_empty() {
        return Err(ModelErr::Text(
            "not enough funds to send to multisig address".into(),
        ));
    }
    let keys: Vec<&[u8]> = req.pubkeys.iter().map(Vec::as_slice).collect();
    let ms = match stdscript::multi_sig_script_v0(i64::from(req.n_required), &keys) {
        Ok(s) => s,
        Err(err) => return Err(ModelErr::Text(err.to_string())),
    };
    let p2sh = stdaddr::new_address_script_hash_v0(&ms, &f.params).unwrap();
    let mut tx = MsgTx::default();
    let mut total = 0i64;
    for e in &eligible {
        tx.tx_in.push(TxIn {
            previous_out_point: e.outpoint,
            sequence: u32::MAX,
            value_in: e.prev_out.value,
            block_height: 0,
            block_index: u32::MAX,
            signature_script: Vec::new(),
        });
        total = total.wrapping_add(e.prev_out.value);
    }
    let (v, s) = p2sh.payment_script();
    tx.tx_out.push(TxOut {
        value: req.amount,
        version: v,
        pk_script: s,
    });
    let change_size = if total > req.amount.wrapping_add(allowance) {
        25
    } else {
        0
    };
    let sizes = vec![110i64; eligible.len()];
    let fee = purse_txrules::fee_for_serialize_size(
        f.w.relay_fee(),
        estimate_serialize_size(&sizes, &tx.tx_out, change_size),
    )
    .0;
    let needed = req.amount.wrapping_add(fee);
    if total < needed {
        return Err(ModelErr::Kind(Kind::InsufficientBalance));
    }
    if total > needed {
        let acct = if req.account == IMPORTED_ADDR_ACCOUNT {
            0
        } else {
            req.account
        };
        if f.internal_cursor(acct) >= f.w.gap_limit() {
            return Err(ModelErr::Kind(Kind::Policy));
        }
        let child = f.next_internal(acct);
        tx.tx_out.push(out(
            total.wrapping_sub(needed),
            script_of(&f.addr(acct, 1, child)),
        ));
    }
    Ok(tx)
}

/// Go's `compressWalletInternal` up to the signing, from the wallet's
/// state now: the unsigned transaction it builds.
fn model_consolidate(
    f: &Fx,
    inputs: i64,
    account: u32,
    change: Option<&Address>,
) -> Result<MsgTx, ModelErr> {
    let eligible = {
        let held = f.w.hold_outpoints();
        f.store
            .view(|tx| {
                let mut r = tx;
                f.w.find_eligible_outputs(&mut r, &held, account, 1, f.tip)
            })
            .expect("eligible")
    };
    if eligible.len() <= 1 {
        return Err(ModelErr::Text("too few outputs to consolidate".into()));
    }
    let script = match change {
        Some(a) => script_of(a),
        None => {
            let acct = if account == IMPORTED_ADDR_ACCOUNT {
                0
            } else {
                account
            };
            script_of(&f.addr(acct, 1, f.next_internal(acct)))
        }
    };
    let mut tx = MsgTx::default();
    tx.tx_out.push(out(0, script));
    let max = if f.params.net == CurrencyNet::MAIN_NET {
        100_000
    } else {
        f.params.max_tx_size as i64
    };
    let mut sizes = Vec::new();
    let mut sz = 0i64;
    let mut total = 0i64;
    for (count, e) in eligible.iter().enumerate() {
        if count as i64 >= inputs {
            break;
        }
        sizes.push(108);
        let n = estimate_serialize_size(&sizes, &tx.tx_out, 0);
        if n > max {
            break;
        }
        sz = n;
        tx.tx_in.push(TxIn {
            previous_out_point: e.outpoint,
            sequence: u32::MAX,
            value_in: e.prev_out.value,
            block_height: 0,
            block_index: u32::MAX,
            signature_script: Vec::new(),
        });
        total += e.prev_out.value;
    }
    let rate = f.w.relay_fee();
    let fee = purse_txrules::fee_for_serialize_size(rate, sz).0;
    tx.tx_out[0].value = total.wrapping_sub(fee);
    if purse_txrules::is_dust_output(&tx.tx_out[0], rate) {
        return Err(ModelErr::Kind(Kind::InsufficientBalance));
    }
    Ok(tx)
}

fn prev_scripts(tx: &MsgTx, prev_txs: &HashMap<Hash, MsgTx>) -> Vec<Vec<u8>> {
    tx.tx_in
        .iter()
        .map(|i| {
            let p = &i.previous_out_point;
            prev_txs.get(&p.hash).expect("previous transaction").tx_out[p.index as usize]
                .pk_script
                .clone()
        })
        .collect()
}

/// Every transaction a test fixture funded or the wallet made, by hash.
#[derive(Default)]
struct Txs(HashMap<Hash, MsgTx>);

impl Txs {
    fn add(&mut self, tx: &MsgTx) {
        self.0.insert(tx.tx_hash(), tx.clone());
    }
}

fn check_signed(tx: &MsgTx, txs: &Txs) {
    let scripts = prev_scripts(tx, &txs.0);
    validate_msg_tx(&Op::new("test"), tx, &scripts).expect("every input signed");
}

/// Funds `f` with mined and unmined outputs to `acct` and returns them.
fn fund_random(f: &mut Fx, rng: &mut SplitMix64, acct: u32, txs: &mut Txs) {
    let mined = 1 + rng.below(3) as usize;
    for _ in 0..mined {
        let n = 1 + rng.below(5) as usize;
        let amounts: Vec<i64> = (0..n)
            .map(|_| 100_000 + rng.below(400_000_000) as i64)
            .collect();
        let h = f.fund_mined(acct, &amounts);
        record_funding(f, h, txs);
    }
    if rng.below(2) == 0 {
        let amounts = [100_000 + rng.below(300_000_000) as i64];
        let h = f.fund_unmined(acct, &amounts);
        record_funding(f, h, txs);
    }
}

fn record_funding(f: &Fx, h: Hash, txs: &mut Txs) {
    let d = f
        .store
        .view(|tx| {
            let mut r = tx;
            f.w.tx_store().tx_details(&mut r, &Hash32(h.0))
        })
        .expect("details");
    txs.add(d.record.msg_tx());
}

fn cases() -> usize {
    std::env::var("PURSE_WALLET_MULTISIG_SCRIPTS")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(12)
}

// ------------------------------------------------------------ the models

#[test]
fn the_allowance_is_chosen_by_magic() {
    assert_eq!(
        multisig_fee_allowance(CurrencyNet::MAIN_NET),
        Amount(50_000_000)
    );
    assert_eq!(multisig_fee_allowance(TESTNET2_MAGIC), Amount(50_000_000));
    assert_eq!(
        multisig_fee_allowance(CurrencyNet::TEST_NET3),
        Amount(50_000_000)
    );
    assert_eq!(TESTNET2_MAGIC, CurrencyNet(0x48e7_a065));
    for p in [
        dcroxide_chaincfg::simnet_params(),
        dcroxide_chaincfg::regnet_params(),
    ] {
        assert_eq!(multisig_fee_allowance(p.net), Amount(30_000));
    }
    assert_eq!(
        multisig_fee_allowance(dcroxide_chaincfg::mainnet_params().net),
        Amount(50_000_000)
    );
    assert_eq!(
        multisig_fee_allowance(dcroxide_chaincfg::testnet3_params().net),
        Amount(50_000_000)
    );
}

/// The allowance reaches the result: 90,000,000 atoms from a balance of
/// 100,000,000 needs 140,000,000 selectable where the allowance is
/// 50,000,000 (the mainnet, testnet2 and testnet3 magics) and 90,030,000
/// elsewhere.
#[test]
fn the_allowance_decides_the_selection() {
    for (net, short) in [
        (CurrencyNet::MAIN_NET, true),
        (CurrencyNet(0x48e7_a065), true),
        (CurrencyNet::TEST_NET3, true),
        (simnet().net, false),
        (dcroxide_chaincfg::regnet_params().net, false),
    ] {
        let mut f = Fx::with(simnet_with_net(net), 31, basic_config());
        f.fund_mined(0, &[100_000_000]);
        f.empty_block();
        let r = multisig_once(&f, 90_000_000, &[foreign_pub_key(1)], 1, 50);
        match r {
            Err(err) => {
                assert!(short, "{net:?}: {}", render(&err));
                assert!(err.is_kind(Kind::InsufficientBalance), "{}", render(&err));
            }
            Ok(tx) => {
                assert!(!short, "{net:?}");
                assert_eq!(tx.tx_out.len(), 2);
            }
        }
    }
}

#[test]
fn multisig_sends_match_the_model() {
    let mut rng = SplitMix64::from_env("multisig_sends_match_the_model");
    let (mut sent, mut refused, mut with_change) = (0usize, 0usize, 0usize);
    for case in 0..cases() {
        let net = match rng.below(4) {
            0 => CurrencyNet::MAIN_NET,
            1 => TESTNET2_MAGIC,
            2 => CurrencyNet::TEST_NET3,
            _ => simnet().net,
        };
        let mut cfg = basic_config();
        cfg.relay_fee = Amount([10_000, 100_000, 1_000][rng.below(3) as usize]);
        let mut f = Fx::with(simnet_with_net(net), 1 + (case % 200) as u8, cfg);
        let mut txs = Txs::default();
        let acct = if rng.below(3) == 0 { f.second } else { 0 };
        fund_random(&mut f, &mut rng, acct, &mut txs);
        f.empty_block();
        for call in 0..3 {
            let unspent: i64 = f.unspent().iter().map(|(_, a)| a).sum();
            let amount = match rng.below(5) {
                0 => 1 + rng.below(1_000_000) as i64,
                1 => unspent.max(1),
                2 => (unspent - 60_000_000).max(1),
                _ => 100_000 + rng.below(200_000_000) as i64,
            };
            let n_keys = 1 + rng.below(3) as usize;
            let pubkeys: Vec<Vec<u8>> = (0..n_keys)
                .map(|i| {
                    if rng.below(2) == 0 {
                        f.pub_key(acct, rng.below(8) as u32)
                    } else {
                        foreign_pub_key(rng.below(1000) as u32 + i as u32)
                    }
                })
                .collect();
            let n_required = (1 + rng.below(n_keys as u64 + 1)) as i8;
            let req = MsReq {
                account: acct,
                amount,
                pubkeys,
                n_required,
                min_conf: rng.below(3) as i32,
            };
            let seed = [(case * 7 + call) as u8; 32];
            let mut twin = Prng::from_seed(seed);
            let want = model_multisig(&f, &req, &mut twin);
            let cursor_before = f.next_internal(acct);
            let mut ours = Prng::from_seed(seed);
            let keys: Vec<&[u8]> = req.pubkeys.iter().map(Vec::as_slice).collect();
            let got = f.w.create_multisig_tx_with(
                &Ctx::background(),
                req.account,
                Amount(req.amount),
                &keys,
                req.n_required,
                req.min_conf,
                &mut prng_source(&mut ours),
                RECEIVED,
            );
            assert_eq!(
                ours.uint64(),
                twin.uint64(),
                "case {case} call {call}: the same draws"
            );
            match (want, got) {
                (Ok(want), Ok((created, addr, script))) => {
                    assert_eq!(strip(&created.msg_tx), want, "case {case} call {call}");
                    assert_eq!(created.change_addr, None);
                    assert_eq!(created.change_index, -1);
                    assert_eq!(created.fee, Amount(0));
                    assert_eq!(script_of(&addr), want.tx_out[0].pk_script);
                    assert_eq!(stdaddr::hash160(&script), *addr.hash160().unwrap());
                    check_signed(&created.msg_tx, &txs);
                    assert_eq!(f.published().last(), Some(&created.msg_tx));
                    txs.add(&created.msg_tx);
                    let hash = created.msg_tx.tx_hash();
                    // OQ5 (b): recorded unmined, its inputs spent.
                    assert_eq!(f.recorded(&hash), Some(-1));
                    let left = f.unspent_keys();
                    for i in &created.msg_tx.tx_in {
                        assert!(!left.contains(&key(&i.previous_out_point)));
                    }
                    assert!(!f.locked_any(), "the lock set released");
                    let ms =
                        f.w.fetch_p2sh_multisig_output(&OutPoint {
                            hash,
                            index: 0,
                            tree: 0,
                        })
                        .expect("multisig row");
                    assert_eq!(ms.output_amount, Amount(req.amount));
                    assert_eq!(ms.redeem_script, script);
                    assert_eq!(ms.p2sh_address, addr);
                    sent += 1;
                    if want.tx_out.len() == 2 {
                        with_change += 1;
                        assert!(left.contains(&(hash, 1)), "the change credited");
                        assert_eq!(f.next_internal(acct), cursor_before + 1);
                    } else {
                        assert_eq!(f.next_internal(acct), cursor_before);
                    }
                }
                (Err(want), Err(err)) => {
                    assert!(
                        matches_model(&err, &want),
                        "case {case} call {call}: {} against {want:?}",
                        render(&err)
                    );
                    assert!(render(&err).starts_with("wallet.CreateMultisigTx: "));
                    assert!(!f.locked_any());
                    refused += 1;
                }
                (want, got) => panic!(
                    "case {case} call {call}: model {want:?}, wallet {:?}",
                    got.map(|g| g.0.msg_tx.tx_hash()).map_err(|e| render(&e))
                ),
            }
        }
    }
    eprintln!("multisig: {sent} sent ({with_change} with change), {refused} refused");
    if cases() >= 4 {
        assert!(sent > 0 && refused > 0 && with_change > 0);
    }
}

#[test]
fn consolidations_match_the_model() {
    let mut rng = SplitMix64::from_env("consolidations_match_the_model");
    let (mut done, mut refused) = (0usize, 0usize);
    for case in 0..cases() {
        let mut cfg = basic_config();
        cfg.relay_fee = Amount([10_000, 100_000][rng.below(2) as usize]);
        let net = if rng.below(3) == 0 {
            CurrencyNet::MAIN_NET
        } else {
            simnet().net
        };
        let mut f = Fx::with(simnet_with_net(net), 1 + (case % 200) as u8, cfg);
        let mut txs = Txs::default();
        let acct = if rng.below(3) == 0 { f.second } else { 0 };
        fund_random(&mut f, &mut rng, acct, &mut txs);
        if rng.below(2) == 0 {
            // Dust-sized outputs too.
            let small: Vec<i64> = (0..1 + rng.below(4))
                .map(|_| 1 + rng.below(20_000) as i64)
                .collect();
            let h = f.fund_mined(acct, &small);
            record_funding(&f, h, &mut txs);
        }
        if rng.below(2) == 0 {
            f.empty_block();
        }
        for call in 0..2 {
            let n = f.unspent().len() as i64;
            let inputs = match rng.below(6) {
                0 => -(rng.below(3) as i64) - 1,
                1 => 0,
                2 => i64::MAX,
                3 => 1,
                _ => rng.below(n as u64 + 3) as i64,
            };
            let change = match rng.below(3) {
                0 => Some(f.addr(acct, 0, rng.below(8) as u32)),
                1 => Some(
                    stdaddr::new_address_pub_key_hash_ecdsa_secp256k1_v0(&[3; 20], &f.params)
                        .unwrap(),
                ),
                _ => None,
            };
            let want = model_consolidate(&f, inputs, acct, change.as_ref());
            let got =
                f.w.consolidate_with(&Ctx::background(), inputs, acct, change.as_ref(), RECEIVED);
            match (want, got) {
                (Ok(want), Ok(hash)) => {
                    let tx = f.published().last().cloned().expect("published");
                    assert_eq!(tx.tx_hash(), hash);
                    assert_eq!(strip(&tx), want, "case {case} call {call}");
                    check_signed(&tx, &txs);
                    txs.add(&tx);
                    assert_eq!(f.recorded(&hash), Some(-1));
                    assert!(!f.locked_any());
                    done += 1;
                }
                (Err(want), Err(err)) => {
                    assert!(
                        matches_model(&err, &want),
                        "case {case} call {call}: {} against {want:?}",
                        render(&err)
                    );
                    assert!(render(&err).starts_with("wallet.Consolidate: "));
                    assert!(!f.locked_any());
                    refused += 1;
                }
                (want, got) => panic!(
                    "case {case} call {call} (inputs {inputs}): model {want:?}, wallet {:?}",
                    got.map_err(|e| render(&e))
                ),
            }
            f.empty_block();
        }
    }
    eprintln!("consolidate: {done} consolidated, {refused} refused");
    if cases() >= 4 {
        assert!(done > 0 && refused > 0);
    }
}

// --------------------------------------------------- OQ5 (b) and OQ7 (c)

/// OQ5 (b) (QK-0264, QK-0797): the transaction, its spends and its
/// credits are recorded before the publish. Go records only the multisig
/// output's row: after Go's call the input is still unspent and
/// selectable, and neither the change nor the P2SH output is credited.
#[test]
fn a_multisig_send_records_its_spend_and_change() {
    let mut f = Fx::new(11);
    let funding = f.fund_mined(0, &[500_000_000]);
    f.empty_block();
    let keys = [f.pub_key(0, 1), foreign_pub_key(1)];
    let key_refs: Vec<&[u8]> = keys.iter().map(Vec::as_slice).collect();
    let mut p = Prng::from_seed([1; 32]);
    let (created, addr, _script) =
        f.w.create_multisig_tx_with(
            &Ctx::background(),
            0,
            Amount(100_000_000),
            &key_refs,
            1,
            1,
            &mut prng_source(&mut p),
            RECEIVED,
        )
        .expect("sent");
    let tx = &created.msg_tx;
    let hash = tx.tx_hash();
    assert_eq!(tx.tx_in.len(), 1);
    assert_eq!(key(&tx.tx_in[0].previous_out_point), (funding, 0));
    assert_eq!(tx.tx_out.len(), 2, "with change");
    assert_eq!(f.recorded(&hash), Some(-1));
    let left = f.unspent_keys();
    assert!(!left.contains(&(funding, 0)), "the input spent");
    assert!(left.contains(&(hash, 1)), "the change credited");
    assert!(left.contains(&(hash, 0)), "the P2SH output credited");
    // The change's address is marked used, and the P2SH address recorded.
    assert_eq!(f.last_used_internal(0), 0);
    assert!(f.has_row(&addr));
    // A second send spends the change, not the spent output again (Go
    // would choose the funding output a second time, QK-0797).
    let mut p = Prng::from_seed([2; 32]);
    let (second, _, _) =
        f.w.create_multisig_tx_with(
            &Ctx::background(),
            0,
            Amount(10_000_000),
            &key_refs,
            1,
            0,
            &mut prng_source(&mut p),
            RECEIVED,
        )
        .expect("second");
    let spent: Vec<(Hash, u32)> = second
        .msg_tx
        .tx_in
        .iter()
        .map(|i| key(&i.previous_out_point))
        .collect();
    assert!(!spent.contains(&(funding, 0)));
    assert!(spent.iter().all(|k| k.0 == hash), "{spent:?}");
}

/// OQ7 (c) (QK-0793): the filter load after the publish fails. Go rolls
/// the whole write transaction back: on this wallet, whose internal branch
/// has no row and no used address, that removes the change address's row
/// this call wrote and the multisig script it imported, while the network
/// has the transaction. Here the transaction commits and Go's error is
/// returned.
#[test]
fn a_failure_after_the_multisig_publish_keeps_the_change_row() {
    let mut f = Fx::new(12);
    f.fund_mined(0, &[500_000_000]);
    f.empty_block();
    let change_addr = f.addr(0, 1, 0);
    assert!(!f.has_row(&change_addr), "no internal row before the call");
    f.backend
        .script_load_tx_filter(Err(ScriptedError::new(Kind::Other, "filter refused")));
    let keys = [foreign_pub_key(5)];
    let key_refs: Vec<&[u8]> = keys.iter().map(Vec::as_slice).collect();
    let p2sh = stdaddr::new_address_script_hash_v0(
        &stdscript::multi_sig_script_v0(1, &key_refs).unwrap(),
        &f.params,
    )
    .unwrap();
    let mut p = Prng::from_seed([3; 32]);
    let err =
        f.w.create_multisig_tx_with(
            &Ctx::background(),
            0,
            Amount(100_000_000),
            &key_refs,
            1,
            1,
            &mut prng_source(&mut p),
            RECEIVED,
        )
        .unwrap_err();
    assert_eq!(render(&err), "wallet.CreateMultisigTx: filter refused");
    let published = f.published();
    assert_eq!(published.len(), 1, "published before the failure");
    let hash = published[0].tx_hash();
    assert!(f.has_row(&change_addr), "the change row committed");
    assert!(f.has_row(&p2sh), "the multisig script committed");
    assert_eq!(f.recorded(&hash), Some(-1), "the record committed");
    assert!(f.unspent_keys().contains(&(hash, 1)));
    // The step after the failed one did not run: no multisig row.
    let err =
        f.w.fetch_p2sh_multisig_output(&OutPoint {
            hash,
            index: 0,
            tree: 0,
        })
        .unwrap_err();
    assert!(err.is_kind(Kind::NotExist));
    assert!(!f.locked_any());
    assert_eq!(f.next_internal(0), 1);
}

/// QK-0807 with OQ7 (c): a script `AddMultisigOut` refuses (a threshold
/// of 0, which `MultiSigScriptV0` builds, or 17 keys, a count no small
/// integer pushes) gets past the publish and the filter load and fails at
/// the multisig row, `invalid m-of-n multisig script`, with no fault
/// injected. Go's rollback then drops the change row and the imported
/// script while the network has the transaction; here the transaction,
/// its credits, the change row and the script commit, Go's error is
/// returned, and no multisig row is written.
#[test]
fn an_unrecordable_multisig_script_is_published_and_committed() {
    let seventeen: Vec<Vec<u8>> = (30..47).map(foreign_pub_key).collect();
    for (seed, keys, n) in [
        (16u8, vec![foreign_pub_key(7), foreign_pub_key(8)], 0i8),
        (17, seventeen, 1),
    ] {
        let mut f = Fx::new(seed);
        let funding = f.fund_mined(0, &[500_000_000]);
        f.empty_block();
        let change_addr = f.addr(0, 1, 0);
        assert!(!f.has_row(&change_addr), "no internal row before the call");
        let key_refs: Vec<&[u8]> = keys.iter().map(Vec::as_slice).collect();
        let ms_script = stdscript::multi_sig_script_v0(i64::from(n), &key_refs).unwrap();
        let p2sh = stdaddr::new_address_script_hash_v0(&ms_script, &f.params).unwrap();
        let mut p = Prng::from_seed([seed; 32]);
        let err =
            f.w.create_multisig_tx_with(
                &Ctx::background(),
                0,
                Amount(100_000_000),
                &key_refs,
                n,
                1,
                &mut prng_source(&mut p),
                RECEIVED,
            )
            .unwrap_err();
        assert_eq!(
            render(&err),
            "wallet.CreateMultisigTx: I/O error: invalid m-of-n multisig script",
            "{} keys, threshold {n}",
            keys.len()
        );
        assert!(err.is_kind(Kind::Io));
        let published = f.published();
        assert_eq!(published.len(), 1, "published before the failure");
        assert_eq!(published[0].tx_out[0].pk_script, script_of(&p2sh));
        let hash = published[0].tx_hash();
        assert!(f.has_row(&change_addr), "the change row committed");
        assert!(f.has_row(&p2sh), "the script committed");
        assert_eq!(f.recorded(&hash), Some(-1), "the record committed");
        let left = f.unspent_keys();
        assert!(!left.contains(&(funding, 0)), "the input spent");
        assert!(left.contains(&(hash, 0)) && left.contains(&(hash, 1)));
        let err =
            f.w.fetch_p2sh_multisig_output(&OutPoint {
                hash,
                index: 0,
                tree: 0,
            })
            .unwrap_err();
        assert!(err.is_kind(Kind::NotExist), "no multisig row");
        assert!(!f.locked_any());
    }
}

/// OQ5 (b) with an amount of 0: the record before the publish skips the
/// 0-atom P2SH output, as Go's `processTransactionRecord` skips it when the
/// transaction comes back (`wallet/chainntfns.go:568-571`), and nothing
/// else: the record, the spent input, the change credit and its used mark
/// and the multisig output's row are those of any other amount, the row's
/// value 0. The transaction coming back changes nothing, and the redeem
/// helper refuses the output, whose value no fee fits under. Against Go:
/// `a_zero_value_multisig_output_is_credited_on_neither_side` in
/// `purse-udb`'s `tests/oracle.rs`.
#[test]
fn a_zero_value_multisig_output_is_not_credited() {
    let mut f = Fx::new(18);
    let funding = f.fund_mined(0, &[500_000_000]);
    f.empty_block();
    let keys = [foreign_pub_key(9)];
    let key_refs: Vec<&[u8]> = keys.iter().map(Vec::as_slice).collect();
    let mut p = Prng::from_seed([18; 32]);
    let (created, addr, script) =
        f.w.create_multisig_tx_with(
            &Ctx::background(),
            0,
            Amount(0),
            &key_refs,
            1,
            1,
            &mut prng_source(&mut p),
            RECEIVED,
        )
        .expect("sent");
    let tx = created.msg_tx;
    let hash = tx.tx_hash();
    assert_eq!(tx.tx_out.len(), 2);
    assert_eq!(tx.tx_out[0].value, 0);
    assert_eq!(tx.tx_out[0].pk_script, script_of(&addr));
    assert_eq!(f.recorded(&hash), Some(-1), "recorded unmined");
    assert!(f.has_row(&addr), "the script imported");
    let change = vec![((hash, 1), tx.tx_out[1].value)];
    assert_eq!(
        f.unspent(),
        change,
        "the input {funding} spent, the change credited, the 0-atom output not"
    );
    assert_eq!(f.last_used_internal(0), 0, "the change child marked used");
    let outpoint = OutPoint {
        hash,
        index: 0,
        tree: 0,
    };
    let held = f.w.fetch_p2sh_multisig_output(&outpoint).expect("the row");
    assert_eq!(held.output_amount, Amount(0));
    assert_eq!(held.redeem_script, script);
    let mut redeem = MsgTx::default();
    redeem.tx_in.push(dummy_in());
    let err =
        f.w.prepare_redeem_multisig_out_tx_output(&mut redeem, &held, &script_of(&addr))
            .unwrap_err();
    assert!(
        render(&err).ends_with("is above output value 0 DCR"),
        "{}",
        render(&err)
    );

    f.w.add_transaction_received(&Ctx::background(), &tx, RECEIVED)
        .expect("the transaction coming back");
    assert_eq!(f.unspent(), change, "nothing credited when it returns");
}

/// The contrast: a negative value is not skipped. A send of −1 atom
/// (QK-0806) credits its P2SH output before the publish, as Go's
/// `processTransactionRecord` credits it.
#[test]
fn a_negative_multisig_output_is_credited() {
    let mut f = Fx::new(19);
    f.fund_mined(0, &[500_000_000]);
    f.empty_block();
    let tx = multisig_once(&f, -1, &[foreign_pub_key(9)], 1, 19).expect("sent");
    let hash = tx.tx_hash();
    let left: HashMap<_, _> = f.unspent().into_iter().collect();
    assert_eq!(
        left,
        HashMap::from([((hash, 0), -1), ((hash, 1), tx.tx_out[1].value)])
    );
}

/// A failed publish rolls everything back, as Go's does; the cursor stays
/// advanced (QK-0796) and the lock set holds nothing.
#[test]
fn a_failed_multisig_publish_rolls_back() {
    let mut f = Fx::new(13);
    let funding = f.fund_mined(0, &[500_000_000]);
    f.empty_block();
    f.backend
        .script_publish(Err(ScriptedError::new(Kind::Other, "refused")));
    let keys = [foreign_pub_key(6)];
    let key_refs: Vec<&[u8]> = keys.iter().map(Vec::as_slice).collect();
    let p2sh = stdaddr::new_address_script_hash_v0(
        &stdscript::multi_sig_script_v0(1, &key_refs).unwrap(),
        &f.params,
    )
    .unwrap();
    let mut p = Prng::from_seed([4; 32]);
    let err =
        f.w.create_multisig_tx_with(
            &Ctx::background(),
            0,
            Amount(100_000_000),
            &key_refs,
            1,
            1,
            &mut prng_source(&mut p),
            RECEIVED,
        )
        .unwrap_err();
    assert_eq!(render(&err), "wallet.CreateMultisigTx: refused");
    let hash = f.published()[0].tx_hash();
    assert_eq!(f.recorded(&hash), None);
    assert!(f.unspent_keys().contains(&(funding, 0)));
    assert!(!f.has_row(&f.addr(0, 1, 0)));
    assert!(!f.has_row(&p2sh));
    assert!(!f.locked_any());
    assert_eq!(f.next_internal(0), 1, "the cursor stays advanced");
    // The next send's change takes the following child.
    let mut p = Prng::from_seed([5; 32]);
    let (created, _, _) =
        f.w.create_multisig_tx_with(
            &Ctx::background(),
            0,
            Amount(100_000_000),
            &key_refs,
            1,
            1,
            &mut prng_source(&mut p),
            RECEIVED,
        )
        .expect("sent");
    assert_eq!(
        created.msg_tx.tx_out[1].pk_script,
        script_of(&f.addr(0, 1, 1))
    );
}

/// OQ7 (c) for an existing multisig script: importing it again is not an
/// error, and the second send records its own output.
#[test]
fn a_known_multisig_script_is_kept() {
    let mut f = Fx::new(14);
    f.fund_mined(0, &[300_000_000, 300_000_000]);
    f.empty_block();
    let keys = [f.pub_key(0, 2)];
    let key_refs: Vec<&[u8]> = keys.iter().map(Vec::as_slice).collect();
    for i in 0..2u8 {
        let mut p = Prng::from_seed([20 + i; 32]);
        let (created, _, _) =
            f.w.create_multisig_tx_with(
                &Ctx::background(),
                0,
                Amount(50_000_000),
                &key_refs,
                1,
                0,
                &mut prng_source(&mut p),
                RECEIVED,
            )
            .expect("sent");
        f.w.fetch_p2sh_multisig_output(&OutPoint {
            hash: created.msg_tx.tx_hash(),
            index: 0,
            tree: 0,
        })
        .expect("row");
    }
}

// -------------------------------------------------------------- failures

fn multisig_once(
    f: &Fx,
    amount: i64,
    keys: &[Vec<u8>],
    n: i8,
    seed: u8,
) -> Result<MsgTx, AnyError> {
    let key_refs: Vec<&[u8]> = keys.iter().map(Vec::as_slice).collect();
    let mut p = Prng::from_seed([seed; 32]);
    f.w.create_multisig_tx_with(
        &Ctx::background(),
        0,
        Amount(amount),
        &key_refs,
        n,
        0,
        &mut prng_source(&mut p),
        RECEIVED,
    )
    .map(|(c, _, _)| c.msg_tx)
}

#[test]
fn no_backend_fails_before_anything_is_drawn() {
    let mut f = Fx::new(15);
    f.fund_mined(0, &[500_000_000]);
    f.w.set_network_backend(None);
    let mut p = Prng::from_seed([7; 32]);
    let mut twin = Prng::from_seed([7; 32]);
    let keys = [foreign_pub_key(1)];
    let key_refs: Vec<&[u8]> = keys.iter().map(Vec::as_slice).collect();
    let err =
        f.w.create_multisig_tx_with(
            &Ctx::background(),
            0,
            Amount(1_000),
            &key_refs,
            1,
            0,
            &mut prng_source(&mut p),
            RECEIVED,
        )
        .unwrap_err();
    assert!(err.is_kind(Kind::NoPeers), "{}", render(&err));
    assert!(render(&err).starts_with("wallet.CreateMultisigTx: "));
    assert_eq!(p.uint64(), twin.uint64(), "nothing drawn");
    let err =
        f.w.consolidate_with(&Ctx::background(), 10, 0, None, RECEIVED)
            .unwrap_err();
    assert!(err.is_kind(Kind::NoPeers), "{}", render(&err));
    assert!(render(&err).starts_with("wallet.Consolidate: "));
    assert_eq!(f.next_internal(0), 0);
}

#[test]
fn locked_and_watching_only_wallets_are_refused_at_signing() {
    let mut f = Fx::new(16);
    f.fund_mined(0, &[500_000_000, 200_000_000]);
    f.empty_block();
    f.w.lock();
    let keys = vec![foreign_pub_key(2)];
    let err = multisig_once(&f, 1_000_000, &keys, 1, 8).unwrap_err();
    assert!(err.is_kind(Kind::Locked), "{}", render(&err));
    assert_eq!(f.next_internal(0), 1, "the change was taken");
    assert!(!f.has_row(&f.addr(0, 1, 0)), "rolled back");
    let err =
        f.w.consolidate_with(&Ctx::background(), 10, 0, None, RECEIVED)
            .unwrap_err();
    assert!(err.is_kind(Kind::Locked), "{}", render(&err));
    assert_eq!(f.next_internal(0), 2);
    assert!(f.published().is_empty());
    assert!(!f.locked_any());

    let mut w = Fx::watching(17);
    w.fund_mined(0, &[500_000_000, 200_000_000]);
    w.empty_block();
    // The address manager refuses the private key of a watching-only
    // wallet's account as locked.
    let err = multisig_once(&w, 1_000_000, &keys, 1, 9).unwrap_err();
    assert_eq!(
        render(&err),
        "wallet.CreateMultisigTx: wallet locked: default"
    );
    let err =
        w.w.consolidate_with(&Ctx::background(), 10, 0, None, RECEIVED)
            .unwrap_err();
    assert_eq!(render(&err), "wallet.Consolidate: wallet locked: default");
    assert!(w.published().is_empty());
    assert_eq!(w.next_internal(0), 2);
    assert!(!w.locked_any());
}

#[test]
fn multisig_argument_and_balance_errors() {
    let mut f = Fx::new(18);
    f.fund_mined(0, &[100_000_000]);
    f.empty_block();
    // More required signatures than keys: the script's error, after the
    // selection (the outputs were locked and are released).
    let keys = vec![foreign_pub_key(3)];
    let err = multisig_once(&f, 1_000_000, &keys, 2, 10).unwrap_err();
    assert!(
        render(&err).starts_with("wallet.CreateMultisigTx: unable to generate multisig script"),
        "{}",
        render(&err)
    );
    // A key that is not a compressed public key.
    let err = multisig_once(&f, 1_000_000, &[vec![2; 20]], 1, 11).unwrap_err();
    assert!(
        render(&err).contains("unsupported public key"),
        "{}",
        render(&err)
    );
    // Above the balance with the allowance.
    let err = multisig_once(&f, 100_000_000 - 20_000, &keys, 1, 12).unwrap_err();
    assert!(err.is_kind(Kind::InsufficientBalance), "{}", render(&err));
    assert_eq!(f.next_internal(0), 0, "no change taken");
    // The amount plus the allowance is 0: every eligible output is
    // selected, and with the only one locked there is none (spec 10 quirk
    // 29's branch, reachable through the library with this amount).
    let out0 = f.unspent()[0].0;
    f.w.lock_outpoint(&out0.0, out0.1);
    let err = multisig_once(&f, -30_000, &keys, 1, 13).unwrap_err();
    assert_eq!(
        render(&err),
        "wallet.CreateMultisigTx: not enough funds to send to multisig address"
    );
    f.w.unlock_outpoint(&out0.0, out0.1);
    assert!(f.published().is_empty());
}

/// The inputs equal the amount plus the allowance: the estimate assumes
/// no change, and the change is added all the same, with no dust test
/// (quirk 27).
#[test]
fn change_is_added_with_no_dust_test() {
    let mut f = Fx::new(19);
    f.fund_mined(0, &[100_000_000]);
    f.empty_block();
    let keys = vec![foreign_pub_key(4)];
    let tx = multisig_once(&f, 100_000_000 - 30_000, &keys, 1, 14).expect("sent");
    assert_eq!(tx.tx_out.len(), 2);
    let sizes = [110i64];
    let fee = purse_txrules::fee_for_serialize_size(
        f.w.relay_fee(),
        estimate_serialize_size(&sizes, &tx.tx_out[..1], 0),
    );
    assert_eq!(tx.tx_out[1].value, 30_000 - fee.0);
    assert!(
        purse_txrules::is_dust_output(&tx.tx_out[1], f.w.relay_fee()),
        "a dust change, added all the same"
    );
}

#[test]
fn consolidation_errors_and_counts() {
    let mut f = Fx::new(21);
    f.fund_mined(0, &[100_000_000]);
    f.empty_block();
    let err =
        f.w.consolidate_with(&Ctx::background(), 10, 0, None, RECEIVED)
            .unwrap_err();
    assert_eq!(
        render(&err),
        "wallet.Consolidate: too few outputs to consolidate"
    );
    assert_eq!(f.next_internal(0), 0, "no change taken");
    // Mined in the tip block: one confirmation, eligible at minconf 1.
    f.fund_mined(0, &[50_000_000, 25_000_000]);
    for inputs in [0i64, -1, -5, i64::MIN] {
        let err =
            f.w.consolidate_with(&Ctx::background(), inputs, 0, None, RECEIVED)
                .unwrap_err();
        assert_eq!(
            render(&err),
            "wallet.Consolidate: insufficient balance",
            "inputs {inputs}"
        );
    }
    // Each failure took a change address (QK-0796 for consolidate).
    assert_eq!(f.next_internal(0), 4);
    assert!(!f.has_row(&f.addr(0, 1, 0)));
    // Lowest keys first (the store's order): two inputs of three.
    let before: Vec<(Hash, u32)> = f.unspent().iter().map(|(k, _)| *k).collect();
    assert_eq!(before.len(), 3);
    let hash =
        f.w.consolidate_with(&Ctx::background(), 2, 0, None, RECEIVED)
            .expect("consolidated");
    let tx = f.published().last().cloned().unwrap();
    assert_eq!(tx.tx_hash(), hash);
    let ins: Vec<(Hash, u32)> = tx
        .tx_in
        .iter()
        .map(|i| key(&i.previous_out_point))
        .collect();
    assert_eq!(ins, before[..2]);
    let left = f.unspent_keys();
    assert!(
        !left.contains(&ins[0]) && !left.contains(&ins[1]),
        "now spent"
    );
    assert!(left.contains(&before[2]));
    assert_eq!(tx.tx_out[0].pk_script, script_of(&f.addr(0, 1, 4)));
    // The credit, its address marked used.
    assert!(f.unspent_keys().contains(&(hash, 0)));
    assert_eq!(f.last_used_internal(0), 4);
}

#[test]
fn consolidation_dust_is_insufficient_balance() {
    let mut f = Fx::new(22);
    f.fund_mined(0, &[1_000, 2_000, 3_000]);
    f.empty_block();
    let err =
        f.w.consolidate_with(&Ctx::background(), 10, 0, None, RECEIVED)
            .unwrap_err();
    assert!(err.is_kind(Kind::InsufficientBalance), "{}", render(&err));
    assert!(f.published().is_empty());
}

/// The mainnet magic caps the transaction at 100,000 bytes; simnet's
/// `MaxTxSize` does not cap it at this count.
#[test]
fn the_mainnet_size_cap() {
    let amounts = vec![1_000_000i64; 700];
    let mut m = Fx::with(simnet_with_net(CurrencyNet::MAIN_NET), 23, basic_config());
    m.fund_mined(0, &amounts);
    m.empty_block();
    let want = model_consolidate(&m, i64::MAX, 0, None).expect("model");
    assert!(want.tx_in.len() < 700);
    m.w.consolidate_with(&Ctx::background(), i64::MAX, 0, None, RECEIVED)
        .expect("consolidated");
    let tx = m.published().last().cloned().unwrap();
    assert_eq!(strip(&tx), want);
    let est = estimate_serialize_size(&vec![108; tx.tx_in.len()], &tx.tx_out, 0);
    assert!(est <= 100_000);
    assert!(estimate_serialize_size(&vec![108; tx.tx_in.len() + 1], &tx.tx_out, 0) > 100_000);
    assert!(tx.serialize_size() <= 100_000);

    let mut s = Fx::new(23);
    s.fund_mined(0, &amounts);
    s.empty_block();
    s.w.consolidate_with(&Ctx::background(), i64::MAX, 0, None, RECEIVED)
        .expect("consolidated");
    assert_eq!(s.published().last().unwrap().tx_in.len(), 700);
}

// ------------------------------------------------------ the redeem path

#[test]
fn fetch_of_an_unknown_output() {
    let f = Fx::new(24);
    let op = OutPoint {
        hash: Hash([0x42; 32]),
        index: 3,
        tree: 0,
    };
    let err = f.w.fetch_p2sh_multisig_output(&op).unwrap_err();
    assert!(err.is_kind(Kind::NotExist));
    assert!(
        render(&err).starts_with("wallet.FetchP2SHMultiSigOutput: "),
        "{}",
        render(&err)
    );
}

#[test]
fn prepare_redeem_estimates_the_fee() {
    let f = Fx::new(25);
    let ms = purse_wallet::P2shMultiSigOutput {
        out_point: dummy_in().previous_out_point,
        output_amount: Amount(10_000_000),
        containing_block: purse_wallet::BlockIdentity {
            hash: Hash::ZERO,
            height: 0,
        },
        p2sh_address: f.addr(0, 0, 0),
        redeem_script: Vec::new(),
        m: 1,
        n: 1,
        redeemer: None,
    };
    let dest = script_of(&f.addr(0, 0, 1));
    for inputs in 0..4usize {
        let mut tx = MsgTx::default();
        for _ in 0..inputs {
            tx.tx_in.push(dummy_in());
        }
        let before = tx.clone();
        f.w.prepare_redeem_multisig_out_tx_output(&mut tx, &ms, &dest)
            .expect("prepared");
        let fee = purse_txrules::fee_for_serialize_size(
            f.w.relay_fee(),
            estimate_serialize_size(&vec![110; inputs], &[out(0, dest.clone())], 0),
        );
        assert_eq!(tx.tx_in, before.tx_in);
        assert_eq!(tx.tx_out.len(), 1);
        assert_eq!(tx.tx_out[0].value, 10_000_000 - fee.0);
        assert_eq!(tx.tx_out[0].version, 0);
    }
    let small = purse_wallet::P2shMultiSigOutput {
        output_amount: Amount(20_000),
        ..ms
    };
    let mut tx = MsgTx::default();
    tx.tx_in.push(dummy_in());
    let err =
        f.w.prepare_redeem_multisig_out_tx_output(&mut tx, &small, &dest)
            .unwrap_err();
    let fee = purse_txrules::fee_for_serialize_size(
        f.w.relay_fee(),
        estimate_serialize_size(&[110], &[out(0, dest.clone())], 0),
    );
    assert_eq!(
        render(&err),
        format!(
            "wallet.PrepareRedeemMultiSigOutTxOutput: estimated fee {fee} is above output value {}",
            Amount(20_000)
        )
    );
    assert!(tx.tx_out.is_empty(), "nothing added");
}

/// sendtomultisig, then getmultisigoutinfo and redeemmultisigout's path:
/// fetch the output, prepare the redeem output, sign with the wallet's
/// keys, record; the fetch then names the redeemer.
#[test]
fn a_multisig_output_is_redeemed() {
    for (n_keys, own, n_required) in [(1usize, 1usize, 1i8), (3, 2, 2)] {
        let mut f = Fx::new(26);
        f.fund_mined(0, &[500_000_000]);
        f.empty_block();
        let mut keys: Vec<Vec<u8>> = (0..own).map(|i| f.pub_key(0, i as u32)).collect();
        for i in own..n_keys {
            keys.push(foreign_pub_key(i as u32));
        }
        let key_refs: Vec<&[u8]> = keys.iter().map(Vec::as_slice).collect();
        let mut p = Prng::from_seed([30; 32]);
        let (created, addr, script) =
            f.w.create_multisig_tx_with(
                &Ctx::background(),
                0,
                Amount(200_000_000),
                &key_refs,
                n_required,
                0,
                &mut prng_source(&mut p),
                RECEIVED,
            )
            .expect("sent");
        let hash = created.msg_tx.tx_hash();
        let op = OutPoint {
            hash,
            index: 0,
            tree: 0,
        };
        let ms = f.w.fetch_p2sh_multisig_output(&op).expect("fetched");
        assert_eq!(ms.out_point, op);
        assert_eq!(ms.output_amount, Amount(200_000_000));
        assert_eq!(ms.containing_block.hash, Hash::ZERO);
        assert_eq!(ms.containing_block.height, 0);
        assert_eq!(ms.p2sh_address, addr);
        assert_eq!(ms.redeem_script, script);
        assert_eq!((ms.m, ms.n), (n_required as u8, n_keys as u8));
        assert_eq!(ms.redeemer, None);

        let mut redeem = MsgTx::default();
        redeem.tx_in.push(TxIn {
            previous_out_point: op,
            sequence: u32::MAX,
            value_in: 200_000_000,
            block_height: 0,
            block_index: u32::MAX,
            signature_script: Vec::new(),
        });
        let dest = script_of(&f.addr(0, 0, 5));
        f.w.prepare_redeem_multisig_out_tx_output(&mut redeem, &ms, &dest)
            .expect("prepared");
        let (errs, res) = f.w.sign_transaction(
            &mut redeem,
            SIG_HASH_ALL,
            &PrevScripts::new(),
            &BTreeMap::new(),
            &HashMap::new(),
        );
        res.expect("signed");
        assert!(errs.is_empty(), "{errs:?}");
        validate_msg_tx(
            &Op::new("test"),
            &redeem,
            &[created.msg_tx.tx_out[0].pk_script.clone()],
        )
        .expect("valid");
        f.w.add_transaction_received(&Ctx::background(), &redeem, RECEIVED)
            .expect("recorded");
        let ms = f.w.fetch_p2sh_multisig_output(&op).expect("fetched");
        assert_eq!(
            ms.redeemer,
            Some(purse_wallet::OutputRedeemer {
                tx_hash: redeem.tx_hash(),
                input_index: 0,
            })
        );
    }
}

// -------------------------------------------------------- concurrency

/// The two paths hold the lock set, then the write transaction, then the
/// address buffers, as the sends and the record path do: run against
/// them on other threads, nothing deadlocks and no output is spent twice.
#[test]
fn the_paths_run_against_sends_and_records() {
    let mut f = Fx::new(27);
    let amounts = vec![20_000_000i64; 24];
    f.fund_mined(0, &amounts);
    f.empty_block();
    let f = Arc::new(f);
    within_guard(move || {
        let mut handles = Vec::new();
        for t in 0..4u8 {
            let f = Arc::clone(&f);
            handles.push(std::thread::spawn(move || {
                let keys = [foreign_pub_key(u32::from(t))];
                let key_refs: Vec<&[u8]> = keys.iter().map(Vec::as_slice).collect();
                for i in 0..3u8 {
                    let mut p = Prng::from_seed([t * 16 + i; 32]);
                    let _ = f.w.create_multisig_tx_with(
                        &Ctx::background(),
                        0,
                        Amount(1_000_000),
                        &key_refs,
                        1,
                        0,
                        &mut prng_source(&mut p),
                        RECEIVED,
                    );
                    let dest = vec![out(
                        2_000_000,
                        script_of(
                            &stdaddr::new_address_pub_key_hash_ecdsa_secp256k1_v0(
                                &[t; 20], &f.params,
                            )
                            .unwrap(),
                        ),
                    )];
                    let mut p = Prng::from_seed([t * 16 + i + 100; 32]);
                    let _ = f.w.send_outputs_with(
                        &Ctx::background(),
                        &dest,
                        0,
                        0,
                        0,
                        &mut prng_source(&mut p),
                        RECEIVED,
                    );
                    let _ =
                        f.w.consolidate_with(&Ctx::background(), 3, 0, None, RECEIVED);
                }
            }));
        }
        for h in handles {
            h.join().expect("thread");
        }
        let mut seen = HashSet::new();
        for tx in f.published() {
            if f.recorded(&tx.tx_hash()).is_none() {
                continue;
            }
            for i in &tx.tx_in {
                assert!(seen.insert(key(&i.previous_out_point)), "spent twice");
            }
        }
    });
}

#[test]
fn no_notification_is_sent() {
    let mut f = Fx::new(28);
    let sink = Arc::new(RecordingSink::new());
    f.w.set_notification_sink(Some(sink.clone()));
    f.fund_mined(0, &[300_000_000, 300_000_000, 300_000_000]);
    f.empty_block();
    let before = sink.notifications().len();
    f.w.consolidate_with(&Ctx::background(), 10, 0, None, RECEIVED)
        .expect("consolidated");
    multisig_once(&f, 10_000_000, &[foreign_pub_key(9)], 1, 40).expect("sent");
    assert_eq!(sink.notifications().len(), before, "QK-0794");
}

/// The two change sources' gap policies (`wallet/addresses.go:572-604`).
/// `txToMultisigInternal` builds its change source with the policy left
/// at its zero value, the error policy (`wallet/createtx.go:671-676`), so
/// with the internal cursor at the gap limit a send fails with kind
/// `Policy` before signing and publishes nothing. `compressWalletInternal`
/// passes the ignore policy (`:819-826`), so a consolidation past the
/// limit takes the next child and, whenever the cursor is a multiple of
/// the gap limit, first loads that many addresses from the cursor's child
/// into the backend's filter; a refused load fails the call before the
/// child is taken, and the next call loads again. The oracle shows the
/// same records on the four networks (the session with a gap limit of 2
/// in the hand-written scripts `84` to `87`).
#[test]
fn the_change_sources_keep_gos_gap_policies() {
    let cfg = Config {
        gap_limit: 2,
        ..basic_config()
    };
    let mut f = Fx::with(simnet(), 29, cfg);
    f.fund_mined(0, &[100_000_000; 8]);
    f.empty_block();
    let keys = [foreign_pub_key(11)];
    for seed in [50u8, 51] {
        f.backend
            .script_publish(Err(ScriptedError::new(Kind::Protocol, "refused")));
        let err = multisig_once(&f, 1_000_000, &keys, 1, seed).unwrap_err();
        assert!(err.is_kind(Kind::Protocol), "{}", render(&err));
    }
    assert_eq!(f.internal_cursor(0), 2, "each failure advanced the cursor");
    let published = f.published().len();
    let err = multisig_once(&f, 1_000_000, &keys, 1, 52).unwrap_err();
    assert_eq!(
        render(&err),
        "wallet.CreateMultisigTx: policy violation: generating next address violates the \
         unused address gap limit policy"
    );
    assert!(err.is_kind(Kind::Policy));
    assert_eq!(f.published().len(), published, "nothing published");
    assert_eq!(f.internal_cursor(0), 2);
    assert!(!f.locked_any());

    // The loads of the two internal addresses from child `from`.
    let loads_of = |f: &Fx, from: u32| -> usize {
        let want: Vec<String> = (from..from + 2)
            .map(|c| f.w.address_at_idx(0, 1, c).unwrap().to_string())
            .collect();
        f.backend
            .filter_loads()
            .iter()
            .filter(|l| !l.reload && l.addrs == want && l.outpoints.is_empty())
            .count()
    };
    let consolidate = |f: &Fx| {
        f.w.consolidate_with(&Ctx::background(), 2, 0, None, RECEIVED)
    };
    let change_of_last = |f: &Fx| f.published().last().unwrap().tx_out[0].pk_script.clone();
    assert_eq!((loads_of(&f, 2), loads_of(&f, 4)), (0, 0));
    consolidate(&f).expect("at a cursor of 2");
    assert_eq!(loads_of(&f, 2), 1, "loaded at a cursor of 2");
    assert_eq!(change_of_last(&f), script_of(&f.addr(0, 1, 2)));
    consolidate(&f).expect("at a cursor of 3");
    assert_eq!((loads_of(&f, 2), loads_of(&f, 4)), (1, 0), "no load at 3");
    assert_eq!(change_of_last(&f), script_of(&f.addr(0, 1, 3)));
    f.backend
        .script_load_tx_filter(Err(ScriptedError::new(Kind::Protocol, "refused")));
    let published = f.published().len();
    let err = consolidate(&f).unwrap_err();
    assert_eq!(
        render(&err),
        "wallet.Consolidate: protocol violation: refused"
    );
    assert_eq!(f.published().len(), published, "nothing published");
    assert_eq!(f.internal_cursor(0), 4, "no child taken");
    assert_eq!(loads_of(&f, 4), 1, "the refused load is recorded");
    assert!(!f.locked_any());
    consolidate(&f).expect("at a cursor of 4 again");
    assert_eq!(loads_of(&f, 4), 2, "loaded again");
    assert_eq!(change_of_last(&f), script_of(&f.addr(0, 1, 4)));
    // The error policy still refuses the send past the limit.
    let err = multisig_once(&f, 1_000_000, &keys, 1, 53).unwrap_err();
    assert!(err.is_kind(Kind::Policy), "{}", render(&err));
}

/// QK-0808: `txToMultisigInternal`'s sums of the amount with the
/// allowance (`wallet/createtx.go:595`, `:661`) and with the relay fee
/// estimate (`:667`, `:670`, `:682`) are unchecked `int64` sums. For an amount
/// above `i64::MAX` less the fee estimate both wrap: the selection
/// returns after the first eligible output, the balance check passes, and
/// the change, the input total less the wrapped sum, is negative; the
/// high-fee check sees the fee estimate (the outputs' sum wraps too), so
/// the transaction is signed and published with an output 0 of the
/// amount. Above `i64::MAX` less the allowance but not above `i64::MAX`
/// less the fee, only the selection's target wraps: one input, then
/// `InsufficientBalance`. Reproduced (Go's results in the hand-written
/// scripts `84` to `87`).
#[test]
fn an_amount_whose_sums_wrap_is_published_with_a_negative_change() {
    let funded = || {
        let mut f = Fx::new(30);
        f.fund_mined(0, &[100_000_000, 200_000_000]);
        f.empty_block();
        f
    };
    let keys = [foreign_pub_key(12)];
    for (amount, seed) in [(i64::MAX, 54u8), (i64::MAX - 1000, 55)] {
        let f = funded();
        let tx = multisig_once(&f, amount, &keys, 1, seed).expect("published");
        assert_eq!(f.published().last(), Some(&tx));
        assert_eq!(tx.tx_in.len(), 1, "the first eligible output alone");
        assert_eq!(tx.tx_out.len(), 2);
        assert_eq!(tx.tx_out[0].value, amount);
        assert!(tx.tx_out[1].value < 0, "a negative change");
        let fee = tx
            .tx_in
            .iter()
            .map(|i| i.value_in)
            .fold(0i64, i64::wrapping_add)
            .wrapping_sub(tx.tx_out[0].value.wrapping_add(tx.tx_out[1].value));
        assert!(fee > 0 && fee < 100_000, "the fee estimate: {fee}");
    }
    let f = funded();
    for amount in [i64::MAX - 29_999, i64::MAX - 30_000] {
        let err = multisig_once(&f, amount, &keys, 1, 56).unwrap_err();
        assert!(
            err.is_kind(Kind::InsufficientBalance),
            "{amount}: {}",
            render(&err)
        );
    }
    assert!(!f.locked_any());
}
