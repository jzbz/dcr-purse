// Copyright (c) 2026 The dcr-purse developers
// Use of this source code is governed by an ISC license that can be found in
// the LICENSE file.

//! The Rust runner of operation scripts (`purse-opscript 1`, ADR-0002),
//! over [`purse_udb::Manager`] and `purse-store`.
//!
//! It reads the scripts Go's `tools/oracle/cmd/oprunner` reads and writes
//! the same per-operation records (ADR-0002 sections 3 and 4) and, at the
//! end, the logical export of its store. After the setup's creation
//! (`purse_udb::initialize` or `initialize_watch_only`) and opening, after
//! every operation, and before every export (each `rt.checkpoint`'s and
//! the final one), it checks the
//! store as `txstore::verify_backup` does (every row decoded, the chain,
//! record and transaction tables' consistency checks, ADR-0018 BK4); a
//! store that fails is a fault, so every state a script passes through,
//! those of Go's reproduced defects included, is one the check accepts.
//! A group is one top-level operation run in one transaction: the same
//! checks also run after each of its members, on the group's transaction
//! with its writes so far (`runner/groups.rs`), and the check after the
//! group sees the store its transaction left, committed or rolled back.
//! It implements the address
//! manager operations ported so far ([`SUPPORTED`]) and refuses any other
//! operation as a script fault, so no script can pass by skipping one.
//!
//! Each operation runs in its own transaction, as Go's top-level
//! operations do: a read transaction for Go's `readTx` operations, a write
//! transaction committed on success and rolled back on an error for its
//! `writeTx` ones. A conversion and a passphrase change run in the write
//! transaction the manager begins itself, committed and rolled back the
//! same way. The members of an `update` or `view` group run in the group's
//! one transaction instead (`runner/groups.rs`). Address arguments take
//! Go's reference forms (an encoded address, `{"ref": label}`, `{"acct",
//! "branch", "index"}`, `{"p2sh": hex}`), resolved inside the operation's
//! transaction with Go's texts.
//!
//! Its randomness is Go's stream: dcrd's generator (dcroxide's
//! `Prng::from_seed`, the ChaCha20 stream of spec 23 §5.6.2) keyed by
//! `setup.rand`, as Go's runner seeds its injected `crypto/rand`, one
//! stream for the setup, every address manager the runner or a wallet
//! session opens, and the transaction store's random operations
//! (ADR-0002 open item 2, placed in Phase 4, and its addendum of
//! 2026-11-24 as revised on 2026-11-29). The address manager draws what
//! Go's draws, in Go's order, so the stream stands where Go's does after
//! every operation; `support::compare::check_wallet_draws` checks every
//! operation's count, and the differential compares a script's final
//! export unmasked as well as masked when the runner ran all of it.
//!
//! The transaction store's random operations (`store.random_utxo`,
//! `store.select_inputs`) and the wallet session's selections
//! (`wallet.select_inputs`, `wallet.reserve_outputs_for_amount`, which draw
//! from the same stream) restart the stream under their `rand` argument,
//! as Go's runner does (ADR-0002 section 2), so their `~r` results and
//! their `drawn` are Go's exactly, and the stream goes on from there for
//! whatever draws next. Without `rand` such an operation continues the
//! stream where it stands, as Go's does: before the address manager drew
//! from Go's stream the runner refused that unless the operation came
//! right after another random store operation.
//!
//! `rt.checkpoint` writes the export of the store as it stands, as Go's
//! runner writes its snapshot's (`<name>.pe` beside the store), and the
//! run returns each one with the final export ([`Run::checkpoints`]).
//!
//! A top-level record carries `drawn`, as Go's do, when the operation read
//! bytes from the stream: the bytes every source the runner gave the
//! manager handed out while it ran. The general comparison removes it
//! (`compare::comparable`), as it does Go's; tests read it where a draw, or
//! its absence, is the point (a refusal that must come before any draw).
//! Group members carry it as Go's do.

use std::collections::{BTreeMap, HashMap};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, PoisonError};

use dcroxide_txscript::stdaddr::{self, hash160};
use purse_dcrutil::SignatureType;
use purse_errors::AnyError;
use purse_snacl::{Limits, RandomSourceError};
use purse_store::{Store, WriteTx};
use purse_testutil::serde_json::{Map, Value, json};
use purse_testutil::{hex, unhex};
use purse_udb::Manager;
use purse_udb::addrmgr::{
    self, Address, BoxedRandom, ChainParams, ExtendedKey, ManagedAddress, StoreRead, Wif,
};
use purse_udb::export::{ExportOptions, export};
use purse_udb::txstore::{TxRecord, TxStore};

pub mod auxops;
pub mod groups;
pub mod msops;
pub mod phase5ops;
pub mod queryops;
pub mod sendops;
pub mod signops;
pub mod splitops;
mod txops;
pub mod walletops;

use groups::{Cx, Rtx};

