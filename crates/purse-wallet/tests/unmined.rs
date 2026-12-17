// Copyright (c) 2026 The dcr-purse developers
// Use of this source code is governed by an ISC license that can be found in
// the LICENSE file.

//! The unmined record path (`Wallet::add_transaction`; Go's
//! `AddTransaction` with a nil block hash and the header-less branch of
//! `processTransactionRecord`, `wallet/chainntfns.go:318-676`) against Go's
//! rules, read from the pinned source, over simnet wallets with every
//! account kind: two BIP0044 accounts, an imported xpub account, a voting
//! account and the imported account (an imported script).
//!
//! The targeted tests cover each step and each early return: credits and
//! their accounts and change flags, the addresses marked used and the
//! branch synced to the gap, ticket commitments, the lock set (votes and
//! revocations keep theirs; a failure after the removal keeps it removed),
//! the input checks (the wrong tree, a failing script), P2SH multisig
//! signature scripts importing their script with the filter load, multisig
//! outputs recorded (only for a script with a key the wallet holds) and
//! spent (with the spending input's index), duplicates (unmined and
//! mined), double spends, treasury spends and orphan votes dropped, a
//! watching-only wallet, an unserializable transaction, stake-tagged P2SH
//! multisig outputs, the notification sink (one notification when the
//! path reaches its end, a call failing after the commit included, and
//! the sink reading the uncommitted write transaction through its view),
//! and the lock order: records against the lock set's readers, and
//! against the selection functions run inside a write transaction with
//! the lock set held from before it.
//!
//! The property test (`PURSE_WALLET_UNMINED_SCRIPTS` sequences, 8 by
//! default, from `PURSE_TEST_SEED`) adds generated transactions (owned,
//! foreign, zero-value, stake-tagged and null-data outputs, bare multisig
//! outputs of owned and foreign keys, P2SH outputs of multisig scripts,
//! locked and unlocked inputs, owned outputs spent, multisig signature
//! scripts, repeated transactions) and holds the wallet to a model of
//! Go's rules computed from what the test wrote, not from the store's
//! answers: the credits with their accounts and change flags, the account
//! totals, each branch's last used child and recorded range, the lock set,
//! the scripts imported, the multisig outputs, the outpoints and scripts
//! loaded into the filter, and one notification per recorded transaction.
//!
//! None of this runs Go; the differential against the wallet copy is the
//! `wallet.add_transaction` operation of the operation-script runner.

#![allow(
    clippy::arithmetic_side_effects,
    reason = "test code: small indexes, counts and amounts"
)]

mod support;

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::sync::{Arc, Mutex, OnceLock, Weak};

use dcroxide_chaincfg::Params;
use dcroxide_chainhash::Hash;
use dcroxide_gcs::{FilterV2, blockcf2};
use dcroxide_stake::TxType;
use dcroxide_txscript::SIG_HASH_ALL;
use dcroxide_txscript::stdaddr::{self, Address};
use dcroxide_wire::{BlockHeader, MsgTx, NULL_BLOCK_INDEX, OutPoint, TxIn, TxOut};
use purse_dcrutil::Amount;
use purse_errors::{AnyError, DAEMON_SEPARATOR, Kind};
use purse_hdkeychain::{ExtendedKey, HARDENED_KEY_START};
use purse_snacl::{Limits, OsRandom};
use purse_store::{Hash32, HeaderBytes, Store};
use purse_testutil::SplitMix64;
use purse_udb::addrmgr::IMPORTED_ADDR_ACCOUNT;
use purse_udb::txstore::{Balances, TxDetails, TxRecord};
use purse_wallet::{
    Ctx, Notification, NotificationSink, PrevScripts, RecordingSink, ScriptedBackend,
    ScriptedError, TxView, Wallet,
};
use support::{PRIV_PASS, PUB_PASS, basic_config, memory_store};

const OP_0: u8 = 0x00;
const OP_1: u8 = 0x51;
const OP_2: u8 = 0x52;
const OP_RETURN: u8 = 0x6a;
const OP_CHECKMULTISIG: u8 = 0xae;
const OP_SSTX: u8 = 0xba;
const OP_SSGEN: u8 = 0xbb;
const OP_SSRTX: u8 = 0xbc;
const OP_SSTXCHANGE: u8 = 0xbd;
const OP_TSPEND: u8 = 0xc2;
const OP_TGEN: u8 = 0xc3;

/// The received time every test passes.
const RECEIVED: i64 = 1_800_000_000;

/// The compressed encodings of secp256k1's G and 2G: valid keys no test
/// wallet holds.
const G: &str = "0279be667ef9dcbbac55a06295ce870b07029bfcdb2dce28d959f2815b16f81798";
const G2: &str = "02c6047f9441ed7d6d3045406e95c07cd85c778e4b8cef3ca7abac09b95c709ee5";

fn unhex(s: &str) -> Vec<u8> {
    purse_testutil::unhex(s)
}

fn render(err: &AnyError) -> String {
    err.render(DAEMON_SEPARATOR)
}

fn simnet() -> Params {
    dcroxide_chaincfg::simnet_params()
}

fn tagged(tag: u8, script: Vec<u8>) -> Vec<u8> {
    let mut s = vec![tag];
    s.extend(script);
    s
}

fn push(data: &[u8]) -> Vec<u8> {
    assert!(data.len() < 76, "a direct push");
    let mut s = vec![u8::try_from(data.len()).unwrap()];
    s.extend_from_slice(data);
    s
}

/// A 1-of-2 multisig script of two compressed keys.
fn multisig(m: u8, keys: &[&[u8]]) -> Vec<u8> {
    let mut s = vec![OP_1 + m - 1];
    for k in keys {
        s.extend(push(k));
    }
    s.push(OP_1 + u8::try_from(keys.len()).unwrap() - 1);
    s.push(OP_CHECKMULTISIG);
    s
}

/// A signature script redeeming a P2SH multisig output: `OP_0`, a dummy
/// signature and the redeem script.
fn multisig_sig_script(rs: &[u8]) -> Vec<u8> {
    let mut s = vec![OP_0];
    s.extend(push(&[0x30; 71]));
    let len = rs.len();
    if len < 76 {
        s.extend(push(rs));
    } else {
        s.push(0x4c);
        s.push(u8::try_from(len).unwrap());
        s.extend_from_slice(rs);
    }
    s
}

