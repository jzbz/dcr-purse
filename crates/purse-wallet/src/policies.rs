// Copyright (c) 2015-2025 The Decred developers
// Copyright (c) 2026 The dcr-purse developers
// Use of this source code is governed by an ISC license that can be found in
// the LICENSE file.

//! Consensus agenda choices, vote bits, cached treasury spends, and treasury
//! vote policies (`wallet/wallet.go:248-761`).

use std::collections::BTreeMap;
use std::sync::{MutexGuard, PoisonError};

use dcroxide_chaincfg::{ConsensusDeployment, Params};
use dcroxide_chainhash::Hash;
use dcroxide_dcrjson::gojson::go_quote;
use dcroxide_wire::{CurrencyNet, MsgTx};
use purse_chain::TESTNET2_NET;
use purse_errors::{AnyError, Kind, Op, e};
use purse_store::{Hash32, VspTSpendKey, VspTreasuryKey};
use purse_udb::agendas::{
    default_agenda_preference, set_default_agenda_preference, set_ticket_agenda_preference,
    ticket_agenda_preference,
};
use purse_udb::treasury::{
    TREASURY_VOTE_INVALID, TREASURY_VOTE_NO, TREASURY_VOTE_YES, set_treasury_key_policy,
    set_tspend_policy, set_vsp_treasury_key_policy, set_vsp_tspend_policy, treasury_key_policies,
    tspend_policies, vsp_treasury_key_policies, vsp_tspend_policies,
};
use purse_udb::txstore::TxRead;

use crate::wallet::Wallet;

/// Compressed secp256k1 public key byte length (dcrd `secp256k1.PubKeyBytesLenCompressed`).
const PUBKEY_BYTES_LEN_COMPRESSED: usize = 33;
/// Byte offset of the Politeia key inside a TSpend `SignatureScript` (`wallet/wallet.go:615`).
const TSPEND_PIKEY_OFFSET: usize = 66;

fn wrap(op: Op) -> impl Fn(AnyError) -> AnyError {
    move |err| e!(op.clone(), err).into()
}

/// Go's `stake.VoteBits`: the 16-bit vote bits and version-prefixed extended
/// vote bits.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct VoteBits {
    /// Primary 16-bit vote bits (bit 0 = previous block valid).
    pub bits: u16,
    /// Extended vote bits (4-byte little-endian vote version by default).
    pub extended_bits: Vec<u8>,
}

/// Go's `wallet.TreasuryKeyPolicy` (`wallet/wallet.go:633-637`): voting policy
/// for treasury spends signed by a Politeia key, optionally scoped to one VSP
/// ticket.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TreasuryKeyPolicy {
    /// Politeia public key bytes.
    pub pi_key: Vec<u8>,
    /// `None` for wallet-wide policies; `Some(ticket)` for per-ticket VSP
    /// policies.
    pub ticket: Option<Hash>,
    /// Policy byte (`TREASURY_VOTE_YES` / `TREASURY_VOTE_NO`).
    pub policy: u8,
}

/// In-memory cache of vote bits, cached tspends, and treasury policies
/// guarded by `Wallet::stake_settings` (Go's `stakeSettingsLock`).
#[derive(Clone, Debug)]
pub(crate) struct StakeSettings {
    pub(crate) default_vote_bits: VoteBits,
    pub(crate) tspends: BTreeMap<Hash, MsgTx>,
    pub(crate) tspend_policy: BTreeMap<Hash, u8>,
    pub(crate) tspend_key_policy: BTreeMap<Vec<u8>, u8>,
    pub(crate) vsp_tspend_policy: BTreeMap<VspTSpendKey, u8>,
    pub(crate) vsp_tspend_key_policy: BTreeMap<VspTreasuryKey, u8>,
}

/// Go's `voteVersion` (`wallet/wallet.go:291-304`): returns the stake vote
/// version supported by this wallet for `params.net`.
pub fn vote_version(params: &Params) -> u32 {
    match params.net {
        CurrencyNet::MAIN_NET => 11,
        TESTNET2_NET => 6,
        CurrencyNet::TEST_NET3 | CurrencyNet::SIM_NET => 12,
        _ => 1,
    }
}

/// Go's `CurrentAgendas` (`wallet/wallet.go:308-314`): returns the current
/// stake version for `params` and the slice of consensus deployments defined
/// for that version.
pub fn current_agendas(params: &Params) -> (u32, &[ConsensusDeployment]) {
    let version = vote_version(params);
    let agendas = params
        .deployments
        .iter()
        .find(|(v, _)| *v == version)
        .map_or(&[][..], |(_, list)| list.as_slice());
    (version, agendas)
}