/// The operations this runner implements, every one with Go's arguments
/// and result shape.
pub const SUPPORTED: &[&str] = &[
    "udb.coin_types",
    "udb.hd_keys_from_seed",
    "udb.validate_account_name",
    "udb.is_imported_voting",
    "mgr.watching_only",
    "mgr.is_locked",
    "mgr.chain_params",
    "mgr.coin_type",
    "mgr.coin_type_priv_key",
    "mgr.upgrade_to_slip0044_coin_type",
    "mgr.encrypt",
    "mgr.decrypt",
    "mgr.lock",
    "mgr.unlock",
    "mgr.unlocked_with_passphrase",
    "mgr.unlock_account",
    "mgr.lock_account",
    "mgr.set_account_passphrase",
    "mgr.change_passphrase",
    "mgr.convert_to_watching_only",
    "mgr.last_account",
    "mgr.last_imported_account",
    "mgr.account_name",
    "mgr.for_each_account",
    "mgr.account_properties",
    "mgr.account_has_passphrase",
    "mgr.account_extended_pub_key",
    "mgr.account_extended_priv_key",
    "mgr.account_branch_extended_pub_key",
    "mgr.lookup_account",
    "mgr.new_account",
    "mgr.rename_account",
    "mgr.import_xpub_account",
    "mgr.import_voting_account",
    "mgr.address",
    "mgr.addr_account",
    "mgr.exists_hash160",
    "mgr.import_private_key",
    "mgr.import_public_key",
    "mgr.import_script",
    "mgr.private_key",
    "mgr.have_private_key",
    "mgr.redeem_script",
    "mgr.sync_account_to_addr_index",
    "mgr.record_derived_address",
    "mgr.mark_used",
    "mgr.mark_used_child_index",
    "mgr.mark_returned_child_index",
    "mgr.for_each_account_address",
    "mgr.for_each_active_account_address",
    "mgr.for_each_active_address",
    "rt.reopen",
    "rt.clock_set",
    "rt.clock_advance",
    "rt.checkpoint",
    "update",
    "view",
    "tx.build",
    "tx.raw",
    "store.main_chain_tip",
    "store.extend_main_chain",
    "store.processed_txs_block_marker",
    "store.update_processed_txs_block_marker",
    "udb.set_birth_state",
    "udb.birth_state",
    "store.is_missing_main_chain_cfilters",
    "store.missing_cfilters_height",
    "store.insert_missing_cfilters",
    "store.get_main_chain_cfilters",
    "store.cfilter_v2",
    "store.import_cfilters_v2",
    "udb.extract_block_header",
    "store.get_main_chain_block_hash_for_height",
    "store.get_serialized_block_header",
    "store.get_block_header_time",
    "store.get_block_header",
    "store.block_in_main_chain",
    "store.get_block_meta_for_hash",
    "store.get_main_chain_block_hashes",
    "store.rollback",
    "store.insert_mined_tx",
    "store.insert_mem_pool_tx",
    "store.set_published",
    "store.remove_unconfirmed",
    "store.prune_unmined",
    "store.add_credit",
    "store.account_balance",
    "store.account_balances",
    "store.unspent_tickets",
    "store.exists_utxo",
    "store.is_unspent_outpoint",
    "store.unspent_outputs",
    "store.unspent_output",
    "store.for_each_unspent_outpoint",
    "store.previous_pk_scripts",
    "store.unspent_output_count",
    "store.own_ticket",
    "store.iterate_tickets",
    "store.tx_details",
    "store.unique_tx_details",
    "store.ticket_details",
    "store.tx",
    "store.exists_tx",
    "store.exists_tx_mined_or_unmined",
    "store.tx_block_height",
    "store.range_transactions",
    "store.range_blocks",
    "store.unmined_txs",
    "store.unmined_tx_hashes",
    "store.add_ticket_commitment",
    "store.redeem_ticket_commitments",
    "store.add_multisig_out",
    "store.spend_multisig_out",
    "store.get_multisig_output",
    "store.unspent_multisig_credits_for_address",
    "store.random_utxo",
    "store.select_inputs",
    "store.spender",
    "udb.set_vsp_ticket",
    "udb.delete_vsp_ticket",
    "udb.get_vsp_ticket",
    "udb.get_vsp_tickets_by_fee_status",
    "udb.get_vsp_host",
    "udb.get_vsp_pub_key",
    "udb.set_tspend_policy",
    "udb.set_vsp_tspend_policy",
    "udb.tspend_policy",
    "udb.vsp_tspend_policy",
    "udb.tspend_policies",
    "udb.vsp_tspend_policies",
    "udb.set_treasury_key_policy",
    "udb.set_vsp_treasury_key_policy",
    "udb.treasury_key_policy",
    "udb.vsp_treasury_key_policy",
    "udb.treasury_key_policies",
    "udb.vsp_treasury_key_policies",
    "udb.set_default_agenda_preference",
    "udb.set_ticket_agenda_preference",
    "udb.default_agenda_preference",
    "udb.ticket_agenda_preference",
    "wallet.open",
    "wallet.close",
    "wallet.relay_fee",
    "wallet.set_relay_fee",
    "wallet.allows_high_fees",
    "wallet.gap_limit",
    "wallet.initial_height",
    "wallet.watching_only",
    "wallet.network_backend",
    "wallet.unlock",
    "wallet.lock",
    "wallet.locked",
    "wallet.unlock_account",
    "wallet.lock_account",
    "wallet.lock_outpoint",
    "wallet.unlock_outpoint",
    "wallet.locked_outpoint",
    "wallet.reset_locked_outpoints",
    "wallet.locked_outpoints",
    "wallet.sign_transaction",
    "wallet.create_signature",
    "wallet.sign_hashes",
    "wallet.sign_message",
    "wallet.verify_message",
    "wallet.select_inputs",
    "wallet.reserve_outputs_for_amount",
    "wallet.set_account_passphrase",
    "wallet.load_active_data_filters",
    "wallet.backend_filter_loads",
    "wallet.new_external_address",
    "wallet.new_internal_address",
    "wallet.branch_next_indexes",
    "wallet.current_address",
    "wallet.address_at_idx",
    "wallet.known_address",
    "wallet.imported_addresses",
    "wallet.new_change_address",
    "wallet.sync_last_returned_address",
    "wallet.add_transaction",
    "wallet.send_outputs",
    "wallet.send_outputs_to_treasury",
    "wallet.new_unsigned_transaction",
    "wallet.publish_transaction",
    "wallet.abandon_transaction",
    "wallet.set_published",
    "wallet.backend_published",
    "wallet.backend_fail_publish",
    "wallet.create_multisig_tx",
    "wallet.consolidate",
    "wallet.fetch_p2sh_multisig_output",
    "wallet.prepare_redeem_multisig_out_tx_output",
    "wallet.backend_fail_filter_load",
    "wallet.individual_split",
    "wallet.accounts",
    "wallet.account_balance",
    "wallet.account_balances",
    "wallet.tx_block",
    "wallet.tx_confirms",
    "wallet.transaction_summary",
    "wallet.get_transactions",
    "wallet.get_transactions_by_hashes",
    "wallet.list_since_block",
    "wallet.list_transactions",
    "wallet.list_all_transactions",
    "wallet.list_address_transactions",
    "wallet.list_transaction_details",
    "wallet.spender",
    "wallet.unmined_transactions",
    "wallet.sorted_active_payment_addresses",
    "wallet.total_received_for_accounts",
    "wallet.total_received_for_addr",
    "wallet.output_info",
    "wallet.unspent_output",
    "wallet.list_unspent",
    "wallet.get_ticket_info",
    "wallet.get_tickets",
    "wallet.for_unspent_unexpired_tickets",
    "wallet.stake_info",
    "wallet.next_account",
    "wallet.rename_account",
    "wallet.main_chain_tip",
    "wallet.block_in_main_chain",
    "wallet.rescan_point",
    "wallet.chain_switch",
    "wallet.rescan_from_height",
    "wallet.discover_active_addresses",
    "wallet.backend_script_block",
    "wallet.backend_script_rescan",
    "wallet.backend_script_used_addrs",
    "wallet.ntfn_subscribe",
    "wallet.ntfn_drain",
];

/// The `@exporter` meta of this runner's exports.
pub const EXPORTER: &str = "crates/purse-udb/tests/support/runner.rs";

/// The stem of Go's run database (`script.go`, `newRunner`: `dbPath` is
/// `<dir>/wallet.db`), the one checkpoint name Go refuses by its file
/// layout: its snapshot `<name>.db` would be the database itself.
pub const GO_DATABASE_STEM: &str = "wallet";

/// What a run produced.
#[derive(Debug)]
pub struct Run {
    /// One record per top-level operation.
    pub results: Vec<Value>,
    /// The final logical export.
    pub export: String,
    /// The logical export of each `rt.checkpoint`, in script order: its
    /// name and its text (also written as `<name>.pe` in the run's
    /// directory, as Go's runner writes it).
    pub checkpoints: Vec<(String, String)>,
    /// The bytes the setup drew (`initialize` or `initialize_watch_only`
    /// and the opening), as Go's run reports its `setup_drawn`.
    pub setup_drawn: u64,
}

/// Go's kind names, by `purse_errors::Kind` code.
const KIND_NAMES: [&str; 21] = [
    "Other",
    "Bug",
    "Invalid",
    "Permission",
    "IO",
    "Exist",
    "NotExist",
    "Encoding",
    "Crypto",
    "Locked",
    "Passphrase",
    "Seed",
    "WatchingOnly",
    "InsufficientBalance",
    "ScriptFailure",
    "Policy",
    "Consensus",
    "DoubleSpend",
    "Protocol",
    "NoPeers",
    "Deployment",
];

/// The canonical encoding of an error (ADR-0002 section 3): its text with
/// the daemon's separator and the kind `errors.As` finds.
pub fn error_value(err: &AnyError) -> Value {
    let kind = err
        .as_kind()
        .map_or("Other", |k| KIND_NAMES[usize::from(k.code())]);
    json!({"kind": kind, "text": err.render(purse_errors::DAEMON_SEPARATOR)})
}

/// The runner's state.
struct Runner {
    path: PathBuf,
    /// The store, shared with the wallet session's [`purse_wallet::Wallet`]
    /// while one is open.
    store: Option<Arc<Store>>,
    mgr: Option<Manager>,
    /// The open wallet session (`wallet.open` to `wallet.close`,
    /// `runner/walletops.rs`), `None` outside one.
    session: Option<walletops::Session>,
    chain: ChainParams,
    pub_pass: Vec<u8>,
    /// The private passphrase the export's `[privcheck]` uses: none for a
    /// wallet created from an extended key, as Go's runner passes none.
    priv_pass: Option<Vec<u8>>,
    /// The passphrases of accounts with their own, by account (Go's
    /// `runner.acctPass`): set by a successful `SetAccountPassphrase` (an
    /// empty one removes the entry) or `ImportVotingAccount`, cleared by a
    /// conversion; the export's `[privcheck]` unlocks those accounts with
    /// them.
    acct_pass: BTreeMap<u32, Vec<u8>>,
    /// `setup.ncpu`: the processor count new Argon2id parameters record.
    ncpu: usize,
    /// Go's stream (the module documentation), shared by every source the
    /// runner hands out.
    rng: Arc<Mutex<dcroxide_crypto::rand::Prng>>,
    /// The bytes the manager's sources have handed out (`drawn`).
    drawn: Arc<AtomicU64>,
    clock: i64,
    /// The addresses of labelled imports (Go's `runner.addrs`).
    addrs: HashMap<String, Address>,
    /// The transaction store.
    txstore: TxStore,
    /// The network's parameters (the headers' proof-of-work bits).
    params: dcroxide_chaincfg::Params,
    /// Records made by `tx.build` and `tx.raw`, by label (Go's
    /// `runner.txs`).
    txs: HashMap<String, TxRecord>,
    /// Blocks connected by `store.extend_main_chain`, by label (Go's
    /// `runner.blocks`).
    blocks: HashMap<String, purse_store::Hash32>,
    /// `setup.chain_time` (default `setup.clock`): the time of height 0 in
    /// built headers.
    chain_time: i64,
    /// The number of headers built so far (Go's `runner.nonce`).
    nonce: u32,
    /// The export's chain mode (`export.chain` of the script).
    digest: bool,
    /// The members' records of the group the last operation was.
    group_ops: Option<Vec<Value>>,
    /// The exports of the checkpoints so far, by name (`Run::checkpoints`).
    checkpoints: Vec<(String, String)>,
    /// Whether the wallet was converted to watching-only in this process
    /// and not reopened since: Go's manager then answers some methods
    /// from memory, panicking where its private crypto key is nil
    /// (QK-0763, QK-0765), so a group member may not tolerate the error
    /// dcr-purse returns there (`groups::LIVE_CONVERSION_STAND_INS`).
    converted_live: bool,
    /// The index of the top-level operation running.
    op_index: usize,
    /// A test's edit of the store ([`run_corrupted`]).
    corrupt: Option<Corruption>,
}