fn p2sh_address(rs: &[u8], params: &Params) -> Address {
    stdaddr::new_address_script_hash_v0(rs, params).expect("p2sh")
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

fn input(hash: Hash, index: u32, tree: i8, sig: Vec<u8>) -> TxIn {
    TxIn {
        previous_out_point: OutPoint { hash, index, tree },
        sequence: u32::MAX,
        value_in: 0,
        block_height: 0,
        block_index: 0,
        signature_script: sig,
    }
}

fn msg(tx_in: Vec<TxIn>, tx_out: Vec<TxOut>) -> MsgTx {
    MsgTx {
        tx_in,
        tx_out,
        ..MsgTx::default()
    }
}

fn h32(h: Hash) -> Hash32 {
    Hash32(h.0)
}

fn account_key(seed: u8, account: u32) -> ExtendedKey {
    ExtendedKey::new_master(&[seed; 32], &simnet())
        .and_then(|k| k.child(HARDENED_KEY_START + 44))
        .and_then(|k| k.child(HARDENED_KEY_START + 1))
        .and_then(|k| k.child(HARDENED_KEY_START + account))
        .expect("account key")
}

/// A simnet wallet with every account kind, the scripted backend and the
/// recording sink installed.
struct Fx {
    store: Arc<Store>,
    w: Wallet,
    params: Params,
    backend: Arc<ScriptedBackend>,
    sink: Arc<RecordingSink>,
    second: u32,
    xpub: u32,
    voting: u32,
    /// The imported script `OP_1`: anyone can spend its P2SH outputs with
    /// the signature script `push(OP_1)`.
    p2sh_true: Address,
    nonce: u32,
}

fn open(store: &Arc<Store>, params: &Params) -> Wallet {
    Wallet::open(
        Arc::clone(store),
        params.clone(),
        PUB_PASS,
        basic_config(),
        Box::new(OsRandom),
        Limits::DEFAULT,
    )
    .expect("open")
}

impl Fx {
    /// The fixture from `seed`, each account's branches recorded through
    /// child 4, the wallet unlocked.
    fn new(seed: &[u8]) -> Fx {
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
        let w = open(&store, &params);
        w.unlock(PRIV_PASS, None).expect("unlock");
        let xpub_key = account_key(5, 0).neuter();
        let voting_key = account_key(9, 0);
        let (second, xpub, voting, p2sh_true) = store
            .update(|tx| -> Result<_, AnyError> {
                let m = w.manager();
                let second = m.new_account(tx, b"second")?;
                m.import_xpub_account(tx, b"watched", &xpub_key)?;
                let xpub = m.last_imported_account(tx)?;
                let voting = m.import_voting_account(tx, &voting_key, b"votepass", b"voting")?;
                let p2sh = m.import_script(tx, &[OP_1])?.address().clone();
                for acct in [0, second, xpub, voting] {
                    for branch in [0, 1] {
                        m.sync_account_to_addr_index(tx, acct, 4, branch)?;
                    }
                }
                Ok((second, xpub, voting, p2sh))
            })
            .expect("accounts");
        drop(w);
        // Reopened so that every account has its address buffers.
        let w = open(&store, &params);
        w.unlock(PRIV_PASS, None).expect("unlock");
        let backend = Arc::new(ScriptedBackend::new());
        let sink = Arc::new(RecordingSink::new());
        w.set_network_backend(Some(backend.clone()));
        w.set_notification_sink(Some(sink.clone()));
        Fx {
            store,
            w,
            params,
            backend,
            sink,
            second,
            xpub,
            voting,
            p2sh_true,
            nonce: 0,
        }
    }

    fn addr(&self, acct: u32, branch: u32, child: u32) -> Address {
        self.w
            .address_at_idx(acct, branch, child)
            .expect("address")
            .address()
            .clone()
    }

    fn pub_key(&self, acct: u32, branch: u32, child: u32) -> Vec<u8> {
        self.w
            .address_at_idx(acct, branch, child)
            .expect("address")
            .pub_key()
            .to_vec()
    }

    fn pay(&self, acct: u32, branch: u32, child: u32) -> Vec<u8> {
        script_of(&self.addr(acct, branch, child))
    }

    fn foreign_script(&mut self) -> Vec<u8> {
        self.nonce += 1;
        let mut h = [0x77u8; 20];
        h[..4].copy_from_slice(&self.nonce.to_le_bytes());
        script_of(&stdaddr::new_address_pub_key_hash_ecdsa_secp256k1_v0(&h, &self.params).unwrap())
    }

    fn foreign_outpoint(&mut self) -> Hash {
        self.nonce += 1;
        let mut h = [0xeeu8; 32];
        h[..4].copy_from_slice(&self.nonce.to_le_bytes());
        Hash(h)
    }

    fn foreign_in(&mut self) -> TxIn {
        let h = self.foreign_outpoint();
        input(h, 0, 0, Vec::new())
    }

    fn add(&self, tx: &MsgTx) -> Result<(), AnyError> {
        self.w
            .add_transaction_received(&Ctx::background(), tx, RECEIVED)
    }

    fn last_used(&self, acct: u32) -> (u32, u32) {
        let p = self
            .store
            .view(|tx| {
                let mut r = tx;
                self.w.manager().account_properties(&mut r, acct)
            })
            .expect("properties");
        (p.last_used_external_index, p.last_used_internal_index)
    }

    fn owns(&self, addr: &Address) -> bool {
        self.store
            .view(|tx| {
                let mut r = tx;
                match self.w.manager().address(&mut r, addr) {
                    Ok(_) => Ok(true),
                    Err(err) if err.is_kind(Kind::NotExist) => Ok(false),
                    Err(err) => Err(err),
                }
            })
            .expect("address lookup")
    }

    fn imported(&self, rs: &[u8]) -> bool {
        let a = p2sh_address(rs, &self.params);
        self.store
            .view(|tx| {
                let mut r = tx;
                Ok::<_, AnyError>(self.w.manager().redeem_script(&mut r, &a).is_ok())
            })
            .unwrap()
    }

    /// The credits of the unmined or mined record of `hash`: (index,
    /// change), or `None` without a record.
    fn credits(&self, hash: Hash) -> Option<Vec<(u32, bool)>> {
        self.store
            .view(|tx| {
                let mut r = tx;
                match self.w.tx_store().tx_details(&mut r, &h32(hash)) {
                    Ok(d) => Ok(Some(
                        d.credits.iter().map(|c| (c.index, c.change)).collect(),
                    )),
                    Err(err) if err.is_kind(Kind::NotExist) => Ok(None),
                    Err(err) => Err(err),
                }
            })
            .expect("details")
    }

    fn unmined(&self, hash: Hash) -> bool {
        self.store
            .view(|tx| {
                let mut r = tx;
                self.w
                    .tx_store()
                    .exists_tx_mined_or_unmined(&mut r, &h32(hash))
            })
            .expect("exists")
            .1
    }

    /// The account totals of every account with an output counted.
    fn totals(&self) -> BTreeMap<u32, i64> {
        self.store
            .view(|tx| {
                let mut r = tx;
                self.w.tx_store().account_balances(&mut r, 0)
            })
            .expect("balances")
            .into_iter()
            .filter(|b| b.total != 0)
            .map(|b| (b.account, b.total))
            .collect()
    }

    /// The outpoint lists of the filter loads that carried outpoints.
    fn outpoint_loads(&self) -> Vec<Vec<(Hash, u32, i8)>> {
        self.backend
            .filter_loads()
            .into_iter()
            .filter(|l| !l.outpoints.is_empty())
            .map(|l| l.outpoints)
            .collect()
    }

    fn export(&self) -> String {
        self.store
            .view(|tx| {
                purse_udb::export::export(
                    tx,
                    &purse_udb::addrmgr::ChainParams::from(&self.params),
                    &purse_udb::export::ExportOptions {
                        pub_pass: None,
                        priv_pass: None,
                        acct_pass: &[],
                        exporter: "crates/purse-wallet/tests/unmined.rs",
                        limits: Limits::DEFAULT,
                        digest: false,
                    },
                )
            })
            .expect("export")
    }

    /// Extends the main chain by one block and returns its hash.
    fn extend(&self) -> Hash32 {
        let empty = FilterV2::from_bytes(blockcf2::B, blockcf2::M, &[]).expect("empty filter");
        self.store
            .update(|tx| -> Result<Hash32, AnyError> {
                let ts = self.w.tx_store();
                let (tip, height) = ts.main_chain_tip(tx)?;
                let h = BlockHeader {
                    version: 0,
                    prev_block: Hash(tip.0),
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
                    height: u32::try_from(height + 1).unwrap(),
                    size: 0,
                    timestamp: 1_700_000_000,
                    nonce: 0,
                    extra_data: [0; 32],
                    stake_version: 0,
                };
                let hash = Hash32(h.block_hash().0);
                ts.extend_main_chain(tx, &HeaderBytes(h.serialize()), &hash, Some(empty.bytes()))?;
                Ok(hash)
            })
            .expect("extend")
    }

    fn notified(&self) -> Vec<Hash> {
        self.sink
            .notifications()
            .into_iter()
            .map(|n| match n {
                Notification::UnminedTransaction(d) => Hash(d.record.hash().0),
                _ => unreachable!("only unmined notifications are sent"),
            })
            .collect()
    }
}

fn fx() -> Fx {
    Fx::new(&[0x42; 32])
}

#[test]
fn credits_every_account_kind_and_marks_the_addresses_used() {
    let mut f = fx();
    let (second, xpub, voting) = (f.second, f.xpub, f.voting);
    let foreign = f.foreign_script();
    let tx = msg(
        vec![f.foreign_in()],
        vec![
            out(1_000, f.pay(0, 0, 3)),
            out(2_000, f.pay(0, 1, 2)),
            out(3_000, f.pay(second, 0, 4)),
            out(4_000, f.pay(voting, 0, 1)),
            out(5_000, f.pay(xpub, 1, 0)),
            out(6_000, script_of(&f.p2sh_true)),
            out(7_000, foreign),
            // Owned but past the recorded children: not the wallet's.
            out(8_000, f.pay(0, 0, 30)),
        ],
    );
    let hash = tx.tx_hash();
    f.add(&tx).expect("add");

    assert_eq!(
        f.credits(hash).unwrap(),
        vec![
            (0, false),
            (1, true),
            (2, false),
            (3, false),
            (4, true),
            (5, false)
        ]
    );
    let totals = f.totals();
    assert_eq!(
        totals,
        BTreeMap::from([
            (0, 3_000),
            (second, 3_000),
            (IMPORTED_ADDR_ACCOUNT, 6_000),
            (xpub, 5_000),
            (voting, 4_000),
        ])
    );
    // MarkUsed, then the branch synced to the last used child plus the gap
    // limit (20).
    assert_eq!(f.last_used(0), (3, 2));
    assert_eq!(f.last_used(second), (4, u32::MAX));
    assert_eq!(f.last_used(voting), (1, u32::MAX));
    assert_eq!(f.last_used(xpub), (u32::MAX, 0));
    assert!(f.owns(&f.addr(0, 0, 23)));
    assert!(!f.owns(&f.addr(0, 0, 24)));
    assert!(f.owns(&f.addr(0, 1, 22)));
    assert!(!f.owns(&f.addr(0, 1, 23)));
    assert!(f.owns(&f.addr(voting, 0, 21)));
    assert!(!f.owns(&f.addr(voting, 0, 22)));
    // The output past the recorded children stays foreign even though
    // the sync that followed output 0 now records child 30's neighbours
    // only up to 23.
    assert!(!f.owns(&f.addr(0, 0, 30)));

    // The credits' outpoints, all of the regular tree, in output order.
    let want: Vec<(Hash, u32, i8)> = (0..6).map(|i| (hash, i, 0)).collect();
    assert_eq!(f.outpoint_loads(), vec![want]);
    assert_eq!(f.notified(), vec![hash]);
    match &f.sink.notifications()[0] {
        Notification::UnminedTransaction(d) => {
            assert_eq!(d.height(), -1);
            assert_eq!(d.record.received(), RECEIVED);
            assert_eq!(d.credits.len(), 6);
        }
        _ => unreachable!(),
    }
}

#[test]
fn a_later_output_can_be_owned_through_an_earlier_outputs_sync() {
    let mut f = fx();
    // Child 20 is not recorded when the transaction arrives; output 0
    // marks child 3 used, which records children through 23 before
    // output 1 is looked up, in Go's order.
    let tx = msg(
        vec![f.foreign_in()],
        vec![out(1_000, f.pay(0, 0, 3)), out(2_000, f.pay(0, 0, 20))],
    );
    assert!(!f.owns(&f.addr(0, 0, 20)));
    f.add(&tx).expect("add");
    assert_eq!(
        f.credits(tx.tx_hash()).unwrap(),
        vec![(0, false), (1, false)]
    );
    assert_eq!(f.last_used(0), (20, u32::MAX));
    assert!(f.owns(&f.addr(0, 0, 40)));
    // The other order: child 20 is looked up first and is not the
    // wallet's.
    let mut g = fx();
    let tx = msg(
        vec![g.foreign_in()],
        vec![out(2_000, g.pay(0, 0, 20)), out(1_000, g.pay(0, 0, 3))],
    );
    g.add(&tx).expect("add");
    assert_eq!(g.credits(tx.tx_hash()).unwrap(), vec![(1, false)]);
    assert_eq!(g.last_used(0), (3, u32::MAX));
}

#[test]
fn bare_multisig_outputs_are_credited_once_and_watched_per_owned_key() {
    let mut f = fx();
    let (k0, k1) = (f.pub_key(0, 0, 1), f.pub_key(f.second, 1, 2));
    let g = unhex(G);
    let tx = msg(
        vec![f.foreign_in()],
        vec![
            out(5_000, multisig(1, &[&k0, &g, &k1])),
            out(6_000, multisig(1, &[&g, &unhex(G2)])),
        ],
    );
    let hash = tx.tx_hash();
    f.add(&tx).expect("add");
    // One credit, to the first owned key's account and branch; both keys
    // marked used; the outpoint listed once for each owned key.
    assert_eq!(f.credits(hash).unwrap(), vec![(0, false)]);
    assert_eq!(f.totals(), BTreeMap::from([(0, 5_000)]));
    assert_eq!(f.last_used(0), (1, u32::MAX));
    assert_eq!(f.last_used(f.second), (u32::MAX, 2));
    assert_eq!(f.outpoint_loads(), vec![vec![(hash, 0, 0), (hash, 0, 0)]]);
}

#[test]
fn stake_tagged_outputs_are_watched_in_the_stake_tree() {
    let mut f = fx();
    let tx = msg(
        vec![f.foreign_in()],
        vec![
            out(1_000, tagged(OP_SSTXCHANGE, f.pay(0, 0, 2))),
            out(0, f.pay(0, 0, 3)),
            out(0, vec![OP_RETURN, 0x02, 1, 2]),
            out(2_000, tagged(OP_TGEN, script_of(&f.p2sh_true))),
        ],
    );
    let hash = tx.tx_hash();
    f.add(&tx).expect("add");
    // A zero-value output is skipped before any lookup: child 3 is not
    // marked used.
    assert_eq!(f.credits(hash).unwrap(), vec![(0, false), (3, false)]);
    assert_eq!(f.last_used(0), (2, u32::MAX));
    assert_eq!(f.outpoint_loads(), vec![vec![(hash, 0, 1), (hash, 3, 1)]]);
}

#[test]
fn tickets_record_their_commitments() {
    let mut f = fx();
    let commit = |f: &Fx, acct, child, amount: i64| {
        f.w.address_at_idx(acct, 0, child)
            .unwrap()
            .reward_commitment(Amount(amount), 0x5800)
            .0
    };
    let foreign_commit = {
        let mut s = vec![OP_RETURN, 0x1e];
        s.extend_from_slice(&[0x99; 20]);
        s.extend_from_slice(&50_000i64.to_le_bytes());
        s.extend_from_slice(&0x5800u16.to_le_bytes());
        s
    };
    let p2sh_commit = {
        let mut s = vec![OP_RETURN, 0x1e];
        s.extend_from_slice(f.p2sh_true.hash160().unwrap());
        let mut amt = 30_000i64.to_le_bytes();
        amt[7] |= 0x80;
        s.extend_from_slice(&amt);
        s.extend_from_slice(&0x5800u16.to_le_bytes());
        s
    };
    let change = f.foreign_script();
    let ticket = msg(
        vec![f.foreign_in(), f.foreign_in(), f.foreign_in()],
        vec![
            out(100_000, tagged(OP_SSTX, f.pay(0, 0, 1))),
            out(0, commit(&f, 0, 2, 40_000)),
            out(0, tagged(OP_SSTXCHANGE, change)),
            out(0, foreign_commit),
            out(0, tagged(OP_SSTXCHANGE, f.pay(f.second, 0, 3))),
            out(0, p2sh_commit),
            out(0, tagged(OP_SSTXCHANGE, f.foreign_script())),
        ],
    );
    assert_eq!(dcroxide_stake::determine_tx_type(&ticket), TxType::SStx);
    let hash = ticket.tx_hash();
    f.add(&ticket).expect("add");
    // The ticket's submission output is a credit of the stake tree; the
    // commitments are recorded (not credits, not watched); the zero-value
    // change is skipped.
    assert_eq!(f.credits(hash).unwrap(), vec![(0, false)]);
    assert_eq!(f.outpoint_loads(), vec![vec![(hash, 0, 1)]]);
    assert_eq!(f.last_used(0), (2, u32::MAX));
    assert_eq!(f.last_used(f.second), (u32::MAX, u32::MAX));
    let export = f.export();
    let commitments: Vec<&str> = export
        .lines()
        .filter(|l| l.starts_with("commitment "))
        .collect();
    assert_eq!(
        commitments,
        vec![
            format!("commitment tx={hash} index=1 amount=40000 account=0 unspent=1 unminedspent=0"),
            format!(
                "commitment tx={hash} index=5 amount=30000 account={IMPORTED_ADDR_ACCOUNT} unspent=1 unminedspent=0"
            ),
        ]
    );
}

#[test]
fn spent_outpoints_leave_the_lock_set() {
    let mut f = fx();
    let foreign = f.foreign_in();
    let kept = f.foreign_outpoint();
    let fop = foreign.previous_out_point;
    f.w.lock_outpoint(&fop.hash, 0);
    f.w.lock_outpoint(&kept, 0);
    // Keyed by hash and index: the input's tree does not matter.
    let mut stake_in = foreign.clone();
    stake_in.previous_out_point.tree = 1;
    let pay = msg(vec![stake_in], vec![out(9_000, script_of(&f.p2sh_true))]);
    f.add(&pay).expect("add");
    assert!(!f.w.locked_outpoint(&fop.hash, 0));
    assert!(f.w.locked_outpoint(&kept, 0));

    // The wallet's own output, locked, then spent (the input passes the
    // script check against the imported script).
    let a = pay.tx_hash();
    f.w.lock_outpoint(&a, 0);
    let spend = msg(
        vec![input(a, 0, 0, push(&[OP_1]))],
        vec![out(8_000, f.foreign_script())],
    );
    f.add(&spend).expect("spend");
    assert!(!f.w.locked_outpoint(&a, 0));
    assert!(f.unmined(spend.tx_hash()));
    // The spent credit no longer counts.
    assert_eq!(f.totals(), BTreeMap::new());
}

/// A vote on `block` spending `ticket`, paying `pay`.
fn vote(block: Hash, ticket: Hash, pay: Vec<u8>) -> MsgTx {
    let mut reference = vec![OP_RETURN, 0x24];
    reference.extend_from_slice(&block.0);
    reference.extend_from_slice(&0u32.to_le_bytes());
    let mut stakebase = input(Hash::ZERO, u32::MAX, 0, vec![0, 0]);
    stakebase.block_index = NULL_BLOCK_INDEX;
    let tx = msg(
        vec![stakebase, input(ticket, 0, 1, Vec::new())],
        vec![
            out(0, reference),
            out(0, vec![OP_RETURN, 0x02, 0x01, 0x00]),
            out(10_000, tagged(OP_SSGEN, pay)),
        ],
    );
    assert_eq!(dcroxide_stake::determine_tx_type(&tx), TxType::SSGen);
    tx
}

#[test]
fn votes_and_revocations_keep_their_inputs_locked_and_orphan_votes_are_dropped() {
    let mut f = fx();
    let ticket = f.foreign_outpoint();
    f.w.lock_outpoint(&ticket, 0);
    let genesis = f.params.genesis_hash;

    // A vote on a block other than the tip: dropped, nothing written.
    let orphan = vote(Hash([1; 32]), ticket, f.pay(0, 0, 1));
    f.add(&orphan).expect("orphan vote");
    assert!(!f.unmined(orphan.tx_hash()));
    assert_eq!(f.last_used(0), (u32::MAX, u32::MAX));
    assert!(f.notified().is_empty());

    // A vote on the tip is recorded, its ticket input still locked.
    let v = vote(genesis, ticket, f.pay(0, 0, 1));
    f.add(&v).expect("vote");
    assert!(f.unmined(v.tx_hash()));
    assert!(f.w.locked_outpoint(&ticket, 0));
    assert_eq!(f.credits(v.tx_hash()).unwrap(), vec![(2, false)]);
    assert_eq!(f.outpoint_loads(), vec![vec![(v.tx_hash(), 2, 1)]]);

    // A revocation of another ticket.
    let ticket2 = f.foreign_outpoint();
    f.w.lock_outpoint(&ticket2, 0);
    let revocation = MsgTx {
        version: 2,
        ..msg(
            vec![input(ticket2, 0, 1, Vec::new())],
            vec![out(10_000, tagged(OP_SSRTX, f.pay(f.second, 1, 0)))],
        )
    };
    assert_eq!(
        dcroxide_stake::determine_tx_type(&revocation),
        TxType::SSRtx
    );
    f.add(&revocation).expect("revocation");
    assert!(f.w.locked_outpoint(&ticket2, 0));
    assert_eq!(f.credits(revocation.tx_hash()).unwrap(), vec![(0, true)]);
    assert_eq!(f.notified(), vec![v.tx_hash(), revocation.tx_hash()]);
}

#[test]
fn unmined_treasury_spends_are_dropped() {
    let mut f = fx();
    let mut sig = vec![0x40];
    sig.extend_from_slice(&[0x11; 64]);
    sig.push(0x21);
    sig.extend_from_slice(&unhex(G));
    sig.push(OP_TSPEND);
    let mut first = vec![OP_RETURN, 0x20];
    first.extend_from_slice(&[0x22; 32]);
    let mut stakebase = input(Hash::ZERO, u32::MAX, 0, sig);
    stakebase.block_index = NULL_BLOCK_INDEX;
    let tspend = MsgTx {
        version: 3,
        ..msg(
            vec![stakebase],
            vec![out(0, first), out(5_000, tagged(OP_TGEN, f.pay(0, 0, 1)))],
        )
    };
    assert!(dcroxide_stake::is_tspend(&tspend));
    let locked = f.foreign_outpoint();
    f.w.lock_outpoint(&locked, 0);
    f.add(&tspend).expect("tspend");
    assert!(!f.unmined(tspend.tx_hash()));
    assert_eq!(f.last_used(0), (u32::MAX, u32::MAX));
    assert!(f.notified().is_empty());
    assert!(f.backend.filter_loads().is_empty());
}

#[test]
fn inputs_spending_held_outputs_must_name_the_tree_and_pass_the_script() {
    let mut f = fx();
    let pay = msg(
        vec![f.foreign_in()],
        vec![
            out(9_000, script_of(&f.p2sh_true)),
            out(9_000, f.pay(0, 0, 0)),
        ],
    );
    let a = pay.tx_hash();
    f.add(&pay).expect("add");
    f.w.lock_outpoint(&a, 0);
    let notified = f.notified().len();

    let wrong_tree = msg(
        vec![input(a, 0, 1, push(&[OP_1]))],
        vec![out(1, f.foreign_script())],
    );
    let err = f.add(&wrong_tree).unwrap_err();
    assert!(err.is_kind(Kind::ScriptFailure));
    assert_eq!(
        render(&err),
        format!(
            "wallet.AddTransaction: transaction script fails to execute: input 0 spends {a}:0 from the wrong transaction tree"
        )
    );
    assert!(!f.unmined(wrong_tree.tx_hash()));
    // Refused before the lock set is touched.
    assert!(f.w.locked_outpoint(&a, 0));

    let unsigned = msg(
        vec![input(a, 1, 0, Vec::new())],
        vec![out(1, f.foreign_script())],
    );
    let err = f.add(&unsigned).unwrap_err();
    assert!(err.is_kind(Kind::ScriptFailure), "{}", render(&err));
    assert!(
        render(&err).starts_with("wallet.AddTransaction: transaction script fails to execute: ")
    );
    assert!(!f.unmined(unsigned.tx_hash()));

    let bad_push = msg(
        vec![input(a, 0, 0, push(&[OP_2]))],
        vec![out(1, f.foreign_script())],
    );
    assert!(f.add(&bad_push).unwrap_err().is_kind(Kind::ScriptFailure));
    assert_eq!(f.notified().len(), notified);
    assert!(f.w.locked_outpoint(&a, 0));
}

#[test]
fn p2sh_multisig_signature_scripts_import_their_script() {
    let mut f = fx();
    let owned = f.pub_key(0, 0, 3);
    // Child 30 stays past the recorded children (child 3 used records
    // through 23): not the wallet's key.
    let unrecorded = f.pub_key(0, 0, 30);
    let g = unhex(G);
    let rs = multisig(1, &[&owned, &g]);
    let p2sh = p2sh_address(&rs, &f.params);
    let tx = msg(
        vec![{
            let mut i = f.foreign_in();
            i.signature_script = multisig_sig_script(&rs);
            i
        }],
        vec![out(1_000, f.foreign_script())],
    );
    f.add(&tx).expect("add");
    assert!(f.imported(&rs));
    assert_eq!(f.last_used(0), (3, u32::MAX));
    let loads = f.backend.filter_loads();
    assert_eq!(loads.len(), 1, "{loads:?}");
    assert_eq!(loads[0].addrs, vec![p2sh.encode()]);
    assert!(loads[0].outpoints.is_empty() && !loads[0].reload);
    // Nothing paid the wallet: no outpoint to watch, so no watch either.
    assert_eq!(f.notified(), vec![tx.tx_hash()]);

    // The script again: already imported, no load.
    let again = msg(
        vec![{
            let mut i = f.foreign_in();
            i.signature_script = multisig_sig_script(&rs);
            i
        }],
        vec![out(1_000, f.foreign_script())],
    );
    f.add(&again).expect("again");
    assert_eq!(f.backend.filter_loads().len(), 1);

    // A multisig script of keys the wallet does not hold: nothing.
    let foreign_rs = multisig(1, &[&g, &unrecorded]);
    let other = msg(
        vec![{
            let mut i = f.foreign_in();
            i.signature_script = multisig_sig_script(&foreign_rs);
            i
        }],
        vec![out(1_000, f.foreign_script())],
    );
    f.add(&other).expect("other");
    assert!(!f.imported(&foreign_rs));
    // Nothing of the wallet's, and recorded unmined all the same: Go
    // inserts the record before it looks at an input or output (QK-0241).
    assert!(f.unmined(other.tx_hash()));
    assert_eq!(f.credits(other.tx_hash()).unwrap(), Vec::new());

    // Without a backend the script is imported and nothing is loaded.
    let mut h = fx();
    h.w.set_network_backend(None);
    let rs2 = multisig(1, &[&g, &h.pub_key(h.voting, 1, 3)]);
    let tx = msg(
        vec![{
            let mut i = h.foreign_in();
            i.signature_script = multisig_sig_script(&rs2);
            i
        }],
        vec![out(1_000, h.pay(0, 0, 0))],
    );
    h.add(&tx).expect("add");
    assert!(h.imported(&rs2));
    assert_eq!(h.last_used(h.voting), (u32::MAX, 3));
    assert!(h.backend.filter_loads().is_empty());
}

#[test]
fn multisig_outputs_are_recorded_and_spent() {
    let mut f = fx();
    let owned = f.pub_key(0, 0, 2);
    let g = unhex(G);
    let rs = multisig(1, &[&owned, &g]);
    f.store
        .update(|tx| f.w.manager().import_script(tx, &rs).map(|_| ()))
        .expect("import");
    let p2sh = p2sh_address(&rs, &f.params);
    let pay = msg(vec![f.foreign_in()], vec![out(20_000, script_of(&p2sh))]);
    let a = pay.tx_hash();
    f.add(&pay).expect("pay");
    // A credit of the imported account and a multisig output.
    assert_eq!(f.credits(a).unwrap(), vec![(0, false)]);
    assert_eq!(
        f.totals(),
        BTreeMap::from([(IMPORTED_ADDR_ACCOUNT, 20_000)])
    );
    let op = OutPoint {
        hash: a,
        index: 0,
        tree: 0,
    };
    let mso = f
        .store
        .view(|tx| {
            let mut r = tx;
            f.w.tx_store().get_multisig_output(&mut r, &op)
        })
        .expect("multisig output");
    assert_eq!((mso.m, mso.n, mso.amount), (1, 2, 20_000));
    assert!(mso.spender.is_none());

    // Spent by a signed input: the signature script names the script,
    // which is already imported, and the multisig output is marked spent.
    let mut spend = msg(
        vec![input(a, 0, 0, Vec::new())],
        vec![out(19_000, f.foreign_script())],
    );
    let (errs, res) = f.w.sign_transaction(
        &mut spend,
        SIG_HASH_ALL,
        &PrevScripts::new(),
        &BTreeMap::new(),
        &HashMap::new(),
    );
    res.expect("sign");
    assert!(errs.is_empty(), "{errs:?}");
    let loads = f.backend.filter_loads().len();
    f.add(&spend).expect("spend");
    let mso = f
        .store
        .view(|tx| {
            let mut r = tx;
            f.w.tx_store().get_multisig_output(&mut r, &op)
        })
        .expect("multisig output");
    let spender = mso.spender.expect("spent");
    assert_eq!((spender.hash, spender.input), (h32(spend.tx_hash()), 0));
    // The script was imported already: no new script load (and nothing
    // paid the wallet).
    assert_eq!(f.backend.filter_loads().len(), loads);
    assert_eq!(f.last_used(0), (2, u32::MAX));
}

/// Go records a multisig output for a P2SH output only when the address
/// manager knows one of the redeem script's keys
/// (`wallet/chainntfns.go:610-634`): an imported script none of whose
/// keys is the wallet's is credited (its P2SH address is the imported
/// account's) and gets no multisig output. `SpendMultisigOut` takes the
/// spending input's index (`:528-530`), which the multisig output keeps:
/// here input 1.
#[test]
fn multisig_outputs_need_an_owned_key_and_keep_the_spending_input_index() {
    let mut f = fx();
    let g = unhex(G);
    let g2 = unhex(G2);
    let foreign_rs = multisig(1, &[&g, &g2]);
    f.store
        .update(|tx| f.w.manager().import_script(tx, &foreign_rs).map(|_| ()))
        .expect("import");
    let foreign_p2sh = p2sh_address(&foreign_rs, &f.params);
    let pay = msg(
        vec![f.foreign_in()],
        vec![out(20_000, script_of(&foreign_p2sh))],
    );
    f.add(&pay).expect("pay");
    assert_eq!(f.credits(pay.tx_hash()).unwrap(), vec![(0, false)]);
    let multisig_output = |f: &Fx, hash: Hash| {
        let op = OutPoint {
            hash,
            index: 0,
            tree: 0,
        };
        f.store.view(|tx| {
            let mut r = tx;
            f.w.tx_store().get_multisig_output(&mut r, &op)
        })
    };
    let err = multisig_output(&f, pay.tx_hash()).expect_err("no multisig output");
    assert!(err.is_kind(Kind::NotExist), "{err:?}");

    // A multisig output the store tracks (its script imported, as
    // `AddMultisigOut` needs) with no credit, so no script check, spent
    // by the second input.
    let owned = f.pub_key(0, 0, 2);
    let rs = multisig(1, &[&owned, &g]);
    f.store
        .update(|tx| f.w.manager().import_script(tx, &rs).map(|_| ()))
        .expect("import");
    let fund = msg(
        vec![f.foreign_in()],
        vec![out(30_000, script_of(&p2sh_address(&rs, &f.params)))],
    );
    f.store
        .update(|tx| -> Result<(), AnyError> {
            let rec = TxRecord::from_msg_tx(fund.clone(), RECEIVED)?;
            let ts = f.w.tx_store();
            ts.insert_mem_pool_tx(tx, &rec)?;
            ts.add_multisig_out(tx, &rec, None, 0)
        })
        .expect("tracked multisig output");
    let spend = msg(
        vec![
            f.foreign_in(),
            input(fund.tx_hash(), 0, 0, multisig_sig_script(&rs)),
        ],
        vec![out(29_000, f.foreign_script())],
    );
    f.add(&spend).expect("spend");
    let spender = multisig_output(&f, fund.tx_hash())
        .expect("multisig output")
        .spender
        .expect("spent");
    assert_eq!((spender.hash, spender.input), (h32(spend.tx_hash()), 1));
    // The signature script names an owned key: its address is used.
    assert_eq!(f.last_used(0), (2, u32::MAX));
}

/// Go turns a stake-tagged output's class into its sub-class before the
/// P2SH branch (`wallet/chainntfns.go:549-552`), so a stake-tagged P2SH
/// output of a multisig script with an owned key is a multisig output of
/// the stake tree, as an untagged one is of the regular tree.
#[test]
fn stake_tagged_p2sh_multisig_outputs_are_recorded() {
    let mut f = fx();
    let owned = f.pub_key(0, 0, 2);
    let g = unhex(G);
    let rs = multisig(1, &[&owned, &g]);
    f.store
        .update(|tx| f.w.manager().import_script(tx, &rs).map(|_| ()))
        .expect("import");
    let p2sh = script_of(&p2sh_address(&rs, &f.params));
    let tx = msg(
        vec![f.foreign_in()],
        vec![
            out(3_000, tagged(OP_SSTXCHANGE, p2sh.clone())),
            out(4_000, p2sh.clone()),
            out(5_000, tagged(OP_SSGEN, p2sh)),
        ],
    );
    let hash = tx.tx_hash();
    f.add(&tx).expect("add");
    // Each output a credit of the imported account.
    assert_eq!(
        f.credits(hash).unwrap(),
        vec![(0, false), (1, false), (2, false)]
    );
    for (index, tree, amount) in [(0, 1, 3_000), (1, 0, 4_000), (2, 1, 5_000)] {
        let op = OutPoint { hash, index, tree };
        let mso = f
            .store
            .view(|r| {
                let mut r = r;
                f.w.tx_store().get_multisig_output(&mut r, &op)
            })
            .unwrap_or_else(|err| panic!("multisig output {index}: {}", render(&err)));
        assert_eq!(
            (mso.tree, mso.m, mso.n, mso.amount, mso.outpoint.index),
            (tree, 1, 2, amount, index)
        );
    }
}

/// Go notifies inside `processTransactionRecord`, before the commit, and
/// `AddTransaction` can still fail after it (`watchHDAddrs`,
/// `wallet/chainntfns.go:423-427`): such a call has notified.
#[test]
fn a_failure_after_the_commit_has_notified() {
    let mut f = fx();
    let (ctx, cancel) = Ctx::background().with_cancel();
    cancel.cancel();
    let tx = msg(vec![f.foreign_in()], vec![out(1_000, f.pay(0, 0, 2))]);
    let res = f.w.add_transaction_received(&ctx, &tx, RECEIVED);
    let err = res.expect_err("the watch fails on a cancelled context");
    assert_eq!(render(&err), "wallet.AddTransaction: context canceled");
    assert!(f.unmined(tx.tx_hash()));
    assert_eq!(f.notified(), vec![tx.tx_hash()]);
    // A failure before the notification sends none.
    let dbl = msg(vec![tx.tx_in[0].clone()], vec![out(900, f.pay(0, 0, 3))]);
    f.add(&dbl).expect_err("a double spend");
    assert_eq!(f.notified(), vec![tx.tx_hash()]);
}

/// What a sink saw through the view and through a read transaction of the
/// last commit.
#[derive(Debug, PartialEq, Eq)]
struct Seen {
    unmined_in_view: bool,
    unmined_committed: bool,
    imported_in_view: bool,
    imported_committed: bool,
    balance_in_view: i64,
    balance_committed: i64,
}

/// A sink that reads the notified transaction's effects through the
/// [`TxView`], as Go's `notifyUnminedTransaction` reads `dbtx`, and
/// through a snapshot of the last commit.
struct ViewSink {
    wallet: OnceLock<Weak<Wallet>>,
    store: Arc<Store>,
    script: Address,
    seen: Mutex<Vec<Seen>>,
}

impl NotificationSink for ViewSink {
    fn unmined_transaction(&self, dbtx: &mut TxView<'_, '_>, details: &TxDetails) {
        let w = self.wallet.get().and_then(Weak::upgrade).expect("wallet");
        let hash = *details.record.hash();
        let balance = |b: Result<Vec<Balances>, AnyError>| -> i64 {
            b.expect("balances")
                .into_iter()
                .filter(|b| b.account == 0)
                .map(|b| b.total)
                .sum()
        };
        let seen = Seen {
            unmined_in_view: w
                .tx_store()
                .unmined_tx_hashes(dbtx)
                .expect("hashes")
                .contains(&hash),
            unmined_committed: self
                .store
                .view(|r| {
                    let mut r = r;
                    w.tx_store().unmined_tx_hashes(&mut r)
                })
                .expect("hashes")
                .contains(&hash),
            imported_in_view: w.manager().address(dbtx, &self.script).is_ok(),
            imported_committed: self
                .store
                .view(|r| {
                    let mut r = r;
                    Ok::<_, AnyError>(w.manager().address(&mut r, &self.script).is_ok())
                })
                .expect("lookup"),
            balance_in_view: balance(w.tx_store().account_balances(dbtx, 0)),
            balance_committed: balance(self.store.view(|r| {
                let mut r = r;
                w.tx_store().account_balances(&mut r, 0)
            })),
        };
        self.seen.lock().unwrap().push(seen);
    }
}

/// The sink is passed Go's `dbtx` too: the open write transaction, in
/// which the notified transaction's hash is unmined, its imported script
/// held and its credit counted, none of which a read of the last commit
/// shows (spec 08 section 5.23).
#[test]
fn the_sink_reads_the_uncommitted_transaction() {
    let mut f = fx();
    let owned = f.pub_key(0, 0, 2);
    let g = unhex(G);
    let rs = multisig(1, &[&owned, &g]);
    let script = p2sh_address(&rs, &f.params);
    let tx = msg(
        vec![input(f.foreign_outpoint(), 0, 0, multisig_sig_script(&rs))],
        vec![out(1_000, f.pay(0, 0, 1))],
    );
    let Fx { store, w, .. } = f;
    let w = Arc::new(w);
    let sink = Arc::new(ViewSink {
        wallet: OnceLock::new(),
        store: Arc::clone(&store),
        script,
        seen: Mutex::new(Vec::new()),
    });
    sink.wallet.set(Arc::downgrade(&w)).expect("set once");
    w.set_notification_sink(Some(sink.clone()));
    w.add_transaction_received(&Ctx::background(), &tx, RECEIVED)
        .expect("add");
    assert_eq!(
        *sink.seen.lock().unwrap(),
        vec![Seen {
            unmined_in_view: true,
            unmined_committed: false,
            imported_in_view: true,
            imported_committed: false,
            balance_in_view: 1_000,
            balance_committed: 0,
        }]
    );
}

#[test]
fn duplicates_run_the_path_again_and_mined_ones_end_it() {
    let mut f = fx();
    let locked = f.foreign_in();
    let tx = msg(vec![locked.clone()], vec![out(1_000, f.pay(0, 0, 1))]);
    let hash = tx.tx_hash();
    f.add(&tx).expect("first");
    // Locked after the first time, the input is unlocked again by the
    // second; the credit is not written twice; the notification and the
    // filter load are sent again.
    f.w.lock_outpoint(&locked.previous_out_point.hash, 0);
    f.add(&tx).expect("second");
    assert!(!f.w.locked_outpoint(&locked.previous_out_point.hash, 0));
    assert_eq!(f.credits(hash).unwrap(), vec![(0, false)]);
    assert_eq!(f.totals(), BTreeMap::from([(0, 1_000)]));
    assert_eq!(f.notified(), vec![hash, hash]);
    assert_eq!(
        f.outpoint_loads(),
        vec![vec![(hash, 0, 0)], vec![(hash, 0, 0)]]
    );

    // A transaction recorded mined: InsertMemPoolTx refuses it with
    // `Exist`, and the path ends with no error and nothing else done.
    let block = f.extend();
    let mined_in = f.foreign_in();
    let mined = msg(vec![mined_in.clone()], vec![out(2_000, f.pay(0, 0, 4))]);
    f.store
        .update(|tx| -> Result<(), AnyError> {
            let rec = TxRecord::from_msg_tx(mined.clone(), RECEIVED)?;
            f.w.tx_store().insert_mined_tx(tx, &rec, &block)
        })
        .expect("mined");
    f.w.lock_outpoint(&mined_in.previous_out_point.hash, 0);
    let loads = f.backend.filter_loads().len();
    f.add(&mined).expect("mined duplicate");
    assert!(!f.unmined(mined.tx_hash()));
    assert!(f.w.locked_outpoint(&mined_in.previous_out_point.hash, 0));
    assert_eq!(f.last_used(0), (1, u32::MAX));
    assert_eq!(f.notified().len(), 2);
    assert_eq!(f.backend.filter_loads().len(), loads);
}

#[test]
fn a_double_spend_is_refused_before_the_lock_set_changes() {
    let mut f = fx();
    let spent = f.foreign_in();
    let first = msg(vec![spent.clone()], vec![out(1_000, f.foreign_script())]);
    f.add(&first).expect("first");
    let other_locked = f.foreign_in();
    f.w.lock_outpoint(&other_locked.previous_out_point.hash, 0);
    let second = msg(
        vec![other_locked.clone(), spent.clone()],
        vec![out(900, f.pay(0, 0, 2))],
    );
    let err = f.add(&second).unwrap_err();
    assert!(err.is_kind(Kind::DoubleSpend));
    assert_eq!(
        render(&err),
        format!(
            "wallet.AddTransaction: double spend:: wallet.processTransactionRecord: {} conflicts with {} by double spending {}",
            second.tx_hash(),
            first.tx_hash(),
            spent.previous_out_point
        )
    );
    assert!(f.w.locked_outpoint(&other_locked.previous_out_point.hash, 0));
    assert!(!f.unmined(second.tx_hash()));
    assert_eq!(f.last_used(0), (u32::MAX, u32::MAX));
    assert_eq!(f.notified(), vec![first.tx_hash()]);
}

#[test]
fn a_failure_after_the_removal_keeps_the_outpoints_unlocked() {
    let mut f = fx();
    let owned = f.pub_key(f.second, 0, 4);
    let rs = multisig(1, &[&unhex(G), &owned]);
    let mut locked = f.foreign_in();
    locked.signature_script = multisig_sig_script(&rs);
    let lop = locked.previous_out_point.hash;
    f.w.lock_outpoint(&lop, 0);
    f.backend
        .script_load_tx_filter(Err(ScriptedError::new(Kind::Other, "load refused")));
    let tx = msg(vec![locked], vec![out(1_000, f.pay(0, 0, 1))]);
    let err = f.add(&tx).unwrap_err();
    assert_eq!(
        render(&err),
        "wallet.AddTransaction:: wallet.processTransactionRecord: load refused"
    );
    // The store transaction rolled back: no record, no import, no address
    // marked used, no notification. The lock set is memory: the input
    // stays unlocked, as in Go.
    assert!(!f.unmined(tx.tx_hash()));
    assert!(!f.imported(&rs));
    assert_eq!(f.last_used(f.second), (u32::MAX, u32::MAX));
    assert!(f.notified().is_empty());
    assert!(!f.w.locked_outpoint(&lop, 0));
}

#[test]
fn an_unserializable_transaction_is_refused() {
    let mut f = fx();
    let mut bad = f.foreign_in();
    bad.previous_out_point.tree = -1;
    let lop = bad.previous_out_point.hash;
    f.w.lock_outpoint(&lop, 0);
    let tx = msg(vec![bad], vec![out(1_000, f.pay(0, 0, 1))]);
    let err = f.add(&tx).unwrap_err();
    assert!(
        render(&err).starts_with("wallet.AddTransaction: "),
        "{}",
        render(&err)
    );
    assert!(f.w.locked_outpoint(&lop, 0));
    assert_eq!(f.last_used(0), (u32::MAX, u32::MAX));
    assert!(f.notified().is_empty());
}

#[test]
fn a_watching_only_wallet_records_its_credits() {
    let params = simnet();
    let store = Arc::new(memory_store());
    let xpub = account_key(3, 0).neuter().string();
    purse_wallet::create_watch_only(
        &store,
        &params,
        xpub.as_bytes(),
        PUB_PASS,
        &mut OsRandom,
        &Limits::DEFAULT,
    )
    .expect("create");
    let w = open(&store, &params);
    store
        .update(|tx| w.manager().sync_account_to_addr_index(tx, 0, 3, 0))
        .expect("sync");
    let sink = Arc::new(RecordingSink::new());
    w.set_notification_sink(Some(sink.clone()));
    let pay = script_of(w.address_at_idx(0, 0, 2).unwrap().address());
    let tx = msg(
        vec![input(Hash([0xab; 32]), 1, 0, Vec::new())],
        vec![out(3_000, pay)],
    );
    w.add_transaction_received(&Ctx::background(), &tx, RECEIVED)
        .expect("add");
    let details = store
        .view(|r| {
            let mut r = r;
            w.tx_store().tx_details(&mut r, &h32(tx.tx_hash()))
        })
        .expect("details");
    assert_eq!(details.credits.len(), 1);
    assert_eq!(sink.notifications().len(), 1);
}

#[test]
fn without_a_sink_nothing_is_sent() {
    let mut f = fx();
    f.w.set_notification_sink(None);
    let tx = msg(vec![f.foreign_in()], vec![out(1_000, f.pay(0, 0, 1))]);
    f.add(&tx).expect("add");
    assert!(f.sink.notifications().is_empty());
    assert!(f.unmined(tx.tx_hash()));
    // A cancelled context fails the filter loads; the outpoint load's
    // failure is dropped, and the watch's is returned after the commit.
    let (ctx, cancel) = Ctx::background().with_cancel();
    cancel.cancel();
    let tx2 = msg(vec![f.foreign_in()], vec![out(1_000, f.pay(0, 0, 2))]);
    let res = f.w.add_transaction_received(&ctx, &tx2, RECEIVED);
    assert!(f.unmined(tx2.tx_hash()));
    let err = res.expect_err("the watch fails on a cancelled context");
    assert_eq!(render(&err), "wallet.AddTransaction: context canceled");
}

#[test]
fn concurrent_records_and_lock_set_readers_do_not_deadlock() {
    let f = Arc::new(fx());
    let txs: Vec<MsgTx> = (0..8u8)
        .map(|i| {
            msg(
                vec![input(Hash([i; 32]), 0, 0, Vec::new())],
                vec![out(1_000, script_of(&f.p2sh_true))],
            )
        })
        .collect();
    support::within_guard({
        let f = Arc::clone(&f);
        move || {
            let handles: Vec<_> = txs
                .into_iter()
                .enumerate()
                .map(|(i, tx)| {
                    let f = Arc::clone(&f);
                    std::thread::spawn(move || {
                        f.w.lock_outpoint(&Hash([u8::try_from(i).unwrap(); 32]), 0);
                        f.add(&tx).expect("add");
                        let _ = f.w.locked_outpoints("");
                    })
                })
                .collect();
            for h in handles {
                h.join().unwrap();
            }
        }
    });
    assert_eq!(f.notified().len(), 8);
    for i in 0..8u8 {
        assert!(!f.w.locked_outpoint(&Hash([i; 32]), 0));
    }
}

/// Go's callers lock `lockedOutpointMu` before their database transaction
/// (`wallet/createtx.go:92-97`, `:516-517`, `:1670-1729`), as
/// `AddTransaction` does before its `walletdb.Update`
/// (`wallet/chainntfns.go:341-419`). The selection functions run inside a
/// write transaction, with the lock set held from before it as they
/// require, against concurrent records (each waiting for the lock set
/// and then the store's write lock), the selection wrappers and the
/// outpoint locks: every thread finishes. Each round's selection holds
/// its write transaction open until a record has started, so that the
/// record waits while the selection holds both; a selection that took
/// the lock set inside the write transaction instead would wait on the
/// record holding the set while the record waits on the write lock.
#[test]
fn selection_in_a_write_transaction_and_records_take_the_locks_in_one_order() {
    let f = Arc::new(fx());
    // Credits for the selections to find.
    for child in 0..3 {
        let tx = msg(vec![f_in(child)], vec![out(5_000, f.pay(0, 0, child))]);
        f.add(&tx).expect("credit");
    }
    let before = f.notified().len();
    const ROUNDS: u8 = 6;
    support::within_guard({
        let f = Arc::clone(&f);
        move || {
            // `started`: the selection holds both locks; `done`: the round's
            // record has returned (so the selection cannot take the lock
            // set again first and wait on a record that waits on it).
            let started = Arc::new(std::sync::Barrier::new(2));
            let done = Arc::new(std::sync::Barrier::new(2));
            let selector = {
                let f = Arc::clone(&f);
                let started = Arc::clone(&started);
                let done = Arc::clone(&done);
                std::thread::spawn(move || {
                    for _ in 0..ROUNDS {
                        let held = f.w.hold_outpoints();
                        f.store
                            .update(|t| -> Result<(), AnyError> {
                                started.wait();
                                std::thread::sleep(std::time::Duration::from_millis(20));
                                // `others` concurrently calls `reserve_outputs(0, 0)`
                                // then `reset_locked_outpoints()`, so `all` may be
                                // temporarily empty (and amount selection may report
                                // `Kind::InsufficientBalance`) if we acquire `held`
                                // in between; exercise both queries here and assert
                                // eligibility once `others` completes.
                                let _ = f.w.find_eligible_outputs(t, &held, 0, 0, 0)?;
                                match f.w.find_eligible_outputs_amount(
                                    t,
                                    &held,
                                    0,
                                    0,
                                    Amount(1),
                                    0,
                                    Amount(0),
                                    0,
                                    &mut OsRandom,
                                ) {
                                    Ok(_) => {}
                                    Err(e) if e.is_kind(Kind::InsufficientBalance) => {}
                                    Err(e) => return Err(e),
                                }
                                Ok(())
                            })
                            .expect("selection");
                        drop(held);
                        done.wait();
                    }
                })
            };
            let recorder = {
                let f = Arc::clone(&f);
                let started = Arc::clone(&started);
                let done = Arc::clone(&done);
                std::thread::spawn(move || {
                    for i in 0..ROUNDS {
                        started.wait();
                        let tx = msg(
                            vec![f_in(100 + u32::from(i))],
                            vec![out(1_000, script_of(&f.p2sh_true))],
                        );
                        f.add(&tx).expect("record");
                        done.wait();
                    }
                })
            };
            let others = {
                let f = Arc::clone(&f);
                std::thread::spawn(move || {
                    for i in 0..ROUNDS {
                        let h = Hash([0xd0 + i; 32]);
                        f.w.lock_outpoint(&h, 0);
                        let _ = f.w.reserve_outputs(0, 0).expect("reserve_outputs");
                        f.w.reset_locked_outpoints();
                        let _ =
                            f.w.select_inputs(Amount(1_000), 0, 0, &mut OsRandom)
                                .expect("select_inputs");
                        let _ = f.w.locked_outpoints("");
                    }
                })
            };
            for h in [selector, recorder, others] {
                h.join().unwrap();
            }
            let held = f.w.hold_outpoints();
            f.store
                .update(|t| -> Result<(), AnyError> {
                    let all = f.w.find_eligible_outputs(t, &held, 0, 0, 0)?;
                    assert!(!all.is_empty(), "the credits are eligible after unlock");
                    Ok(())
                })
                .expect("post-check");
        }
    });
    assert_eq!(f.notified().len(), before + usize::from(ROUNDS));
}

/// A foreign outpoint for the lock-order test, distinct per `n`.
fn f_in(n: u32) -> TxIn {
    let mut h = [0xc5u8; 32];
    h[..4].copy_from_slice(&n.to_le_bytes());
    input(Hash(h), 0, 0, Vec::new())
}

// ---------------------------------------------------------------------
// The property test: generated transactions against a model of Go's rules.
// ---------------------------------------------------------------------

/// A key of a multisig script: an account branch child's, or a foreign
/// one.
#[derive(Clone, Copy, Debug)]
enum Key {
    Child(u32, u32, u32),
    G,
    G2,
}

/// What an output pays, as the test wrote it.
#[derive(Clone, Debug)]
enum Pay {
    /// P2PKH (stake-tagged with the tag when given) to an account branch
    /// child.
    Child {
        acct: u32,
        branch: u32,
        child: u32,
        tag: Option<u8>,
    },
    /// The imported `OP_1` script's P2SH address.
    True,
    /// P2SH of candidate multisig script `k`.
    Script(usize),
    /// A bare 1-of-2 multisig of two keys.
    Bare([Key; 2]),
    Foreign,
    NullData,
}

/// The model of the wallet's state as Go's rules change it.
#[derive(Default)]
struct Model {
    /// (account, branch) -> (last used child, last recorded child).
    branches: BTreeMap<(u32, u32), (u32, u32)>,
    locked: BTreeSet<(Hash, u32)>,
    imported: BTreeSet<usize>,
    /// (hash, index) -> (account, change, amount).
    credits: BTreeMap<(Hash, u32), (u32, bool, i64)>,
    /// Credited outpoints an unmined transaction spends.
    spent: BTreeSet<(Hash, u32)>,
    multisig_outs: BTreeSet<(Hash, u32)>,
    outpoint_loads: Vec<Vec<(Hash, u32, i8)>>,
    script_loads: Vec<String>,
    notified: Vec<Hash>,
}

/// One transaction the generator wrote: the transaction, the candidate
/// script each input's signature script carries, and what each output
/// pays.
type Written = (MsgTx, Vec<Option<usize>>, Vec<(Pay, i64)>);

struct Gen {
    f: Fx,
    accts: Vec<u32>,
    /// Candidate multisig scripts: the script, its P2SH address and its
    /// keys.
    scripts: Vec<(Vec<u8>, String, [Key; 2])>,
    /// Owned `OP_1` P2SH outputs not yet spent.
    spendable: Vec<(Hash, u32)>,
    /// Foreign outpoints not yet spent.
    foreign: Vec<(Hash, u32)>,
    /// Every outpoint ever locked or lockable.
    lockable: BTreeSet<(Hash, u32)>,
    written: Vec<Written>,
    model: Model,
}

impl Gen {
    fn new(rng: &mut SplitMix64) -> Gen {
        let seed = rng.bytes(32);
        let f = Fx::new(&seed);
        let accts = vec![0, f.second, f.xpub, f.voting];
        let mut model = Model::default();
        for &acct in &accts {
            let (ext, int) = f.last_used(acct);
            model.branches.insert((acct, 0), (ext, 4));
            model.branches.insert((acct, 1), (int, 4));
        }
        let mut g = Gen {
            f,
            accts,
            scripts: Vec::new(),
            spendable: Vec::new(),
            foreign: Vec::new(),
            lockable: BTreeSet::new(),
            written: Vec::new(),
            model,
        };
        for _ in 0..6 {
            let keys = [g.random_key(rng), g.random_key(rng)];
            let (a, b) = (g.key_bytes(keys[0]), g.key_bytes(keys[1]));
            let rs = multisig(1, &[&a, &b]);
            let addr = p2sh_address(&rs, &g.f.params).encode();
            g.scripts.push((rs, addr, keys));
        }
        g
    }

    fn key_bytes(&self, k: Key) -> Vec<u8> {
        match k {
            Key::Child(a, b, c) => self.f.pub_key(a, b, c),
            Key::G => unhex(G),
            Key::G2 => unhex(G2),
        }
    }

    fn random_key(&self, rng: &mut SplitMix64) -> Key {
        match rng.below(5) {
            0 => Key::G,
            1 => Key::G2,
            _ => {
                let acct = self.accts[rng.below(self.accts.len() as u64) as usize];
                Key::Child(acct, rng.below(2) as u32, rng.below(30) as u32)
            }
        }
    }

    fn random_pay(&self, rng: &mut SplitMix64) -> Pay {
        match rng.below(10) {
            0..=3 => Pay::Child {
                acct: self.accts[rng.below(self.accts.len() as u64) as usize],
                branch: rng.below(2) as u32,
                child: rng.below(30) as u32,
                tag: match rng.below(5) {
                    0 => Some(OP_SSTXCHANGE),
                    1 => Some(OP_SSGEN),
                    _ => None,
                },
            },
            4 => Pay::True,
            5 => Pay::Script(rng.below(self.scripts.len() as u64) as usize),
            6 => Pay::Bare([self.random_key(rng), self.random_key(rng)]),
            7 => Pay::NullData,
            _ => Pay::Foreign,
        }
    }

    fn script(&self, p: &Pay) -> Vec<u8> {
        match p {
            Pay::Child {
                acct,
                branch,
                child,
                tag,
            } => {
                let s = self.f.pay(*acct, *branch, *child);
                match tag {
                    Some(t) => tagged(*t, s),
                    None => s,
                }
            }
            Pay::True => script_of(&self.f.p2sh_true),
            Pay::Script(k) => script_of(&p2sh_address(&self.scripts[*k].0, &self.f.params)),
            Pay::Bare(keys) => {
                let (a, b) = (self.key_bytes(keys[0]), self.key_bytes(keys[1]));
                multisig(1, &[&a, &b])
            }
            Pay::Foreign => {
                let h = [0x55u8; 20];
                script_of(
                    &stdaddr::new_address_pub_key_hash_ecdsa_secp256k1_v0(&h, &self.f.params)
                        .unwrap(),
                )
            }
            Pay::NullData => vec![OP_RETURN, 0x03, 9, 9, 9],
        }
    }

    fn owned_child(&self, acct: u32, branch: u32, child: u32) -> bool {
        self.model.branches[&(acct, branch)].1.wrapping_add(1) > child
    }

    /// Go's `markUsedAddress` for a derived address: `MarkUsedChildIndex`,
    /// then the branch synced to the last used child plus the gap limit.
    fn mark_used(&mut self, acct: u32, branch: u32, child: u32) {
        let e = self.model.branches.get_mut(&(acct, branch)).unwrap();
        if child.wrapping_add(1) > e.0.wrapping_add(1) {
            e.0 = child;
        }
        let to = (HARDENED_KEY_START - 1).min(e.0.wrapping_add(20));
        if to.wrapping_add(1) > e.1.wrapping_add(1) {
            e.1 = to;
        }
    }

    /// The owned keys among `keys`, each read after the previous one was
    /// marked used, as Go's loops look them up; marks each used when
    /// `mark` is set.
    fn walk_keys(&mut self, keys: &[Key], mark: bool) -> Vec<(u32, u32, u32)> {
        let mut owned = Vec::new();
        for key in keys {
            if let Key::Child(a, b, c) = *key
                && self.owned_child(a, b, c)
            {
                owned.push((a, b, c));
                if mark {
                    self.mark_used(a, b, c);
                }
            }
        }
        owned
    }

    /// The model's run of the record path for a written transaction.
    fn expect(&mut self, (tx, ins, pays): &Written) {
        let hash = tx.tx_hash();
        for (input, script) in tx.tx_in.iter().zip(ins) {
            let prev = input.previous_out_point;
            self.model.locked.remove(&(prev.hash, prev.index));
            if self.model.credits.contains_key(&(prev.hash, prev.index)) {
                self.model.spent.insert((prev.hash, prev.index));
            }
            let Some(k) = *script else { continue };
            let keys = self.scripts[k].2;
            let relevant = !self.walk_keys(&keys, true).is_empty();
            if relevant && self.model.imported.insert(k) {
                self.model.script_loads.push(self.scripts[k].1.clone());
            }
        }
        let mut watch = Vec::new();
        for (i, (pay, value)) in pays.iter().enumerate() {
            let index = u32::try_from(i).unwrap();
            if matches!(pay, Pay::NullData | Pay::Foreign) || *value == 0 {
                continue;
            }
            let mut tree = 0;
            let credit = |model: &mut Model, acct: u32, change: bool| {
                model
                    .credits
                    .entry((hash, index))
                    .or_insert((acct, change, *value));
            };
            match pay {
                Pay::Child {
                    acct,
                    branch,
                    child,
                    tag,
                } => {
                    tree = i8::from(tag.is_some());
                    if self.owned_child(*acct, *branch, *child) {
                        credit(&mut self.model, *acct, *branch == 1);
                        self.mark_used(*acct, *branch, *child);
                        watch.push((hash, index, tree));
                    }
                }
                Pay::True => {
                    credit(&mut self.model, IMPORTED_ADDR_ACCOUNT, false);
                    watch.push((hash, index, tree));
                }
                Pay::Script(k) => {
                    if self.model.imported.contains(k) {
                        credit(&mut self.model, IMPORTED_ADDR_ACCOUNT, false);
                        watch.push((hash, index, tree));
                        // The redeem script's keys, looked up without
                        // marking them used: a multisig output when one is
                        // owned.
                        let keys = self.scripts[*k].2;
                        if !self.walk_keys(&keys, false).is_empty() {
                            self.model.multisig_outs.insert((hash, index));
                        }
                    }
                }
                Pay::Bare(keys) => {
                    for key in keys {
                        if let Key::Child(a, b, c) = *key
                            && self.owned_child(a, b, c)
                        {
                            credit(&mut self.model, a, b == 1);
                            self.mark_used(a, b, c);
                            watch.push((hash, index, tree));
                        }
                    }
                }
                Pay::Foreign | Pay::NullData => unreachable!(),
            }
        }
        if !watch.is_empty() {
            self.model.outpoint_loads.push(watch);
        }
        self.model.notified.push(hash);
    }

    /// Writes, models and adds one transaction.
    fn step(&mut self, rng: &mut SplitMix64) {
        for _ in 0..rng.below(3) {
            let pool: Vec<(Hash, u32)> = self
                .foreign
                .iter()
                .chain(self.spendable.iter())
                .copied()
                .collect();
            if pool.is_empty() {
                break;
            }
            let op = pool[rng.below(pool.len() as u64) as usize];
            self.f.w.lock_outpoint(&op.0, op.1);
            self.model.locked.insert(op);
            self.lockable.insert(op);
        }
        if !self.written.is_empty() && rng.below(8) == 0 {
            let again = self.written[rng.below(self.written.len() as u64) as usize].clone();
            self.expect(&again);
            self.f.add(&again.0).expect("add a repeated transaction");
            return;
        }
        let mut tx_in = Vec::new();
        let mut ins = Vec::new();
        for _ in 0..=rng.below(3) {
            match rng.below(4) {
                0 if !self.spendable.is_empty() => {
                    let (h, i) = self
                        .spendable
                        .swap_remove(rng.below(self.spendable.len() as u64) as usize);
                    tx_in.push(input(h, i, 0, push(&[OP_1])));
                    ins.push(None);
                }
                1 if !self.foreign.is_empty() => {
                    let (h, i) = self
                        .foreign
                        .swap_remove(rng.below(self.foreign.len() as u64) as usize);
                    tx_in.push(input(h, i, 0, Vec::new()));
                    ins.push(None);
                }
                2 => {
                    let k = rng.below(self.scripts.len() as u64) as usize;
                    let mut i = self.f.foreign_in();
                    i.signature_script = multisig_sig_script(&self.scripts[k].0);
                    tx_in.push(i);
                    ins.push(Some(k));
                }
                _ => {
                    tx_in.push(self.f.foreign_in());
                    ins.push(None);
                }
            }
            // A few foreign outpoints for later locks and spends.
            let h = self.f.foreign_outpoint();
            self.foreign.push((h, 0));
            self.lockable.insert((h, 0));
        }
        let mut pays = Vec::new();
        for _ in 0..=rng.below(5) {
            let p = self.random_pay(rng);
            let value = if rng.below(6) == 0 {
                0
            } else {
                1_000 + rng.below(1_000) as i64
            };
            pays.push((p, value));
        }
        let tx_out = pays.iter().map(|(p, v)| out(*v, self.script(p))).collect();
        let tx = msg(tx_in, tx_out);
        assert_eq!(dcroxide_stake::determine_tx_type(&tx), TxType::Regular);
        let w: Written = (tx, ins, pays);
        self.expect(&w);
        self.f.add(&w.0).expect("add");
        let hash = w.0.tx_hash();
        for (i, (p, v)) in w.2.iter().enumerate() {
            if matches!(p, Pay::True) && *v != 0 {
                let op = (hash, u32::try_from(i).unwrap());
                self.spendable.push(op);
                self.lockable.insert(op);
            }
        }
        self.written.push(w);
    }

    fn check(&self) {
        let f = &self.f;
        let m = &self.model;
        for (tx, _, pays) in &self.written {
            let hash = tx.tx_hash();
            let want: Vec<(u32, bool)> = m
                .credits
                .range((hash, 0)..=(hash, u32::MAX))
                .map(|((_, i), (_, change, _))| (*i, *change))
                .collect();
            assert_eq!(
                f.credits(hash).expect("recorded"),
                want,
                "credits of {hash}"
            );
            for (i, (p, _)) in pays.iter().enumerate() {
                if !matches!(p, Pay::Script(_)) {
                    continue;
                }
                let op = OutPoint {
                    hash,
                    index: u32::try_from(i).unwrap(),
                    tree: 0,
                };
                let got = f
                    .store
                    .view(|tx| {
                        let mut r = tx;
                        Ok::<_, AnyError>(f.w.tx_store().get_multisig_output(&mut r, &op).is_ok())
                    })
                    .unwrap();
                assert_eq!(
                    got,
                    m.multisig_outs.contains(&(op.hash, op.index)),
                    "multisig output {hash}:{i}"
                );
            }
        }
        let mut totals = BTreeMap::new();
        for (op, (acct, _, amount)) in &m.credits {
            if !m.spent.contains(op) {
                *totals.entry(*acct).or_insert(0) += amount;
            }
        }
        assert_eq!(f.totals(), totals, "account totals");
        for (&(acct, branch), &(last_used, recorded)) in &m.branches {
            let (ext, int) = f.last_used(acct);
            assert_eq!(
                if branch == 0 { ext } else { int },
                last_used,
                "last used of {acct}/{branch}"
            );
            assert!(
                f.owns(&f.addr(acct, branch, recorded)),
                "{acct}/{branch}/{recorded}"
            );
            assert!(
                !f.owns(&f.addr(acct, branch, recorded + 1)),
                "{acct}/{branch}/{}",
                recorded + 1
            );
        }
        for op in &self.lockable {
            assert_eq!(
                f.w.locked_outpoint(&op.0, op.1),
                m.locked.contains(op),
                "lock of {}:{}",
                op.0,
                op.1
            );
        }
        for (k, (rs, _, _)) in self.scripts.iter().enumerate() {
            assert_eq!(f.imported(rs), m.imported.contains(&k), "script {k}");
        }
        let mut got_outpoints = f.outpoint_loads();
        let mut want_outpoints = m.outpoint_loads.clone();
        got_outpoints.sort();
        want_outpoints.sort();
        assert_eq!(got_outpoints, want_outpoints, "outpoint loads");
        let candidates: BTreeSet<&String> = self.scripts.iter().map(|s| &s.1).collect();
        let mut got_scripts: Vec<String> = f
            .backend
            .filter_loads()
            .into_iter()
            .filter(|l| {
                l.outpoints.is_empty() && l.addrs.len() == 1 && candidates.contains(&l.addrs[0])
            })
            .map(|l| l.addrs[0].clone())
            .collect();
        let mut want_scripts = m.script_loads.clone();
        got_scripts.sort();
        want_scripts.sort();
        assert_eq!(got_scripts, want_scripts, "script loads");
        assert_eq!(f.notified(), m.notified, "notifications");
    }
}

#[test]
fn generated_transactions_follow_gos_rules() {
    let count: u64 = std::env::var("PURSE_WALLET_UNMINED_SCRIPTS")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(8);
    let mut rng = SplitMix64::from_env("purse-wallet-unmined-model");
    // What the sequences reached, so that a change to the generator that
    // stops reaching a rule fails here rather than passing vacuously.
    let (mut credits, mut spent, mut imported, mut multisig_outs, mut repeats, mut multi_watch) =
        (0, 0, 0, 0, 0, 0);
    for _ in 0..count {
        let mut g = Gen::new(&mut rng);
        for _ in 0..24 {
            g.step(&mut rng);
            g.check();
        }
        credits += g.model.credits.len();
        spent += g.model.spent.len();
        imported += g.model.imported.len();
        multisig_outs += g.model.multisig_outs.len();
        repeats += g.model.notified.len() - g.written.len();
        multi_watch += g
            .model
            .outpoint_loads
            .iter()
            .filter(|l| l.windows(2).any(|w| w[0] == w[1]))
            .count();
    }
    eprintln!(
        "credits {credits}, spent {spent}, scripts imported {imported}, multisig outputs \
         {multisig_outs}, repeated transactions {repeats}, loads listing an outpoint twice \
         {multi_watch}"
    );
    if count >= 8 {
        assert!(credits > 0 && spent > 0 && imported > 0 && multisig_outs > 0);
        assert!(repeats > 0 && multi_watch > 0);
    }
}