pub(crate) fn read_db_vote_bits(
    params: &Params,
    r: &mut (impl TxRead + ?Sized),
) -> Result<VoteBits, AnyError> {
    let (version, deployments) = current_agendas(params);
    let mut vb = VoteBits {
        bits: 0x0001,
        extended_bits: version.to_le_bytes().to_vec(),
    };
    if deployments.is_empty() {
        return Ok(vb);
    }
    for d in deployments {
        let choice_id = default_agenda_preference(r, version, d.vote.id.as_bytes())?;
        if choice_id.is_empty() {
            continue;
        }
        if let Some(choice) = d
            .vote
            .choices
            .iter()
            .find(|c| c.id.as_bytes() == choice_id.as_slice())
        {
            vb.bits |= choice.bits;
        }
    }
    Ok(vb)
}

pub(crate) fn read_db_ticket_vote_bits(
    params: &Params,
    r: &mut (impl TxRead + ?Sized),
    ticket_hash: &Hash,
) -> Result<(VoteBits, bool), AnyError> {
    let (version, deployments) = current_agendas(params);
    let mut tvb = VoteBits {
        bits: 0x0001,
        extended_bits: version.to_le_bytes().to_vec(),
    };
    if deployments.is_empty() {
        return Ok((tvb, false));
    }
    let mut has_saved_prefs = false;
    let ticket32 = Hash32(ticket_hash.0);
    for d in deployments {
        let choice_id = ticket_agenda_preference(r, &ticket32, version, d.vote.id.as_bytes())?;
        if choice_id.is_empty() {
            continue;
        }
        has_saved_prefs = true;
        if let Some(choice) = d
            .vote
            .choices
            .iter()
            .find(|c| c.id.as_bytes() == choice_id.as_slice())
        {
            tvb.bits |= choice.bits;
        }
    }
    Ok((tvb, has_saved_prefs))
}

pub(crate) fn load_stake_settings(
    params: &Params,
    r: &mut (impl TxRead + ?Sized),
) -> Result<StakeSettings, AnyError> {
    let default_vote_bits = read_db_vote_bits(params, r)?;
    let tspend_policy = tspend_policies(r)?
        .into_iter()
        .map(|(h, p)| (Hash(h.0), p))
        .collect();
    let vsp_tspend_policy = vsp_tspend_policies(r)?.into_iter().collect();
    let tspend_key_policy = treasury_key_policies(r)?.into_iter().collect();
    let vsp_tspend_key_policy = vsp_treasury_key_policies(r)?.into_iter().collect();
    Ok(StakeSettings {
        default_vote_bits,
        tspends: BTreeMap::new(),
        tspend_policy,
        tspend_key_policy,
        vsp_tspend_policy,
        vsp_tspend_key_policy,
    })
}

fn validate_treasury_policy(policy: u8) -> Result<(), AnyError> {
    match policy {
        TREASURY_VOTE_INVALID | TREASURY_VOTE_NO | TREASURY_VOTE_YES => Ok(()),
        _ => Err(e!(
            Kind::Invalid,
            format!("invalid treasury vote policy {policy:#x}")
        )
        .into()),
    }
}