/// A test's edit of the store at one point of a run ([`run_corrupted`]),
/// made where the consistency checks must then refuse it, to show that
/// they run there.
#[derive(Clone, Copy)]
pub struct Corruption {
    /// The index of the top-level operation, a group.
    pub op: usize,
    /// Where: `Some(j)`, inside the `update` group's transaction right
    /// after its member `j` ran, before that member's check; `None`, in a
    /// write transaction of its own after the group's transaction ended,
    /// committed or rolled back, before the per-operation check.
    pub member: Option<usize>,
    /// The edit.
    pub edit: fn(&mut WriteTx<'_>) -> purse_store::Result<()>,
}

/// An address argument before its resolution: ready, or the P2PKH address
/// of a derived key, which needs the operation's transaction.
enum AddrRef {
    Ready(Address),
    Derived { acct: u32, branch: u32, index: u32 },
}

/// Go's `managedAddressValue` (`tools/oracle/cmd/oprunner/refs.go`).
fn managed_value(m: &ManagedAddress) -> Value {
    let mut v = json!({
        "addr": m.address().encode(),
        "account": m.account(),
        "addrhash": hex(&m.addr_hash()),
        "imported": m.imported(),
        "internal": m.internal(),
        "multisig": m.multisig(),
    });
    match m {
        ManagedAddress::PubKey { pub_key, index, .. } => {
            v["kind"] = json!("pubkey");
            v["pubkey"] = json!(hex(pub_key));
            v["index"] = json!(index);
        }
        ManagedAddress::Script { script, .. } => {
            v["kind"] = json!("script");
            v["scriptversion"] = json!(0);
            v["script"] = json!(hex(script));
        }
    }
    v
}

/// Go's `resolveErr`: `<what>: <entry>: <udb's text>`, keeping udb's kind.
fn resolve_err(what: &str, entry: &str, err: AnyError) -> AnyError {
    let text = format!(
        "{what}: {entry}: {}",
        err.render(purse_errors::DAEMON_SEPARATOR)
    );
    AnyError::wrap(text, [err])
}

/// A random source for the manager drawing from the runner's stream,
/// adding the bytes it hands out to `drawn`.
fn source(rng: &Arc<Mutex<dcroxide_crypto::rand::Prng>>, drawn: &Arc<AtomicU64>) -> BoxedRandom {
    let r = Arc::clone(rng);
    let drawn = Arc::clone(drawn);
    Box::new(move |buf: &mut [u8]| -> Result<(), RandomSourceError> {
        r.lock().unwrap_or_else(PoisonError::into_inner).read(buf);
        drawn.fetch_add(
            u64::try_from(buf.len()).unwrap_or(u64::MAX),
            Ordering::Relaxed,
        );
        Ok(())
    })
}

/// An error of the runner's own: a script fault (ADR-0002 section 2) or a
/// store failure, never an operation result.
fn fault(msg: impl Into<String>) -> String {
    msg.into()
}

/// The arguments of one operation, checked against what it reads.
struct Args<'a> {
    op: &'a str,
    map: &'a Map<String, Value>,
}

impl Args<'_> {
    fn check(&self, allowed: &[&str]) -> Result<(), String> {
        for k in self.map.keys() {
            if k != "op" && !allowed.contains(&k.as_str()) {
                return Err(fault(format!("{}: unknown argument {k:?}", self.op)));
            }
        }
        Ok(())
    }

    fn value(&self, name: &str) -> Result<&Value, String> {
        self.map
            .get(name)
            .ok_or_else(|| fault(format!("{}: missing argument {name:?}", self.op)))
    }

    fn str(&self, name: &str) -> Result<&str, String> {
        self.value(name)?
            .as_str()
            .ok_or_else(|| fault(format!("{}: {name} must be a string", self.op)))
    }

    fn u32(&self, name: &str) -> Result<u32, String> {
        self.value(name)?
            .as_u64()
            .and_then(|v| u32::try_from(v).ok())
            .ok_or_else(|| fault(format!("{}: {name} must be a uint32", self.op)))
    }

    fn i64(&self, name: &str) -> Result<i64, String> {
        self.value(name)?
            .as_i64()
            .ok_or_else(|| fault(format!("{}: {name} must be an integer", self.op)))
    }

    fn hex(&self, name: &str) -> Result<Vec<u8>, String> {
        let s = self.str(name)?;
        if s.len() % 2 != 0 || !s.bytes().all(|b| b.is_ascii_hexdigit()) {
            return Err(fault(format!("{}: {name} must be hex", self.op)));
        }
        Ok(unhex(s))
    }

    fn has(&self, name: &str) -> bool {
        self.map.contains_key(name)
    }
}

/// Go's `keySpec`: an encoded extended key, or `{"seed", "path"}` (a
/// master key from the seed, then each child, `'` marking a hardened
/// index); neutered unless `private`.
pub fn key_spec(v: &Value, chain: &ChainParams, private: bool) -> Result<ExtendedKey, String> {
    let key = if let Some(s) = v.as_str() {
        ExtendedKey::new_key_from_string(s, &chain.hd)
            .map_err(|e| fault(format!("extended key: {e}")))?
    } else {
        let o = v.as_object().ok_or_else(|| fault("bad key spec"))?;
        for k in o.keys() {
            if k != "seed" && k != "path" {
                return Err(fault(format!("bad key spec: unknown field {k:?}")));
            }
        }
        let seed = o
            .get("seed")
            .and_then(Value::as_str)
            .ok_or_else(|| fault("key spec seed is not hex"))?;
        let mut k = ExtendedKey::new_master(&unhex(seed), &chain.hd)
            .map_err(|e| fault(format!("key spec: NewMaster: {e}")))?;
        for p in o
            .get("path")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
        {
            let p = p.as_str().ok_or_else(|| fault("key spec path element"))?;
            let hard = p.ends_with('\'');
            let n: u32 = p
                .trim_end_matches('\'')
                .parse()
                .ok()
                .filter(|n| *n < 0x8000_0000)
                .ok_or_else(|| fault(format!("key spec path element {p:?}")))?;
            let idx = if hard { n | 0x8000_0000 } else { n };
            k = k
                .child(idx)
                .map_err(|e| fault(format!("key spec child {p:?}: {e}")))?;
        }
        k
    };
    Ok(if private { key } else { key.neuter() })
}

type OpResult = Result<Value, AnyError>;

impl Runner {
    fn store(&self) -> &Store {
        // A group holds the store while its members run, and its members
        // reach it only through the group's transaction (`groups.rs`).
        self.store
            .as_ref()
            .expect("store open, outside a group")
            .as_ref()
    }

    fn mgr(&self) -> &Manager {
        self.mgr.as_ref().expect("manager open")
    }

    /// Runs `f` on a read transaction, as a Go caller's `walletdb.View`:
    /// its own at the top level, or the transaction of the group `cx`
    /// names (a `view` group's read transaction, or an `update` group's
    /// write transaction, whose writes so far it reads).
    fn view<T>(
        &self,
        cx: &mut Cx<'_, '_>,
        f: impl FnOnce(&mut Rtx<'_, '_>) -> Result<T, AnyError>,
    ) -> Result<Result<T, AnyError>, String> {
        match cx {
            Cx::Top => {
                let mut tx = self
                    .store()
                    .read()
                    .map_err(|e| fault(format!("read: {e}")))?;
                let r = f(&mut Rtx::Read(&mut tx));
                tx.close().map_err(|e| fault(format!("close: {e}")))?;
                Ok(r)
            }
            Cx::View(tx) => Ok(f(&mut Rtx::Read(tx))),
            Cx::Update(tx) => Ok(f(&mut Rtx::Write(tx))),
        }
    }

