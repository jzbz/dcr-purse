// Copyright (c) 2026 The dcr-purse developers
// Use of this source code is governed by an ISC license that can be found in
// the LICENSE file.

//! The selection wrappers against Go's rules (`wallet/createtx.go:
//! 1670-1987`, `wallet/utxos.go:20-52`; spec 10 §4.13 and §4.14).
//!
//! The property tests build UTXO sets in a simnet wallet's store: blocks,
//! mined and unmined transactions paying two accounts' addresses, an
//! imported script's P2SH address and foreign addresses, with P2PKH,
//! coinbase, vote, revocation, ticket change, ticket submission, treasury
//! add and generation, plain and stake-tagged P2SH, P2PK, bare multisig and
//! null-data outputs at heights around maturity; some outputs spent by
//! mined transactions and some by unmined ones; and each output credited to
//! an account drawn at random, which need not be the one its address
//! belongs to. Each answer is then held to a model computed from what the
//! test wrote (heights, scripts, owners, spends), with the outputs' trees
//! taken from the store's listing:
//!
//! - `find_eligible_outputs` and `reserve_outputs` against Go's
//!   eligibility rules, in the store's order;
//! - `find_eligible_outputs_amount` and `reserve_outputs_for_amount`
//!   against a transliteration of Go's loop (the tries of `RandomUTXO`
//!   with its seek, direction and walk, the shuffle, the target, the
//!   minimum amount and the count) drawing from a twin of the stream
//!   through dcroxide's own `Prng::read`, `Prng::int_n` and
//!   `Prng::shuffle`: the same outputs in the same order, and both streams
//!   left at the same place, so the same bytes were drawn;
//! - `select_inputs` against the store's input source made directly on a
//!   twin stream, outputs in the lock set selected like any other
//!   (QK-0205), and its account check.
//!
//! The transliteration test runs `find_eligible_outputs_amount` over
//! scripted byte streams on four outputs whose hashes are ground into a
//! known order, so every seek, direction, pick and swap is written by hand
//! with its expected answer and byte count. Targeted tests pin QK-0799
//! (a negative amount is met by one output) and QK-0798 (an outpoint the
//! store lists twice is taken twice), the latter in QK-0781's store state
//! (a transaction mined in two blocks and credited at the lower one, the
//! higher one rolled back, then the output credited without a block),
//! where `unspent_outputs` lists the outpoint twice, both times unmined.
//!
//! None of this runs Go. The differential of `select_inputs` and
//! `reserve_outputs_for_amount`, with `drawn` compared, runs in
//! `purse-udb`'s `tests/oracle.rs` and `tests/frozen.rs` (ADR-0002,
//! addendum "The wallet's input selection").

#![allow(
    clippy::arithmetic_side_effects,
    reason = "test code: small heights, counts and amounts"
)]

mod support;

use std::collections::{HashMap, HashSet};

use dcroxide_chaincfg::Params;
use dcroxide_chainhash::Hash;
use dcroxide_crypto::rand::Prng;
use dcroxide_gcs::{FilterV2, blockcf2};
use dcroxide_txscript::stdaddr::{self, Address};
use dcroxide_wire::{BlockHeader, MsgTx, OutPoint, TxIn, TxOut};
use purse_dcrutil::Amount;
use purse_errors::{AnyError, DAEMON_SEPARATOR, Kind};
use purse_snacl::{RandomSource, RandomSourceError};
use purse_store::{Hash32, HeaderBytes};
use purse_testutil::SplitMix64;
use purse_udb::addrmgr::IMPORTED_ADDR_ACCOUNT;
use purse_udb::txstore::{BlockMeta, TxRecord};
use purse_wallet::{Input, Wallet, prng_source};
use support::{PRIV_PASS, basic_config, test_wallet};

const OP_SSTX: u8 = 0xba;
const OP_SSGEN: u8 = 0xbb;
const OP_SSRTX: u8 = 0xbc;
const OP_SSTXCHANGE: u8 = 0xbd;
const OP_TADD: u8 = 0xc1;
const OP_TGEN: u8 = 0xc3;

/// What an output's script is, as the test wrote it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Shape {
    /// P2PKH to a wallet address.
    P2pkh,
    /// `OP_SSGEN` P2PKH.
    Vote,
    /// `OP_SSRTX` P2PKH.
    Revocation,
    /// `OP_SSTXCHANGE` P2PKH.
    TicketChange,
    /// `OP_SSTX` P2PKH (a ticket submission: never spent by selection).
    Submission,
    /// `OP_TGEN` P2PKH.
    TreasuryGen,
    /// `OP_TADD` alone: no address.
    TreasuryAdd,
    /// P2SH to the imported script.
    P2sh,
    /// `OP_SSGEN` P2SH to the imported script.
    VoteP2sh,
    /// P2PK of a wallet key.
    P2pk,
    /// A one-of-one bare multisig of a wallet key.
    Multisig,
    /// `OP_RETURN` data.
    NullData,
    /// P2PKH to an address the wallet does not know.
    Foreign,
}

const SHAPES: &[Shape] = &[
    Shape::P2pkh,
    Shape::P2pkh,
    Shape::P2pkh,
    Shape::Vote,
    Shape::Revocation,
    Shape::TicketChange,
    Shape::Submission,
    Shape::TreasuryGen,
    Shape::TreasuryAdd,
    Shape::P2sh,
    Shape::VoteP2sh,
    Shape::P2pk,
    Shape::Multisig,
    Shape::NullData,
    Shape::Foreign,
];

/// One output the test wrote, with what Go's rules read from it.
#[derive(Clone, Debug)]
struct Out {
    hash: Hash,
    index: u32,
    amount: i64,
    script: Vec<u8>,
    shape: Shape,
    /// The block height, -1 when unmined.
    height: i32,
    coinbase: bool,
    /// The account of the script's single address in the address manager;
    /// `None` for a foreign address or a script without exactly one.
    owner: Option<u32>,
    /// Spent by a mined transaction: gone from `unspent`.
    gone: bool,
    /// Spent by an unmined transaction.
    unmined_spent: bool,
}

impl Out {
    fn key(&self) -> (Hash, u32) {
        (self.hash, self.index)
    }
    fn mined(&self) -> bool {
        self.height >= 0
    }
}

/// A wallet with a UTXO set and the model of it.
struct World {
    w: Wallet,
    params: Params,
    tip: i32,
    blocks: Vec<(Hash32, BlockMeta)>,
    outs: Vec<Out>,
    second: u32,
    /// Wallet addresses with their public keys, by account.
    owned: Vec<(u32, Address, Vec<u8>)>,
    p2sh: Address,
    nonce: u32,
}

fn p2pkh_script(addr: &Address) -> Vec<u8> {
    addr.payment_script().1
}

fn tagged(tag: u8, script: Vec<u8>) -> Vec<u8> {
    let mut s = vec![tag];
    s.extend(script);
    s
}