impl Wallet {
    pub(crate) fn stake_settings_lock(&self) -> MutexGuard<'_, StakeSettings> {
        self.stake_settings
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
    }

    /// Go's `IsTSpendCached` (`wallet/wallet.go:249-256`).
    pub fn is_tspend_cached(&self, hash: &Hash) -> bool {
        self.stake_settings_lock().tspends.contains_key(hash)
    }

    /// Go's `AddTSpend` (`wallet/wallet.go:259-270`): caches a tspend
    /// transaction by its tx hash.
    ///
    /// # Errors
    ///
    /// Returns `"tspend already cached"` if `tx` is already cached.
    pub fn add_tspend(&self, tx: MsgTx) -> Result<(), AnyError> {
        let hash = tx.tx_hash();
        let mut settings = self.stake_settings_lock();
        if settings.tspends.contains_key(&hash) {
            return Err(e!("tspend already cached").into());
        }
        settings.tspends.insert(hash, tx);
        Ok(())
    }

    /// Go's `GetAllTSpends` (`wallet/wallet.go:274-289`): culls expired cached
    /// tspends (`tip_height as u32 > tx.expiry`) and returns the remaining
    /// cached tspends in deterministic tx-hash order (ADR-0012 Rule 3(a)).
    pub fn get_all_tspends(&self) -> Vec<MsgTx> {
        let (_, height) = self.main_chain_tip();
        let height_u32 = height as u32;
        let mut settings = self.stake_settings_lock();
        settings.tspends.retain(|_, tx| height_u32 <= tx.expiry);
        settings.tspends.values().cloned().collect()
    }

    /// Go's `VoteBits` (`wallet/wallet.go:401-406`): returns the cached
    /// default vote bits.
    pub fn vote_bits(&self) -> VoteBits {
        self.stake_settings_lock().default_vote_bits.clone()
    }

    /// Go's `AgendaChoices` (`wallet/wallet.go:412-469`): returns choice IDs
    /// for every agenda of the active stake version and the combined 16-bit
    /// vote bits.
    ///
    /// When `ticket_hash` is `Some` and the ticket has no per-ticket saved
    /// preferences, falls back to the wallet's default choices.
    ///
    /// # Errors
    ///
    /// Returns `Kind::NotExist` (`ticket not found`, unwrapped as in Go) if
    /// `ticket_hash` is not owned by the wallet, or wraps store errors in
    /// `wallet.AgendaChoices`.
    pub fn agenda_choices(
        &self,
        ticket_hash: Option<&Hash>,
    ) -> Result<(BTreeMap<String, String>, u16), AnyError> {
        const OP: Op = Op::new("wallet.AgendaChoices");
        let (version, deployments) = current_agendas(self.chain_params());
        if deployments.is_empty() {
            return Ok((BTreeMap::new(), 0));
        }

        let mut choices = BTreeMap::new();
        for d in deployments {
            choices.insert(d.vote.id.to_string(), "abstain".to_string());
        }

        let mut own_ticket = false;
        let mut has_saved_prefs = false;
        let mut vote_bits: u16 = 1;

        self.store()
            .view(|tx| -> Result<_, AnyError> {
                let mut r = tx;
                if let Some(th) = ticket_hash {
                    own_ticket = self.tx_store().own_ticket(&mut r, &Hash32(th.0))?;
                    if !own_ticket {
                        return Ok(());
                    }
                }
                for d in deployments {
                    let agenda = &d.vote;
                    let choice_bytes = match ticket_hash {
                        None => default_agenda_preference(&mut r, version, agenda.id.as_bytes())?,
                        Some(th) => ticket_agenda_preference(
                            &mut r,
                            &Hash32(th.0),
                            version,
                            agenda.id.as_bytes(),
                        )?,
                    };
                    if choice_bytes.is_empty() {
                        continue;
                    }
                    has_saved_prefs = true;
                    let choice_str = String::from_utf8_lossy(&choice_bytes).into_owned();
                    if let Some(c) = agenda.choices.iter().find(|c| c.id == choice_str) {
                        vote_bits |= c.bits;
                    }
                    choices.insert(agenda.id.to_string(), choice_str);
                }
                Ok(())
            })
            .map_err(wrap(OP))?;

        if ticket_hash.is_some() && !own_ticket {
            return Err(e!(Kind::NotExist, "ticket not found").into());
        }
        if ticket_hash.is_some() && !has_saved_prefs {
            return self.agenda_choices(None);
        }
        Ok((choices, vote_bits))
    }

    /// Go's `SetAgendaChoices` (`wallet/wallet.go:476-567`): validates and
    /// persists choices for the active stake version, either wallet-wide
    /// (`ticket_hash == None`) or for a single owned ticket, updating the
    /// cached default vote bits on commit.
    ///
    /// # Errors
    ///
    /// Matches Go: unwrapped `"no agendas to set for this network"` when the
    /// active stake version defines no agendas; unwrapped `Kind::NotExist`
    /// (`ticket not found`) for an unknown ticket; `Kind::Invalid` wrapped in
    /// `wallet.SetAgendaChoices` for unknown agenda or choice IDs.
    pub fn set_agenda_choices(
        &self,
        ticket_hash: Option<&Hash>,
        choices: &BTreeMap<String, String>,
    ) -> Result<u16, AnyError> {
        const OP: Op = Op::new("wallet.SetAgendaChoices");
        let (version, deployments) = current_agendas(self.chain_params());
        if deployments.is_empty() {
            return Err(e!("no agendas to set for this network").into());
        }

        if let Some(th) = ticket_hash {
            let own_ticket = self
                .store()
                .view(|tx| -> Result<_, AnyError> {
                    let mut r = tx;
                    self.tx_store().own_ticket(&mut r, &Hash32(th.0))
                })
                .map_err(wrap(OP))?;
            if !own_ticket {
                return Err(e!(Kind::NotExist, "ticket not found").into());
            }
        }

        let mut applied: Vec<(u16, u16)> = Vec::with_capacity(choices.len());
        let mut vote_bits: u16 = 0;

        self.store()
            .update(|tx| -> Result<_, AnyError> {
                for (agenda_id, choice_id) in choices {
                    let Some(matching_agenda) = deployments
                        .iter()
                        .map(|d| &d.vote)
                        .find(|v| v.id == agenda_id)
                    else {
                        return Err(e!(
                            Kind::Invalid,
                            format!("no agenda with ID {}", go_quote(agenda_id))
                        )
                        .into());
                    };
                    let Some(matching_choice) =
                        matching_agenda.choices.iter().find(|c| c.id == choice_id)
                    else {
                        return Err(e!(
                            Kind::Invalid,
                            format!(
                                "agenda {} has no choice ID {}",
                                go_quote(agenda_id),
                                go_quote(choice_id)
                            )
                        )
                        .into());
                    };

                    match ticket_hash {
                        None => set_default_agenda_preference(
                            tx,
                            version,
                            agenda_id.as_bytes(),
                            choice_id.as_bytes(),
                        )?,
                        Some(th) => set_ticket_agenda_preference(
                            tx,
                            &Hash32(th.0),
                            version,
                            agenda_id.as_bytes(),
                            choice_id.as_bytes(),
                        )?,
                    }
                    applied.push((matching_agenda.mask, matching_choice.bits));

                    if let Some(th) = ticket_hash {
                        let (tvb, _) = read_db_ticket_vote_bits(self.chain_params(), tx, th)?;
                        vote_bits = tvb.bits;
                    }
                }
                Ok(())
            })
            .map_err(wrap(OP))?;

        if ticket_hash.is_none() {
            let mut settings = self.stake_settings_lock();
            for (mask, bits) in applied {
                settings.default_vote_bits.bits &= !mask;
                settings.default_vote_bits.bits |= bits;
            }
            vote_bits = settings.default_vote_bits.bits;
        }

        Ok(vote_bits)
    }

    /// Go's `TreasuryKeyPolicy` (`wallet/wallet.go:572-584`): returns the
    /// policy byte (`0` / `TREASURY_VOTE_INVALID` if unset).
    pub fn treasury_key_policy(&self, pikey: &[u8], ticket: Option<&Hash>) -> u8 {
        let settings = self.stake_settings_lock();
        if let Some(th) = ticket {
            return settings
                .vsp_tspend_key_policy
                .get(&VspTreasuryKey {
                    ticket: Hash32(th.0),
                    pikey: pikey.to_vec(),
                })
                .copied()
                .unwrap_or(TREASURY_VOTE_INVALID);
        }
        settings
            .tspend_key_policy
            .get(pikey)
            .copied()
            .unwrap_or(TREASURY_VOTE_INVALID)
    }

    /// Go's `TSpendPolicy` (`wallet/wallet.go:591-628`): returns the policy
    /// for `tspend_hash`, falling back from per-ticket tspend policy ->
    /// wallet-wide tspend policy -> cached tspend's Pi-key policy (per-ticket
    /// then wallet-wide) -> `0` (`TREASURY_VOTE_INVALID`).
    pub fn tspend_policy(&self, tspend_hash: &Hash, ticket_hash: Option<&Hash>) -> u8 {
        let settings = self.stake_settings_lock();
        if let Some(th) = ticket_hash
            && let Some(&policy) = settings.vsp_tspend_policy.get(&VspTSpendKey {
                ticket: Hash32(th.0),
                tspend: Hash32(tspend_hash.0),
            })
        {
            return policy;
        }
        if let Some(&policy) = settings.tspend_policy.get(tspend_hash) {
            return policy;
        }

        let Some(tspend) = settings.tspends.get(tspend_hash) else {
            return TREASURY_VOTE_INVALID;
        };
        let Some(tx_in) = tspend.tx_in.first() else {
            return TREASURY_VOTE_INVALID;
        };
        let Some(pikey) = tx_in
            .signature_script
            .get(TSPEND_PIKEY_OFFSET..TSPEND_PIKEY_OFFSET + PUBKEY_BYTES_LEN_COMPRESSED)
        else {
            return TREASURY_VOTE_INVALID;
        };

        if let Some(th) = ticket_hash
            && let Some(&policy) = settings.vsp_tspend_key_policy.get(&VspTreasuryKey {
                ticket: Hash32(th.0),
                pikey: pikey.to_vec(),
            })
        {
            return policy;
        }
        settings
            .tspend_key_policy
            .get(pikey)
            .copied()
            .unwrap_or(TREASURY_VOTE_INVALID)
    }

    /// Go's `TreasuryKeyPolicies` (`wallet/wallet.go:640-661`): returns all
    /// configured treasury-key policies in deterministic key order (wallet-wide
    /// first sorted by `pi_key`, then per-ticket sorted by `(ticket, pi_key)`).
    pub fn treasury_key_policies(&self) -> Vec<TreasuryKeyPolicy> {
        let settings = self.stake_settings_lock();
        let mut policies = Vec::with_capacity(
            settings
                .tspend_key_policy
                .len()
                .saturating_add(settings.vsp_tspend_key_policy.len()),
        );
        for (pikey, &policy) in &settings.tspend_key_policy {
            policies.push(TreasuryKeyPolicy {
                pi_key: pikey.clone(),
                ticket: None,
                policy,
            });
        }
        for (k, &policy) in &settings.vsp_tspend_key_policy {
            policies.push(TreasuryKeyPolicy {
                pi_key: k.pikey.clone(),
                ticket: Some(Hash(k.ticket.0)),
                policy,
            });
        }
        policies
    }

    /// Go's `SetTreasuryKeyPolicy` (`wallet/wallet.go:666-711`): validates
    /// `policy`, writes to the store, and updates the in-memory cache.
    ///
    /// # Errors
    ///
    /// Returns `Kind::Invalid` (`invalid treasury vote policy ...`) for policy
    /// bytes other than 0, 1, or 2, or propagates store errors unwrapped.
    pub fn set_treasury_key_policy(
        &self,
        pikey: &[u8],
        policy: u8,
        ticket_hash: Option<&Hash>,
    ) -> Result<(), AnyError> {
        validate_treasury_policy(policy)?;

        let mut settings = self.stake_settings_lock();
        self.store().update(|tx| -> Result<_, AnyError> {
            match ticket_hash {
                Some(th) => set_vsp_treasury_key_policy(tx, &Hash32(th.0), pikey, policy),
                None => set_treasury_key_policy(tx, pikey, policy),
            }
        })?;

        if let Some(th) = ticket_hash {
            let k = VspTreasuryKey {
                ticket: Hash32(th.0),
                pikey: pikey.to_vec(),
            };
            if policy == TREASURY_VOTE_INVALID {
                settings.vsp_tspend_key_policy.remove(&k);
            } else {
                settings.vsp_tspend_key_policy.insert(k, policy);
            }
        } else if policy == TREASURY_VOTE_INVALID {
            settings.tspend_key_policy.remove(pikey);
        } else {
            settings.tspend_key_policy.insert(pikey.to_vec(), policy);
        }
        Ok(())
    }

    /// Go's `SetTSpendPolicy` (`wallet/wallet.go:716-761`): validates `policy`,
    /// writes to the store, and updates the in-memory cache.
    ///
    /// # Errors
    ///
    /// Returns `Kind::Invalid` (`invalid treasury vote policy ...`) for policy
    /// bytes other than 0, 1, or 2, or propagates store errors unwrapped.
    pub fn set_tspend_policy(
        &self,
        tspend_hash: &Hash,
        policy: u8,
        ticket_hash: Option<&Hash>,
    ) -> Result<(), AnyError> {
        validate_treasury_policy(policy)?;

        let mut settings = self.stake_settings_lock();
        self.store().update(|tx| -> Result<_, AnyError> {
            match ticket_hash {
                Some(th) => {
                    set_vsp_tspend_policy(tx, &Hash32(th.0), &Hash32(tspend_hash.0), policy)
                }
                None => set_tspend_policy(tx, &Hash32(tspend_hash.0), policy),
            }
        })?;

        if let Some(th) = ticket_hash {
            let k = VspTSpendKey {
                ticket: Hash32(th.0),
                tspend: Hash32(tspend_hash.0),
            };
            if policy == TREASURY_VOTE_INVALID {
                settings.vsp_tspend_policy.remove(&k);
            } else {
                settings.vsp_tspend_policy.insert(k, policy);
            }
        } else if policy == TREASURY_VOTE_INVALID {
            settings.tspend_policy.remove(tspend_hash);
        } else {
            settings.tspend_policy.insert(*tspend_hash, policy);
        }
        Ok(())
    }
}