    /// Runs `f` in a write transaction, committed when `f` succeeds and
    /// rolled back when it fails, as Go's `walletdb.Update`; inside an
    /// `update` group, in the group's transaction, which keeps what `f`
    /// wrote before an error until the group commits or rolls back
    /// (`groups.rs`). A `view` group has no write transaction to give: the
    /// script is refused, as Go's runner refuses a changing operation in a
    /// `view`.
    fn update<T>(
        &self,
        cx: &mut Cx<'_, '_>,
        f: impl FnOnce(&mut WriteTx<'_>) -> Result<T, AnyError>,
    ) -> Result<Result<T, AnyError>, String> {
        match cx {
            Cx::Top => {
                let r: Result<T, RunErr> = self.store().update(|tx| f(tx).map_err(RunErr::Udb));
                match r {
                    Ok(v) => Ok(Ok(v)),
                    Err(RunErr::Udb(e)) => Ok(Err(e)),
                    Err(RunErr::Store(e)) => Err(fault(format!("update: {e}"))),
                }
            }
            Cx::Update(tx) => Ok(f(tx)),
            Cx::View(_) => Err(fault(
                "a changing operation needs a read-write transaction, not a view",
            )),
        }
    }

    /// Go's `address`: an address argument, as far as it resolves without
    /// a transaction.
    fn addr_ref(&self, a: &Args<'_>, key: &str) -> Result<AddrRef, String> {
        let what = format!("{} {key}", a.op);
        let v = a.value(key)?;
        if let Some(s) = v.as_str() {
            return stdaddr::decode_address(s, &self.chain)
                .map(AddrRef::Ready)
                .map_err(|e| fault(format!("{what}: {e}")));
        }
        let o = v
            .as_object()
            .ok_or_else(|| fault(format!("{what}: bad address reference {v}")))?;
        for k in o.keys() {
            if !["ref", "acct", "branch", "index", "p2sh"].contains(&k.as_str()) {
                return Err(fault(format!("{what}: bad address reference: {k:?}")));
            }
        }
        let u = |k: &str| -> Option<u32> { o.get(k)?.as_u64().and_then(|v| u32::try_from(v).ok()) };
        if let Some(r) = o.get("ref") {
            let r = r.as_str().ok_or_else(|| fault(format!("{what}: ref")))?;
            return self
                .addrs
                .get(r)
                .cloned()
                .map(AddrRef::Ready)
                .ok_or_else(|| fault(format!("{what}: unknown address label {r:?}")));
        }
        if let (Some(acct), Some(branch), Some(index)) = (u("acct"), u("branch"), u("index")) {
            return Ok(AddrRef::Derived {
                acct,
                branch,
                index,
            });
        }
        if let Some(p) = o.get("p2sh").and_then(Value::as_str) {
            if p.len() % 2 != 0 || !p.bytes().all(|b| b.is_ascii_hexdigit()) {
                return Err(fault(format!("{what}: p2sh is not hex")));
            }
            return stdaddr::new_address_script_hash_v0(&unhex(p), &self.chain)
                .map(AddrRef::Ready)
                .map_err(|e| fault(format!("{what}: {e}")));
        }
        Err(fault(format!("{what}: bad address reference {v}")))
    }

    /// Resolves an address argument in the operation's transaction.
    fn resolve<S: StoreRead + ?Sized>(
        &self,
        tx: &mut S,
        r: AddrRef,
        what: &str,
    ) -> Result<Address, AnyError> {
        match r {
            AddrRef::Ready(a) => Ok(a),
            AddrRef::Derived {
                acct,
                branch,
                index,
            } => {
                let xpub = self
                    .mgr()
                    .account_branch_extended_pub_key(tx, acct, branch)
                    .map_err(|e| resolve_err(what, "AccountBranchExtendedPubKey", e))?;
                let child = xpub.child(index).map_err(|e| {
                    resolve_err(what, &format!("Child({index})"), AnyError::foreign(e))
                })?;
                stdaddr::new_address_pub_key_hash_ecdsa_secp256k1_v0(
                    &hash160(child.serialized_pub_key()),
                    &self.chain,
                )
                .map_err(AnyError::foreign)
            }
        }
    }

    /// Go's `addrLabel`: an import's optional label, checked before the
    /// call.
    fn label(&self, a: &Args<'_>) -> Result<Option<String>, String> {
        if !a.has("label") {
            return Ok(None);
        }
        let l = a.str("label")?.to_owned();
        if l.is_empty() {
            return Ok(None);
        }
        if self.addrs.contains_key(&l) {
            return Err(fault(format!("{}: address label {l:?} already used", a.op)));
        }
        Ok(Some(l))
    }

    fn reopen(&mut self) -> Result<OpResult, String> {
        let cx = &mut Cx::Top;
        drop(self.mgr.take());
        self.converted_live = false;
        if let Some(s) = self.store.take() {
            close_store(s)?;
        }
        self.store = Some(Arc::new(
            Store::open(&self.path).map_err(|e| fault(format!("open store: {e}")))?,
        ));
        let rng = source(&self.rng, &self.drawn);
        let opened = self.view(cx, |tx| {
            Manager::open(tx, &self.chain, &self.pub_pass, rng, Limits::DEFAULT)
        })?;
        Ok(opened.map(|m| {
            self.mgr = Some(m.with_num_cpu(self.ncpu));
            Value::Null
        }))
    }

    /// One operation, in its own transaction at the top level or in its
    /// group's (`cx`).
    fn op(&mut self, cx: &mut Cx<'_, '_>, raw: &Value) -> Result<(String, OpResult), String> {
        let map = raw
            .as_object()
            .ok_or_else(|| fault("an operation must be an object"))?;
        let name = map
            .get("op")
            .and_then(Value::as_str)
            .ok_or_else(|| fault("an operation needs an op name"))?
            .to_owned();
        let a = Args { op: &name, map };
        walletops::session_allows(self.session.is_some(), &name)?;
        let account_arg = |a: &Args<'_>| -> Result<u32, String> {
            a.check(&["account"])?;
            a.u32("account")
        };
        let ok_null = |r: Result<(), AnyError>| r.map(|()| Value::Null);
        let key = |r: Result<ExtendedKey, AnyError>| r.map(|k| json!(k.string().as_str()));
        let result: OpResult = match name.as_str() {
            "udb.coin_types" => {
                a.check(&[])?;
                let (legacy, slip) = addrmgr::coin_types(&self.chain);
                Ok(json!({"legacy": legacy, "slip0044": slip}))
            }
            "udb.hd_keys_from_seed" => {
                a.check(&["seed"])?;
                let seed = a.hex("seed")?;
                addrmgr::hd_keys_from_seed(&seed, &self.chain).map(|k| {
                    json!({
                        "cointype_legacy": k.coin_type_legacy.string().as_str(),
                        "cointype_slip0044": k.coin_type_slip0044.string().as_str(),
                        "account0_legacy": k.account0_legacy.string().as_str(),
                        "account0_slip0044": k.account0_slip0044.string().as_str(),
                    })
                })
            }
            "udb.validate_account_name" => {
                a.check(&["name"])?;
                ok_null(addrmgr::validate_account_name(a.str("name")?.as_bytes()))
            }
            "udb.is_imported_voting" => {
                a.check(&["type"])?;
                let t = a
                    .u32("type")
                    .ok()
                    .and_then(|t| u8::try_from(t).ok())
                    .ok_or_else(|| fault("udb.is_imported_voting: type must be 0..255"))?;
                Ok(json!(addrmgr::is_imported_voting(t)))
            }
            "mgr.watching_only" => {
                a.check(&[])?;
                Ok(json!(self.mgr().watching_only()))
            }
            "mgr.is_locked" => {
                a.check(&[])?;
                Ok(json!(self.mgr().is_locked()))
            }
            "mgr.chain_params" => {
                a.check(&[])?;
                Ok(json!(self.mgr().chain_params().name))
            }
            "mgr.lock" => {
                a.check(&[])?;
                ok_null(self.mgr().lock())
            }
            "mgr.unlock" => {
                a.check(&["pass"])?;
                let p = a.str("pass")?.as_bytes().to_vec();
                // Go runs it in a View, for the bucket it never reads.
                self.view(cx, |_| self.mgr().unlock(&p))?
                    .map(|()| Value::Null)
            }
            "mgr.convert_to_watching_only" => {
                a.check(&[])?;
                // The one method that commits its own transaction (it
                // changes the manager's memory only after the commit). As
                // Go's runner, a converted wallet's exports get no private
                // passphrase.
                let was_watching = self.mgr().watching_only();
                let r = self.mgr().convert_to_watching_only(self.store());
                if r.is_ok() {
                    self.priv_pass = None;
                    self.acct_pass.clear();
                    // Go's conversion of a watching-only wallet returns
                    // before it touches memory.
                    self.converted_live |= !was_watching;
                }
                ok_null(r)
            }
            "mgr.change_passphrase" => {
                a.check(&["old", "new", "private"])?;
                let old = a.str("old")?.as_bytes().to_vec();
                let new = a.str("new")?.as_bytes().to_vec();
                let private = a
                    .value("private")?
                    .as_bool()
                    .ok_or_else(|| fault(format!("{}: private must be a boolean", a.op)))?;
                // Commits its own transaction, as a conversion does. As
                // Go's runner, a successful change replaces the passphrase
                // later reopens and the export use.
                let r = self
                    .mgr()
                    .change_passphrase(self.store(), &old, &new, private);
                if r.is_ok() {
                    if private {
                        self.priv_pass = Some(new);
                    } else {
                        self.pub_pass = new;
                    }
                }
                ok_null(r)
            }
            "mgr.unlock_account" => {
                a.check(&["account", "pass"])?;
                let (acct, p) = (a.u32("account")?, a.str("pass")?.as_bytes().to_vec());
                ok_null(self.view(cx, |tx| self.mgr().unlock_account(tx, acct, &p))?)
            }
            "mgr.lock_account" => {
                let acct = account_arg(&a)?;
                ok_null(self.view(cx, |tx| self.mgr().lock_account(tx, acct))?)
            }
            "mgr.set_account_passphrase" => {
                a.check(&["account", "pass"])?;
                let (acct, p) = (a.u32("account")?, a.str("pass")?.as_bytes().to_vec());
                let r = self.update(cx, |tx| self.mgr().set_account_passphrase(tx, acct, &p))?;
                if r.is_ok() {
                    if p.is_empty() {
                        self.acct_pass.remove(&acct);
                    } else {
                        self.acct_pass.insert(acct, p);
                    }
                }
                ok_null(r)
            }
            "mgr.unlocked_with_passphrase" => {
                a.check(&["pass"])?;
                ok_null(
                    self.mgr()
                        .unlocked_with_passphrase(a.str("pass")?.as_bytes()),
                )
            }
            "mgr.coin_type" => {
                a.check(&[])?;
                self.view(cx, |tx| self.mgr().coin_type(tx))?
                    .map(|v| json!(v))
            }
            "mgr.coin_type_priv_key" => {
                a.check(&[])?;
                key(self.view(cx, |tx| self.mgr().coin_type_priv_key(tx))?)
            }
            "mgr.upgrade_to_slip0044_coin_type" => {
                a.check(&[])?;
                // `null`, as for Go's call, unless account 0's own
                // passphrase was dropped (QK-0767): `oprunner` reports that
                // from Go's state before the call.
                self.update(cx, |tx| self.mgr().upgrade_to_slip0044_coin_type(tx))?
                    .map(|dropped| {
                        if dropped {
                            json!({"passphrase_dropped": true})
                        } else {
                            Value::Null
                        }
                    })
            }
            "mgr.encrypt" | "mgr.decrypt" => {
                a.check(&["key", "data"])?;
                let private = match a.str("key")? {
                    "private" => true,
                    "public" => false,
                    _ => return Err(fault(format!("{name}: key must be private or public"))),
                };
                let data = a.hex("data")?;
                let m = self.mgr();
                if name == "mgr.encrypt" {
                    let r = if private {
                        m.encrypt_private(&data)
                    } else {
                        m.encrypt_public(&data)
                    };
                    r.map(|s| json!({"sealed~r": hex(&s)}))
                } else {
                    let r = if private {
                        m.decrypt_private(&data)
                    } else {
                        m.decrypt_public(&data)
                    };
                    r.map(|p| json!(hex(p.as_bytes())))
                }
            }
            "mgr.last_account" => {
                a.check(&[])?;
                self.view(cx, |tx| self.mgr().last_account(tx))?
                    .map(|v| json!(v))
            }
            "mgr.last_imported_account" => {
                a.check(&[])?;
                self.view(cx, |tx| self.mgr().last_imported_account(tx))?
                    .map(|v| json!(v))
            }
            "mgr.account_name" => {
                let acct = account_arg(&a)?;
                self.view(cx, |tx| self.mgr().account_name(tx, acct))?
                    .map(|n| json!(String::from_utf8_lossy(&n)))
            }
            "mgr.for_each_account" => {
                a.check(&[])?;
                self.view(cx, |tx| self.mgr().for_each_account(tx))?
                    .map(|v| json!(v))
            }
            "mgr.account_properties" => {
                let acct = account_arg(&a)?;
                self.view(cx, |tx| self.mgr().account_properties(tx, acct))?
                    .map(|p| {
                        json!({
                            "account": p.account_number,
                            "name": String::from_utf8_lossy(&p.account_name),
                            "type": p.account_type,
                            "extused": p.last_used_external_index,
                            "intused": p.last_used_internal_index,
                            "extret": p.last_returned_external_index,
                            "intret": p.last_returned_internal_index,
                            "importedkeys": p.imported_key_count,
                            "encrypted": p.account_encrypted,
                            "unlocked": p.account_unlocked,
                        })
                    })
            }
            "mgr.account_has_passphrase" => {
                let acct = account_arg(&a)?;
                self.view(cx, |tx| Ok(self.mgr().account_has_passphrase(tx, acct)))?
                    .map(|(has, unlocked)| json!({"has": has, "unlocked": unlocked}))
            }
            "mgr.account_extended_pub_key" => {
                let acct = account_arg(&a)?;
                key(self.view(cx, |tx| self.mgr().account_extended_pub_key(tx, acct))?)
            }
            "mgr.account_extended_priv_key" => {
                let acct = account_arg(&a)?;
                key(self.view(cx, |tx| self.mgr().account_extended_priv_key(tx, acct))?)
            }
            "mgr.account_branch_extended_pub_key" => {
                a.check(&["account", "branch"])?;
                let (acct, branch) = (a.u32("account")?, a.u32("branch")?);
                key(self.view(cx, |tx| {
                    self.mgr().account_branch_extended_pub_key(tx, acct, branch)
                })?)
            }
            "mgr.lookup_account" => {
                a.check(&["name"])?;
                let name = a.str("name")?.as_bytes().to_vec();
                self.view(cx, |tx| self.mgr().lookup_account(tx, &name))?
                    .map(|v| json!(v))
            }
            "mgr.new_account" => {
                a.check(&["name"])?;
                let name = a.str("name")?.as_bytes().to_vec();
                self.update(cx, |tx| self.mgr().new_account(tx, &name))?
                    .map(|v| json!(v))
            }
            "mgr.rename_account" => {
                a.check(&["account", "name"])?;
                let (acct, name) = (a.u32("account")?, a.str("name")?.as_bytes().to_vec());
                ok_null(self.update(cx, |tx| self.mgr().rename_account(tx, acct, &name))?)
            }
            "mgr.import_xpub_account" => {
                a.check(&["name", "xpub"])?;
                let name = a.str("name")?.as_bytes().to_vec();
                let xpub = key_spec(a.value("xpub")?, &self.chain, false)?;
                ok_null(self.update(cx, |tx| self.mgr().import_xpub_account(tx, &name, &xpub))?)
            }
            "mgr.import_voting_account" => {
                a.check(&["name", "pass", "xpriv"])?;
                let name = a.str("name")?.as_bytes().to_vec();
                let p = a.str("pass")?.as_bytes().to_vec();
                let key = key_spec(a.value("xpriv")?, &self.chain, true)?;
                let r = self.update(cx, |tx| {
                    self.mgr().import_voting_account(tx, &key, &p, &name)
                })?;
                if let Ok(acct) = r
                    && !p.is_empty()
                {
                    self.acct_pass.insert(acct, p);
                }
                r.map(|v| json!(v))
            }
            "mgr.address" => {
                a.check(&["addr"])?;
                let r = self.addr_ref(&a, "addr")?;
                let what = format!("{name} addr");
                self.view(cx, |tx| {
                    let addr = self.resolve(tx, r, &what)?;
                    self.mgr().address(tx, &addr)
                })?
                .map(|m| managed_value(&m))
            }
            "mgr.addr_account" => {
                a.check(&["addr"])?;
                let r = self.addr_ref(&a, "addr")?;
                let what = format!("{name} addr");
                self.view(cx, |tx| {
                    let addr = self.resolve(tx, r, &what)?;
                    self.mgr().addr_account(tx, &addr)
                })?
                .map(|v| json!(v))
            }
            "mgr.exists_hash160" => {
                a.check(&["hash160"])?;
                let h = a.hex("hash160")?;
                self.view(cx, |tx| self.mgr().exists_hash160(tx, &h))?
                    .map(|v| json!(v))
            }
            "mgr.import_private_key" => {
                a.check(&["key", "label"])?;
                let key = a.hex("key")?;
                if key.len() != 32 {
                    return Err(fault(format!("{name}: key must be 32 bytes")));
                }
                let wif = Wif::new(
                    &key,
                    self.chain.ids.private_key,
                    SignatureType::ECDSA_SECP256K1,
                )
                .map_err(|e| fault(format!("{name}: NewWIF: {e}")))?;
                let label = self.label(&a)?;
                let r = self.update(cx, |tx| self.mgr().import_private_key(tx, &wif))?;
                self.labelled(label, r)
            }
            "mgr.import_public_key" => {
                a.check(&["pubkey", "label"])?;
                let pk = a.hex("pubkey")?;
                let label = self.label(&a)?;
                let r = self.update(cx, |tx| self.mgr().import_public_key(tx, &pk))?;
                self.labelled(label, r)
            }
            "mgr.import_script" => {
                a.check(&["script", "label"])?;
                let script = a.hex("script")?;
                let label = self.label(&a)?;
                let r = self.update(cx, |tx| self.mgr().import_script(tx, &script))?;
                self.labelled(label, r)
            }
            "mgr.private_key" => {
                a.check(&["addr"])?;
                let r = self.addr_ref(&a, "addr")?;
                let what = format!("{name} addr");
                self.view(cx, |tx| {
                    let addr = self.resolve(tx, r, &what)?;
                    self.mgr().private_key(tx, &addr)
                })?
                .map(|k| {
                    json!({
                        "key": hex(&k.serialize()[..]),
                        "pubkey": hex(&k.public_point().serialize_compressed()),
                    })
                })
            }
            "mgr.have_private_key" => {
                a.check(&["addr"])?;
                let r = self.addr_ref(&a, "addr")?;
                let what = format!("{name} addr");
                self.view(cx, |tx| {
                    let addr = self.resolve(tx, r, &what)?;
                    self.mgr().have_private_key(tx, &addr)
                })?
                .map(|v| json!(v))
            }
            "mgr.redeem_script" => {
                a.check(&["addr"])?;
                let r = self.addr_ref(&a, "addr")?;
                let what = format!("{name} addr");
                self.view(cx, |tx| {
                    let addr = self.resolve(tx, r, &what)?;
                    self.mgr().redeem_script(tx, &addr)
                })?
                .map(|s| json!(hex(&s)))
            }
            "mgr.sync_account_to_addr_index" => {
                a.check(&["account", "index", "branch"])?;
                let (acct, idx, branch) = (a.u32("account")?, a.u32("index")?, a.u32("branch")?);
                ok_null(self.update(cx, |tx| {
                    self.mgr().sync_account_to_addr_index(tx, acct, idx, branch)
                })?)
            }
            "mgr.record_derived_address" => {
                a.check(&["account", "branch", "child", "pubkey"])?;
                let (acct, branch, child) = (a.u32("account")?, a.u32("branch")?, a.u32("child")?);
                let pk = if a.has("pubkey") {
                    Some(a.hex("pubkey")?)
                } else {
                    None
                };
                ok_null(self.update(cx, |tx| {
                    let pk = match pk {
                        Some(pk) => pk,
                        // The public key of the derived child, as Go's
                        // runner derives it in the same transaction.
                        None => {
                            let xpub = self
                                .mgr()
                                .account_branch_extended_pub_key(tx, acct, branch)?;
                            let k = xpub.child(child).map_err(AnyError::foreign)?;
                            k.serialized_pub_key().to_vec()
                        }
                    };
                    self.mgr()
                        .record_derived_address(tx, acct, branch, child, &pk)
                })?)
            }
            "mgr.mark_used" => {
                a.check(&["addr"])?;
                let r = self.addr_ref(&a, "addr")?;
                let what = format!("{name} addr");
                ok_null(self.update(cx, |tx| {
                    let addr = self.resolve(tx, r, &what)?;
                    self.mgr().mark_used(tx, &addr)
                })?)
            }
            "mgr.mark_used_child_index" | "mgr.mark_returned_child_index" => {
                a.check(&["account", "branch", "child"])?;
                let (acct, branch, child) = (a.u32("account")?, a.u32("branch")?, a.u32("child")?);
                let used = name == "mgr.mark_used_child_index";
                ok_null(self.update(cx, |tx| {
                    if used {
                        self.mgr().mark_used_child_index(tx, acct, branch, child)
                    } else {
                        self.mgr()
                            .mark_returned_child_index(tx, acct, branch, child)
                    }
                })?)
            }
            "mgr.for_each_account_address" | "mgr.for_each_active_account_address" => {
                let acct = account_arg(&a)?;
                let active = name == "mgr.for_each_active_account_address";
                self.view(cx, |tx| {
                    let mut out = Vec::new();
                    let f = |m: ManagedAddress| {
                        out.push(managed_value(&m));
                        Ok(())
                    };
                    if active {
                        self.mgr().for_each_active_account_address(tx, acct, f)?;
                    } else {
                        self.mgr().for_each_account_address(tx, acct, f)?;
                    }
                    Ok(Value::Array(out))
                })?
            }
            "mgr.for_each_active_address" => {
                a.check(&[])?;
                self.view(cx, |tx| {
                    let mut out = Vec::new();
                    self.mgr().for_each_active_address(tx, |addr| {
                        out.push(json!(addr.encode()));
                        Ok(())
                    })?;
                    Ok(Value::Array(out))
                })?
            }
            "rt.reopen" => {
                a.check(&[])?;
                self.reopen()?
            }
            "rt.clock_set" => {
                a.check(&["unix"])?;
                self.clock = a.i64("unix")?;
                Ok(Value::Null)
            }
            "rt.clock_advance" => {
                a.check(&["seconds"])?;
                self.clock = self.clock.saturating_add(a.i64("seconds")?);
                Ok(Value::Null)
            }
            "rt.checkpoint" => {
                a.check(&["name"])?;
                self.checkpoint(a.str("name")?)?
            }
            "update" | "view" => {
                let (r, records) = self.group(&a)?;
                self.group_ops = Some(records);
                r
            }
            other if txops::handles(other) => self.tx_op(cx, &a)?,
            other if auxops::handles(other) => self.aux_op(cx, &a)?,
            other if signops::handles(other) => self.sign_op(&a)?,
            other if sendops::handles(other) => self.send_ops(&a)?,
            other if msops::handles(other) => self.multisig_op(&a)?,
            other if splitops::handles(other) => self.split_op(&a)?,
            other if queryops::handles(other) => self.query_op(&a)?,
            other if phase5ops::handles(other) => self.phase5_op(&a)?,
            other if walletops::handles(other) => self.wallet_op(&a)?,
            other => {
                return Err(fault(format!(
                    "operation {other:?} is not ported to purse-udb yet"
                )));
            }
        };
        Ok((name, result))
    }
}