impl World {
    /// A simnet wallet from a seed drawn from `rng`, unlocked, with a
    /// second account, four external addresses in each of the two, an
    /// imported script, and a main chain of `tip` blocks.
    fn new(rng: &mut SplitMix64, tip: i32) -> World {
        let params = dcroxide_chaincfg::simnet_params();
        let seed = rng.bytes(32);
        let w = test_wallet(params.clone(), basic_config(), Some(&seed));
        w.unlock(PRIV_PASS, None).expect("unlock");
        let (second, owned, p2sh) = w
            .store()
            .update(|tx| -> Result<_, AnyError> {
                let second = w.manager().new_account(tx, b"second")?;
                let mut owned = Vec::new();
                for acct in [0, second] {
                    w.manager().sync_account_to_addr_index(tx, acct, 3, 0)?;
                    w.manager().for_each_account_address(tx, acct, |m| {
                        let pk = m.pub_key().expect("an HD address has a key").to_vec();
                        owned.push((acct, m.address().clone(), pk));
                        Ok(())
                    })?;
                }
                let p2sh = w.manager().import_script(tx, &[0x51])?.address().clone();
                Ok((second, owned, p2sh))
            })
            .expect("accounts");
        assert_eq!(owned.len(), 8, "four addresses in each account");
        let mut world = World {
            w,
            params,
            tip: 0,
            blocks: Vec::new(),
            outs: Vec::new(),
            second,
            owned,
            p2sh,
            nonce: 0,
        };
        world.extend_to(tip);
        world
    }

    fn extend_to(&mut self, tip: i32) {
        let empty = FilterV2::from_bytes(blockcf2::B, blockcf2::M, &[]).expect("empty filter");
        let mut prev = self
            .blocks
            .last()
            .map_or(self.params.genesis_hash, |(h, _)| Hash(h.0));
        let w = &self.w;
        let mut added = Vec::new();
        w.store()
            .update(|tx| -> Result<(), AnyError> {
                for height in self.tip + 1..=tip {
                    let h = BlockHeader {
                        version: 0,
                        prev_block: prev,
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
                        height: u32::try_from(height).expect("positive"),
                        size: 0,
                        timestamp: 1_700_000_000 + u32::try_from(height).expect("positive"),
                        nonce: 0,
                        extra_data: [0; 32],
                        stake_version: 0,
                    };
                    let hash = h.block_hash();
                    let bytes = HeaderBytes(h.serialize());
                    let hash32 = Hash32(hash.0);
                    w.tx_store()
                        .extend_main_chain(tx, &bytes, &hash32, Some(empty.bytes()))?;
                    added.push((hash32, BlockMeta::from_header(&hash32, &bytes)));
                    prev = hash;
                }
                Ok(())
            })
            .expect("extend the main chain");
        self.blocks.extend(added);
        self.tip = tip;
    }

    fn foreign(&mut self) -> Vec<u8> {
        self.nonce += 1;
        let mut h = [0xf0u8; 20];
        h[..4].copy_from_slice(&self.nonce.to_le_bytes());
        let a = stdaddr::new_address_pub_key_hash_ecdsa_secp256k1_v0(&h, &self.params)
            .expect("address");
        p2pkh_script(&a)
    }

