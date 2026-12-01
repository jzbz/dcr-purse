// Copyright (c) 2026 The dcr-purse developers
// Use of this source code is governed by an ISC license that can be found in
// the LICENSE file.

//! The wallet's transaction creation and sends (`wallet/createtx.go:
//! 82-161`, `:319-365`, `:388-540`; `wallet/wallet.go:4572-4643`,
//! `:5073-5167`, `:5636-5649`; spec 10 §4.7 to §4.10) against Go's rules,
//! read from the pinned source, over simnet wallets with mined and unmined
//! outputs in two BIP0044 accounts, an imported xpub account and a
//! watching-only wallet.
//!
//! The model of a send is a transliteration of Go's `authorTx` over a twin
//! of the random stream: the store's input source made on the twin over
//! the same account, confirmations and tip, the locked outpoints ignored;
//! a change source paying the change account's next internal address,
//! taken from the address buffers before the call; `purse_txauthor`'s loop
//! with the relay fee and the network's size limit; then, when there is
//! change and the send randomizes it, `rand.Int32N(len(outputs))` drawn
//! from the twin through dcroxide's own `Prng::int32n` (not the wallet's
//! draw) and the swap. The wallet's published transaction must carry the
//! model's outputs, in the model's order, and the model's inputs, and the
//! two streams must stand at the same place afterwards, so the wallet drew
//! the same bytes in the same order: the selection first, then the change
//! position. The property test (`PURSE_WALLET_CREATETX_SCRIPTS` sends, 12
//! by default, from `PURSE_TEST_SEED`) runs that over random UTXO sets,
//! outputs, fees, confirmation counts and accounts.
//!
//! The targeted tests cover each step and each failure in Go's order: the
//! output check before anything is read or drawn; the high-fee check after
//! signing and before the script check, and the wallet option that skips
//! it; a locked and a watching-only wallet; an insufficient balance; the
//! record (the change row, the credit, the inputs spent, the lock set
//! emptied, the notification); a failed publish abandoning the
//! transaction; no backend leaving it recorded (QK-0204); the in-memory
//! change cursor left advanced by every failure after the change address
//! was taken (QK-0796, N6); treasury adds (version 3, change last with
//! its `OP_SSTXCHANGE` prefix, no position drawn, the error gap policy);
//! `NewUnsignedTransaction`'s account check (QK-0261), its two selection
//! algorithms, the caller's sources, its error gap policy and its change
//! row written with nothing recorded or locked; `AbandonTransaction`,
//! `PublishTransaction` and `SetPublished`; a failed record releasing the
//! inputs; and the lock order of QK-0259's design row: sends on several
//! threads against records, selection, the outpoint locks and address
//! issuers, no deadlock and no output spent twice.
//!
//! None of this runs Go; the differential against the wallet copy is the
//! operation-script runner's.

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
use dcroxide_stake::TxType;
use dcroxide_txscript::SIG_HASH_ALL;
use dcroxide_txscript::stdaddr::{self, Address};
use dcroxide_wire::{BlockHeader, MsgTx, OutPoint, TxIn, TxOut};
use purse_dcrutil::Amount;
use purse_errors::{AnyError, DAEMON_SEPARATOR, Kind};
use purse_hdkeychain::{ExtendedKey, HARDENED_KEY_START};
use purse_snacl::{Limits, OsRandom, RandomSource, RandomSourceError};
use purse_store::{Hash32, HeaderBytes, Store};
use purse_testutil::{SplitMix64, unhex};
use purse_txauthor::{AuthoredTx, ChangeSource, InputDetail};
use purse_udb::addrmgr::IMPORTED_ADDR_ACCOUNT;
use purse_udb::txstore::{BlockMeta, TxRecord};
use purse_wallet::{
    Config, Ctx, Notification, OutputSelectionAlgorithm, PrevScripts, RecordingSink,
    ScriptedBackend, ScriptedError, Wallet, prng_source,
};
use support::{GUARD, PRIV_PASS, PUB_PASS, basic_config, memory_store};

const OP_TADD: u8 = 0xc1;
const OP_SSTXCHANGE: u8 = 0xbd;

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

fn account_key(seed: u8, account: u32) -> ExtendedKey {
    ExtendedKey::new_master(&[seed; 32], &simnet())
        .and_then(|k| k.child(HARDENED_KEY_START + 44))
        .and_then(|k| k.child(HARDENED_KEY_START + 1))
        .and_then(|k| k.child(HARDENED_KEY_START + account))
        .expect("account key")
}

/// A random source over a [`Prng`], counting the bytes it gives: the
/// stream the wallet draws from.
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

/// A change source paying a fixed script, declaring the P2PKH size.
struct FixedChange(Vec<u8>);

impl ChangeSource for FixedChange {
    fn script(&mut self) -> Result<(Vec<u8>, u16), AnyError> {
        Ok((self.0.clone(), 0))
    }
    fn script_size(&self) -> i64 {
        P2PKH_SCRIPT_SIZE
    }
}