impl Runner {
    /// The logical export of the store as it stands, with the passphrases
    /// Go's runner would pass (`tools/oracle/cmd/oprunner/script.go`,
    /// `exportNow`): `what` names it in a failure, which is the runner's
    /// fault, never an operation result. The store is checked first, on
    /// the export's read transaction, as `txstore::verify_backup` checks
    /// it ([`consistent`]), so no export, a checkpoint's or the final one,
    /// is written from a store the check refuses.
    fn export_now(&self, what: &str) -> Result<String, String> {
        let acct_pass: Vec<(u32, &[u8])> = self
            .acct_pass
            .iter()
            .map(|(a, p)| (*a, p.as_slice()))
            .collect();
        let opts = ExportOptions {
            pub_pass: Some(&self.pub_pass),
            priv_pass: self.priv_pass.as_deref(),
            acct_pass: &acct_pass,
            exporter: EXPORTER,
            limits: Limits::DEFAULT,
            digest: self.digest,
        };
        let tx = self
            .store()
            .read()
            .map_err(|e| fault(format!("read: {e}")))?;
        consistent(&tx)
            .map_err(|e| format!("{what}: the store fails the consistency checks: {e}"))?;
        let text = export(&tx, &self.chain, &opts).map_err(|e| {
            fault(format!(
                "{what}: {}",
                e.render(purse_errors::DAEMON_SEPARATOR)
            ))
        })?;
        drop(tx);
        Ok(text)
    }