    /// An input spending a foreign outpoint no other transaction spends.
    fn foreign_input(&mut self) -> TxIn {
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

    /// A script of `shape` and the account its address belongs to.
    fn script(&mut self, rng: &mut SplitMix64, shape: Shape) -> (Vec<u8>, Option<u32>) {
        let i = rng.below(self.owned.len() as u64) as usize;
        let (acct, addr, pk) = self.owned[i].clone();
        match shape {
            Shape::P2pkh => (p2pkh_script(&addr), Some(acct)),
            Shape::Vote => (tagged(OP_SSGEN, p2pkh_script(&addr)), Some(acct)),
            Shape::Revocation => (tagged(OP_SSRTX, p2pkh_script(&addr)), Some(acct)),
            Shape::TicketChange => (tagged(OP_SSTXCHANGE, p2pkh_script(&addr)), Some(acct)),
            Shape::Submission => (tagged(OP_SSTX, p2pkh_script(&addr)), Some(acct)),
            Shape::TreasuryGen => (tagged(OP_TGEN, p2pkh_script(&addr)), Some(acct)),
            Shape::TreasuryAdd => (vec![OP_TADD], None),
            Shape::P2sh => (p2pkh_script(&self.p2sh), Some(IMPORTED_ADDR_ACCOUNT)),
            Shape::VoteP2sh => (
                tagged(OP_SSGEN, p2pkh_script(&self.p2sh)),
                Some(IMPORTED_ADDR_ACCOUNT),
            ),
            Shape::P2pk => {
                let mut s = vec![0x21];
                s.extend_from_slice(&pk);
                s.push(0xac);
                (s, Some(acct))
            }
            Shape::Multisig => {
                let mut s = vec![0x51, 0x21];
                s.extend_from_slice(&pk);
                s.extend_from_slice(&[0x51, 0xae]);
                (s, Some(acct))
            }
            Shape::NullData => (vec![0x6a, 0x04, 1, 2, 3, 4], None),
            Shape::Foreign => (self.foreign(), None),
        }
    }

    /// Records a transaction with these outputs, after a foreign P2PKH
    /// output 0, mined at `height` (unmined at -1), crediting each output
    /// to an account drawn from `rng`, and adds the outputs to the model.
    fn pay(&mut self, rng: &mut SplitMix64, height: i32, coinbase: bool, shapes: &[(Shape, i64)]) {
        let mut tx_out = vec![TxOut {
            value: 1_000,
            version: 0,
            pk_script: self.foreign(),
        }];
        let mut model = Vec::new();
        for &(shape, amount) in shapes {
            let (script, owner) = self.script(rng, shape);
            tx_out.push(TxOut {
                value: amount,
                version: 0,
                pk_script: script.clone(),
            });
            model.push((shape, amount, script, owner));
        }
        let tx_in = if coinbase {
            self.nonce += 1;
            vec![TxIn {
                previous_out_point: OutPoint {
                    hash: Hash::ZERO,
                    index: u32::MAX,
                    tree: 0,
                },
                sequence: u32::MAX,
                value_in: 0,
                block_height: 0,
                block_index: 0,
                // Unique coinbases.
                signature_script: [&self.nonce.to_le_bytes()[..], &[0, 0]].concat(),
            }]
        } else {
            vec![self.foreign_input()]
        };
        let msg = MsgTx {
            tx_in,
            tx_out,
            ..MsgTx::default()
        };
        let hash = msg.tx_hash();
        let rec = TxRecord::from_msg_tx(msg, 1_700_000_000).expect("record");
        let n = u32::try_from(shapes.len()).expect("few");
        let accounts: Vec<u32> = (0..=n)
            .map(|_| match rng.below(3) {
                0 => self.second,
                _ => 0,
            })
            .collect();
        // Output 0 is credited now and then, to an account it does not
        // belong to (its address is foreign).
        let credit0 = rng.below(3) == 0;
        let block = (height >= 0).then(|| self.blocks[(height - 1) as usize]);
        let w = &self.w;
        w.store()
            .update(|tx| -> Result<(), AnyError> {
                match &block {
                    Some((bh, _)) => w.tx_store().insert_mined_tx(tx, &rec, bh)?,
                    None => w.tx_store().insert_mem_pool_tx(tx, &rec)?,
                }
                let meta = block.as_ref().map(|(_, m)| m);
                if credit0 {
                    w.tx_store()
                        .add_credit(tx, &rec, meta, 0, false, accounts[0])?;
                }
                for i in 1..=n {
                    w.tx_store()
                        .add_credit(tx, &rec, meta, i, false, accounts[i as usize])?;
                }
                Ok(())
            })
            .expect("record a payment");
        if credit0 {
            let script = rec.msg_tx().tx_out[0].pk_script.clone();
            self.outs.push(Out {
                hash,
                index: 0,
                amount: 1_000,
                script,
                shape: Shape::Foreign,
                height,
                coinbase,
                owner: None,
                gone: false,
                unmined_spent: false,
            });
        }
        for (i, (shape, amount, script, owner)) in model.into_iter().enumerate() {
            self.outs.push(Out {
                hash,
                index: u32::try_from(i + 1).expect("few"),
                amount,
                script,
                shape,
                height,
                coinbase,
                owner,
                gone: false,
                unmined_spent: false,
            });
        }
    }

    /// Spends the model's output `i`: in the block at `height`, or by an
    /// unmined transaction at -1.
    fn spend(&mut self, i: usize, height: i32) {
        let o = self.outs[i].clone();
        let tree = self.listed_trees().get(&o.key()).copied().unwrap_or(0);
        let msg = MsgTx {
            tx_in: vec![TxIn {
                previous_out_point: OutPoint {
                    hash: o.hash,
                    index: o.index,
                    tree,
                },
                sequence: u32::MAX,
                value_in: o.amount,
                block_height: 0,
                block_index: 0,
                signature_script: Vec::new(),
            }],
            tx_out: vec![TxOut {
                value: 1,
                version: 0,
                pk_script: self.foreign(),
            }],
            ..MsgTx::default()
        };
        let rec = TxRecord::from_msg_tx(msg, 1_700_000_100).expect("record");
        let block = (height >= 0).then(|| self.blocks[(height - 1) as usize].0);
        let w = &self.w;
        w.store()
            .update(|tx| -> Result<(), AnyError> {
                match &block {
                    Some(bh) => w.tx_store().insert_mined_tx(tx, &rec, bh),
                    None => w.tx_store().insert_mem_pool_tx(tx, &rec),
                }
            })
            .expect("record a spend");
        if height >= 0 {
            self.outs[i].gone = true;
        } else {
            self.outs[i].unmined_spent = true;
        }
    }

    /// The trees of the outputs the store lists, by outpoint.
    fn listed_trees(&self) -> HashMap<(Hash, u32), i8> {
        let w = &self.w;
        w.store()
            .view(|tx| -> Result<_, AnyError> {
                let mut r = tx;
                Ok(w.tx_store()
                    .unspent_outputs(&mut r)?
                    .into_iter()
                    .map(|c| ((c.outpoint.hash, c.outpoint.index), c.outpoint.tree))
                    .collect())
            })
            .expect("unspent outputs")
    }

    /// Go's `UnspentOutputs` from the model: the mined outputs still in
    /// `unspent` that no unmined transaction spends, in key order, then
    /// the unmined credits no unmined transaction spends, in key order.
    fn listing(&self) -> Vec<&Out> {
        let mut mined: Vec<&Out> = self
            .outs
            .iter()
            .filter(|o| o.mined() && !o.gone && !o.unmined_spent)
            .collect();
        mined.sort_by_key(|a| (a.hash.0, a.index));
        let mut unmined: Vec<&Out> = self
            .outs
            .iter()
            .filter(|o| !o.mined() && !o.unmined_spent)
            .collect();
        unmined.sort_by_key(|a| (a.hash.0, a.index));
        mined.extend(unmined);
        mined
    }

    /// The rows of `unspent`, in key order: mined outputs no mined
    /// transaction spends.
    fn unspent_table(&self) -> Vec<&Out> {
        let mut v: Vec<&Out> = self.outs.iter().filter(|o| o.mined() && !o.gone).collect();
        v.sort_by_key(|a| (a.hash.0, a.index));
        v
    }

    fn set_locks(&self, locked: &HashSet<(Hash, u32)>) {
        self.w.reset_locked_outpoints();
        for (h, i) in locked {
            self.w.lock_outpoint(h, *i);
        }
    }

    fn lock_set(&self) -> HashSet<(Hash, u32)> {
        self.outs
            .iter()
            .map(Out::key)
            .filter(|(h, i)| self.w.locked_outpoint(h, *i))
            .collect()
    }
}

/// The query of Go's two eligibility tests.
#[derive(Clone, Copy, Debug)]
struct Query {
    account: u32,
    min_conf: i32,
    cur: i32,
    min_amount: i64,
}

/// Go's `confirms`, in 64 bits (the model's heights are small).
fn confirms(h: i32, cur: i32) -> i64 {
    if h == -1 || h > cur {
        0
    } else {
        i64::from(cur) - i64::from(h) + 1
    }
}

/// Go's eligibility rules, as `findEligibleOutputs` and
/// `findEligibleOutputsAmount`'s `skip` state them (spec 10 §4.13.4).
fn go_eligible(p: &Params, o: &Out, q: Query, locked: &HashSet<(Hash, u32)>) -> bool {
    if locked.contains(&o.key()) {
        return false;
    }
    if confirms(o.height, q.cur) < i64::from(q.min_conf) {
        return false;
    }
    if q.min_amount != 0 && o.amount < q.min_amount {
        return false;
    }
    let age = i64::from(q.cur) - i64::from(o.height) + 1;
    let cb = o.height >= 0 && age > i64::from(p.coinbase_maturity);
    let mature = match o.shape {
        Shape::P2pkh => !o.coinbase || cb,
        Shape::Vote | Shape::Revocation | Shape::TreasuryGen | Shape::VoteP2sh => cb,
        Shape::TicketChange => o.height >= 0 && age > i64::from(p.sstx_change_maturity),
        _ => false,
    };
    mature && o.owner == Some(q.account)
}

/// The model's `RandomUTXO` over the rows of `unspent`: 33 bytes (a seek
/// key and a direction), the walk one way and then the other, and one
/// `IntN` over the keys collected, drawn from `p` through dcroxide's own
/// `Prng` methods.
fn model_random_utxo<'a>(
    table: &[&'a Out],
    min_conf: i32,
    cur: i32,
    p: &mut Prng,
) -> Option<&'a Out> {
    let mut b = [0u8; 33];
    p.read(&mut b);
    let mut seek = [0u8; 32];
    seek.copy_from_slice(&b[..32]);
    let back_first = b[32] & 1 == 1;
    let skip = |o: &Out| o.unmined_spent || confirms(o.height, cur) < i64::from(min_conf);
    let start = table.partition_point(|o| (o.hash.0, o.index) < (seek, 0));
    let pass = |back: bool| -> Vec<&'a Out> {
        let walk: Vec<&'a Out> = if back {
            table[..start].iter().rev().copied().collect()
        } else {
            table[start..].to_vec()
        };
        let mut keys: Vec<&'a Out> = Vec::new();
        for o in walk {
            if keys.first().is_some_and(|f| f.hash != o.hash) {
                break;
            }
            if !skip(o) {
                keys.push(o);
            }
        }
        keys
    };
    let mut keys = pass(back_first);
    if keys.is_empty() {
        keys = pass(!back_first);
    }
    if keys.is_empty() {
        return None;
    }
    Some(keys[p.int_n(keys.len())])
}

