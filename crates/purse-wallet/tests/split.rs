// Copyright (c) 2026 The dcr-purse developers
// Use of this source code is governed by an ISC license that can be found in
// the LICENSE file.

//! The wallet's individual split transaction (`individualSplit`,
//! `wallet/createtx.go:1095-1150`; spec 10 §4.16; OQ9 (a)) against Go's
//! rules, read from the pinned source, over simnet wallets with mined and
//! unmined outputs in two BIP0044 accounts.
//!
//! The model of a split is a transliteration of Go's steps over a twin of
//! the random stream: the split address is the source account's next
//! internal child under the wrap gap policy, computed from the address
//! buffers before the call (`last_used + 1 + cursor`, the cursor taken
//! as 0 once it has reached the gap limit); `count` outputs of the
//! per-ticket amount pay it; the change address is the change account's
//! next internal child by the same rule after the split address was taken;
//! the store's input source is made on the twin over the source account,
//! its confirmations and the tip, the locked outpoints ignored, and
//! `purse_txauthor`'s loop runs with the relay fee and the network's size
//! limit; no change position is drawn. The wallet's transaction must
//! carry the model's outputs, in order (the change last), and its inputs,
//! and the two streams must stand at the same place afterwards: the
//! wallet drew the selection's bytes and nothing else. Independently of
//! `purse_txauthor`, the fee of a transaction with change is checked to be
//! the relay fee for the worst-case size of its inputs, its split outputs
//! and a P2PKH change output.
//!
//! The property test (`PURSE_WALLET_SPLIT_SCRIPTS` cases of three splits,
//! 12 by default, from `PURSE_TEST_SEED`) runs that over random UTXO sets,
//! counts (0 to 12, and sometimes 40), ticket prices and relay fees through
//! `needed_per_ticket`, confirmation counts, source and change accounts,
//! caller locks, `dont_sign_tx` and refused publishes, and checks after
//! each split the record, the publish, the change row (written for
//! `dont_sign_tx` too, QK-0272), both internal cursors and the lock set.
//!
//! The targeted tests cover a split without change (an exact input and a
//! dust remainder), a count of 0 (with change, without, and at no relay
//! fee), output totals near the ends of `int64` (QK-0744, QK-0753), many
//! outputs, the wrap gap policy of the split address and of the change
//! source at a gap limit of 2, a locked and a watching-only wallet
//! (refused when signing, authored with `dont_sign_tx`), an insufficient
//! balance, the high-fee guard and the option that skips it, minimum
//! confirmations, a refused publish abandoning the split (QK-0804), no
//! backend leaving it recorded (QK-0204), the outpoints loaded into the
//! filter after the publish and a refused filter load, the imported
//! account as source and as change account, and splits on several threads
//! against sends, records and address issuers.
//!
//! None of this runs Go; the differential against the wallet copy is the
//! operation-script runner's (`crates/purse-udb/tests/oracle.rs`, scripts
//! `89` to `94` and `generated_wallet_split_scripts_match_go`).

#![allow(
    clippy::arithmetic_side_effects,
    reason = "test code: small indexes, counts and amounts"
)]

mod support;

use std::collections::HashSet;
use std::sync::Arc;

use dcroxide_chaincfg::Params;
use dcroxide_chainhash::Hash;
use dcroxide_crypto::rand::Prng;
use dcroxide_gcs::{FilterV2, blockcf2};
use dcroxide_txscript::stdaddr::{self, Address};
use dcroxide_wire::{BlockHeader, MsgTx, OutPoint, TxIn, TxOut};
use purse_dcrutil::Amount;
use purse_errors::{AnyError, DAEMON_SEPARATOR, Kind};
use purse_hdkeychain::{ExtendedKey, HARDENED_KEY_START};
use purse_snacl::{Limits, OsRandom, RandomSource, RandomSourceError};
use purse_store::{Hash32, HeaderBytes, Store};
use purse_testutil::SplitMix64;
use purse_txauthor::{AuthoredTx, ChangeSource};
use purse_txrules::txsizes::{REDEEM_P2PKH_SIG_SCRIPT_SIZE, estimate_serialize_size};
use purse_udb::addrmgr::IMPORTED_ADDR_ACCOUNT;
use purse_udb::txstore::{BlockMeta, TxRecord};
use purse_wallet::{
    Config, Ctx, Notification, PurchaseTicketsRequest, RecordingSink, ScriptedBackend,
    ScriptedError, Wallet, needed_per_ticket, prng_source,
};
use support::{PRIV_PASS, PUB_PASS, basic_config, memory_store};

/// The received time every test passes.
const RECEIVED: i64 = 1_800_000_000;

/// The change script size of the wallet's P2PKH change source.
const P2PKH_SCRIPT_SIZE: i64 = 25;

fn render(err: &AnyError) -> String {
    err.render(DAEMON_SEPARATOR)
}

fn simnet() -> Params {
    dcroxide_chaincfg::simnet_params()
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

fn req(count: i64, source: u32, change: u32, min_conf: i32) -> PurchaseTicketsRequest {
    PurchaseTicketsRequest {
        count,
        source_account: source,
        change_account: change,
        min_conf,
        dont_sign_tx: false,
        ..PurchaseTicketsRequest::default()
    }
}

/// A random source over a [`Prng`], counting the bytes it gives.
struct Counting<'a> {
    prng: &'a mut Prng,
    drawn: usize,
}

impl RandomSource for Counting<'_> {
    fn fill(&mut self, buf: &mut [u8]) -> Result<(), RandomSourceError> {
        buf.fill(0);
        self.prng.read(buf);
        self.drawn += buf.len();
        Ok(())
    }
}

/// A change source paying a fixed script with a declared size.
struct Sized(Vec<u8>, i64);

impl ChangeSource for Sized {
    fn script(&mut self) -> Result<(Vec<u8>, u16), AnyError> {
        Ok((self.0.clone(), 0))
    }
    fn script_size(&self) -> i64 {
        self.1
    }
}

/// What Go's `individualSplit` does for a request on the wallet's state
/// now (see the module documentation).
struct Model {
    split_child: u32,
    split_script: Vec<u8>,
    change_account: u32,
    change_child: u32,
    change_script: Vec<u8>,
    atx: Result<AuthoredTx, AnyError>,
}

/// A simnet wallet with a second BIP0044 account, each account's
/// external branch recorded through child 7 and no internal row,
/// unlocked, with the scripted backend and the recording sink installed.
struct Fx {
    store: Arc<Store>,
    w: Wallet,
    params: Params,
    backend: Arc<ScriptedBackend>,
    sink: Arc<RecordingSink>,
    second: u32,
    tip: i32,
    prev: Hash,
    nonce: u32,
    next_ext: u32,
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
    fn new(seed: &[u8]) -> Fx {
        Fx::with_config(seed, basic_config())
    }