    /// Go's `rt.checkpoint` (`script.go`, `top`): the export of the store
    /// as it stands, written as `<name>.pe` beside the store and kept for
    /// [`Run::checkpoints`], under Go's naming rules (not `final`, not
    /// empty, no `/`, `\` or `.`, not repeated; otherwise a script fault)
    /// and one name Go refuses through its file layout rather than its
    /// name check: `wallet`. Go's run keeps its database at
    /// `<dir>/wallet.db` and `exportNow` creates the snapshot
    /// `<dir>/<name>.db` with `O_EXCL`, so a checkpoint named `wallet`
    /// fails Go's run with "file exists" (an I/O error, not a script
    /// fault); this runner's store is `wallet.redb` and it writes no
    /// snapshot, so it refuses the name explicitly. No other file is in
    /// Go's run directory while a script runs (`results.jsonl` is
    /// written after the last operation and is not a `.db`).
    /// The record is Go's ExportSummary (ADR-0002 section 4) computed from
    /// this runner's export, whose digests cover what Go's producer writes
    /// and this one does not; the comparison reads its file name and
    /// section names and compares the exports themselves
    /// (`compare::compare_checkpoints`). Neither side draws: Go's exporter
    /// opens its snapshot with the real generator, never the injected one.
    fn checkpoint(&mut self, name: &str) -> Result<OpResult, String> {
        if name == "final"
            || name.is_empty()
            || name.contains(['/', '\\', '.'])
            || self.checkpoints.iter().any(|(n, _)| n == name)
        {
            return Err(fault(format!("bad or repeated checkpoint name {name:?}")));
        }
        if name == GO_DATABASE_STEM {
            return Err(fault(format!(
                "checkpoint name {name:?}: Go's snapshot {name}.db would be its own database"
            )));
        }
        let text = self.export_now(&format!("logical export {name:?}"))?;
        let file = format!("{name}.pe");
        let dir = self
            .path
            .parent()
            .ok_or_else(|| fault("no run directory"))?;
        std::fs::write(dir.join(&file), &text).map_err(|e| fault(format!("write {file}: {e}")))?;
        let ex = purse_export_check::parse(&text)
            .map_err(|e| fault(format!("{file} does not parse: {e}")))?;
        let sections: Vec<Value> = ex
            .sections
            .iter()
            .map(|s| {
                json!({
                    "name": s.name,
                    "records": s.records.len(),
                    "sha256~cr": s.digest(purse_export_check::Profile::EXACT),
                    "msha256~c": s.digest(purse_export_check::Profile::MASKED),
                })
            })
            .collect();
        let file_sha256: String = {
            use sha2::{Digest, Sha256};
            Sha256::digest(text.as_bytes())
                .iter()
                .map(|b| format!("{b:02x}"))
                .collect()
        };
        let summary = json!({
            "file": file,
            "sha256~cr": ex.sha256,
            "msha256~c": ex.msha256,
            "file_sha256~cr": file_sha256,
            "lines": text.lines().count(),
            "sections": sections,
        });
        self.checkpoints.push((name.to_owned(), text));
        Ok(Ok(summary))
    }