/// Which phase answered, for the coverage counts.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
enum Phase {
    Random,
    Scan,
    Short,
}

/// The model's `findEligibleOutputsAmount`, drawing from `p`.
fn model_amount(
    world: &World,
    q: Query,
    amount: i64,
    max_results: i64,
    locked: &HashSet<(Hash, u32)>,
    p: &mut Prng,
) -> (Result<Vec<(Hash, u32)>, Kind>, Phase) {
    let table = world.unspent_table();
    let mut picked: Vec<(Hash, u32)> = Vec::new();
    let mut total = 0i64;
    let mut seen = HashSet::new();
    let full = |n: usize| max_results != 0 && n as i64 == max_results;
    let max_tries = if (amount != 0 || max_results != 0) && q.min_conf > 0 {
        table.len() / 2
    } else {
        0
    };
    for _ in 0..max_tries {
        let Some(o) = model_random_utxo(&table, q.min_conf, q.cur, p) else {
            break;
        };
        if seen.contains(&o.key()) || !go_eligible(&world.params, o, q, locked) {
            continue;
        }
        seen.insert(o.key());
        picked.push(o.key());
        total += o.amount;
        if (amount != 0 && total >= amount) || full(picked.len()) {
            return (Ok(picked), Phase::Random);
        }
    }
    picked.clear();
    total = 0;
    let mut listed = world.listing();
    p.shuffle(&mut listed);
    for o in listed {
        if !go_eligible(&world.params, o, q, locked) {
            continue;
        }
        picked.push(o.key());
        total += o.amount;
        if (amount != 0 && total >= amount) || full(picked.len()) {
            return (Ok(picked), Phase::Scan);
        }
    }
    if amount != 0 && total < amount {
        return (Err(Kind::InsufficientBalance), Phase::Short);
    }
    (Ok(picked), Phase::Scan)
}

fn keys(inputs: &[Input]) -> Vec<(Hash, u32)> {
    inputs
        .iter()
        .map(|i| (i.outpoint.hash, i.outpoint.index))
        .collect()
}

/// Each input carries the output's amount, script and tree, with script
/// version 0.
fn check_inputs(world: &World, inputs: &[Input]) {
    let trees = world.listed_trees();
    for i in inputs {
        let o = world
            .outs
            .iter()
            .find(|o| o.key() == (i.outpoint.hash, i.outpoint.index))
            .expect("a model output");
        assert_eq!(i.prev_out.value, o.amount);
        assert_eq!(i.prev_out.pk_script, o.script);
        assert_eq!(i.prev_out.version, 0);
        assert_eq!(
            Some(&i.outpoint.tree),
            trees.get(&o.key()),
            "tree of {:?}",
            o.key()
        );
    }
}

/// A random UTXO set: blocks to a tip between 18 and 40, then between 6
/// and 15 payments (a fifth unmined, a sixth of the mined ones coinbases,
/// heights weighted towards the tip, so maturity boundaries fall inside),
/// then spends of some outputs, mined or unmined, then two payments at
/// height 1 that are always there.
fn random_world(rng: &mut SplitMix64) -> World {
    let tip = 18 + rng.below(23) as i32;
    let mut world = World::new(rng, tip);
    let payments = 6 + rng.below(10);
    for _ in 0..payments {
        let height = if rng.below(5) == 0 {
            -1
        } else {
            (tip - rng.below(22) as i32).max(1)
        };
        let coinbase = height >= 0 && rng.below(6) == 0;
        let n = 1 + rng.below(5) as usize;
        let shapes: Vec<(Shape, i64)> = (0..n)
            .map(|_| {
                let shape = SHAPES[rng.below(SHAPES.len() as u64) as usize];
                // Zero-value outputs now and then: Go keeps them.
                let amount = if rng.below(12) == 0 {
                    0
                } else {
                    1 + rng.below(100_000) as i64
                };
                (shape, amount)
            })
            .collect();
        world.pay(rng, height, coinbase, &shapes);
    }
    let candidates = world.outs.len();
    for i in 0..candidates {
        if rng.below(8) != 0 {
            continue;
        }
        let o = &world.outs[i];
        let height = if o.mined() && rng.below(2) == 0 {
            o.height + rng.below((tip - o.height + 1) as u64) as i32
        } else {
            -1
        };
        world.spend(i, height);
    }
    // Outputs every set has, mature at the tip and left unspent, so that
    // each class Go spends is met in every run: a coinbase's P2PKH, and a
    // vote, ticket change, P2SH vote and P2PKH, all at height 1.
    world.pay(rng, 1, true, &[(Shape::P2pkh, 5_000)]);
    world.pay(
        rng,
        1,
        false,
        &[
            (Shape::Vote, 6_000),
            (Shape::TicketChange, 7_000),
            (Shape::VoteP2sh, 8_000),
            (Shape::P2pkh, 9_000),
        ],
    );
    world
}

fn random_locks(rng: &mut SplitMix64, world: &World) -> HashSet<(Hash, u32)> {
    let mut locked: HashSet<(Hash, u32)> = world
        .outs
        .iter()
        .filter(|_| rng.below(5) == 0)
        .map(Out::key)
        .collect();
    // An outpoint the store does not hold, as Go allows.
    locked.insert((Hash([0x99; 32]), 0));
    locked
}

fn random_query(rng: &mut SplitMix64, world: &World) -> Query {
    let account = match rng.below(6) {
        0 => world.second,
        1 => IMPORTED_ADDR_ACCOUNT,
        2 => world.second + 1,
        _ => 0,
    };
    let min_conf = match rng.below(6) {
        0 => 0,
        1 => -1,
        2 => 2 + rng.below(20) as i32,
        _ => 1,
    };
    let cur = match rng.below(4) {
        0 => world.tip - rng.below(6) as i32,
        1 => world.tip + rng.below(4) as i32,
        _ => world.tip,
    };
    // A minimum now and then, half the time exactly some output's amount
    // (Go skips only an amount below it).
    let min_amount = match rng.below(8) {
        0 => rng.below(60_000) as i64,
        1 if !world.outs.is_empty() => {
            world.outs[rng.below(world.outs.len() as u64) as usize].amount
        }
        _ => 0,
    };
    Query {
        account,
        min_conf,
        cur,
        min_amount,
    }
}

fn eligible_total(world: &World, q: Query, locked: &HashSet<(Hash, u32)>) -> i64 {
    world
        .listing()
        .iter()
        .filter(|o| go_eligible(&world.params, o, q, locked))
        .map(|o| o.amount)
        .sum()
}