/// A simnet wallet with a second BIP0044 account and an imported xpub
/// account, each branch recorded through child 7, unlocked, with the
/// scripted backend and the recording sink installed.
struct Fx {
    store: Arc<Store>,
    w: Wallet,
    params: Params,
    backend: Arc<ScriptedBackend>,
    sink: Arc<RecordingSink>,
    second: u32,
    xpub: u32,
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
        let xpub_key = account_key(5, 0).neuter();
        let (second, xpub) = store
            .update(|tx| -> Result<_, AnyError> {
                let m = w.manager();
                let second = m.new_account(tx, b"second")?;
                m.import_xpub_account(tx, b"watched", &xpub_key)?;
                let xpub = m.last_imported_account(tx)?;
                for acct in [0, second, xpub] {
                    m.sync_account_to_addr_index(tx, acct, 7, 0)?;
                }
                Ok((second, xpub))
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
            xpub,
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

    /// The next of an account's first eight external addresses, in turn.
    fn pay(&mut self, acct: u32) -> Vec<u8> {
        let n = self.next_ext.entry(acct).or_insert(0);
        let child = *n % 8;
        *n += 1;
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

    fn locked_set(&self) -> HashSet<(Hash, u32)> {
        let held = self.w.hold_outpoints();
        let all: Vec<(Hash, u32)> = self
            .unspent()
            .into_iter()
            .filter(|k| held.contains(&k.0, k.1))
            .collect();
        all.into_iter().collect()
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

    fn tx_type(&self, hash: &Hash) -> TxType {
        self.store
            .view(|tx| {
                let mut r = tx;
                self.w.tx_store().tx_details(&mut r, &Hash32(hash.0))
            })
            .expect("details")
            .record
            .tx_type()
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

    /// The transaction Go's `authorTx` builds for these arguments from
    /// the wallet's state now, drawing from `twin` (see the module
    /// documentation), or the authoring error.
    #[allow(
        clippy::too_many_arguments,
        reason = "authorTx's arguments with the twin stream and the change script"
    )]
    fn model(
        &self,
        twin: &mut Prng,
        outputs: &[TxOut],
        account: u32,
        change_account: u32,
        minconf: i32,
        randomize: bool,
        change_script: Vec<u8>,
        change_size: i64,
    ) -> Result<AuthoredTx, AnyError> {
        let held: HashSet<(Hash, u32)> = {
            let h = self.w.hold_outpoints();
            self.unspent()
                .into_iter()
                .filter(|k| h.contains(&k.0, k.1))
                .collect()
        };
        let _ = change_account;
        let fee = self.w.relay_fee();
        let max = i64::try_from(self.params.max_tx_size).unwrap();
        struct Sized(Vec<u8>, i64);
        impl ChangeSource for Sized {
            fn script(&mut self) -> Result<(Vec<u8>, u16), AnyError> {
                Ok((self.0.clone(), 0))
            }
            fn script_size(&self) -> i64 {
                self.1
            }
        }
        let mut atx = self.store.view(|tx| -> Result<AuthoredTx, AnyError> {
            let mut r = tx;
            let (_, tip) = self.w.tx_store().main_chain_tip(&mut r)?;
            let ignore = |op: &OutPoint| held.contains(&key(op));
            let mut src = prng_source(twin);
            let mut source = self.w.tx_store().make_input_source(
                &mut r,
                &mut src,
                account,
                minconf,
                tip,
                Some(&ignore),
            )?;
            let mut change = Sized(change_script, change_size);
            Ok(purse_txauthor::new_unsigned_transaction(
                outputs.to_vec(),
                fee,
                &mut source,
                &mut change,
                max,
            )?)
        })?;
        if atx.change_index >= 0 && randomize {
            let n = i32::try_from(atx.tx.tx_out.len()).unwrap();
            let r = twin.int32n(n) as usize;
            atx.tx.tx_out.swap(r, atx.change_index as usize);
            atx.change_index = r as i64;
        }
        Ok(atx)
    }

    /// The change script the wallet's P2PKH change source will pay for
    /// `acct` now (account 0 for the imported account).
    fn change_script(&self, acct: u32) -> Vec<u8> {
        let acct = if acct == IMPORTED_ADDR_ACCOUNT {
            0
        } else {
            acct
        };
        script_of(&self.addr(acct, 1, self.next_internal(acct)))
    }

    fn send(
        &self,
        prng: &mut Prng,
        outputs: &[TxOut],
        account: u32,
        change_account: u32,
        minconf: i32,
    ) -> (Result<Hash, AnyError>, usize) {
        let mut s = Counting { prng, drawn: 0 };
        let r = self.w.send_outputs_with(
            &Ctx::background(),
            outputs,
            account,
            change_account,
            minconf,
            &mut s,
            RECEIVED,
        );
        (r, s.drawn)
    }
}

fn same_place(a: &mut Prng, b: &mut Prng) -> bool {
    a.uint64() == b.uint64()
}

/// Holds the published transaction to the model: the model's outputs in
/// order, its inputs with their values, every input signed.
fn check_against_model(tx: &MsgTx, model: &AuthoredTx) {
    assert_eq!(tx.version, model.tx.version, "version");
    assert_eq!(tx.tx_out, model.tx.tx_out, "outputs and their order");
    let ins: Vec<_> = tx
        .tx_in
        .iter()
        .map(|i| (i.previous_out_point, i.value_in, i.sequence))
        .collect();
    let want: Vec<_> = model
        .tx
        .tx_in
        .iter()
        .map(|i| (i.previous_out_point, i.value_in, i.sequence))
        .collect();
    assert_eq!(ins, want, "inputs");
    assert!(tx.tx_in.iter().all(|i| !i.signature_script.is_empty()));
    assert_eq!(tx.lock_time, 0);
    assert_eq!(tx.expiry, 0);
}

#[test]
fn a_send_is_authored_recorded_and_published_in_go_s_steps() {
    let mut f = Fx::new(&[1; 32]);
    let funding = f.fund_mined(0, &[30_000_000, 40_000_000, 50_000_000]);
    let dest = f.foreign_script();
    let outputs = vec![out(45_000_000, dest)];
    let key32 = [7u8; 32];
    let mut ours = Prng::from_seed(key32);
    let mut twin = Prng::from_seed(key32);
    let next = f.next_internal(0);
    let model = f
        .model(
            &mut twin,
            &outputs,
            0,
            0,
            1,
            true,
            f.change_script(0),
            P2PKH_SCRIPT_SIZE,
        )
        .expect("model");
    assert!(model.change_index >= 0, "the scenario makes change");
    let (r, drawn) = f.send(&mut ours, &outputs, 0, 0, 1);
    let hash = r.expect("send");
    assert!(drawn > 0);
    assert!(same_place(&mut ours, &mut twin), "the same bytes drawn");

    let published = f.published();
    assert_eq!(published.len(), 1, "one publish of one transaction");
    let tx = &published[0];
    assert_eq!(tx.tx_hash(), hash);
    check_against_model(tx, &model);
    for i in &tx.tx_in {
        assert_eq!(i.previous_out_point.hash, funding);
    }

    // Recorded unmined, its inputs spent and its change credited.
    assert_eq!(f.recorded(&hash), Some(-1));
    for i in &tx.tx_in {
        assert!(!f.unspent().contains(&key(&i.previous_out_point)));
    }
    let change = model.change_index as u32;
    assert!(f.unspent().contains(&(hash, change)));
    // The change address was taken and recorded used (its row, its last
    // returned index under OQ4 (b), its use by the record).
    assert_eq!(f.next_internal(0), next + 1);
    assert_eq!(f.last_returned_internal(0), next);
    // Nothing locked once recorded.
    assert!(f.locked_set().is_empty());
    assert!(!f.w.locked_outpoint(&funding, 0));
    // One unmined notification, of this transaction.
    let notes = f.sink.notifications();
    let ours_notes: Vec<_> = notes
        .iter()
        .filter_map(|n| match n {
            Notification::UnminedTransaction(d) => Some(Hash(d.record.hash().0)),
            _ => None,
        })
        .collect();
    assert_eq!(ours_notes, vec![hash]);
    // The change outpoint loaded into the filter after the publish.
    let loads = f.backend.filter_loads();
    assert!(
        loads
            .iter()
            .any(|l| l.outpoints.contains(&(hash, change, 0))),
        "the change outpoint watched: {loads:?}"
    );
}

#[test]
fn sends_follow_the_model_draw_for_draw() {
    let mut rng = SplitMix64::from_env("sends_follow_the_model_draw_for_draw");
    let n: usize = std::env::var("PURSE_WALLET_CREATETX_SCRIPTS")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(12);
    for case in 0..n {
        let seed = rng.bytes(32);
        let mut f = Fx::new(&seed);
        let fee = [10_000i64, 100_000, 250_000, 1_000_000][rng.below(4) as usize];
        f.w.set_relay_fee(Amount(fee));
        // Outputs in both BIP0044 accounts, some mined, some unmined.
        for _ in 0..1 + rng.below(4) {
            let acct = if rng.below(3) == 0 { f.second } else { 0 };
            let k = 1 + rng.below(4) as usize;
            let amounts: Vec<i64> = (0..k)
                .map(|_| 2_000_000 + rng.below(80_000_000) as i64)
                .collect();
            if rng.below(2) == 0 {
                f.fund_mined(acct, &amounts);
            } else {
                f.fund_unmined(acct, &amounts);
            }
        }
        // Some outputs locked by the caller.
        let unspent = f.unspent();
        for k in &unspent {
            if rng.below(6) == 0 {
                f.w.lock_outpoint(&k.0, k.1);
            }
        }
        let user_locked: HashSet<(Hash, u32)> = f.locked_set();
        // Outpoints spent by the unmined sends so far.
        let mut spent_unmined: HashSet<(Hash, u32)> = HashSet::new();
        for step in 0..3 {
            let account = if rng.below(3) == 0 { f.second } else { 0 };
            let change_account = if rng.below(4) == 0 { f.second } else { account };
            let minconf = rng.below(2) as i32;
            let n_out = 1 + rng.below(3) as usize;
            let mut outputs = Vec::new();
            for _ in 0..n_out {
                let v = 1_000_000 + rng.below(60_000_000) as i64;
                let script = if rng.below(4) == 0 {
                    script_of(
                        &stdaddr::new_address_script_hash_v0(&[0x51, 0x52], &f.params).unwrap(),
                    )
                } else {
                    f.foreign_script()
                };
                outputs.push(out(v, script));
            }
            let key32: [u8; 32] = rng.bytes(32).try_into().unwrap();
            let mut ours = Prng::from_seed(key32);
            let mut twin = Prng::from_seed(key32);
            let next = f.next_internal(change_account);
            let model = f.model(
                &mut twin,
                &outputs,
                account,
                change_account,
                minconf,
                true,
                f.change_script(change_account),
                P2PKH_SCRIPT_SIZE,
            );
            let before = f.published().len();
            let (r, _) = f.send(&mut ours, &outputs, account, change_account, minconf);
            assert!(
                same_place(&mut ours, &mut twin),
                "case {case} step {step}: the same bytes drawn"
            );
            match (model, r) {
                (Ok(model), Ok(hash)) => {
                    let published = f.published();
                    assert_eq!(published.len(), before + 1);
                    let tx = published.last().unwrap();
                    assert_eq!(tx.tx_hash(), hash);
                    check_against_model(tx, &model);
                    for i in &tx.tx_in {
                        assert!(
                            !user_locked.contains(&key(&i.previous_out_point)),
                            "a locked outpoint spent"
                        );
                    }
                    assert_eq!(f.recorded(&hash), Some(-1));
                    let took = u32::from(model.change_index >= 0);
                    assert_eq!(f.next_internal(change_account), next + took);
                    spent_unmined.extend(tx.tx_in.iter().map(|i| key(&i.previous_out_point)));
                }
                // At minconf 0 the store offers an unmined credit that an
                // unmined transaction spends (QK-0105); the record then
                // refuses the double spend, after the change address was
                // taken (QK-0796).
                (Ok(model), Err(got)) if got.is_kind(Kind::DoubleSpend) => {
                    assert_eq!(minconf, 0);
                    assert!(
                        model
                            .tx
                            .tx_in
                            .iter()
                            .any(|i| spent_unmined.contains(&key(&i.previous_out_point))),
                        "case {case} step {step}: {}",
                        render(&got)
                    );
                    assert!(render(&got).starts_with("wallet.SendOutputs: "));
                    assert_eq!(f.published().len(), before);
                    let took = u32::from(model.change_index >= 0);
                    assert_eq!(f.next_internal(change_account), next + took);
                }
                (Err(want), Err(got)) => {
                    assert!(
                        want.is_kind(Kind::InsufficientBalance),
                        "model: {}",
                        render(&want)
                    );
                    assert!(got.is_kind(Kind::InsufficientBalance), "{}", render(&got));
                    assert!(render(&got).starts_with("wallet.SendOutputs: "));
                    assert_eq!(f.published().len(), before);
                }
                (m, r) => panic!(
                    "case {case} step {step}: model {:?}, wallet {:?}",
                    m.map(|a| a.tx.tx_hash()).map_err(|e| render(&e)),
                    r.map_err(|e| render(&e))
                ),
            }
            // Only the caller's locks remain.
            assert_eq!(f.locked_set(), user_locked, "case {case} step {step}");
        }
    }
}

#[test]
fn outputs_are_checked_before_anything_is_drawn() {
    let mut f = Fx::new(&[2; 32]);
    f.fund_mined(0, &[50_000_000]);
    let next = f.next_internal(0);
    let dust = vec![out(100, f.foreign_script())];
    let mut prng = Prng::from_seed([1; 32]);
    let (r, drawn) = f.send(&mut prng, &dust, 0, 0, 1);
    let err = r.unwrap_err();
    assert!(err.is_kind(Kind::Policy));
    assert_eq!(
        render(&err),
        "wallet.SendOutputs: policy violation: transaction output is dust"
    );
    let negative = vec![out(-1, f.foreign_script())];
    let (r, drawn2) = f.send(&mut prng, &negative, 0, 0, 1);
    let text = render(&r.unwrap_err());
    assert!(text.starts_with("wallet.SendOutputs: "), "{text}");
    assert!(
        text.ends_with("transaction output amount is negative"),
        "{text}"
    );
    assert_eq!((drawn, drawn2), (0, 0));
    assert_eq!(f.next_internal(0), next);
    assert!(f.published().is_empty());
}

#[test]
fn the_high_fee_guard_comes_after_signing_and_leaves_the_cursor_advanced() {
    let mut f = Fx::new(&[3; 32]);
    let funding = f.fund_mined(0, &[900_000_000]);
    // Above the high-fee rate (1000 times the default relay fee, 1e7
    // atoms per kB), so the fee paid exceeds it.
    f.w.set_relay_fee(Amount(20_000_000));
    let outputs = vec![out(100_000_000, f.foreign_script())];
    let key32 = [9u8; 32];
    let mut ours = Prng::from_seed(key32);
    let mut twin = Prng::from_seed(key32);
    let next = f.next_internal(0);
    let model = f
        .model(
            &mut twin,
            &outputs,
            0,
            0,
            1,
            true,
            f.change_script(0),
            P2PKH_SCRIPT_SIZE,
        )
        .expect("model");
    assert!(model.change_index >= 0);
    let (r, _) = f.send(&mut ours, &outputs, 0, 0, 1);
    let err = r.unwrap_err();
    assert!(err.is_kind(Kind::Policy));
    assert_eq!(
        render(&err),
        "wallet.SendOutputs: policy violation: high fee"
    );
    // The change position was drawn before the guard.
    assert!(same_place(&mut ours, &mut twin));
    // Nothing recorded, published or locked; the cursor stays advanced
    // with no row recorded (QK-0796).
    assert!(f.published().is_empty());
    assert!(f.unspent().contains(&(funding, 0)));
    assert!(f.locked_set().is_empty());
    assert_eq!(f.next_internal(0), next + 1);
    assert_eq!(f.last_returned_internal(0), next.wrapping_sub(1));
    // The next send's change pays the following child.
    f.w.set_relay_fee(Amount(100_000));
    let mut p = Prng::from_seed([4; 32]);
    let want_change = f.change_script(0);
    let (r, _) = f.send(&mut p, &outputs, 0, 0, 1);
    let hash = r.expect("send");
    let tx = f.published().pop().unwrap();
    assert_eq!(tx.tx_hash(), hash);
    assert!(tx.tx_out.iter().any(|o| o.pk_script == want_change));
    assert_eq!(f.next_internal(0), next + 2);

    // A wallet allowing high fees sends.
    let cfg = Config {
        allow_high_fees: true,
        ..basic_config()
    };
    let mut g = Fx::with_config(&[3; 32], cfg);
    g.fund_mined(0, &[900_000_000]);
    g.w.set_relay_fee(Amount(20_000_000));
    let mut p = Prng::from_seed([4; 32]);
    let (r, _) = g.send(&mut p, &outputs, 0, 0, 1);
    r.expect("high fees allowed");
}

#[test]
fn check_high_fees_is_txrules_bound_unless_allowed() {
    let f = Fx::new(&[4; 32]);
    let tx = MsgTx {
        tx_out: vec![out(1_000, vec![0x51])],
        ..MsgTx::default()
    };
    f.w.check_high_fees(Amount(1_000), &tx).expect("no fee");
    let err = f.w.check_high_fees(Amount(100_000_000), &tx).unwrap_err();
    assert!(err.is_kind(Kind::Policy));
    assert_eq!(render(&err), "policy violation: high fee");
}

#[test]
fn a_locked_wallet_fails_at_signing_after_taking_the_change_address() {
    let mut f = Fx::new(&[5; 32]);
    let funding = f.fund_mined(0, &[90_000_000]);
    f.w.lock();
    let next = f.next_internal(0);
    let outputs = vec![out(10_000_000, f.foreign_script())];
    let mut p = Prng::from_seed([5; 32]);
    let (r, drawn) = f.send(&mut p, &outputs, 0, 0, 1);
    let err = r.unwrap_err();
    assert!(err.is_kind(Kind::Locked), "{}", render(&err));
    assert!(render(&err).starts_with("wallet.SendOutputs: "));
    // Selection and the change position were drawn.
    assert!(drawn > 0);
    assert_eq!(f.next_internal(0), next + 1);
    assert!(f.unspent().contains(&(funding, 0)));
    assert!(f.locked_set().is_empty());
    assert!(f.published().is_empty());
}

#[test]
fn an_insufficient_balance_is_the_author_s_error() {
    let mut f = Fx::new(&[6; 32]);
    f.fund_mined(0, &[5_000_000]);
    let next = f.next_internal(0);
    let outputs = vec![out(10_000_000, f.foreign_script())];
    let mut p = Prng::from_seed([6; 32]);
    let (r, _) = f.send(&mut p, &outputs, 0, 0, 1);
    let err = r.unwrap_err();
    assert!(err.is_kind(Kind::InsufficientBalance));
    let text = render(&err);
    assert!(text.starts_with("wallet.SendOutputs: "), "{text}");
    assert!(text.contains("txauthor.NewUnsignedTransaction"), "{text}");
    assert_eq!(f.next_internal(0), next, "no change address taken");
    assert!(f.locked_set().is_empty());
}

#[test]
fn a_failed_publish_abandons_the_transaction() {
    let mut f = Fx::new(&[7; 32]);
    let funding = f.fund_mined(0, &[60_000_000]);
    f.backend
        .script_publish(Err(ScriptedError::new(Kind::Other, "rejected")));
    let next = f.next_internal(0);
    let outputs = vec![out(10_000_000, f.foreign_script())];
    let mut p = Prng::from_seed([7; 32]);
    let (r, _) = f.send(&mut p, &outputs, 0, 0, 1);
    let err = r.unwrap_err();
    assert!(
        render(&err).starts_with("wallet.SendOutputs: "),
        "{}",
        render(&err)
    );
    assert!(render(&err).ends_with("rejected"), "{}", render(&err));
    let published = f.published();
    assert_eq!(published.len(), 1, "the publish was tried");
    let hash = published[0].tx_hash();
    // Recorded, then abandoned: the record gone, the funding unspent.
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
    // The change row was committed with the record and stays; the cursor
    // stays advanced.
    assert_eq!(f.next_internal(0), next + 1);
    // No filter load of the change after the failed publish.
    assert!(
        !f.backend
            .filter_loads()
            .iter()
            .any(|l| l.outpoints.iter().any(|o| o.0 == hash))
    );
}

#[test]
fn no_backend_leaves_the_transaction_recorded() {
    let mut f = Fx::new(&[8; 32]);
    f.fund_mined(0, &[60_000_000]);
    f.w.set_network_backend(None);
    let outputs = vec![out(10_000_000, f.foreign_script())];
    let mut p = Prng::from_seed([8; 32]);
    let (r, _) = f.send(&mut p, &outputs, 0, 0, 1);
    let err = r.unwrap_err();
    assert!(err.is_kind(Kind::NoPeers));
    let text = render(&err);
    assert!(text.starts_with("wallet.SendOutputs: "), "{text}");
    assert!(text.contains("wallet.NetworkBackend"), "{text}");
    // QK-0204: recorded all the same.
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

#[test]
fn a_watching_only_wallet_is_refused() {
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
    let dest = script_of(
        &stdaddr::new_address_pub_key_hash_ecdsa_secp256k1_v0(&[1; 20], &params).unwrap(),
    );
    let mut p = Prng::from_seed([3; 32]);
    let mut s = Counting {
        prng: &mut p,
        drawn: 0,
    };
    let err = w
        .send_outputs_with(
            &Ctx::background(),
            &[out(10_000_000, dest)],
            0,
            0,
            0,
            &mut s,
            RECEIVED,
        )
        .unwrap_err();
    assert!(
        render(&err).starts_with("wallet.SendOutputs: "),
        "{}",
        render(&err)
    );
    assert!(backend.published().is_empty());
}

#[test]
fn treasury_adds_are_version_3_with_change_last_and_no_position_drawn() {
    let mut f = Fx::new(&[10; 32]);
    f.fund_mined(0, &[70_000_000, 20_000_000]);
    let outputs = vec![out(30_000_000, vec![OP_TADD])];
    let key32 = [10u8; 32];
    let mut ours = Prng::from_seed(key32);
    let mut twin = Prng::from_seed(key32);
    let next = f.next_internal(0);
    let mut change = vec![OP_SSTXCHANGE];
    change.extend(f.change_script(0));
    let mut model = f
        .model(&mut twin, &outputs, 0, 0, 1, false, change.clone(), 26)
        .expect("model");
    model.tx.version = dcroxide_stake::TX_VERSION_TREASURY;
    let mut s = Counting {
        prng: &mut ours,
        drawn: 0,
    };
    let hash =
        f.w.send_outputs_to_treasury_with(&Ctx::background(), &outputs, 0, 0, 1, &mut s, RECEIVED)
            .expect("treasury send");
    assert!(same_place(&mut ours, &mut twin), "the selection only drawn");
    let tx = f.published().pop().unwrap();
    assert_eq!(tx.tx_hash(), hash);
    check_against_model(&tx, &model);
    assert_eq!(tx.version, 3);
    assert_eq!(model.change_index, 1, "change last");
    assert_eq!(tx.tx_out[1].pk_script, change);
    assert!(dcroxide_stake::is_tadd(&tx));
    assert_eq!(f.tx_type(&hash), TxType::TAdd);
    assert_eq!(f.next_internal(0), next + 1);
    assert!(f.locked_set().is_empty());
}

#[test]
fn treasury_change_uses_the_error_gap_policy() {
    let cfg = Config {
        gap_limit: 2,
        ..basic_config()
    };
    let mut f = Fx::with_config(&[11; 32], cfg);
    f.fund_mined(0, &[700_000_000]);
    // Two change addresses issued and unused fill the gap.
    for _ in 0..2 {
        let mut p = Prng::from_seed([1; 32]);
        let dest = f.foreign_script();
        f.w.new_unsigned_transaction(
            &[out(10_000_000, dest)],
            Amount(100_000),
            0,
            1,
            OutputSelectionAlgorithm::Default,
            None,
            None,
            &mut prng_source(&mut p),
        )
        .expect("authored");
    }
    let mut p = Prng::from_seed([2; 32]);
    let mut s = Counting {
        prng: &mut p,
        drawn: 0,
    };
    let err =
        f.w.send_outputs_to_treasury_with(
            &Ctx::background(),
            &[out(10_000_000, vec![OP_TADD])],
            0,
            0,
            1,
            &mut s,
            RECEIVED,
        )
        .unwrap_err();
    assert!(err.is_kind(Kind::Policy), "{}", render(&err));
    assert!(render(&err).starts_with("wallet.SendOutputsToTreasury: "));
    // SendOutputs wraps and goes on.
    let mut p = Prng::from_seed([3; 32]);
    let dest = f.foreign_script();
    let (r, _) = f.send(&mut p, &[out(10_000_000, dest)], 0, 0, 1);
    r.expect("the wrap policy");
}

#[test]
fn new_unsigned_transaction_checks_the_account_against_the_last() {
    let mut f = Fx::new(&[12; 32]);
    f.fund_mined(0, &[50_000_000]);
    let outputs = [out(10_000_000, f.foreign_script())];
    let nut = |acct: u32| {
        let mut p = Prng::from_seed([1; 32]);
        f.w.new_unsigned_transaction(
            &outputs,
            Amount(100_000),
            acct,
            1,
            OutputSelectionAlgorithm::Default,
            None,
            None,
            &mut prng_source(&mut p),
        )
    };
    // QK-0261: the imported xpub account is numbered past the last.
    for acct in [f.xpub, f.second + 1] {
        let err = nut(acct).unwrap_err();
        assert!(err.is_kind(Kind::NotExist));
        assert_eq!(
            render(&err),
            "wallet.NewUnsignedTransaction: item does not exist: missing account"
        );
    }
    // The imported account passes the check (and has nothing to spend).
    let err = nut(IMPORTED_ADDR_ACCOUNT).unwrap_err();
    assert!(err.is_kind(Kind::InsufficientBalance));
    nut(0).expect("account 0");
}

#[test]
fn new_unsigned_transaction_records_and_locks_nothing_but_the_change_row() {
    let mut f = Fx::new(&[13; 32]);
    let funding = f.fund_mined(0, &[30_000_000, 40_000_000]);
    let outputs = [out(35_000_000, f.foreign_script())];
    let key32 = [13u8; 32];
    let mut ours = Prng::from_seed(key32);
    let mut twin = Prng::from_seed(key32);
    let next = f.next_internal(0);
    let model = f
        .model(
            &mut twin,
            &outputs,
            0,
            0,
            1,
            false,
            f.change_script(0),
            P2PKH_SCRIPT_SIZE,
        )
        .expect("model");
    let mut s = Counting {
        prng: &mut ours,
        drawn: 0,
    };
    let atx =
        f.w.new_unsigned_transaction(
            &outputs,
            Amount(100_000),
            0,
            1,
            OutputSelectionAlgorithm::Default,
            None,
            None,
            &mut s,
        )
        .expect("authored");
    assert!(same_place(&mut ours, &mut twin), "the selection only drawn");
    assert_eq!(atx.tx, model.tx, "unsigned, change last");
    assert_eq!(atx.change_index, model.change_index);
    assert_eq!(atx.total_input, model.total_input);
    assert_eq!(atx.prev_scripts, model.prev_scripts);
    assert_eq!(
        atx.estimated_signed_serialize_size,
        model.estimated_signed_serialize_size
    );
    assert!(atx.tx.tx_in.iter().all(|i| i.signature_script.is_empty()));
    // Nothing recorded, published or locked; the change row written.
    assert!(f.published().is_empty());
    assert!(f.unspent().contains(&(funding, 0)));
    assert!(f.unspent().contains(&(funding, 1)));
    assert!(f.locked_set().is_empty());
    assert_eq!(f.next_internal(0), next + 1);
    assert_eq!(f.last_returned_internal(0), next);
    assert!(f.sink.notifications().len() <= 1, "the funding only");
}

#[test]
fn new_unsigned_transaction_ignores_locked_outputs() {
    let mut f = Fx::new(&[16; 32]);
    let funding = f.fund_mined(0, &[30_000_000, 25_000_000, 20_000_000]);
    let locked = (funding, 0);
    f.w.lock_outpoint(&locked.0, locked.1);
    let outputs = [out(35_000_000, f.foreign_script())];
    let key32 = [16u8; 32];
    for phase in ["locked", "unlocked"] {
        let mut ours = Prng::from_seed(key32);
        let mut twin = Prng::from_seed(key32);
        // The model reads the lock set itself and ignores what it holds,
        // as Go's MakeInputSource is passed ignoreInput over
        // w.lockedOutpoints (createtx.go:87-93).
        let model = f
            .model(
                &mut twin,
                &outputs,
                0,
                0,
                1,
                false,
                f.change_script(0),
                P2PKH_SCRIPT_SIZE,
            )
            .expect("model");
        let mut s = Counting {
            prng: &mut ours,
            drawn: 0,
        };
        let atx =
            f.w.new_unsigned_transaction(
                &outputs,
                Amount(100_000),
                0,
                1,
                OutputSelectionAlgorithm::Default,
                None,
                None,
                &mut s,
            )
            .expect("authored");
        assert!(
            same_place(&mut ours, &mut twin),
            "{phase}: drawn as the model"
        );
        assert_eq!(atx.tx, model.tx, "{phase}");
        let inputs: Vec<(Hash, u32)> = atx
            .tx
            .tx_in
            .iter()
            .map(|i| key(&i.previous_out_point))
            .collect();
        if phase == "locked" {
            assert!(
                !inputs.contains(&locked),
                "the locked output is not selected"
            );
            assert_eq!(inputs.len(), 2, "the other two outputs");
        }
        // The explicit lock is the caller's; the call adds none.
        let held = f.locked_set();
        assert_eq!(held.contains(&locked), phase == "locked");
        assert_eq!(held.len(), usize::from(phase == "locked"));
        // The sweep takes every eligible output but a locked one.
        let mut change = FixedChange(f.foreign_script());
        let mut p = Prng::from_seed(key32);
        let sweep =
            f.w.new_unsigned_transaction(
                &[],
                Amount(100_000),
                0,
                1,
                OutputSelectionAlgorithm::All,
                Some(&mut change),
                None,
                &mut prng_source(&mut p),
            )
            .expect("sweep");
        let mut got: Vec<(Hash, u32)> = sweep
            .tx
            .tx_in
            .iter()
            .map(|i| key(&i.previous_out_point))
            .collect();
        got.sort();
        let mut want: Vec<(Hash, u32)> = (0..3)
            .map(|i| (funding, i))
            .filter(|k| phase == "unlocked" || *k != locked)
            .collect();
        want.sort();
        assert_eq!(got, want, "{phase}");
        f.w.unlock_outpoint(&locked.0, locked.1);
    }
}

#[test]
fn a_sweep_takes_every_eligible_output_and_signs_with_the_secrets_source() {
    let mut f = Fx::new(&[14; 32]);
    let mined = f.fund_mined(0, &[30_000_000, 40_000_000]);
    let unmined = f.fund_unmined(0, &[25_000_000]);
    let account0 = [mined, unmined];
    f.fund_mined(f.second, &[90_000_000]);
    // An eligible output of account 0, so that the sweep's lock filter
    // decides whether it is taken.
    let first = (mined, 0);
    f.w.lock_outpoint(&first.0, first.1);
    let addr = f.addr(0, 0, 6);
    let mut change = FixedChange(script_of(&addr));
    let mut p = Prng::from_seed([14; 32]);
    let mut atx =
        f.w.new_unsigned_transaction(
            &[],
            Amount(100_000),
            0,
            0,
            OutputSelectionAlgorithm::All,
            Some(&mut change),
            None,
            &mut prng_source(&mut p),
        )
        .expect("sweep");
    // Every output of account 0 at minconf 0 but the locked one.
    let mut got: Vec<(Hash, u32)> = atx
        .tx
        .tx_in
        .iter()
        .map(|i| key(&i.previous_out_point))
        .collect();
    got.sort();
    let all = f.unspent();
    let mut want: Vec<(Hash, u32)> = f
        .store
        .view(|tx| {
            let mut r = tx;
            f.w.tx_store().unspent_outputs(&mut r)
        })
        .unwrap()
        .into_iter()
        .filter(|c| account0.contains(&c.outpoint.hash) && key(&c.outpoint) != first)
        .map(|c| key(&c.outpoint))
        .collect();
    want.sort();
    assert_eq!(got, want);
    assert!(all.contains(&(unmined, 0)));
    assert_eq!(atx.tx.tx_out.len(), 1, "the change alone");
    assert_eq!(atx.change_index, 0);
    assert_eq!(atx.tx.tx_out[0].pk_script, script_of(&addr));
    // Signed with the wallet's secrets source, every input checks.
    let mut secrets = f.w.secrets_source().expect("secrets");
    atx.add_all_input_scripts(&mut secrets).expect("signed");
    secrets.close().expect("close");
    purse_wallet::validate_msg_tx(&purse_errors::Op::new("test"), &atx.tx, &atx.prev_scripts)
        .expect("valid");
    // Or with SignTransaction.
    let mut unsigned = atx.tx.clone();
    for i in &mut unsigned.tx_in {
        i.signature_script.clear();
    }
    let (errs, r) = f.w.sign_transaction(
        &mut unsigned,
        SIG_HASH_ALL,
        &PrevScripts::new(),
        &BTreeMap::new(),
        &HashMap::new(),
    );
    r.expect("sign_transaction");
    assert!(errs.is_empty());
    assert_eq!(unsigned, atx.tx);
}

#[test]
fn the_caller_s_sources_replace_the_wallet_s() {
    let mut f = Fx::new(&[15; 32]);
    let next = f.next_internal(0);
    let prev = OutPoint {
        hash: Hash([0x42; 32]),
        index: 3,
        tree: 0,
    };
    let script = script_of(&f.addr(0, 0, 0));
    let mut calls = Vec::new();
    let mut source = |target: Amount| -> Result<InputDetail, AnyError> {
        calls.push(target.0);
        Ok(InputDetail {
            amount: Amount(80_000_000),
            inputs: vec![TxIn {
                previous_out_point: prev,
                sequence: u32::MAX,
                value_in: 80_000_000,
                block_height: 0,
                block_index: 0,
                signature_script: Vec::new(),
            }],
            scripts: vec![script.clone()],
            redeem_script_sizes: vec![109],
        })
    };
    let mut change = FixedChange(vec![0x51; 25]);
    let dest = f.foreign_script();
    let mut p = Prng::from_seed([15; 32]);
    let mut s = Counting {
        prng: &mut p,
        drawn: 0,
    };
    let atx =
        f.w.new_unsigned_transaction(
            &[out(10_000_000, dest)],
            Amount(100_000),
            0,
            1,
            OutputSelectionAlgorithm::All,
            Some(&mut change),
            Some(&mut source),
            &mut s,
        )
        .expect("authored");
    assert_eq!(s.drawn, 0, "the caller's sources draw nothing");
    assert_eq!(
        calls.len(),
        1,
        "the algorithm is not applied to a caller's source"
    );
    assert_eq!(atx.tx.tx_in[0].previous_out_point, prev);
    assert_eq!(atx.tx.tx_out[1].pk_script, vec![0x51; 25]);
    assert_eq!(f.next_internal(0), next, "no wallet change address");
    assert!(f.locked_set().is_empty());
    // The account check still applies.
    let mut p = Prng::from_seed([15; 32]);
    let err =
        f.w.new_unsigned_transaction(
            &[],
            Amount(100_000),
            f.xpub,
            1,
            OutputSelectionAlgorithm::Default,
            Some(&mut change),
            None,
            &mut prng_source(&mut p),
        )
        .unwrap_err();
    assert!(err.is_kind(Kind::NotExist));
}

#[test]
fn new_unsigned_transaction_change_uses_the_error_gap_policy() {
    let cfg = Config {
        gap_limit: 3,
        ..basic_config()
    };
    let mut f = Fx::with_config(&[16; 32], cfg);
    f.fund_mined(0, &[500_000_000]);
    let dest = f.foreign_script();
    let mut results = Vec::new();
    for i in 0..4u8 {
        let mut p = Prng::from_seed([i; 32]);
        results.push(f.w.new_unsigned_transaction(
            &[out(10_000_000, dest.clone())],
            Amount(100_000),
            0,
            1,
            OutputSelectionAlgorithm::Default,
            None,
            None,
            &mut prng_source(&mut p),
        ));
    }
    for r in &results[..3] {
        assert!(r.is_ok());
    }
    let err = results[3].as_ref().unwrap_err();
    assert!(err.is_kind(Kind::Policy), "{}", render(err));
    assert!(render(err).starts_with("wallet.NewUnsignedTransaction: "));
}

#[test]
fn abandon_transaction_errors_as_go_s() {
    let mut f = Fx::new(&[17; 32]);
    let unknown = Hash([0x99; 32]);
    let err = f.w.abandon_transaction(&unknown).unwrap_err();
    assert!(err.is_kind(Kind::NotExist));
    assert!(
        render(&err).starts_with(&format!("wallet.AbandonTransaction({unknown})")),
        "{}",
        render(&err)
    );
    let mined = f.fund_mined(0, &[10_000_000]);
    let err = f.w.abandon_transaction(&mined).unwrap_err();
    assert!(err.is_kind(Kind::Invalid));
    assert_eq!(
        render(&err),
        format!(
            "wallet.AbandonTransaction({mined}): invalid operation: transaction {mined} is mined \
             in main chain"
        )
    );
    // An unmined one goes, with the unmined spenders of its outputs.
    let second = f.second;
    let funding = f.fund_unmined(second, &[60_000_000]);
    let mut p = Prng::from_seed([17; 32]);
    let dest = f.foreign_script();
    let (r, _) = f.send(&mut p, &[out(10_000_000, dest)], second, second, 0);
    let spender = r.expect("send");
    let spent: Vec<(Hash, u32)> = f
        .published()
        .last()
        .unwrap()
        .tx_in
        .iter()
        .map(|i| key(&i.previous_out_point))
        .collect();
    assert_eq!(spent, vec![(funding, 0)]);
    f.w.abandon_transaction(&funding).expect("abandon");
    assert_eq!(f.recorded(&funding), None);
    assert_eq!(f.recorded(&spender), None);
    // Only the abandoned hash is notified (QK-0203).
    let last = f.sink.notifications().pop().unwrap();
    assert_eq!(last, Notification::RemovedTransaction(funding));
}

#[test]
fn publish_transaction_records_relevant_transactions_only() {
    let mut f = Fx::new(&[18; 32]);
    let ctx = Ctx::background();
    let backend = f.backend.clone();
    // A transaction paying no address of the wallet.
    let foreign = MsgTx {
        tx_in: vec![f.foreign_in()],
        tx_out: vec![out(1_000, f.foreign_script())],
        ..MsgTx::default()
    };
    let h =
        f.w.publish_transaction_received(&ctx, &foreign, &*backend, RECEIVED)
            .expect("publish");
    assert_eq!(h, foreign.tx_hash());
    assert_eq!(f.recorded(&h), None);
    // A failing publish of an irrelevant transaction: nothing to abandon.
    backend.script_publish(Err(ScriptedError::new(Kind::Other, "no")));
    let err =
        f.w.publish_transaction_received(&ctx, &foreign, &*backend, RECEIVED)
            .unwrap_err();
    assert_eq!(render(&err), format!("wallet.PublishTransaction({h}): no"));
    // One paying the wallet: recorded, its credit watched.
    let pays = MsgTx {
        tx_in: vec![f.foreign_in()],
        tx_out: vec![out(5_000_000, f.pay(0))],
        ..MsgTx::default()
    };
    let h2 =
        f.w.publish_transaction_received(&ctx, &pays, &*backend, RECEIVED)
            .expect("publish");
    assert_eq!(f.recorded(&h2), Some(-1));
    assert!(
        backend
            .filter_loads()
            .iter()
            .any(|l| l.outpoints.contains(&(h2, 0, 0)))
    );
    // A relevant one whose publish fails is abandoned.
    let pays2 = MsgTx {
        tx_in: vec![f.foreign_in()],
        tx_out: vec![out(5_000_000, f.pay(0))],
        ..MsgTx::default()
    };
    backend.script_publish(Err(ScriptedError::new(Kind::Other, "no")));
    let err =
        f.w.publish_transaction_received(&ctx, &pays2, &*backend, RECEIVED)
            .unwrap_err();
    assert!(render(&err).ends_with(": no"));
    assert_eq!(f.recorded(&pays2.tx_hash()), None);
    // A transaction spending a wallet output is relevant.
    let spend = MsgTx {
        tx_in: vec![TxIn {
            previous_out_point: OutPoint {
                hash: h2,
                index: 0,
                tree: 0,
            },
            ..f.foreign_in()
        }],
        tx_out: vec![out(1_000, f.foreign_script())],
        ..MsgTx::default()
    };
    let h3 =
        f.w.publish_transaction_received(&ctx, &spend, &*backend, RECEIVED)
            .expect("publish");
    assert_eq!(f.recorded(&h3), Some(-1));
    assert!(!f.unspent().contains(&(h2, 0)));
}

/// A data push of `data` (shorter than `OP_PUSHDATA1`'s range).
fn push(data: &[u8]) -> Vec<u8> {
    assert!(data.len() < 0x4c);
    let mut s = vec![u8::try_from(data.len()).expect("short")];
    s.extend_from_slice(data);
    s
}

/// A version 0 1-of-1 multisig script of `pub_key`.
fn multisig_1of1(pub_key: &[u8]) -> Vec<u8> {
    let mut s = vec![0x51];
    s.extend_from_slice(&push(pub_key));
    s.extend_from_slice(&[0x51, 0xae]);
    s
}

/// `isRelevantTx`'s input branch (`wallet/wallet.go:4955-4967`): the final
/// data push of a signature script, multisig or not, is taken as a redeem
/// script and makes the transaction relevant when its HASH160 is recorded
/// (QK-0214); a script that does not parse, or whose final opcode pushes no
/// data, gives none. The output branch skips a P2PK output of a wallet key.
#[test]
fn publish_transaction_input_relevance_follows_the_final_push() {
    let mut f = Fx::new(&[19; 32]);
    let ctx = Ctx::background();
    let backend = f.backend.clone();
    // An imported 1-of-1 multisig script of a key the wallet does not
    // hold, and one that is not imported.
    let g = unhex("0279be667ef9dcbbac55a06295ce870b07029bfcdb2dce28d959f2815b16f81798");
    let other = unhex("02f9308a019258c31049344f85f89d5229b531c845836f99b08601f113bce036f9");
    let imported = multisig_1of1(&g);
    f.store
        .update(|tx| -> Result<_, AnyError> {
            f.w.manager().import_script(tx, &imported)?;
            Ok(())
        })
        .expect("import");
    let publish = |f: &mut Fx, sig_script: Vec<u8>, pk_script: Option<Vec<u8>>| {
        let tx_in = TxIn {
            signature_script: sig_script,
            ..f.foreign_in()
        };
        let pk_script = pk_script.unwrap_or_else(|| f.foreign_script());
        let tx = MsgTx {
            tx_in: vec![tx_in],
            tx_out: vec![out(1_000, pk_script)],
            ..MsgTx::default()
        };
        let h =
            f.w.publish_transaction_received(&ctx, &tx, &*backend, RECEIVED)
                .expect("publish");
        f.recorded(&h)
    };
    let mut sig = vec![0x00];
    sig.extend_from_slice(&push(&imported));
    assert_eq!(publish(&mut f, sig.clone(), None), Some(-1));
    // The same push followed by an opcode that pushes no data.
    let mut tail = sig.clone();
    tail.push(0x51);
    assert_eq!(publish(&mut f, tail, None), None);
    // The same push followed by a truncated OP_PUSHDATA1.
    let mut bad = sig;
    bad.push(0x4c);
    assert_eq!(publish(&mut f, bad, None), None);
    // A multisig script the wallet does not record.
    let mut unknown = vec![0x00];
    unknown.extend_from_slice(&push(&multisig_1of1(&other)));
    assert_eq!(publish(&mut f, unknown, None), None);
    // A P2PKH signature script whose final push is a wallet key's public
    // key: its HASH160 is the address's, so the transaction is recorded
    // although it spends no output of the wallet (QK-0214).
    let wallet_key =
        f.w.address_at_idx(0, 0, 3)
            .expect("address")
            .pub_key()
            .to_vec();
    let mut p2pkh = push(&[0x30; 71]);
    p2pkh.extend_from_slice(&push(&wallet_key));
    assert_eq!(publish(&mut f, p2pkh, None), Some(-1));
    // A P2PK output of a wallet key is not a HASH160 address.
    let mut p2pk = push(&wallet_key);
    p2pk.push(0xac);
    assert_eq!(publish(&mut f, Vec::new(), Some(p2pk)), None);
}

#[test]
fn set_published_hides_and_restores_unmined_credits() {
    let mut f = Fx::new(&[19; 32]);
    let funding = f.fund_unmined(0, &[30_000_000]);
    let select = |f: &Fx| {
        let mut p = Prng::from_seed([1; 32]);
        f.w.select_inputs(Amount(0), 0, 0, &mut prng_source(&mut p))
            .expect("select")
            .inputs
            .len()
    };
    assert_eq!(select(&f), 1);
    f.w.set_published(&funding, false).expect("unpublished");
    assert_eq!(select(&f), 0);
    f.w.set_published(&funding, true).expect("published");
    assert_eq!(select(&f), 1);
    // An unknown hash is no error.
    f.w.set_published(&Hash([5; 32]), false).expect("unknown");
}

#[test]
fn a_failed_record_releases_the_inputs() {
    let mut f = Fx::new(&[20; 32]);
    // An unmined credit, spent by an unmined transaction recorded through
    // PublishTransaction, which does not check scripts.
    let funding = f.fund_unmined(0, &[60_000_000]);
    let spend = MsgTx {
        tx_in: vec![TxIn {
            previous_out_point: OutPoint {
                hash: funding,
                index: 0,
                tree: 0,
            },
            ..f.foreign_in()
        }],
        tx_out: vec![out(1_000, f.foreign_script())],
        ..MsgTx::default()
    };
    let backend = f.backend.clone();
    f.w.publish_transaction_received(&Ctx::background(), &spend, &*backend, RECEIVED)
        .expect("publish");
    let mut p = Prng::from_seed([20; 32]);
    let dest = f.foreign_script();
    let (r, _) = f.send(&mut p, &[out(10_000_000, dest)], 0, 0, 0);
    match r {
        // The unmined credit is offered though an unmined transaction
        // spends it (QK-0105): the record finds the double spend.
        Err(err) if err.is_kind(Kind::DoubleSpend) => {
            assert!(render(&err).starts_with("wallet.SendOutputs: "));
            assert!(f.locked_set().is_empty());
            assert!(!f.w.locked_outpoint(&funding, 0));
            assert_eq!(f.published().len(), 1, "only the first transaction");
        }
        other => panic!("{:?}", other.map_err(|e| render(&e))),
    }
}

/// QK-0259's design row: sends on several threads, each holding the lock
/// set from authoring to the end of its record, against records, the
/// selection, the outpoint locks, address issuers and a holder of the
/// lock set opening a write transaction in Go's order. Every thread
/// finishes (no lock cycle), and no output is spent by two successful
/// sends.
#[test]
fn concurrent_sends_take_the_locks_in_one_order_and_never_share_an_input() {
    let mut f = Fx::new(&[21; 32]);
    let amounts: Vec<i64> = (0..24).map(|i| 20_000_000 + i * 1_000_000).collect();
    f.fund_mined(0, &amounts);
    f.fund_mined(f.second, &amounts[..8]);
    let foreign: Vec<Vec<u8>> = (0..32).map(|_| f.foreign_script()).collect();
    let extra: Vec<MsgTx> = (0..8)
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
                let mut senders = Vec::new();
                for t in 0..6u8 {
                    let f = &f;
                    let foreign = &foreign;
                    senders.push(s.spawn(move || {
                        let mut got = Vec::new();
                        for k in 0..3usize {
                            let mut p = Prng::from_seed([t * 16 + k as u8; 32]);
                            let dest = foreign[usize::from(t) * 3 + k].clone();
                            let acct = if t % 3 == 2 { f.second } else { 0 };
                            let (r, _) = f.send(&mut p, &[out(15_000_000, dest)], acct, 0, 1);
                            got.push(r.map_err(|e| render(&e)));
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
                    for i in 0..20u8 {
                        let mut p = Prng::from_seed([i; 32]);
                        let _ =
                            f2.w.select_inputs(Amount(5_000_000), 0, 1, &mut prng_source(&mut p));
                        f2.w.lock_outpoint(&Hash([i; 32]), 0);
                        f2.w.unlock_outpoint(&Hash([i; 32]), 0);
                        let _ = f2.w.locked_outpoints("");
                    }
                });
                s.spawn(move || {
                    for _ in 0..10 {
                        f2.w.new_change_address(&Ctx::background(), 1)
                            .expect("issue");
                        f2.w.new_external_address(
                            &Ctx::background(),
                            0,
                            purse_wallet::GapPolicy::Wrap,
                        )
                        .expect("issue");
                    }
                });
                s.spawn(move || {
                    for _ in 0..10 {
                        // Go's order: the lock set, then a transaction.
                        let held = f2.w.hold_outpoints();
                        f2.w.store()
                            .update(|tx| {
                                let mut p = Prng::from_seed([3; 32]);
                                let _ = f2.w.find_eligible_outputs_amount(
                                    tx,
                                    &held,
                                    0,
                                    1,
                                    Amount(1),
                                    f2.tip,
                                    Amount(0),
                                    0,
                                    &mut prng_source(&mut p),
                                );
                                Ok::<(), AnyError>(())
                            })
                            .expect("update");
                        drop(held);
                    }
                });
                senders
                    .into_iter()
                    .flat_map(|h| h.join().expect("sender"))
                    .collect::<Vec<_>>()
            })
        }
    });
    let ok = results.iter().filter(|r| r.is_ok()).count();
    assert!(ok > 0, "{results:?}");
    // With the inputs held from authoring through recording, no send
    // records a double spend of another's input (QK-0259).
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
    let _ = GUARD;
}

/// A random source over a [`Prng`] that reports, once, when `at` bytes
/// have been drawn.
struct Signal {
    prng: Prng,
    drawn: usize,
    at: usize,
    tx: Option<std::sync::mpsc::Sender<()>>,
}

impl RandomSource for Signal {
    fn fill(&mut self, buf: &mut [u8]) -> Result<(), RandomSourceError> {
        buf.fill(0);
        self.prng.read(buf);
        self.drawn += buf.len();
        if self.drawn >= self.at
            && let Some(tx) = self.tx.take()
        {
            let _ = tx.send(());
        }
        Ok(())
    }
}

/// The lock order of a send, observed: a send that has drawn from its
/// stream (inside authoring, with the lock set held) and then waits for
/// the store's write lock to record keeps the lock set while it waits,
/// so a reader of the lock set waits for the record to end, as Go's
/// `recordAuthoredTx` holds `lockedOutpointMu` across its `walletdb.Update`.
/// The reader then finds the input unlocked and spent by the recorded
/// transaction. That the inputs also stay in the set between authoring
/// and recording (QK-0259's design row, where Go's `authorTx` releases
/// them) is pinned by the unit test
/// `inputs_stay_locked_from_authoring_to_the_record` in
/// `src/createtx.rs`: from outside the crate the gap is a timing window
/// that no deterministic test reaches.
#[test]
fn a_send_holds_the_lock_set_while_it_waits_to_record() {
    use std::sync::mpsc::{RecvTimeoutError, channel};
    use std::time::Duration;

    let mut f = Fx::new(&[22; 32]);
    let funding = f.fund_mined(0, &[60_000_000]);
    let outputs = vec![out(10_000_000, f.foreign_script())];
    let key32 = [22u8; 32];
    let model = {
        let mut probe = Prng::from_seed(key32);
        f.model(
            &mut probe,
            &outputs,
            0,
            0,
            1,
            true,
            f.change_script(0),
            P2PKH_SCRIPT_SIZE,
        )
        .expect("model")
    };
    // The change position is drawn inside authoring, with the lock set
    // held, so the first draw comes after the send took the set.
    assert!(model.change_index >= 0);
    let f = Arc::new(f);
    let (drew_tx, drew_rx) = channel();
    let (probe_tx, probe_rx) = channel();
    let (sent_tx, sent_rx) = channel();
    let store = Arc::clone(&f.store);
    store
        .update(|_| -> Result<(), AnyError> {
            let fs = Arc::clone(&f);
            let outs = outputs.clone();
            std::thread::spawn(move || {
                let mut s = Signal {
                    prng: Prng::from_seed(key32),
                    drawn: 0,
                    at: 1,
                    tx: Some(drew_tx),
                };
                let r =
                    fs.w.send_outputs_with(&Ctx::background(), &outs, 0, 0, 1, &mut s, RECEIVED);
                let _ = sent_tx.send(r.map_err(|e| render(&e)));
            });
            drew_rx.recv_timeout(GUARD).expect("the send drew");
            let fp = Arc::clone(&f);
            std::thread::spawn(move || {
                let _ = probe_tx.send(fp.w.locked_outpoint(&funding, 0));
            });
            // The send waits for this write transaction, holding the lock
            // set: the reader cannot answer.
            match probe_rx.recv_timeout(Duration::from_millis(300)) {
                Err(RecvTimeoutError::Timeout) => {}
                other => panic!("the lock set was free during the send: {other:?}"),
            }
            Ok(())
        })
        .expect("hold the write lock");
    let locked = probe_rx.recv_timeout(GUARD).expect("the reader answers");
    assert!(!locked, "released once recorded");
    let hash = sent_rx.recv_timeout(GUARD).expect("sent").expect("send");
    assert_eq!(f.recorded(&hash), Some(-1));
    assert!(!f.unspent().contains(&(funding, 0)));
}