    /// Go's `labelAddress`: a successful import's address under its label.
    fn labelled(&mut self, label: Option<String>, r: Result<ManagedAddress, AnyError>) -> OpResult {
        r.map(|m| {
            if let Some(l) = label {
                self.addrs.insert(l, m.address().clone());
            }
            managed_value(&m)
        })
    }
}

fn network(name: &str) -> Result<ChainParams, String> {
    ChainParams::by_name(name).ok_or_else(|| fault(format!("unknown network {name:?}")))
}

/// The store's consistency checks as `txstore::verify_backup` runs them
/// (every row decoded, the chain's, the record tables' and the transaction
/// tables' with their decoded part, ADR-0018 BK4), on a read transaction.
/// [`run`] holds the store to them after the setup's creation and opening,
/// after every operation (a group's after it commits or rolls back, its
/// members inside its transaction: `groups::consistent_in`) and before
/// every export; tests that drive the
/// creation entry point outside the runner call it too.
///
/// # Errors
///
/// The first check that refuses the store.
pub fn consistent(tx: &purse_store::ReadTx) -> purse_store::Result<()> {
    tx.check_rows()?;
    tx.check_chain()?;
    tx.check_records()?;
    tx.check_tx_tables()?;
    let mut r = tx;
    purse_udb::txstore::check_decoded(&mut r)
}

/// Runs `script` with its store in `dir` (created if missing).
///
/// # Errors
///
/// A script fault, an operation not yet ported, a setup error (as Go, a
/// setup error fails the run) or a store failure.
pub fn run(script: &Value, dir: &Path) -> Result<Run, String> {
    Ok(run_with(script, dir, None, &mut |_, _, _| Vec::new())?.0)
}

/// What [`run_inserting`] asks for the operations to run next: given the
/// operations run so far, their records, and the operation that runs next
/// if it returns none (`None` at the end of the script).
pub type Insert<'a> = dyn FnMut(&[Value], &[Value], Option<&Value>) -> Vec<Value> + 'a;

/// [`run`], asking `insert` after each operation for operations to run
/// next, before the script's ([`Insert`]); those already waiting from an
/// earlier answer run first. Returns the run and the script as it ran, so
/// that Go can run the same one (`support::splitgen`).
///
/// # Errors
///
/// As [`run`].
pub fn run_inserting(
    script: &Value,
    dir: &Path,
    insert: &mut Insert<'_>,
) -> Result<(Run, Value), String> {
    let (run, ops) = run_with(script, dir, None, insert)?;
    let mut ran = script.clone();
    ran["ops"] = Value::Array(ops);
    Ok((run, ran))
}

/// [`run`], with the store edited as `corrupt` says: a test of the
/// consistency checks inside and after a group (`tests/groups.rs`).
///
/// # Errors
///
/// As [`run`]; a check that refuses the edited store is a failure.
pub fn run_corrupted(script: &Value, dir: &Path, corrupt: Corruption) -> Result<Run, String> {
    Ok(run_with(script, dir, Some(corrupt), &mut |_, _, _| Vec::new())?.0)
}