fn random_amount(
    rng: &mut SplitMix64,
    world: &World,
    q: Query,
    locked: &HashSet<(Hash, u32)>,
) -> i64 {
    let total = eligible_total(world, q, locked);
    match rng.below(6) {
        0 => 0,
        1 => total + 1 + rng.below(1_000) as i64,
        2 => total,
        3 => 1 + rng.below(5_000) as i64,
        _ => 1 + rng.below((total.max(1) as u64) + 1) as i64,
    }
}

/// `find_eligible_outputs` and `reserve_outputs` hold to Go's rules in
/// the store's order, and `reserve_outputs` adds exactly its answer to the
/// lock set.
#[test]
fn eligibility_follows_go_s_rules() {
    let mut rng = SplitMix64::from_env("purse-wallet eligibility");
    let mut kept = 0usize;
    let mut shapes_kept: HashSet<String> = HashSet::new();
    for _ in 0..6 {
        let world = random_world(&mut rng);
        // Random queries, then one per account with nothing locked at the
        // tip.
        let fixed = [0, world.second, IMPORTED_ADDR_ACCOUNT].map(|account| Query {
            account,
            min_conf: 1,
            cur: world.tip,
            min_amount: 0,
        });
        for n in 0..40 + fixed.len() {
            let (locked, q) = match fixed.get(n.wrapping_sub(40)) {
                Some(q) if n >= 40 => (HashSet::new(), *q),
                _ => (
                    random_locks(&mut rng, &world),
                    Query {
                        min_amount: 0,
                        ..random_query(&mut rng, &world)
                    },
                ),
            };
            world.set_locks(&locked);
            let w = &world.w;
            let held = w.hold_outpoints();
            let got = w
                .store()
                .view(|tx| -> Result<_, AnyError> {
                    let mut r = tx;
                    w.find_eligible_outputs(&mut r, &held, q.account, q.min_conf, q.cur)
                })
                .expect("find_eligible_outputs");
            drop(held);
            let want: Vec<(Hash, u32)> = world
                .listing()
                .into_iter()
                .filter(|o| go_eligible(&world.params, o, q, &locked))
                .map(Out::key)
                .collect();
            assert_eq!(keys(&got), want, "{q:?}");
            check_inputs(&world, &got);
            kept += got.len();
            for o in world.outs.iter().filter(|o| want.contains(&o.key())) {
                shapes_kept.insert(format!("{:?}", o.shape));
                if o.coinbase && o.shape == Shape::P2pkh {
                    shapes_kept.insert("P2pkh from a coinbase".to_owned());
                }
            }
            // The set is untouched by the query.
            assert_eq!(
                world.lock_set(),
                locked
                    .iter()
                    .filter(|k| k.0 != Hash([0x99; 32]))
                    .copied()
                    .collect()
            );

            // reserve_outputs: the same at the tip, every answer locked.
            let q_tip = Query {
                cur: world.tip,
                ..q
            };
            let reserved = w
                .reserve_outputs(q.account, q.min_conf)
                .expect("reserve_outputs");
            let want: Vec<(Hash, u32)> = world
                .listing()
                .into_iter()
                .filter(|o| go_eligible(&world.params, o, q_tip, &locked))
                .map(Out::key)
                .collect();
            assert_eq!(keys(&reserved), want, "reserve_outputs {q_tip:?}");
            let mut after = locked.clone();
            after.extend(want.iter().copied());
            for o in &world.outs {
                assert_eq!(
                    w.locked_outpoint(&o.hash, o.index),
                    after.contains(&o.key())
                );
            }
            let unknown = (Hash([0x99; 32]), 0);
            assert_eq!(
                w.locked_outpoint(&unknown.0, unknown.1),
                locked.contains(&unknown)
            );
        }
    }
    assert!(kept > 0, "some outputs were eligible");
    for s in [
        "P2pkh",
        "P2pkh from a coinbase",
        "Vote",
        "TicketChange",
        "VoteP2sh",
    ] {
        assert!(shapes_kept.contains(s), "no eligible {s}: {shapes_kept:?}");
    }
}

/// `find_eligible_outputs_amount` against the transliteration of Go's
/// loop on a twin stream: the same outputs in the same order, the same
/// error, and the same bytes drawn.
#[test]
fn amount_selection_is_go_s_loop_draw_for_draw() {
    let mut rng = SplitMix64::from_env("purse-wallet amount selection");
    let mut phases: HashMap<Phase, usize> = HashMap::new();
    for _ in 0..6 {
        let world = random_world(&mut rng);
        for _ in 0..60 {
            let locked = random_locks(&mut rng, &world);
            world.set_locks(&locked);
            let q = random_query(&mut rng, &world);
            let amount = random_amount(&mut rng, &world, q, &locked);
            let max_results = match rng.below(5) {
                0 => 1 + rng.below(4) as i64,
                _ => 0,
            };
            let key: [u8; 32] = rng.bytes(32).try_into().expect("32 bytes");
            let mut ours = Prng::from_seed(key);
            let mut twin = Prng::from_seed(key);
            let w = &world.w;
            let held = w.hold_outpoints();
            let got = w.store().view(|tx| -> Result<_, AnyError> {
                let mut r = tx;
                Ok(w.find_eligible_outputs_amount(
                    &mut r,
                    &held,
                    q.account,
                    q.min_conf,
                    Amount(amount),
                    q.cur,
                    Amount(q.min_amount),
                    max_results,
                    &mut prng_source(&mut ours),
                ))
            });
            drop(held);
            let got = got.expect("the store");
            let (want, phase) = model_amount(&world, q, amount, max_results, &locked, &mut twin);
            *phases.entry(phase).or_default() += 1;
            match (&got, &want) {
                (Ok(g), Ok(w)) => {
                    assert_eq!(&keys(g), w, "{q:?} amount {amount} max {max_results}");
                    check_inputs(&world, g);
                }
                (Err(e), Err(k)) => {
                    assert!(e.is_kind(*k), "{q:?}: {e:?}");
                    // The bare kind, as Go returns it.
                    assert_eq!(e.render(DAEMON_SEPARATOR), "insufficient balance");
                }
                _ => panic!("{q:?} amount {amount}: got {got:?}, want {want:?}"),
            }
            assert_eq!(
                ours.uint64(),
                twin.uint64(),
                "{q:?}: the bytes drawn differ"
            );
        }
    }
    for p in [Phase::Random, Phase::Scan, Phase::Short] {
        assert!(
            phases.get(&p).copied().unwrap_or(0) > 0,
            "{p:?} never answered: {phases:?}"
        );
    }
}