    fn with_config(seed: &[u8], cfg: Config) -> Fx {
        let params = simnet();
        let store = Arc::new(memory_store());
        purse_wallet::create(
            &store,
            &params,
            PUB_PASS,
            PRIV_PASS,
            Some(seed),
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
        // Reopened so that every account has its address buffers.
        let w = open(&store, &params, cfg);
        w.unlock(PRIV_PASS, None).expect("unlock");
        let backend = Arc::new(ScriptedBackend::new());
        let sink = Arc::new(RecordingSink::new());
        w.set_network_backend(Some(backend.clone()));
        w.set_notification_sink(Some(sink.clone()));
        let genesis = params.genesis_hash;
        Fx {
            store,
            w,
            params,
            backend,
            sink,
            second,
            tip: 0,
            prev: genesis,
            nonce: 0,
            next_ext: 0,
        }
    }

    fn addr(&self, acct: u32, branch: u32, child: u32) -> Address {
        self.w
            .address_at_idx(acct, branch, child)
            .expect("address")
            .address()
            .clone()
    }

    /// One of an account's first eight external addresses, in turn.
    fn pay(&mut self, acct: u32) -> Vec<u8> {
        let child = self.next_ext % 8;
        self.next_ext += 1;
        script_of(&self.addr(acct, 0, child))
    }

    fn foreign_script(&mut self) -> Vec<u8> {
        self.nonce += 1;
        let mut h = [0x77u8; 20];
        h[..4].copy_from_slice(&self.nonce.to_le_bytes());
        script_of(&stdaddr::new_address_pub_key_hash_ecdsa_secp256k1_v0(&h, &self.params).unwrap())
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
        let msg = MsgTx {
            tx_in,
            tx_out,
            ..MsgTx::default()
        };
        let hash = msg.tx_hash();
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
        let n = u32::try_from(amounts.len()).unwrap();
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

    fn unspent(&self) -> Vec<(Hash, u32)> {
        self.store
            .view(|tx| {
                let mut r = tx;
                self.w.tx_store().unspent_outputs(&mut r)
            })
            .expect("unspent")
            .iter()
            .map(|c| key(&c.outpoint))
            .collect()
    }

    fn locked_set(&self) -> HashSet<(Hash, u32)> {
        let held = self.w.hold_outpoints();
        self.unspent()
            .into_iter()
            .filter(|k| held.contains(&k.0, k.1))
            .collect()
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

    /// The internal branch's last returned child in the database.
    fn last_returned_internal(&self, acct: u32) -> u32 {
        self.store
            .view(|tx| {
                let mut r = tx;
                self.w.manager().account_properties(&mut r, acct)
            })
            .expect("properties")
            .last_returned_internal_index
    }

    fn published(&self) -> Vec<MsgTx> {
        self.backend.published().into_iter().flatten().collect()
    }

    /// The internal children the wrap gap policy issues for `acct` in the
    /// next `n` issues (Go's `nextAddress`, `wallet/addresses.go:
    /// 566-598`): `last_used + 1 + cursor`, the cursor set to 0 first
    /// when it has reached the gap limit, then advanced.
    fn wrap_children(&self, acct: u32, n: usize) -> Vec<u32> {
        let [_, int] = self.w.address_buffer_state(acct).expect("buffers");
        let gap = self.w.gap_limit();
        let mut cursor = int.cursor;
        (0..n)
            .map(|_| {
                if cursor >= gap {
                    cursor = 0;
                }
                let child = int.last_used.wrapping_add(1).wrapping_add(cursor);
                cursor += 1;
                child
            })
            .collect()
    }

    /// Go's `individualSplit` for `r` and `needed` on the wallet's state
    /// now, drawing from `twin`.
    fn model(&self, twin: &mut Prng, r: &PurchaseTicketsRequest, needed: Amount) -> Model {
        let change_account = if r.change_account == IMPORTED_ADDR_ACCOUNT {
            0
        } else {
            r.change_account
        };
        let (split_child, change_child) = if change_account == r.source_account {
            let c = self.wrap_children(r.source_account, 2);
            (c[0], c[1])
        } else {
            (
                self.wrap_children(r.source_account, 1)[0],
                self.wrap_children(change_account, 1)[0],
            )
        };
        let split_script = script_of(&self.addr(r.source_account, 1, split_child));
        let change_script = script_of(&self.addr(change_account, 1, change_child));
        let outputs: Vec<TxOut> = (0..r.count.max(0))
            .map(|_| out(needed.0, split_script.clone()))
            .collect();
        let held = self.locked_set();
        let fee = self.w.relay_fee();
        let max = i64::try_from(self.params.max_tx_size).unwrap();
        let atx = self.store.view(|tx| -> Result<AuthoredTx, AnyError> {
            let mut rd = tx;
            let (_, tip) = self.w.tx_store().main_chain_tip(&mut rd)?;
            let ignore = |op: &OutPoint| held.contains(&key(op));
            let mut src = prng_source(twin);
            let mut source = self.w.tx_store().make_input_source(
                &mut rd,
                &mut src,
                r.source_account,
                r.min_conf,
                tip,
                Some(&ignore),
            )?;
            let mut change = Sized(change_script.clone(), P2PKH_SCRIPT_SIZE);
            Ok(purse_txauthor::new_unsigned_transaction(
                outputs,
                fee,
                &mut source,
                &mut change,
                max,
            )?)
        });
        Model {
            split_child,
            split_script,
            change_account,
            change_child,
            change_script,
            atx,
        }
    }

    fn split(
        &self,
        prng: &mut Prng,
        r: &PurchaseTicketsRequest,
        needed: Amount,
    ) -> (Result<(MsgTx, Vec<usize>), AnyError>, usize) {
        let mut s = Counting { prng, drawn: 0 };
        let got = self
            .w
            .individual_split_with(&Ctx::background(), r, needed, &mut s, RECEIVED);
        (got, s.drawn)
    }
}

fn same_place(a: &mut Prng, b: &mut Prng) -> bool {
    a.uint64() == b.uint64()
}

/// Holds the wallet's transaction to the model and to Go's rules: the
/// model's outputs in order, its inputs, the indexes `0..count`, every
/// split output paying the split address, change last, the fee of a
/// transaction with change the relay fee for its worst-case size, and the
/// inputs signed unless `dont_sign_tx`.
fn check_against_model(
    tx: &MsgTx,
    indexes: &[usize],
    model: &Model,
    atx: &AuthoredTx,
    r: &PurchaseTicketsRequest,
    needed: Amount,
    relay_fee: Amount,
) {
    let count = usize::try_from(r.count.max(0)).unwrap();
    assert_eq!(indexes, (0..count).collect::<Vec<_>>(), "the split indexes");
    assert_eq!(tx.version, 1);
    assert_eq!((tx.lock_time, tx.expiry), (0, 0));
    assert_eq!(tx.tx_out, atx.tx.tx_out, "outputs and their order");
    for o in &tx.tx_out[..count] {
        assert_eq!(o.value, needed.0);
        assert_eq!(o.pk_script, model.split_script);
        assert_eq!(o.version, 0);
    }
    let with_change = tx.tx_out.len() == count + 1;
    assert!(with_change || tx.tx_out.len() == count);
    if with_change {
        assert_eq!(
            tx.tx_out[count].pk_script, model.change_script,
            "change last"
        );
    }
    let ins: Vec<_> = tx
        .tx_in
        .iter()
        .map(|i| (i.previous_out_point, i.value_in, i.sequence))
        .collect();
    let want: Vec<_> = atx
        .tx
        .tx_in
        .iter()
        .map(|i| (i.previous_out_point, i.value_in, i.sequence))
        .collect();
    assert_eq!(ins, want, "inputs");
    let total_in: i64 = tx.tx_in.iter().map(|i| i.value_in).sum();
    let total_out: i64 = tx.tx_out.iter().map(|o| o.value).sum();
    let sizes = vec![REDEEM_P2PKH_SIG_SCRIPT_SIZE; tx.tx_in.len()];
    let fee_with_change = purse_txrules::fee_for_serialize_size(
        relay_fee,
        estimate_serialize_size(&sizes, &tx.tx_out[..count], P2PKH_SCRIPT_SIZE),
    );
    if with_change {
        assert_eq!(
            total_in - total_out,
            fee_with_change.0,
            "the change pays the fee"
        );
    } else {
        assert!(total_in - total_out >= fee_with_change.0 - relay_fee.0);
    }
    if r.dont_sign_tx {
        assert!(tx.tx_in.iter().all(|i| i.signature_script.is_empty()));
    } else {
        assert!(tx.tx_in.iter().all(|i| !i.signature_script.is_empty()));
    }
}

#[test]
fn a_split_is_authored_recorded_and_published_in_go_s_steps() {
    let mut f = Fx::new(&[1; 32]);
    let funding = f.fund_mined(0, &[30_000_000, 40_000_000, 50_000_000]);
    let needed = needed_per_ticket(Amount(20_000_000), f.w.relay_fee());
    let r = req(3, 0, 0, 1);
    let key32 = [7u8; 32];
    let mut ours = Prng::from_seed(key32);
    let mut twin = Prng::from_seed(key32);
    let model = f.model(&mut twin, &r, needed);
    let atx = model.atx.as_ref().expect("model");
    assert!(atx.change_index >= 0, "the scenario makes change");
    assert_eq!((model.split_child, model.change_child), (0, 1));
    let (got, drawn) = f.split(&mut ours, &r, needed);
    let (tx, indexes) = got.expect("split");
    assert!(drawn > 0);
    assert!(same_place(&mut ours, &mut twin), "the same bytes drawn");
    check_against_model(&tx, &indexes, &model, atx, &r, needed, f.w.relay_fee());
    assert_eq!(atx.change_index, 3, "no change position drawn");

    // Published once, recorded unmined, inputs spent, every output
    // credited (the split outputs pay the wallet's own address).
    let hash = tx.tx_hash();
    assert_eq!(f.published(), vec![tx.clone()]);
    assert_eq!(f.recorded(&hash), Some(-1));
    for i in &tx.tx_in {
        assert_eq!(i.previous_out_point.hash, funding);
        assert!(!f.unspent().contains(&key(&i.previous_out_point)));
    }
    for i in 0..4u32 {
        assert!(f.unspent().contains(&(hash, i)));
    }
    // Both internal addresses recorded, the last returned raised (OQ4
    // (b)), both used by the record: the cursor sits after them.
    assert!(f.has_row(&f.addr(0, 1, 0)));
    assert!(f.has_row(&f.addr(0, 1, 1)));
    assert_eq!(f.last_returned_internal(0), 1);
    assert_eq!(f.next_internal(0), 2);
    // The record marks both used in the database; the buffer in memory
    // moves only with discovery, as Go's does.
    let [_, int] = f.w.address_buffer_state(0).unwrap();
    assert_eq!((int.last_used, int.cursor), (u32::MAX, 2));
    assert!(f.locked_set().is_empty());
    // One unmined notification, of this transaction.
    let notes: Vec<Hash> = f
        .sink
        .notifications()
        .iter()
        .filter_map(|n| match n {
            Notification::UnminedTransaction(d) => Some(Hash(d.record.hash().0)),
            _ => None,
        })
        .collect();
    assert_eq!(notes, vec![hash]);
    // Every output loaded into the filter after the publish.
    let loads = f.backend.filter_loads();
    for i in 0..4u32 {
        assert!(
            loads.iter().any(|l| l.outpoints.contains(&(hash, i, 0))),
            "output {i} watched: {loads:?}"
        );
    }
}

#[test]
fn splits_follow_the_model_draw_for_draw() {
    let mut rng = SplitMix64::from_env("splits_follow_the_model_draw_for_draw");
    let n: usize = std::env::var("PURSE_WALLET_SPLIT_SCRIPTS")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(12);
    for case in 0..n {
        let seed = rng.bytes(32);
        let mut f = Fx::new(&seed);
        let fee = [10_000i64, 100_000, 250_000, 1_000_000][rng.below(4) as usize];
        f.w.set_relay_fee(Amount(fee));
        for _ in 0..1 + rng.below(4) {
            let acct = if rng.below(3) == 0 { f.second } else { 0 };
            let k = 1 + rng.below(4) as usize;
            let amounts: Vec<i64> = (0..k)
                .map(|_| 2_000_000 + rng.below(300_000_000) as i64)
                .collect();
            if rng.below(2) == 0 {
                f.fund_mined(acct, &amounts);
            } else {
                f.fund_unmined(acct, &amounts);
            }
        }
        for k in &f.unspent() {
            if rng.below(6) == 0 {
                f.w.lock_outpoint(&k.0, k.1);
            }
        }
        let user_locked = f.locked_set();
        let mut spent_unmined: HashSet<(Hash, u32)> = HashSet::new();
        for step in 0..3 {
            let source = if rng.below(3) == 0 { f.second } else { 0 };
            let change = match rng.below(5) {
                0 => f.second,
                1 => IMPORTED_ADDR_ACCOUNT,
                _ => source,
            };
            let count = match rng.below(8) {
                0 => 40,
                _ => rng.below(13) as i64,
            };
            let price = [1_000_000i64, 5_000_000, 20_000_000][rng.below(3) as usize];
            let needed = needed_per_ticket(Amount(price), f.w.relay_fee());
            let r = PurchaseTicketsRequest {
                dont_sign_tx: rng.below(4) == 0,
                ..req(count, source, change, rng.below(2) as i32)
            };
            let key32: [u8; 32] = rng.bytes(32).try_into().unwrap();
            let mut ours = Prng::from_seed(key32);
            let mut twin = Prng::from_seed(key32);
            let model = f.model(&mut twin, &r, needed);
            // A refused publish, scripted only where the split reaches the
            // publish (the record cannot refuse a double spend at minconf
            // 1), so that no scripted result is left for a later call.
            let refuse =
                !r.dont_sign_tx && model.atx.is_ok() && r.min_conf == 1 && rng.below(5) == 0;
            if refuse {
                f.backend
                    .script_publish(Err(ScriptedError::new(Kind::Other, "rejected")));
            }
            let change_addr = f.addr(model.change_account, 1, model.change_child);
            let change_row_before = f.has_row(&change_addr);
            let lr_change_before = f.last_returned_internal(model.change_account);
            let before = f.published().len();
            let (got, _) = f.split(&mut ours, &r, needed);
            let ctx = format!("case {case} step {step} {r:?}");
            assert!(
                same_place(&mut ours, &mut twin),
                "{ctx}: the same bytes drawn"
            );
            // The split address is always taken first.
            let same = model.change_account == source;
            match (&model.atx, got) {
                (Ok(atx), Ok((tx, indexes))) => {
                    check_against_model(&tx, &indexes, &model, atx, &r, needed, f.w.relay_fee());
                    let hash = tx.tx_hash();
                    let took_change = atx.change_index >= 0;
                    if r.dont_sign_tx {
                        assert_eq!(f.published().len(), before, "{ctx}");
                        assert_eq!(f.recorded(&hash), None, "{ctx}");
                        // QK-0272, fixed: the change row and last returned
                        // child are written when the split has change.
                        if took_change {
                            assert!(f.has_row(&change_addr), "{ctx}");
                        } else if !change_row_before {
                            assert!(!f.has_row(&change_addr), "{ctx}");
                        }
                        let mut want = (lr_change_before != u32::MAX).then_some(lr_change_before);
                        if same {
                            want =
                                Some(want.map_or(model.split_child, |v| v.max(model.split_child)));
                        }
                        if took_change {
                            want = Some(
                                want.map_or(model.change_child, |v| v.max(model.change_child)),
                            );
                        }
                        assert_eq!(
                            f.last_returned_internal(model.change_account),
                            want.unwrap_or(u32::MAX),
                            "{ctx}"
                        );
                    } else {
                        let published = f.published();
                        assert_eq!(published.len(), before + 1, "{ctx}");
                        assert_eq!(published.last().unwrap(), &tx, "{ctx}");
                        assert_eq!(f.recorded(&hash), Some(-1), "{ctx}");
                        if took_change {
                            assert!(f.has_row(&change_addr), "{ctx}");
                        }
                        for i in &tx.tx_in {
                            assert!(!user_locked.contains(&key(&i.previous_out_point)));
                        }
                        spent_unmined.extend(tx.tx_in.iter().map(|i| key(&i.previous_out_point)));
                    }
                }
                (Ok(atx), Err(got)) if refuse => {
                    assert_eq!(render(&got), "individualSplit: rejected", "{ctx}");
                    let published = f.published();
                    assert_eq!(published.len(), before + 1, "{ctx}");
                    let hash = published.last().unwrap().tx_hash();
                    assert_eq!(&published.last().unwrap().tx_out, &atx.tx.tx_out);
                    assert_eq!(f.recorded(&hash), None, "{ctx}: abandoned");
                }
                // At minconf 0 the store offers an unmined credit that an
                // unmined split spends (QK-0105); the record refuses it.
                (Ok(atx), Err(got)) if got.is_kind(Kind::DoubleSpend) => {
                    assert_eq!(r.min_conf, 0, "{ctx}");
                    assert!(
                        atx.tx
                            .tx_in
                            .iter()
                            .any(|i| spent_unmined.contains(&key(&i.previous_out_point))),
                        "{ctx}: {}",
                        render(&got)
                    );
                    assert!(render(&got).starts_with("individualSplit: "));
                    assert_eq!(f.published().len(), before);
                }
                (Err(want), Err(got)) => {
                    assert!(
                        want.is_kind(Kind::InsufficientBalance),
                        "{ctx}: {}",
                        render(want)
                    );
                    assert!(
                        got.is_kind(Kind::InsufficientBalance),
                        "{ctx}: {}",
                        render(&got)
                    );
                    assert!(render(&got).starts_with("individualSplit: "));
                    assert_eq!(f.published().len(), before);
                }
                (m, g) => panic!(
                    "{ctx}: model {:?}, wallet {:?}",
                    m.as_ref().map(|a| a.tx.tx_hash()).map_err(render),
                    g.map(|(t, _)| t.tx_hash()).map_err(|e| render(&e))
                ),
            }
            // Only the caller's locks remain.
            assert_eq!(f.locked_set(), user_locked, "{ctx}");
        }
    }
}

/// The internal cursors after each outcome: the split address is taken
/// first, the change address only when there is change; neither is given
/// back by a failure (QK-0796).
#[test]
fn the_cursors_advance_as_go_s_do() {
    let mut f = Fx::new(&[2; 32]);
    f.fund_mined(0, &[90_000_000]);
    let needed = Amount(10_000_000);
    let mut p = Prng::from_seed([2; 32]);
    // An insufficient balance: the split address only.
    let (got, _) = f.split(&mut p, &req(20, 0, f.second, 1), needed);
    assert!(got.unwrap_err().is_kind(Kind::InsufficientBalance));
    assert_eq!(f.next_internal(0), 1);
    assert_eq!(f.next_internal(f.second), 0);
    assert!(f.has_row(&f.addr(0, 1, 0)), "its own write transaction");
    // A split with change into the second account.
    let (got, _) = f.split(&mut p, &req(2, 0, f.second, 1), needed);
    let (tx, _) = got.expect("split");
    assert_eq!(tx.tx_out[2].pk_script, script_of(&f.addr(f.second, 1, 0)));
    assert_eq!(tx.tx_out[0].pk_script, script_of(&f.addr(0, 1, 1)));
    assert_eq!(f.next_internal(0), 2);
    assert_eq!(f.next_internal(f.second), 1);
}

#[test]
fn a_split_without_change_pays_the_remainder_as_fee() {
    let relay = Amount(100_000);
    let needed = Amount(20_000_000);
    // One P2PKH input, two split outputs of 25-byte scripts, no change.
    let split_outs = vec![out(needed.0, vec![0; 25]); 2];
    let fee = purse_txrules::fee_for_serialize_size(
        relay,
        estimate_serialize_size(&[REDEEM_P2PKH_SIG_SCRIPT_SIZE], &split_outs, 0),
    );
    let with_change_fee = purse_txrules::fee_for_serialize_size(
        relay,
        estimate_serialize_size(&[REDEEM_P2PKH_SIG_SCRIPT_SIZE], &split_outs, 25),
    );
    // An input of exactly the outputs and the fee with change leaves no
    // change; so does a dust remainder.
    for extra in [0i64, 100] {
        let mut f = Fx::new(&[3; 32]);
        let amount = 2 * needed.0 + with_change_fee.0 + extra;
        f.fund_mined(0, &[amount]);
        let r = req(2, 0, 0, 1);
        let mut p = Prng::from_seed([3; 32]);
        let mut twin = Prng::from_seed([3; 32]);
        let model = f.model(&mut twin, &r, needed);
        let (got, _) = f.split(&mut p, &r, needed);
        let (tx, indexes) = got.expect("split");
        let atx = model.atx.as_ref().expect("model");
        check_against_model(&tx, &indexes, &model, atx, &r, needed, relay);
        assert_eq!(tx.tx_out.len(), 2, "no change (extra {extra})");
        assert!(amount - 2 * needed.0 >= fee.0);
        // Only the split address was taken.
        assert_eq!(f.next_internal(0), 1);
    }
}

/// A count of 0 (and below) builds no split output: at a relay fee above 0
/// Go authors a transaction paying only change.
#[test]
fn a_count_of_zero_pays_only_change() {
    for count in [0i64, -3] {
        let mut f = Fx::new(&[4; 32]);
        f.fund_mined(0, &[50_000_000]);
        let r = req(count, 0, 0, 1);
        let key32 = [4u8; 32];
        let mut ours = Prng::from_seed(key32);
        let mut twin = Prng::from_seed(key32);
        let model = f.model(&mut twin, &r, Amount(1));
        let (got, _) = f.split(&mut ours, &r, Amount(1));
        let (tx, indexes) = got.expect("split");
        assert!(indexes.is_empty());
        assert_eq!(tx.tx_out.len(), 1);
        assert_eq!(tx.tx_out, model.atx.as_ref().unwrap().tx.tx_out);
        assert_eq!(tx.tx_out[0].pk_script, script_of(&f.addr(0, 1, 1)));
        assert!(same_place(&mut ours, &mut twin));
        assert_eq!(f.published(), vec![tx]);
    }
}

/// The other transactions a count of 0 gives. An input that leaves no
/// change above dust is spent into no output at all. At a relay fee of 0
/// the target is 0, which the store's input source answers with every
/// eligible output of the account (`wallet/udb/txmined.go:3101`), paid to
/// one change output; with none eligible the transaction is empty, and is
/// recorded and published like any other, where a relay fee above 0 gives
/// an insufficient balance.
#[test]
fn a_count_of_zero_without_change_or_without_a_fee() {
    let free = Config {
        relay_fee: Amount(0),
        ..basic_config()
    };
    // The session, the amounts mined, and the inputs and outputs of the
    // transaction (none: an insufficient balance).
    type Case<'a> = (Config, &'a [i64], Option<(usize, usize)>);
    let cases: [Case<'_>; 4] = [
        (basic_config(), &[30_000], Some((1, 0))),
        (free, &[50_000_000, 40_000_000, 30_000_000], Some((3, 1))),
        (free, &[], Some((0, 0))),
        (basic_config(), &[], None),
    ];
    for (k, (cfg, amounts, want)) in cases.into_iter().enumerate() {
        let relay = cfg.relay_fee;
        let mut f = Fx::with_config(&[17; 32], cfg);
        if !amounts.is_empty() {
            f.fund_mined(0, amounts);
        }
        let r = req(0, 0, 0, 1);
        let mut ours = Prng::from_seed([17; 32]);
        let mut twin = Prng::from_seed([17; 32]);
        let model = f.model(&mut twin, &r, Amount(1_000_000));
        let (got, _) = f.split(&mut ours, &r, Amount(1_000_000));
        assert!(same_place(&mut ours, &mut twin), "case {k}");
        let Some((inputs, outputs)) = want else {
            assert_eq!(
                render(&got.unwrap_err()),
                "individualSplit: insufficient balance:: txauthor.NewUnsignedTransaction"
            );
            assert!(f.published().is_empty());
            continue;
        };
        let (tx, indexes) = got.expect("split");
        assert!(indexes.is_empty());
        assert_eq!(
            (tx.tx_in.len(), tx.tx_out.len()),
            (inputs, outputs),
            "case {k}"
        );
        assert_eq!(tx.tx_out, model.atx.as_ref().expect("model").tx.tx_out);
        if outputs == 1 {
            assert_eq!(relay, Amount(0));
            assert_eq!(tx.tx_out[0].value, amounts.iter().sum::<i64>());
            assert_eq!(tx.tx_out[0].pk_script, script_of(&f.addr(0, 1, 1)));
        }
        if inputs == 0 {
            assert_eq!(
                tx.serialize().len(),
                15,
                "version, two counts, lock time, expiry"
            );
        }
        assert_eq!(f.recorded(&tx.tx_hash()), Some(-1), "recorded unmined");
        assert_eq!(f.published(), vec![tx], "case {k}");
    }
}

#[test]
fn many_tickets_in_one_split() {
    let mut f = Fx::new(&[5; 32]);
    f.fund_mined(0, &[900_000_000, 900_000_000, 900_000_000]);
    let needed = needed_per_ticket(Amount(10_000_000), f.w.relay_fee());
    let r = req(150, 0, 0, 1);
    let key32 = [5u8; 32];
    let mut ours = Prng::from_seed(key32);
    let mut twin = Prng::from_seed(key32);
    let model = f.model(&mut twin, &r, needed);
    let (got, _) = f.split(&mut ours, &r, needed);
    let (tx, indexes) = got.expect("split");
    let atx = model.atx.as_ref().unwrap();
    check_against_model(&tx, &indexes, &model, atx, &r, needed, f.w.relay_fee());
    assert_eq!(tx.tx_out.len(), 151);
    assert!(same_place(&mut ours, &mut twin));
}

/// A split past the network's size limit fails in the authoring loop,
/// after the selection drew.
#[test]
fn a_split_past_the_size_limit_is_refused() {
    let mut f = Fx::new(&[6; 32]);
    f.fund_mined(0, &[1_000_000_000_000, 1_000_000_000_000]);
    let r = req(30_000, 0, 0, 1);
    let mut p = Prng::from_seed([6; 32]);
    let (got, drawn) = f.split(&mut p, &r, Amount(10_000));
    let err = got.unwrap_err();
    assert_eq!(
        render(&err),
        "individualSplit: invalid operation: signed tx size exceeds allowed maximum"
    );
    assert!(drawn > 0);
    assert!(f.published().is_empty());
}

#[test]
fn a_huge_split_count_is_refused_before_allocating() {
    let mut f = Fx::new(&[6; 32]);
    f.fund_mined(0, &[1_000_000_000_000]);
    let r = req(i64::MAX, 0, 0, 1);
    let mut p = Prng::from_seed([6; 32]);
    let (got, _) = f.split(&mut p, &r, Amount(10_000));
    let err = got.unwrap_err();
    assert_eq!(
        render(&err),
        "individualSplit: invalid operation: signed tx size exceeds allowed maximum"
    );
    assert!(f.published().is_empty());
}

/// The output totals for which Go's authoring loop never ends: those above
/// `math.MaxInt64` less the fee of a transaction without inputs, whose
/// target wraps (QK-0744), and exactly `math.MinInt64`, whose remaining
/// amount wraps (QK-0753). The total is the wrapped sum of the outputs, so
/// several smaller amounts reach it too. `purse_txauthor` answers with an
/// insufficient balance, wrapped as the split wraps it. Nothing is
/// published, and no input stays locked. (Go is shown by
/// `split_totals_that_never_end_in_go_are_refused` in
/// `crates/purse-udb/tests/oracle.rs`.)
#[test]
fn totals_near_the_int64_ends_are_refused_where_go_never_ends() {
    let mut f = Fx::new(&[16; 32]);
    let hash = f.fund_mined(0, &[300_000_000]);
    let fee = purse_txrules::fee_for_serialize_size(
        f.w.relay_fee(),
        estimate_serialize_size(&[], &[out(0, vec![0; 25])], P2PKH_SCRIPT_SIZE),
    );
    assert_eq!(fee, Amount(8_700), "87 bytes at 100,000 atoms per kB");
    for (count, needed) in [
        (1, i64::MAX),
        (1, i64::MAX - fee.0 + 1),
        (3, -3_074_457_345_618_258_603),
        (1, i64::MIN),
        (2, 1 << 62),
        (4, 1 << 61),
    ] {
        let mut p = Prng::from_seed([16; 32]);
        let (got, _) = f.split(&mut p, &req(count, 0, 0, 1), Amount(needed));
        assert_eq!(
            render(&got.unwrap_err()),
            "individualSplit: insufficient balance:: txauthor.NewUnsignedTransaction",
            "{count} of {needed}"
        );
        assert!(f.published().is_empty());
        assert!(!f.w.locked_outpoint(&hash, 0));
    }
}

/// The split address and the change both take internal addresses under
/// the wrap gap policy: with a gap limit of 2 and nothing used (splits
/// that are not signed record nothing), the second split's addresses
/// are the first's again, where the error policy would fail.
#[test]
fn the_split_and_change_addresses_wrap_at_the_gap_limit() {
    let cfg = Config {
        gap_limit: 2,
        ..basic_config()
    };
    let mut f = Fx::with_config(&[7; 32], cfg);
    f.fund_mined(0, &[700_000_000, 700_000_000, 700_000_000]);
    let r = PurchaseTicketsRequest {
        dont_sign_tx: true,
        ..req(1, 0, 0, 1)
    };
    let needed = Amount(10_000_000);
    let mut scripts = Vec::new();
    for i in 0..3u8 {
        let mut p = Prng::from_seed([i; 32]);
        let (got, _) = f.split(&mut p, &r, needed);
        let (tx, _) = got.expect("the wrap policy");
        scripts.push((
            tx.tx_out[0].pk_script.clone(),
            tx.tx_out[1].pk_script.clone(),
        ));
    }
    let a0 = script_of(&f.addr(0, 1, 0));
    let a1 = script_of(&f.addr(0, 1, 1));
    for s in &scripts {
        assert_eq!(s, &(a0.clone(), a1.clone()));
    }
    // Signed splits record both as used in the database, but the buffer
    // in memory moves only with discovery: Go's wrap policy pays the same
    // two children again.
    for i in 9..11u8 {
        let mut p = Prng::from_seed([i; 32]);
        let (got, _) = f.split(&mut p, &req(1, 0, 0, 1), needed);
        let (tx, _) = got.expect("split");
        assert_eq!(tx.tx_out[0].pk_script, a0);
        assert_eq!(tx.tx_out[1].pk_script, a1);
        let [_, int] = f.w.address_buffer_state(0).unwrap();
        assert_eq!((int.last_used, int.cursor), (u32::MAX, 2));
    }
}

/// The change source alone reaching the gap limit: the split address
/// fills it from another account, and the change wraps.
#[test]
fn the_change_source_wraps_at_the_gap_limit() {
    let cfg = Config {
        gap_limit: 2,
        ..basic_config()
    };
    let mut f = Fx::with_config(&[8; 32], cfg);
    f.fund_mined(0, &[700_000_000]);
    let second = f.second;
    // Fill the second account's internal gap.
    for _ in 0..2 {
        f.w.new_internal_address(&Ctx::background(), second, purse_wallet::GapPolicy::Error)
            .expect("issue");
    }
    assert!(
        f.w.new_internal_address(&Ctx::background(), second, purse_wallet::GapPolicy::Error)
            .unwrap_err()
            .is_kind(Kind::Policy)
    );
    let mut p = Prng::from_seed([8; 32]);
    let (got, _) = f.split(&mut p, &req(1, 0, second, 1), Amount(10_000_000));
    let (tx, _) = got.expect("the wrap policy");
    assert_eq!(tx.tx_out[1].pk_script, script_of(&f.addr(second, 1, 0)));
}

#[test]
fn a_locked_wallet_signs_nothing_but_authors_with_dont_sign_tx() {
    let mut f = Fx::new(&[9; 32]);
    let funding = f.fund_mined(0, &[90_000_000, 50_000_000, 40_000_000]);
    f.w.lock();
    let mut p = Prng::from_seed([9; 32]);
    let (got, drawn) = f.split(&mut p, &req(1, 0, 0, 1), Amount(10_000_000));
    let err = got.unwrap_err();
    assert!(err.is_kind(Kind::Locked), "{}", render(&err));
    assert!(render(&err).starts_with("individualSplit: "));
    assert!(drawn > 0);
    // Both addresses taken (QK-0796); nothing recorded, locked, sent.
    assert_eq!(f.next_internal(0), 2);
    assert!(f.unspent().contains(&(funding, 0)));
    assert!(f.locked_set().is_empty());
    assert!(f.published().is_empty());
    let r = PurchaseTicketsRequest {
        dont_sign_tx: true,
        ..req(1, 0, 0, 1)
    };
    let (got, _) = f.split(&mut p, &r, Amount(10_000_000));
    let (tx, _) = got.expect("unsigned");
    assert!(tx.tx_in.iter().all(|i| i.signature_script.is_empty()));
    assert!(f.published().is_empty());
    assert_eq!(f.next_internal(0), 4);
}

fn account_key(seed: u8, account: u32) -> ExtendedKey {
    ExtendedKey::new_master(&[seed; 32], &simnet())
        .and_then(|k| k.child(HARDENED_KEY_START + 44))
        .and_then(|k| k.child(HARDENED_KEY_START + 1))
        .and_then(|k| k.child(HARDENED_KEY_START + account))
        .expect("account key")
}

#[test]
fn a_watching_only_wallet_is_refused_unless_unsigned() {
    let params = simnet();
    let store = Arc::new(memory_store());
    let xpub = account_key(3, 0).neuter();
    purse_wallet::create_watch_only(
        &store,
        &params,
        xpub.string().as_bytes(),
        PUB_PASS,
        &mut OsRandom,
        &Limits::DEFAULT,
    )
    .expect("create");
    let w = open(&store, &params, basic_config());
    store
        .update(|tx| w.manager().sync_account_to_addr_index(tx, 0, 3, 0))
        .expect("rows");
    let addr = w.address_at_idx(0, 0, 1).unwrap().address().clone();
    let msg = MsgTx {
        tx_in: vec![TxIn {
            previous_out_point: OutPoint {
                hash: Hash([0xab; 32]),
                index: 0,
                tree: 0,
            },
            sequence: u32::MAX,
            value_in: 0,
            block_height: 0,
            block_index: 0,
            signature_script: Vec::new(),
        }],
        tx_out: vec![out(50_000_000, script_of(&addr))],
        ..MsgTx::default()
    };
    w.add_transaction_received(&Ctx::background(), &msg, RECEIVED)
        .expect("fund");
    let backend = Arc::new(ScriptedBackend::new());
    w.set_network_backend(Some(backend.clone()));
    let mut p = Prng::from_seed([3; 32]);
    let err = w
        .individual_split_with(
            &Ctx::background(),
            &req(1, 0, 0, 0),
            Amount(10_000_000),
            &mut prng_source(&mut p),
            RECEIVED,
        )
        .unwrap_err();
    assert!(
        render(&err).starts_with("individualSplit: "),
        "{}",
        render(&err)
    );
    assert!(backend.published().is_empty());
    let r = PurchaseTicketsRequest {
        dont_sign_tx: true,
        ..req(1, 0, 0, 0)
    };
    let (tx, _) = w
        .individual_split_with(
            &Ctx::background(),
            &r,
            Amount(10_000_000),
            &mut prng_source(&mut p),
            RECEIVED,
        )
        .expect("unsigned");
    assert_eq!(tx.tx_out.len(), 2);
    assert!(backend.published().is_empty());
}

#[test]
fn the_high_fee_guard_applies_signed_or_not() {
    for dont_sign in [false, true] {
        let mut f = Fx::new(&[10; 32]);
        f.fund_mined(0, &[900_000_000]);
        f.w.set_relay_fee(Amount(20_000_000));
        let r = PurchaseTicketsRequest {
            dont_sign_tx: dont_sign,
            ..req(1, 0, 0, 1)
        };
        let mut p = Prng::from_seed([10; 32]);
        let (got, _) = f.split(&mut p, &r, Amount(100_000_000));
        let err = got.unwrap_err();
        assert_eq!(render(&err), "individualSplit: policy violation: high fee");
        assert!(f.published().is_empty());
        assert!(f.locked_set().is_empty());
        assert_eq!(f.next_internal(0), 2);
    }
    let cfg = Config {
        allow_high_fees: true,
        ..basic_config()
    };
    let mut g = Fx::with_config(&[10; 32], cfg);
    g.fund_mined(0, &[900_000_000]);
    g.w.set_relay_fee(Amount(20_000_000));
    let mut p = Prng::from_seed([10; 32]);
    let (got, _) = g.split(&mut p, &req(1, 0, 0, 1), Amount(100_000_000));
    got.expect("high fees allowed");
}

#[test]
fn minimum_confirmations_choose_the_outputs() {
    let mut f = Fx::new(&[11; 32]);
    let unmined = f.fund_unmined(0, &[80_000_000]);
    let mut p = Prng::from_seed([11; 32]);
    let (got, _) = f.split(&mut p, &req(1, 0, 0, 1), Amount(20_000_000));
    assert!(got.unwrap_err().is_kind(Kind::InsufficientBalance));
    let (got, _) = f.split(&mut p, &req(1, 0, 0, 0), Amount(20_000_000));
    let (tx, _) = got.expect("split");
    assert_eq!(tx.tx_in[0].previous_out_point.hash, unmined);
}

#[test]
fn locked_outputs_are_not_spent() {
    let mut f = Fx::new(&[12; 32]);
    let funding = f.fund_mined(0, &[90_000_000, 30_000_000]);
    f.w.lock_outpoint(&funding, 0);
    let mut p = Prng::from_seed([12; 32]);
    let (got, _) = f.split(&mut p, &req(2, 0, 0, 1), Amount(20_000_000));
    assert!(got.unwrap_err().is_kind(Kind::InsufficientBalance));
    let (got, _) = f.split(&mut p, &req(1, 0, 0, 1), Amount(20_000_000));
    let (tx, _) = got.expect("split");
    assert_eq!(key(&tx.tx_in[0].previous_out_point), (funding, 1));
    assert!(f.w.locked_outpoint(&funding, 0), "the caller's lock stays");
}

#[test]
fn a_failed_publish_abandons_the_split() {
    let mut f = Fx::new(&[13; 32]);
    let funding = f.fund_mined(0, &[60_000_000]);
    f.backend
        .script_publish(Err(ScriptedError::new(Kind::Other, "rejected")));
    let mut p = Prng::from_seed([13; 32]);
    let (got, _) = f.split(&mut p, &req(1, 0, 0, 1), Amount(20_000_000));
    assert_eq!(render(&got.unwrap_err()), "individualSplit: rejected");
    let published = f.published();
    assert_eq!(published.len(), 1, "the publish was tried");
    let hash = published[0].tx_hash();
    assert_eq!(f.recorded(&hash), None);
    assert!(f.unspent().contains(&(funding, 0)));
    assert!(f.locked_set().is_empty());
    let kinds: Vec<String> = f
        .sink
        .notifications()
        .iter()
        .map(|n| match n {
            Notification::UnminedTransaction(d) => format!("unmined {}", Hash(d.record.hash().0)),
            Notification::RemovedTransaction(h) => format!("removed {h}"),
            _ => unreachable!(),
        })
        .collect();
    assert_eq!(
        kinds,
        vec![format!("unmined {hash}"), format!("removed {hash}")]
    );
    // QK-0804: the rows the record committed stay, the cursor too.
    assert!(f.has_row(&f.addr(0, 1, 1)));
    assert_eq!(f.next_internal(0), 2);
    assert!(
        !f.backend
            .filter_loads()
            .iter()
            .any(|l| l.outpoints.iter().any(|o| o.0 == hash))
    );
}

#[test]
fn no_backend_leaves_the_split_recorded() {
    let mut f = Fx::new(&[14; 32]);
    f.fund_mined(0, &[60_000_000]);
    f.w.set_network_backend(None);
    let mut p = Prng::from_seed([14; 32]);
    let (got, _) = f.split(&mut p, &req(1, 0, 0, 1), Amount(20_000_000));
    let err = got.unwrap_err();
    assert!(err.is_kind(Kind::NoPeers));
    let text = render(&err);
    assert!(text.starts_with("individualSplit: "), "{text}");
    assert!(text.contains("wallet.NetworkBackend"), "{text}");
    let unmined: Vec<Hash> = f
        .sink
        .notifications()
        .iter()
        .filter_map(|n| match n {
            Notification::UnminedTransaction(d) => Some(Hash(d.record.hash().0)),
            _ => None,
        })
        .collect();
    assert_eq!(unmined.len(), 1);
    assert_eq!(f.recorded(&unmined[0]), Some(-1));
}

/// Refused filter loads after the publish are dropped, as Go logs them.
#[test]
fn a_refused_filter_load_still_succeeds() {
    let mut f = Fx::new(&[15; 32]);
    f.fund_mined(0, &[60_000_000]);
    for _ in 0..4 {
        f.backend
            .script_load_tx_filter(Err(ScriptedError::new(Kind::Other, "refused")));
    }
    let mut p = Prng::from_seed([15; 32]);
    let (got, _) = f.split(&mut p, &req(1, 0, 0, 1), Amount(20_000_000));
    let (tx, _) = got.expect("split");
    assert_eq!(f.recorded(&tx.tx_hash()), Some(-1));
    assert!(!f.backend.filter_loads().is_empty());
}

/// The imported account cannot issue the split address
/// (`NewInternalAddress` finds no address buffers), before anything is
/// drawn; as the change account, its change goes to account 0.
#[test]
fn the_imported_account_as_source_and_as_change_account() {
    let mut f = Fx::new(&[16; 32]);
    f.fund_mined(0, &[60_000_000]);
    let mut p = Prng::from_seed([16; 32]);
    let (got, drawn) = f.split(&mut p, &req(1, IMPORTED_ADDR_ACCOUNT, 0, 1), Amount(1));
    let err = got.unwrap_err();
    assert!(err.is_kind(Kind::NotExist), "{}", render(&err));
    assert_eq!(
        render(&err),
        format!("wallet.NewInternalAddress: item does not exist: account {IMPORTED_ADDR_ACCOUNT}")
    );
    assert_eq!(drawn, 0);
    let (got, _) = f.split(
        &mut p,
        &req(1, 0, IMPORTED_ADDR_ACCOUNT, 1),
        Amount(20_000_000),
    );
    let (tx, _) = got.expect("split");
    assert_eq!(tx.tx_out[1].pk_script, script_of(&f.addr(0, 1, 1)));
}

/// Splits on several threads against sends, records and address issuers:
/// the locks are taken in one order (no deadlock) and no output is spent
/// twice.
#[test]
fn concurrent_splits_never_share_an_input() {
    let mut f = Fx::new(&[17; 32]);
    let amounts: Vec<i64> = (0..24).map(|i| 30_000_000 + i * 1_000_000).collect();
    f.fund_mined(0, &amounts);
    let foreign: Vec<Vec<u8>> = (0..12).map(|_| f.foreign_script()).collect();
    let extra: Vec<MsgTx> = (0..6)
        .map(|_| MsgTx {
            tx_in: vec![f.foreign_in()],
            tx_out: vec![out(3_000_000, f.pay(0))],
            ..MsgTx::default()
        })
        .collect();
    let f = Arc::new(f);
    let results = support::within_guard({
        let f = Arc::clone(&f);
        move || {
            std::thread::scope(|s| {
                let mut workers = Vec::new();
                for t in 0..4u8 {
                    let f = &f;
                    let foreign = &foreign;
                    workers.push(s.spawn(move || {
                        let mut got = Vec::new();
                        for k in 0..3u8 {
                            let mut p = Prng::from_seed([t * 16 + k; 32]);
                            if t % 2 == 0 {
                                let (r, _) = f.split(&mut p, &req(2, 0, 0, 1), Amount(12_000_000));
                                got.push(r.map(|(tx, _)| tx.tx_hash()).map_err(|e| render(&e)));
                            } else {
                                let dest = foreign[usize::from(t) * 3 + usize::from(k)].clone();
                                let r = f.w.send_outputs_with(
                                    &Ctx::background(),
                                    &[out(15_000_000, dest)],
                                    0,
                                    0,
                                    1,
                                    &mut prng_source(&mut p),
                                    RECEIVED,
                                );
                                got.push(r.map_err(|e| render(&e)));
                            }
                        }
                        got
                    }));
                }
                let f2 = &f;
                let extra = &extra;
                s.spawn(move || {
                    for tx in extra {
                        f2.w.add_transaction_received(&Ctx::background(), tx, RECEIVED)
                            .expect("record");
                    }
                });
                s.spawn(move || {
                    for _ in 0..10 {
                        f2.w.new_change_address(&Ctx::background(), 1)
                            .expect("issue");
                        f2.w.new_internal_address(
                            &Ctx::background(),
                            0,
                            purse_wallet::GapPolicy::Wrap,
                        )
                        .expect("issue");
                    }
                });
                workers
                    .into_iter()
                    .flat_map(|h| h.join().expect("worker"))
                    .collect::<Vec<_>>()
            })
        }
    });
    assert!(
        results.iter().filter(|r| r.is_ok()).count() > 0,
        "{results:?}"
    );
    assert!(
        !results
            .iter()
            .any(|r| r.as_ref().is_err_and(|e| e.contains("double spend"))),
        "{results:?}"
    );
    let mut seen = HashSet::new();
    for tx in f.published() {
        for i in &tx.tx_in {
            assert!(
                seen.insert(key(&i.previous_out_point)),
                "an output spent twice"
            );
        }
    }
    assert!(f.locked_set().is_empty());
}