/// The run of [`run`], [`run_corrupted`] and [`run_inserting`], with the
/// operations it ran.
fn run_with(
    script: &Value,
    dir: &Path,
    corrupt: Option<Corruption>,
    insert: &mut Insert<'_>,
) -> Result<(Run, Vec<Value>), String> {
    purse_errors::set_separator(purse_errors::DAEMON_SEPARATOR);
    let s = script
        .as_object()
        .ok_or_else(|| fault("a script is an object"))?;
    if s.get("format").and_then(Value::as_str) != Some("purse-opscript 1") {
        return Err(fault("not a purse-opscript 1 script"));
    }
    for k in s.keys() {
        if !["format", "name", "setup", "export", "ops"].contains(&k.as_str()) {
            return Err(fault(format!("unknown script member {k:?}")));
        }
    }
    let setup = s
        .get("setup")
        .and_then(Value::as_object)
        .ok_or_else(|| fault("missing setup"))?;
    for k in setup.keys() {
        if ![
            "network",
            "seed",
            "xpub",
            "pubpass",
            "privpass",
            "rand",
            "clock",
            "ncpu",
            "chain_time",
        ]
        .contains(&k.as_str())
        {
            return Err(fault(format!("setup member {k:?} is not supported yet")));
        }
    }
    let get_str = |k: &str| -> Result<&str, String> {
        setup
            .get(k)
            .and_then(Value::as_str)
            .ok_or_else(|| fault(format!("setup.{k} must be a string")))
    };
    let chain = network(get_str("network")?)?;
    let txstore = TxStore::new(&chain).map_err(|e| fault(format!("TxStore::new: {e:?}")))?;
    let params = match chain.name {
        "mainnet" => dcroxide_chaincfg::mainnet_params(),
        "testnet3" => dcroxide_chaincfg::testnet3_params(),
        "simnet" => dcroxide_chaincfg::simnet_params(),
        _ => dcroxide_chaincfg::regnet_params(),
    };
    // The script's export options: the chain mode is read; the others
    // shape only Go's export and are ignored here, as before.
    let digest = match s.get("export") {
        None => false,
        Some(x) => {
            let o = x
                .as_object()
                .ok_or_else(|| fault("export must be an object"))?;
            match o.get("chain").and_then(Value::as_str) {
                None | Some("full") => false,
                Some("digest") => true,
                Some(m) => return Err(fault(format!("export.chain {m:?}"))),
            }
        }
    };
    // Go's setup: exactly one of a seed (Initialize) and an extended key
    // (InitializeWatchOnly): a key spec, neutered, or {"raw": string}
    // passed unparsed.
    let wallet_key = match (setup.get("seed"), setup.get("xpub")) {
        (Some(_), None) => WalletKey::Seed(unhex(get_str("seed")?)),
        (None, Some(x)) => match x.as_object().and_then(|o| o.get("raw")) {
            Some(raw) if x.as_object().is_some_and(|o| o.len() == 1) => WalletKey::Xpub(
                raw.as_str()
                    .ok_or_else(|| fault("setup.xpub.raw must be a string"))?
                    .as_bytes()
                    .to_vec(),
            ),
            _ => WalletKey::Xpub(key_spec(x, &chain, false)?.string().as_bytes().to_vec()),
        },
        _ => return Err(fault("setup needs exactly one of seed and xpub")),
    };
    let pub_pass = get_str("pubpass")?.as_bytes().to_vec();
    let priv_pass = get_str("privpass")?.as_bytes().to_vec();
    let rand_key = unhex(get_str("rand")?);
    let clock = setup
        .get("clock")
        .and_then(Value::as_i64)
        .ok_or_else(|| fault("setup.clock must be an integer"))?;
    let chain_time = match setup.get("chain_time") {
        None => clock,
        Some(v) => v
            .as_i64()
            .ok_or_else(|| fault("setup.chain_time must be an integer"))?,
    };
    // Go's setup.ncpu: 1 unless given, within 1 to 1024.
    let ncpu = match setup.get("ncpu") {
        None => 1,
        Some(v) => v
            .as_u64()
            .and_then(|n| usize::try_from(n).ok())
            .filter(|n| (1..=1024).contains(n))
            .ok_or_else(|| fault("setup.ncpu out of range"))?,
    };
    let rand_key: [u8; 32] = rand_key
        .try_into()
        .map_err(|_| fault("setup.rand must be 32 bytes of hex"))?;
    let rng = Arc::new(Mutex::new(dcroxide_crypto::rand::Prng::from_seed(rand_key)));

    std::fs::create_dir_all(dir).map_err(|e| fault(format!("create {}: {e}", dir.display())))?;
    let path = dir.join(purse_store::STORE_FILE_NAME);
    let store = Store::create(&path).map_err(|e| fault(format!("create store: {e}")))?;
    let drawn = Arc::new(AtomicU64::new(0));
    let mut create_rng = source(&rng, &drawn);
    // Go's setup: udb.Initialize or udb.InitializeWatchOnly, the address
    // manager and the transaction store in one transaction.
    let created = match &wallet_key {
        WalletKey::Seed(seed) => purse_udb::initialize(
            &store,
            &chain,
            seed,
            &pub_pass,
            &priv_pass,
            &mut *create_rng,
            &Limits::DEFAULT,
        ),
        WalletKey::Xpub(key) => purse_udb::initialize_watch_only(
            &store,
            &chain,
            key,
            &pub_pass,
            &mut *create_rng,
            &Limits::DEFAULT,
        ),
    };
    if let Err(e) = created {
        return Err(fault(format!(
            "setup: {}",
            e.render(purse_errors::DAEMON_SEPARATOR)
        )));
    }
    let mut runner = Runner {
        path,
        store: Some(Arc::new(store)),
        mgr: None,
        session: None,
        chain,
        pub_pass,
        priv_pass: match wallet_key {
            WalletKey::Seed(_) => Some(priv_pass),
            WalletKey::Xpub(_) => None,
        },
        acct_pass: BTreeMap::new(),
        ncpu,
        rng,
        drawn,
        clock,
        addrs: HashMap::new(),
        txstore,
        params,
        txs: HashMap::new(),
        blocks: HashMap::new(),
        chain_time,
        nonce: 0,
        digest,
        group_ops: None,
        checkpoints: Vec::new(),
        converted_live: false,
        op_index: 0,
        corrupt,
    };
    match runner.reopen()? {
        Ok(_) => {}
        Err(e) => {
            return Err(fault(format!(
                "setup: open: {}",
                e.render(purse_errors::DAEMON_SEPARATOR)
            )));
        }
    }
    // The wallet the creation entry point committed, before any operation
    // (a script without operations is otherwise checked only before its
    // final export).
    if let Some(store) = runner.store.as_ref() {
        let tx = store.read().map_err(|e| fault(format!("read: {e}")))?;
        consistent(&tx)
            .map_err(|e| format!("setup: the store fails the consistency checks: {e}"))?;
        tx.close().map_err(|e| fault(format!("close: {e}")))?;
    }

    let setup_drawn = runner.drawn.load(Ordering::Relaxed);
    let ops = s
        .get("ops")
        .and_then(Value::as_array)
        .ok_or_else(|| fault("missing ops"))?;
    let mut results = Vec::with_capacity(ops.len());
    let mut ran = Vec::with_capacity(ops.len());
    let mut inserted = std::collections::VecDeque::new();
    let mut ops = ops.iter();
    while let Some(raw) = inserted.pop_front().or_else(|| ops.next().cloned()) {
        let i = ran.len();
        runner.op_index = i;
        let before = runner.drawn.load(Ordering::Relaxed);
        let (name, r) = runner
            .op(&mut Cx::Top, &raw)
            .map_err(|e| format!("op {i}: {e}"))?;
        let drawn = runner.drawn.load(Ordering::Relaxed).saturating_sub(before);
        let mut rec = Map::new();
        rec.insert("i".to_owned(), json!(i));
        rec.insert("op".to_owned(), json!(name));
        match r {
            Ok(v) => rec.insert("ok".to_owned(), v),
            Err(e) => rec.insert("err".to_owned(), error_value(&e)),
        };
        if drawn != 0 {
            rec.insert("drawn".to_owned(), json!(drawn));
        }
        if let Some(members) = runner.group_ops.take() {
            rec.insert("ops".to_owned(), Value::Array(members));
        }
        results.push(Value::Object(rec));
        if let Some(store) = runner.store.as_ref() {
            if let Some(c) = runner.corrupt.filter(|c| c.op == i && c.member.is_none()) {
                store
                    .update(|tx| (c.edit)(tx))
                    .map_err(|e| fault(format!("op {i}: the test's edit: {e}")))?;
            }
            // After a group, this checks the state its transaction left,
            // committed or rolled back; its members were checked inside
            // it (`groups.rs`).
            let tx = store.read().map_err(|e| fault(format!("read: {e}")))?;
            consistent(&tx).map_err(|e| {
                format!("op {i} ({name}): the store fails the consistency checks: {e}")
            })?;
            tx.close().map_err(|e| fault(format!("close: {e}")))?;
        }
        ran.push(raw);
        let next = inserted.front().or_else(|| ops.as_slice().first());
        let more = insert(&ran, &results, next);
        inserted.extend(more);
    }

    if runner.session.is_some() {
        return Err(fault(
            "the script ends with a wallet session open (wallet.close missing)",
        ));
    }
    let text = runner.export_now("final export")?;
    drop(runner.mgr.take());
    if let Some(s) = runner.store.take() {
        close_store(s)?;
    }
    let run = Run {
        results,
        export: text,
        checkpoints: runner.checkpoints,
        setup_drawn,
    };
    Ok((run, ran))
}

/// Closes the runner's store, which no wallet session holds any more.
fn close_store(s: Arc<Store>) -> Result<(), String> {
    Arc::try_unwrap(s)
        .map_err(|_| fault("close store: a wallet session still holds it"))?
        .close()
        .map_err(|e| fault(format!("close store: {e}")))
}

/// What the setup creates the wallet from.
enum WalletKey {
    /// A seed: `Initialize`.
    Seed(Vec<u8>),
    /// An extended key's string: `InitializeWatchOnly`.
    Xpub(Vec<u8>),
}

/// The error of the creating transaction.
enum RunErr {
    Store(purse_store::Error),
    Udb(AnyError),
}

impl From<purse_store::Error> for RunErr {
    fn from(e: purse_store::Error) -> Self {
        RunErr::Store(e)
    }
}