/// `reserve_outputs_for_amount` is the amount selection at the tip with no
/// minimum and no count, and locks exactly its answer; on an error it
/// locks nothing.
#[test]
fn reserve_outputs_for_amount_locks_its_answer() {
    let mut rng = SplitMix64::from_env("purse-wallet reserve for amount");
    let mut short = 0;
    for _ in 0..4 {
        let world = random_world(&mut rng);
        for _ in 0..40 {
            let locked = random_locks(&mut rng, &world);
            world.set_locks(&locked);
            let q = Query {
                cur: world.tip,
                min_amount: 0,
                ..random_query(&mut rng, &world)
            };
            let amount = random_amount(&mut rng, &world, q, &locked);
            let key: [u8; 32] = rng.bytes(32).try_into().expect("32 bytes");
            let mut ours = Prng::from_seed(key);
            let mut twin = Prng::from_seed(key);
            let got = world.w.reserve_outputs_for_amount(
                q.account,
                Amount(amount),
                q.min_conf,
                &mut prng_source(&mut ours),
            );
            let (want, _) = model_amount(&world, q, amount, 0, &locked, &mut twin);
            let mut after = locked.clone();
            match (&got, &want) {
                (Ok(g), Ok(w)) => {
                    assert_eq!(&keys(g), w);
                    after.extend(w.iter().copied());
                }
                (Err(e), Err(k)) => {
                    assert!(e.is_kind(*k));
                    short += 1;
                }
                _ => panic!("got {got:?}, want {want:?}"),
            }
            assert_eq!(ours.uint64(), twin.uint64());
            for o in &world.outs {
                assert_eq!(
                    world.w.locked_outpoint(&o.hash, o.index),
                    after.contains(&o.key())
                );
            }
        }
    }
    assert!(short > 0, "no insufficient balance");
}

/// `select_inputs` is the store's input source made with no ignore
/// function, on the same stream: the same inputs, the same bytes drawn,
/// outputs in the lock set selected like any other (QK-0205); an account
/// past the last one is refused, the imported account is not.
#[test]
fn select_inputs_is_the_store_source_ignoring_the_lock_set() {
    let mut rng = SplitMix64::from_env("purse-wallet select inputs");
    let mut locked_selected = 0usize;
    for _ in 0..4 {
        let world = random_world(&mut rng);
        for _ in 0..30 {
            let locked = random_locks(&mut rng, &world);
            world.set_locks(&locked);
            let account = match rng.below(4) {
                0 => world.second,
                1 => IMPORTED_ADDR_ACCOUNT,
                _ => 0,
            };
            let confs = rng.below(3) as i32;
            let target = Amount(match rng.below(4) {
                0 => 0,
                _ => 1 + rng.below(200_000) as i64,
            });
            let key: [u8; 32] = rng.bytes(32).try_into().expect("32 bytes");
            let mut ours = Prng::from_seed(key);
            let mut twin = Prng::from_seed(key);
            let got = world
                .w
                .select_inputs(target, account, confs, &mut prng_source(&mut ours))
                .expect("select_inputs");
            let w = &world.w;
            let want = w
                .store()
                .view(|tx| -> Result<_, AnyError> {
                    let mut r = tx;
                    let (_, tip) = w.tx_store().main_chain_tip(&mut r)?;
                    let mut src = prng_source(&mut twin);
                    let mut s = w
                        .tx_store()
                        .make_input_source(&mut r, &mut src, account, confs, tip, None)?;
                    s.select_inputs(target).cloned()
                })
                .expect("the store's source");
            assert_eq!(got, want);
            assert_eq!(ours.uint64(), twin.uint64());
            locked_selected += got
                .inputs
                .iter()
                .filter(|i| {
                    locked.contains(&(i.previous_out_point.hash, i.previous_out_point.index))
                })
                .count();
        }
        // Past the last account.
        let err = world
            .w
            .select_inputs(
                Amount(1),
                world.second + 1,
                1,
                &mut purse_wallet::ProcessRandom,
            )
            .unwrap_err();
        assert!(err.is_kind(Kind::NotExist));
        // Go's `errors.E(op, err)` lifts the inner kind into the outer
        // error and drops the inner one (`errors/errors.go:213-233`).
        assert_eq!(
            err.render(DAEMON_SEPARATOR),
            "wallet.SelectInputs: item does not exist: account not found"
        );
        assert!(
            world
                .w
                .select_inputs(Amount(0), u32::MAX, 1, &mut purse_wallet::ProcessRandom)
                .unwrap_err()
                .is_kind(Kind::NotExist)
        );
    }
    assert!(locked_selected > 0, "no locked output was selected");
}

// ---------------------------------------------------------- transliteration

/// A source over a fixed byte string, counting what it hands out.
struct Script<'a> {
    rest: &'a [u8],
    drawn: usize,
}

impl RandomSource for Script<'_> {
    fn fill(&mut self, buf: &mut [u8]) -> Result<(), RandomSourceError> {
        if buf.len() > self.rest.len() {
            return Err(RandomSourceError::new("script exhausted"));
        }
        let (head, tail) = self.rest.split_at(buf.len());
        buf.copy_from_slice(head);
        self.rest = tail;
        self.drawn += buf.len();
        Ok(())
    }
}

/// One `RandomUTXO` try: a seek key (the byte `seek` and 31 zero bytes,
/// or 32 bytes of 0xff for `0xff`, past every key), the direction byte,
/// then one eight-byte `IntN` word when the walk finds keys.
fn try_bytes(seek: u8, back_first: bool, pick: Option<u64>) -> Vec<u8> {
    let mut b = if seek == 0xff {
        vec![0xff; 32]
    } else {
        let mut k = vec![0; 32];
        k[0] = seek;
        k
    };
    b.push(u8::from(back_first));
    if let Some(w) = pick {
        b.extend_from_slice(&w.to_le_bytes());
    }
    b
}

fn word(w: u64) -> Vec<u8> {
    w.to_le_bytes().to_vec()
}

/// Four outputs, one per transaction, mined at height 2 under a tip at
/// 20, with hashes ground so their first bytes fall in the four quarters:
/// A (first byte below 0x40), B, C and D (0xc0 and above), so the store
/// orders them A, B, C, D and a seek key of 0x00, 0x40, 0x80 or 0xc0 bytes
/// lands on A, B, C or D. A, B and C pay account 0 with 1,000, 2,000 and
/// 4,000 atoms; D pays the second account 8,000.
struct Four {
    world: World,
    a: (Hash, u32),
    b: (Hash, u32),
    c: (Hash, u32),
    d: (Hash, u32),
}

fn four() -> Four {
    let mut rng = SplitMix64(0x5e1e_c7ed_0004);
    let world = World::new(&mut rng, 20);
    let acct0 = world
        .owned
        .iter()
        .find(|o| o.0 == 0)
        .map(|o| o.1.clone())
        .expect("an account 0 address");
    let acct1 = world
        .owned
        .iter()
        .find(|o| o.0 == world.second)
        .map(|o| o.1.clone())
        .expect("a second account address");
    let second = world.second;
    let mut out = Vec::new();
    for (quarter, amount, addr, acct) in [
        (0u8, 1_000i64, &acct0, 0u32),
        (1, 2_000, &acct0, 0),
        (2, 4_000, &acct0, 0),
        (3, 8_000, &acct1, second),
    ] {
        let rec = (0u32..)
            .map(|n| {
                let msg = MsgTx {
                    tx_in: vec![TxIn {
                        previous_out_point: OutPoint {
                            hash: Hash([0xd0 + quarter; 32]),
                            index: n,
                            tree: 0,
                        },
                        sequence: u32::MAX,
                        value_in: 0,
                        block_height: 0,
                        block_index: 0,
                        signature_script: Vec::new(),
                    }],
                    tx_out: vec![TxOut {
                        value: amount,
                        version: 0,
                        pk_script: p2pkh_script(addr),
                    }],
                    ..MsgTx::default()
                };
                TxRecord::from_msg_tx(msg, 1_700_000_000).expect("record")
            })
            .find(|r| r.hash().0[0] >> 6 == quarter)
            .expect("a hash in the quarter");
        let (bh, meta) = world.blocks[1];
        let w = &world.w;
        w.store()
            .update(|tx| -> Result<(), AnyError> {
                w.tx_store().insert_mined_tx(tx, &rec, &bh)?;
                w.tx_store()
                    .add_credit(tx, &rec, Some(&meta), 0, false, acct)
            })
            .expect("record");
        out.push((Hash(rec.hash().0), 0u32));
    }
    Four {
        world,
        a: out[0],
        b: out[1],
        c: out[2],
        d: out[3],
    }
}

impl Four {
    /// `find_eligible_outputs_amount` for account 0 at the tip over the
    /// scripted stream: the answer and the bytes drawn, the whole script
    /// consumed.
    fn run(
        &self,
        min_conf: i32,
        amount: i64,
        max_results: i64,
        script: &[u8],
    ) -> (Result<Vec<(Hash, u32)>, AnyError>, usize) {
        let mut s = Script {
            rest: script,
            drawn: 0,
        };
        let w = &self.world.w;
        let held = w.hold_outpoints();
        let got = w
            .store()
            .view(|tx| -> Result<_, AnyError> {
                let mut r = tx;
                Ok(w.find_eligible_outputs_amount(
                    &mut r,
                    &held,
                    0,
                    min_conf,
                    Amount(amount),
                    self.world.tip,
                    Amount(0),
                    max_results,
                    &mut s,
                ))
            })
            .expect("the store");
        assert!(
            s.rest.is_empty(),
            "{} bytes of the script left",
            s.rest.len()
        );
        (got.map(|g| keys(&g)), s.drawn)
    }
}

/// The shuffle words that turn the listing [A, B, C, D] into [C, A, D, B]:
/// `Uint64N(4)` of 1 swaps 3 and 1 ([A, D, C, B]); `Uint64N(3)` of 2⁶³ is
/// 1 (the product's high half, its low half 2⁶³ above the threshold) and
/// swaps 2 and 1 ([A, C, D, B]); `Uint64N(2)` of 0 swaps 1 and 0
/// ([C, A, D, B]).
fn shuffle_cadb() -> Vec<u8> {
    [word(1), word(1 << 63), word(0)].concat()
}

/// Go's try and shuffle order, each case's stream written out by hand
/// (`wallet/createtx.go:1908-1986`; spec 10 §4.13.5). Four outputs in
/// `unspent` give two tries.
#[test]
fn the_try_and_shuffle_order_is_go_s() {
    let f = four();
    let (a, b, c, d) = (f.a, f.b, f.c, f.d);
    let shuffle = shuffle_cadb();

    // 1. Neither try reaches 2,500. Try 1 seeks past every key forward
    // (0xff bytes, direction 0), finds nothing, walks back and finds D
    // (one key: IntN(1) still draws a word); D is the second account's,
    // skipped, the try spent. Try 2 seeks 0x00 forward: A, 1,000. The
    // picks are dropped; the scan shuffles all four to [C, A, D, B] and
    // C's 4,000 reaches the target. 33+8 + 33+8 + 3×8 = 106 bytes.
    let script = [
        try_bytes(0xff, false, Some(0)),
        try_bytes(0x00, false, Some(0)),
        shuffle.clone(),
    ]
    .concat();
    let (got, drawn) = f.run(1, 2_500, 0, &script);
    assert_eq!(got.unwrap(), [c]);
    assert_eq!(drawn, 106);

    // 2. The same stream with C locked: the scan skips C and D and takes
    // A then B, 3,000.
    f.world.w.lock_outpoint(&c.0, c.1);
    let (got, drawn) = f.run(1, 2_500, 0, &script);
    assert_eq!(got.unwrap(), [a, b]);
    assert_eq!(drawn, 106);
    f.world.w.reset_locked_outpoints();

    // 3. The random phase reaches 3,000 with B (seek 0x40) then A (seek
    // 0x00, backward first: the key below the seek position is none, so
    // the walk turns forward to A): the answer in the order drawn, no
    // shuffle. 2×41 bytes.
    let script = [
        try_bytes(0x40, false, Some(0)),
        try_bytes(0x00, true, Some(0)),
    ]
    .concat();
    let (got, drawn) = f.run(1, 3_000, 0, &script);
    assert_eq!(got.unwrap(), [b, a]);
    assert_eq!(drawn, 82);

    // 4. A drawn twice (seek 0x00 both times): the second is skipped as
    // seen, the try spent; the
    // picks are dropped, and the scan answers C, A (5,000), not A first.
    let script = [
        try_bytes(0x00, false, Some(0)),
        try_bytes(0x00, false, Some(0)),
        shuffle.clone(),
    ]
    .concat();
    let (got, _) = f.run(1, 5_000, 0, &script);
    assert_eq!(got.unwrap(), [c, a]);

    // 5. Short: every eligible output (7,000) is below the target. The
    // bare kind, after both tries and the shuffle.
    let script = [
        try_bytes(0x80, true, Some(0)),
        try_bytes(0xc0, false, Some(0)),
        shuffle.clone(),
    ]
    .concat();
    let (got, drawn) = f.run(1, 7_001, 0, &script);
    let err = got.unwrap_err();
    assert!(err.is_kind(Kind::InsufficientBalance));
    assert_eq!(err.render(DAEMON_SEPARATOR), "insufficient balance");
    assert_eq!(drawn, 106);

    // 6. A try that finds nothing ends the phase without its IntN: at 20
    // confirmations no output (19 confirmations each) passes the store's
    // test, so try 1 draws 33 bytes and returns nothing. The scan finds
    // nothing eligible either: short, after 33 + 24 bytes.
    let script = [try_bytes(0x00, false, None), shuffle.clone()].concat();
    let (got, drawn) = f.run(20, 1, 0, &script);
    assert!(got.unwrap_err().is_kind(Kind::InsufficientBalance));
    assert_eq!(drawn, 57);

    // 7. No target and no count: no random phase; every eligible output in
    // shuffled order (D is the second account's).
    let (got, drawn) = f.run(1, 0, 0, &shuffle);
    assert_eq!(got.unwrap(), [c, a, b]);
    assert_eq!(drawn, 24);

    // 8. A target with min_conf 0: no random phase either.
    let (got, _) = f.run(0, 2_000, 0, &shuffle);
    assert_eq!(got.unwrap(), [c]);

    // 9. A count with no target enters the random phase, which answers
    // when it holds two.
    let script = [
        try_bytes(0x00, false, Some(0)),
        try_bytes(0x40, false, Some(0)),
    ]
    .concat();
    let (got, _) = f.run(1, 0, 2, &script);
    assert_eq!(got.unwrap(), [a, b]);

    // 10. A count the random phase does not reach: the scan stops at it.
    let script = [
        try_bytes(0xc0, false, Some(0)),
        try_bytes(0xc0, false, Some(0)),
        shuffle.clone(),
    ]
    .concat();
    let (got, _) = f.run(1, 0, 2, &script);
    assert_eq!(got.unwrap(), [c, a]);
    let _ = d;
}

/// QK-0799: a negative amount is met by the first eligible output.
/// `reserve_outputs_for_amount` locks that one.
#[test]
fn a_negative_amount_takes_one_output() {
    let f = four();
    // The random phase's first eligible pick answers.
    let script = try_bytes(0x40, false, Some(0));
    let (got, drawn) = f.run(1, -1, 0, &script);
    assert_eq!(got.unwrap(), [f.b]);
    assert_eq!(drawn, 41);
    // Without a random phase, the first eligible output of the scan.
    let (got, _) = f.run(0, -5_000, 0, &shuffle_cadb());
    assert_eq!(got.unwrap(), [f.c]);
    let mut s = Script {
        rest: &shuffle_cadb(),
        drawn: 0,
    };
    let reserved = f
        .world
        .w
        .reserve_outputs_for_amount(0, Amount(-1), 0, &mut s)
        .unwrap();
    assert_eq!(keys(&reserved), [f.c]);
    assert!(f.world.w.locked_outpoint(&f.c.0, f.c.1));
    assert!(!f.world.w.locked_outpoint(&f.a.0, f.a.1));
}

/// QK-0798 in QK-0781's store state: a transaction paying account 0 5,000
/// atoms, mined in blocks 1 and 2 and credited at block 1, block 2 rolled
/// back, then the output credited without a block. `unspent_outputs`
/// lists the outpoint twice, both times unmined, and with no confirmation
/// required `find_eligible_outputs`, `find_eligible_outputs_amount` (also
/// for a 6,000-atom target that one output cannot meet),
/// `reserve_outputs_for_amount` and `reserve_outputs` take it twice, as Go
/// does: Go's `ReserveOutputsForAmount` for 6,000 atoms answers with the
/// same outpoint twice, against which
/// `a_transaction_mined_twice_and_rolled_back_is_reserved_twice` in
/// `purse-udb`'s `tests/oracle.rs` runs the session operations. At one
/// confirmation neither copy is eligible.
#[test]
fn an_outpoint_listed_twice_is_taken_twice() {
    let mut rng = SplitMix64(0x5e1e_c7ed_0798);
    let world = World::new(&mut rng, 2);
    let w = &world.w;
    let addr = world
        .owned
        .iter()
        .find(|(acct, _, _)| *acct == 0)
        .map(|(_, a, _)| a.clone())
        .expect("an account 0 address");
    let msg = MsgTx {
        tx_in: vec![TxIn {
            previous_out_point: OutPoint {
                hash: Hash([0x11; 32]),
                index: 0,
                tree: 0,
            },
            sequence: u32::MAX,
            value_in: 6_000,
            block_height: 0,
            block_index: 0,
            signature_script: Vec::new(),
        }],
        tx_out: vec![TxOut {
            value: 5_000,
            version: 0,
            pk_script: p2pkh_script(&addr),
        }],
        ..MsgTx::default()
    };
    let hash = msg.tx_hash();
    let rec = TxRecord::from_msg_tx(msg, 1_700_000_000).expect("record");
    let (b1, m1) = world.blocks[0];
    let (b2, _) = world.blocks[1];
    w.store()
        .update(|tx| -> Result<(), AnyError> {
            w.tx_store().insert_mined_tx(tx, &rec, &b1)?;
            w.tx_store().add_credit(tx, &rec, Some(&m1), 0, false, 0)?;
            w.tx_store().insert_mined_tx(tx, &rec, &b2)?;
            w.tx_store().rollback(tx, 2)?;
            w.tx_store().add_credit(tx, &rec, None, 0, false, 0)?;
            Ok(())
        })
        .expect("QK-0781's state");
    let twice = [(hash, 0), (hash, 0)];
    let listed = w
        .store()
        .view(|tx| -> Result<_, AnyError> {
            let mut r = tx;
            w.tx_store().unspent_outputs(&mut r)
        })
        .expect("unspent outputs");
    assert_eq!(listed.len(), 2, "listed twice");
    assert!(
        listed
            .iter()
            .all(|c| c.outpoint.hash == hash && c.outpoint.index == 0)
    );
    assert!(
        listed.iter().all(|c| c.block.block.height == -1),
        "both unmined"
    );
    // The main chain tip is block 1 after the rollback.
    let held = w.hold_outpoints();
    let found = w
        .store()
        .view(|tx| -> Result<_, AnyError> {
            let mut r = tx;
            Ok((
                w.find_eligible_outputs(&mut r, &held, 0, 0, 1)?,
                w.find_eligible_outputs(&mut r, &held, 0, 1, 1)?,
            ))
        })
        .expect("find_eligible_outputs");
    assert_eq!(keys(&found.0), twice);
    assert!(found.1.is_empty(), "unmined copies need no confirmation");
    for amount in [0, 5_000, 6_000, 10_000] {
        let mut p = Prng::from_seed([7; 32]);
        let got = w
            .store()
            .view(|tx| -> Result<_, AnyError> {
                let mut r = tx;
                w.find_eligible_outputs_amount(
                    &mut r,
                    &held,
                    0,
                    0,
                    Amount(amount),
                    1,
                    Amount(0),
                    0,
                    &mut prng_source(&mut p),
                )
            })
            .expect("find_eligible_outputs_amount");
        let want: &[(Hash, u32)] = if amount == 5_000 { &twice[..1] } else { &twice };
        assert_eq!(keys(&got), want, "amount {amount}");
    }
    let short = w.store().view(|tx| -> Result<_, AnyError> {
        let mut r = tx;
        Ok(w.find_eligible_outputs_amount(
            &mut r,
            &held,
            0,
            0,
            Amount(10_001),
            1,
            Amount(0),
            0,
            &mut prng_source(&mut Prng::from_seed([7; 32])),
        ))
    });
    assert!(
        short
            .expect("view")
            .expect_err("10,001 atoms out of reach")
            .is_kind(Kind::InsufficientBalance)
    );
    drop(held);
    let mut p = Prng::from_seed([0; 32]);
    let reserved = w
        .reserve_outputs_for_amount(0, Amount(6_000), 0, &mut prng_source(&mut p))
        .expect("reserve_outputs_for_amount");
    assert_eq!(keys(&reserved), twice);
    assert!(w.locked_outpoint(&hash, 0));
    w.reset_locked_outpoints();
    let reserved = w.reserve_outputs(0, 0).expect("reserve_outputs");
    assert_eq!(keys(&reserved), twice);
}
