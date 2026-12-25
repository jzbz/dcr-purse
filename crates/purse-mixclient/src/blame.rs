// Copyright (c) 2026 The dcr-purse developers
// Copyright (c) 2023-2026 The Decred developers
// Use of this source code is governed by an ISC license that can be found in
// the LICENSE file.

//! StakeShuffle blame assignment and cryptographic verification of revealed
//! secrets (`dcrd/mixing@v0.7.5/mixclient/blame.go`, Spec 12 §5.12).

use std::collections::{HashMap, HashSet};
use std::fmt;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Mutex, PoisonError};

use dcroxide_chainhash::Hash;
use dcroxide_dcrec::secp256k1::PublicKey;
use dcroxide_mixing::{
    ChaCha20Prng, FieldInt, MixMessage, SEED_SIZE, dc_mix, in_field_be_bytes, sr_mix, sr_mix_pads,
};
use dcroxide_wire::{
    MsgMixCiphertexts, MsgMixDCNet, MsgMixKeyExchange, MsgMixPairReq, MsgMixSecrets,
    MsgMixSlotReserve,
};
use purse_logging::SubsystemLogger;

use crate::coinjoin::secrets_commitment;
use crate::keyagreement::{KeyAgreementError, Kx, PqCiphertext, PqPublicKey};

/// Set of peer identities blamed for misbehavior or timeout during a mix run
/// (`mixclient/blame.go:34-51`).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct BlamedIdentities(pub Vec<[u8; 33]>);

impl BlamedIdentities {
    /// Whether no peers were blamed.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    /// Number of blamed entries (preserving duplicates for Quirk `Q28` count
    /// parity with Go).
    #[must_use]
    pub fn len(&self) -> usize {
        self.0.len()
    }
}

impl fmt::Display for BlamedIdentities {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("blamed peers [")?;
        for (i, id) in self.0.iter().enumerate() {
            if i != 0 {
                f.write_str(" ")?;
            }
            for b in id {
                write!(f, "{b:02x}")?;
            }
        }
        f.write_str("]")
    }
}

impl std::error::Error for BlamedIdentities {}

/// Stage that timed out waiting for peer messages (`mixclient/client.go:67-72`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum TimeoutStage {
    Ct,
    Sr,
    Dc,
    Cm,
}

impl TimeoutStage {
    pub(crate) fn label(self) -> &'static str {
        match self {
            Self::Ct => "CT",
            Self::Sr => "SR",
            Self::Dc => "DC",
            Self::Cm => "CM",
        }
    }
}

/// Snapshot of one peer's messages needed for cryptographic blame verification.
pub(crate) struct BlamePeerSnapshot<'a> {
    pub(crate) id: [u8; 33],
    pub(crate) my_vk: u32,
    pub(crate) pr: &'a MsgMixPairReq,
    pub(crate) ke: Option<&'a MsgMixKeyExchange>,
    pub(crate) ct: Option<&'a MsgMixCiphertexts>,
    pub(crate) sr: Option<&'a MsgMixSlotReserve>,
    pub(crate) dc: Option<&'a MsgMixDCNet>,
    pub(crate) rs: Option<&'a MsgMixSecrets>,
}

/// Outcome of cryptographic blame verification (`blame.go:138-493`).
#[derive(Debug)]
pub(crate) enum BlameOutcome {
    /// One or more peers were deterministically blamed.
    Blamed(BlamedIdentities),
    /// All checks passed and no peer could be blamed (unexpected).
    Failed(String),
}

/// Check that an SR message's `dc_mix` matrix has exact dimensions
/// `mcount × mtot` (`mixclient/client.go:1489-1499`).
#[must_use]
pub(crate) fn has_sr_mix_dimensions(mix: &[Vec<Vec<u8>>], mcount: u32, mtot: u32) -> bool {
    if mix.len() != mcount as usize {
        return false;
    }
    for vec in mix {
        if vec.len() != mtot as usize {
            return false;
        }
    }
    true
}

/// Unreduced big-endian comparison of a canonical `FieldInt` against raw wire
/// bytes (`blame.go:391`, Spec 12 Quirk `Q35`): any wire value `>= F` fails to
/// match a canonical residue `< F`.
#[must_use]
fn field_int_eq_wire_bytes(expected: FieldInt, raw: &[u8]) -> bool {
    if !in_field_be_bytes(raw) {
        return false;
    }
    FieldInt::from_be_bytes(raw) == expected
}

/// Format bytes as lower-case hex for `MIXC` debug logs.
pub(crate) fn hex_bytes(bytes: &[u8]) -> String {
    let mut s = String::with_capacity(bytes.len().saturating_mul(2));
    for &b in bytes {
        use std::fmt::Write as _;
        let _ = write!(s, "{b:02x}");
    }
    s
}

/// Log a session-scoped debug message if `logger` is present.
pub(crate) fn log_session_debug(
    logger: Option<&SubsystemLogger>,
    sid: &[u8; 32],
    run_idx: usize,
    msg: &str,
) {
    if let Some(l) = logger {
        l.debug(&format!("sid={}/{run_idx} {msg}", hex_bytes(sid)));
    }
}

/// Log a session-scoped info message if `logger` is present.
pub(crate) fn log_session_info(
    logger: Option<&SubsystemLogger>,
    sid: &[u8; 32],
    run_idx: usize,
    msg: &str,
) {
    if let Some(l) = logger {
        l.info(&format!("sid={}/{run_idx} {msg}", hex_bytes(sid)));
    }
}

/// Log a session-scoped warning message if `logger` is present.
pub(crate) fn log_session_warn(
    logger: Option<&SubsystemLogger>,
    sid: &[u8; 32],
    run_idx: usize,
    msg: &str,
) {
    if let Some(l) = logger {
        l.warn(&format!("sid={}/{run_idx} {msg}", hex_bytes(sid)));
    }
}

/// Log a session-scoped error message if `logger` is present.
pub(crate) fn log_session_error(
    logger: Option<&SubsystemLogger>,
    sid: &[u8; 32],
    run_idx: usize,
    msg: &str,
) {
    if let Some(l) = logger {
        l.error(&format!("sid={}/{run_idx} {msg}", hex_bytes(sid)));
    }
}

/// Verify revealed secrets from every peer in session order and assign blame
/// (`dcrd/mixing@v0.7.5/mixclient/blame.go:130-493`).
///
/// Precondition: every peer in `peers` has `rs.is_some()` (RS timeout is
/// handled before calling this function, matching `blame.go:116-129`).
pub(crate) fn verify_revealed_secrets(
    sid: [u8; 32],
    run_idx: usize,
    mtot: u32,
    mcounts: &[u32],
    roots: &[FieldInt],
    peers: &[BlamePeerSnapshot<'_>],
    logger: Option<&SubsystemLogger>,
) -> BlameOutcome {
    let mut blamed: Vec<[u8; 33]> = Vec::new();
    let n = peers.len();

    // Stage 1: Verify KE presence, secrets commitment, seed size, SR in-field,
    // PRNG -> KX derivation, ECDH/PQPK match, and SR/DC message counts.
    let mut starts: Vec<u32> = Vec::with_capacity(n);
    let mut ecdh_pubs: Vec<PublicKey> = Vec::with_capacity(n);
    let mut pq_pubs: Vec<PqPublicKey> = Vec::with_capacity(n);
    let mut recovered_prngs: Vec<Option<ChaCha20Prng>> = Vec::with_capacity(n);
    let mut recovered_kxs: Vec<Option<Kx>> = Vec::with_capacity(n);
    let mut peer_sr_msgs: Vec<Vec<FieldInt>> = Vec::with_capacity(n);
    let mut peer_dc_msgs: Vec<Vec<[u8; 20]>> = Vec::with_capacity(n);
    let mut start: u32 = 0;

    'ke_loop: for p in peers {
        recovered_prngs.push(None);
        recovered_kxs.push(None);
        peer_sr_msgs.push(Vec::new());
        peer_dc_msgs.push(Vec::new());
        let slot_idx = recovered_kxs.len().saturating_sub(1);

        let Some(ke) = p.ke else {
            log_session_debug(
                logger,
                &sid,
                run_idx,
                &format!("blaming {} for missing messages", hex_bytes(&p.id)),
            );
            blamed.push(p.id);
            continue;
        };
        let Some(rs) = p.rs else {
            blamed.push(p.id);
            continue;
        };

        // Blame when revealed secrets do not match KE commitment.
        let cm = secrets_commitment(
            rs.identity,
            rs.session_id,
            rs.run,
            rs.seed,
            rs.slot_reserve_msgs.clone(),
            rs.dc_net_msgs.clone(),
        );
        if cm.0 != ke.commitment {
            log_session_debug(
                logger,
                &sid,
                run_idx,
                &format!(
                    "blaming {} for false commitment, got {} want {}",
                    hex_bytes(&p.id),
                    hex_bytes(&cm.0),
                    hex_bytes(&ke.commitment)
                ),
            );
            blamed.push(p.id);
            continue;
        }

        // Blame peers with seed length != 32 (fixed-size array in wire struct,
        // checked explicitly for symmetry with blame.go:219).
        if rs.seed.len() != SEED_SIZE {
            log_session_debug(
                logger,
                &sid,
                run_idx,
                &format!(
                    "blaming {} for bad seed size in RS message",
                    hex_bytes(&p.id)
                ),
            );
            blamed.push(p.id);
            continue;
        }

        // Blame peers with any SR message outside F.
        for m in &rs.slot_reserve_msgs {
            if !in_field_be_bytes(m) {
                log_session_debug(
                    logger,
                    &sid,
                    run_idx,
                    &format!("blaming {} for SR message outside field", hex_bytes(&p.id)),
                );
                blamed.push(p.id);
                continue 'ke_loop;
            }
        }

        // Recover PRNG (run == 0 per Q1) and KX.
        let mut prng = ChaCha20Prng::new(&rs.seed, 0);
        let kx = match Kx::from_prng(&mut prng) {
            Ok(kx) => kx,
            Err(_) => {
                log_session_debug(
                    logger,
                    &sid,
                    run_idx,
                    &format!("blaming {} for bad KX", hex_bytes(&p.id)),
                );
                blamed.push(p.id);
                continue;
            }
        };

        // Blame when published ECDH or PQ public keys differ from recovered PRNG.
        if ke.ecdh != kx.ecdh_public_key.serialize_compressed() || ke.pqpk != *kx.pq_public_key {
            log_session_debug(
                logger,
                &sid,
                run_idx,
                &format!(
                    "blaming {} for KE public keys not derived from their PRNG",
                    hex_bytes(&p.id)
                ),
            );
            blamed.push(p.id);
            continue 'ke_loop;
        }

        let Ok(published_ecdh) = PublicKey::parse(&ke.ecdh) else {
            log_session_debug(
                logger,
                &sid,
                run_idx,
                &format!("blaming {} for unparsable pubkey", hex_bytes(&p.id)),
            );
            blamed.push(p.id);
            continue;
        };

        ecdh_pubs.push(published_ecdh);
        pq_pubs.push(ke.pqpk);

        let mcount = p.pr.message_count;
        starts.push(start);
        start = start.saturating_add(mcount);

        if rs.slot_reserve_msgs.len() != mcount as usize || rs.dc_net_msgs.len() != mcount as usize
        {
            log_session_debug(
                logger,
                &sid,
                run_idx,
                &format!("blaming {} for bad message count", hex_bytes(&p.id)),
            );
            blamed.push(p.id);
            continue;
        }

        peer_sr_msgs[slot_idx] = rs
            .slot_reserve_msgs
            .iter()
            .map(|b| FieldInt::from_be_bytes(b))
            .collect();
        peer_dc_msgs[slot_idx] = rs.dc_net_msgs.clone();
        recovered_prngs[slot_idx] = Some(prng);
        recovered_kxs[slot_idx] = Some(kx);
    }
    if !blamed.is_empty() {
        return BlameOutcome::Blamed(BlamedIdentities(blamed));
    }

    // Stage 2: Recreate shared keys and ciphertexts from each peer's PRNG in
    // parallel across available cores (fallible `spawn_scoped` with inline
    // caller fallback).
    let pq_pub_refs: Vec<&PqPublicKey> = pq_pubs.iter().collect();
    let mut kx_prng_slots: Vec<Mutex<Option<(Kx, ChaCha20Prng)>>> = recovered_kxs
        .into_iter()
        .zip(recovered_prngs)
        .map(|(kx, prng)| {
            Mutex::new(Some((
                kx.expect("all peers passed stage 1"),
                prng.expect("all peers passed stage 1"),
            )))
        })
        .collect();
    type EncapSlot = Option<Result<Vec<PqCiphertext>, ()>>;
    let encap_results: Vec<Mutex<EncapSlot>> = (0..n).map(|_| Mutex::new(None)).collect();
    {
        let workers = std::thread::available_parallelism()
            .map(std::num::NonZeroUsize::get)
            .unwrap_or(1)
            .min(n.max(1))
            .clamp(1, 8);
        let next_peer = AtomicUsize::new(0);
        let pq_refs = &pq_pub_refs;
        let slots_ref = &kx_prng_slots;
        let out_ref = &encap_results;
        let work = || {
            loop {
                let idx = next_peer.fetch_add(1, Ordering::Relaxed);
                if idx >= n {
                    break;
                }
                let mut pair = slots_ref[idx]
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner);
                let Some((ref mut kx, ref mut prng)) = *pair else {
                    continue;
                };
                let res = kx.encapsulate_prng(prng, pq_refs).map_err(|_| ());
                *out_ref[idx].lock().unwrap_or_else(PoisonError::into_inner) = Some(res);
            }
        };
        if workers <= 1 || n < 2 {
            work();
        } else {
            std::thread::scope(|scope| {
                for _ in 1..workers {
                    let _ = std::thread::Builder::new()
                        .name("mix-blame-encap".into())
                        .spawn_scoped(scope, work);
                }
                work();
            });
        }
    }
    let mut recovered_kxs: Vec<Kx> = Vec::with_capacity(n);
    let mut recovered_cts: Vec<Vec<PqCiphertext>> = Vec::with_capacity(n);
    for i in 0..n {
        let (kx, _) = kx_prng_slots[i]
            .get_mut()
            .unwrap_or_else(PoisonError::into_inner)
            .take()
            .expect("slot populated");
        recovered_kxs.push(kx);
        match encap_results[i]
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .take()
        {
            Some(Ok(cts)) => recovered_cts.push(cts),
            _ => blamed.push(peers[i].id),
        }
    }
    if !blamed.is_empty() {
        return BlameOutcome::Blamed(BlamedIdentities(blamed));
    }

    // Compare published CTs against recovered CTs.
    for (i, p) in peers.iter().enumerate() {
        let Some(ct) = p.ct else {
            log_session_debug(
                logger,
                &sid,
                run_idx,
                &format!("blaming {} for missing messages", hex_bytes(&p.id)),
            );
            blamed.push(p.id);
            continue;
        };
        if recovered_cts[i].len() != ct.ciphertexts.len() {
            log_session_debug(
                logger,
                &sid,
                run_idx,
                &format!(
                    "blaming {} for different ciphertexts count {} != {}",
                    hex_bytes(&p.id),
                    recovered_cts[i].len(),
                    ct.ciphertexts.len()
                ),
            );
            blamed.push(p.id);
            continue;
        }
        for (pub_ct, rec_ct) in ct.ciphertexts.iter().zip(recovered_cts[i].iter()) {
            if pub_ct != rec_ct {
                log_session_debug(
                    logger,
                    &sid,
                    run_idx,
                    &format!("blaming {} for different ciphertexts", hex_bytes(&p.id)),
                );
                blamed.push(p.id);
                break;
            }
        }
    }
    if !blamed.is_empty() {
        return BlameOutcome::Blamed(BlamedIdentities(blamed));
    }

    // Stage 3: Blame peers who share SR messages (blame.go:327-344).
    let mut shared: HashMap<Vec<u8>, Vec<[u8; 33]>> = HashMap::new();
    for (i, p) in peers.iter().enumerate() {
        for m in &peer_sr_msgs[i] {
            shared.entry(m.to_be_bytes()).or_default().push(p.id);
        }
    }
    for pids in shared.values() {
        if pids.len() > 1 {
            for pid in pids {
                log_session_debug(
                    logger,
                    &sid,
                    run_idx,
                    &format!("blaming {} for shared SR message", hex_bytes(pid)),
                );
            }
            blamed.extend_from_slice(pids);
        }
    }
    if !blamed.is_empty() {
        return BlameOutcome::Blamed(BlamedIdentities(blamed));
    }

    // Stage 4 & Stage 5: Verify SR DC-mix vectors (blame.go:346-401) and, when
    // roots were solved, verify DC-net vectors immediately per peer while that
    // peer's `shared_secrets.dc_secrets` is in cache — avoiding retaining the
    // `O(mtot^3)` (~2.68 GiB at mtot=512) `peer_dc_kps` tensor across all peers,
    // and parallelizing across CPU cores while replaying outcomes in exact
    // session order `0..n`.
    let root_slots: HashMap<Vec<u8>, u32> = if roots.is_empty() {
        HashMap::new()
    } else {
        let mut map = HashMap::with_capacity(roots.len());
        for (idx, r) in roots.iter().enumerate() {
            map.insert(r.to_be_bytes(), idx as u32);
        }
        map
    };

    enum Stage4Outcome {
        Ok(Stage5Outcome),
        MissingSr,
        BadSrDims,
        UnrecoverableSecrets,
        BadSrMix,
        Failed(String),
    }

    enum Stage5Outcome {
        NotChecked,
        Ok,
        MissingDc,
        MissingDcVectors,
        NoSlot(String),
        BadDcMix,
    }

    let verify_one_peer = |i: usize| -> Stage4Outcome {
        let p = &peers[i];
        let Some(sr) = p.sr else {
            return Stage4Outcome::MissingSr;
        };
        if !has_sr_mix_dimensions(&sr.dc_mix, p.pr.message_count, mtot) {
            return Stage4Outcome::BadSrDims;
        }

        // Stage 2 already verified every peer's published ciphertexts against
        // `recovered_cts`, so `recovered_kxs[j].pq_cleartexts[my_vk]` holds the
        // exact decapsulated PQ shared key without re-running `n^2`
        // `sntrup4591761::decapsulate` calls.
        let my_vk_usize = p.my_vk as usize;
        let peer_cleartexts: Vec<&_> = recovered_kxs
            .iter()
            .map(|kx| &kx.pq_cleartexts[my_vk_usize])
            .collect();
        let shared = match recovered_kxs[i].shared_pads_from_cleartexts(
            &ecdh_pubs,
            p.my_vk,
            &peer_cleartexts,
            &sid,
            mcounts,
            !roots.is_empty(),
        ) {
            Ok(sp) => sp,
            // Quirk Q12 (blame.go:371-377): blame `p.id` (decapsulating peer).
            Err(KeyAgreementError::Decapsulate(_)) => {
                return Stage4Outcome::UnrecoverableSecrets;
            }
            Err(e) => {
                return Stage4Outcome::Failed(format!("blame shared secrets error: {e}"));
            }
        };
        let sr_secrets = &shared.sr_secrets;
        let dc_pads = &shared.dc_pads;

        for (j, &m) in peer_sr_msgs[i].iter().enumerate() {
            let my_pos = starts[i].saturating_add(j as u32);
            let pads = sr_mix_pads(&sr_secrets[j], my_pos);
            let expected_sr = sr_mix(&m, &pads);
            for (k, &exp_val) in expected_sr.iter().enumerate() {
                // Quirk Q35: unreduced wire comparison.
                if !field_int_eq_wire_bytes(exp_val, &sr.dc_mix[j][k]) {
                    return Stage4Outcome::BadSrMix;
                }
            }
        }

        if roots.is_empty() {
            return Stage4Outcome::Ok(Stage5Outcome::NotChecked);
        }

        let Some(dc) = p.dc else {
            return Stage4Outcome::Ok(Stage5Outcome::MissingDc);
        };
        if dc.dc_net.len() != p.pr.message_count as usize {
            return Stage4Outcome::Ok(Stage5Outcome::MissingDcVectors);
        }

        for (j, dc_msg) in peer_dc_msgs[i].iter().enumerate() {
            let sr_bytes = peer_sr_msgs[i][j].to_be_bytes();
            let Some(&slot) = root_slots.get(&sr_bytes) else {
                return Stage4Outcome::Ok(Stage5Outcome::NoSlot(hex_bytes(dc_msg)));
            };
            let expected_dc = dc_mix(&dc_pads[j], dc_msg, slot);
            if expected_dc != dc.dc_net[j] {
                return Stage4Outcome::Ok(Stage5Outcome::BadDcMix);
            }
        }
        Stage4Outcome::Ok(Stage5Outcome::Ok)
    };

    let stage_outcomes: Vec<Mutex<Option<Stage4Outcome>>> =
        (0..n).map(|_| Mutex::new(None)).collect();
    {
        let workers = std::thread::available_parallelism()
            .map(std::num::NonZeroUsize::get)
            .unwrap_or(1)
            .min(n.max(1))
            .clamp(1, 8);
        let next_peer = AtomicUsize::new(0);
        let out_ref = &stage_outcomes;
        let work = || {
            loop {
                let idx = next_peer.fetch_add(1, Ordering::Relaxed);
                if idx >= n {
                    break;
                }
                let res = verify_one_peer(idx);
                *out_ref[idx].lock().unwrap_or_else(PoisonError::into_inner) = Some(res);
            }
        };
        if workers <= 1 || n < 2 {
            work();
        } else {
            std::thread::scope(|scope| {
                for _ in 1..workers {
                    let _ = std::thread::Builder::new()
                        .name("mix-blame-verify".into())
                        .spawn_scoped(scope, work);
                }
                work();
            });
        }
    }

    let mut stage5_results: Vec<Stage5Outcome> = Vec::with_capacity(n);
    for (i, slot) in stage_outcomes.into_iter().enumerate() {
        let p = &peers[i];
        let outcome = slot
            .into_inner()
            .unwrap_or_else(PoisonError::into_inner)
            .expect("peer stage4 outcome populated");
        match outcome {
            Stage4Outcome::Ok(s5) => stage5_results.push(s5),
            Stage4Outcome::MissingSr => {
                log_session_debug(
                    logger,
                    &sid,
                    run_idx,
                    &format!("blaming {} for missing messages", hex_bytes(&p.id)),
                );
                blamed.push(p.id);
            }
            Stage4Outcome::BadSrDims => {
                log_session_debug(
                    logger,
                    &sid,
                    run_idx,
                    &format!(
                        "blaming {} for wrong SR DC-mix dimensions",
                        hex_bytes(&p.id)
                    ),
                );
                blamed.push(p.id);
            }
            Stage4Outcome::UnrecoverableSecrets => {
                log_session_debug(
                    logger,
                    &sid,
                    run_idx,
                    &format!("blaming {} for unrecoverable secrets", hex_bytes(&p.id)),
                );
                blamed.push(p.id);
            }
            Stage4Outcome::BadSrMix => {
                log_session_debug(
                    logger,
                    &sid,
                    run_idx,
                    &format!("blaming {} for bad SR mix", hex_bytes(&p.id)),
                );
                blamed.push(p.id);
            }
            Stage4Outcome::Failed(msg) => return BlameOutcome::Failed(msg),
        }
    }
    if !blamed.is_empty() {
        return BlameOutcome::Blamed(BlamedIdentities(blamed));
    }

    // Stage 5 replay (blame.go:406-464).
    if roots.is_empty() {
        if let Some(l) = logger {
            l.error("Blame failed: unknown cause of root solving error");
        }
        return fallback_false_accusation(sid, run_idx, peers, logger);
    }

    for (i, s5) in stage5_results.into_iter().enumerate() {
        let p = &peers[i];
        match s5 {
            Stage5Outcome::Ok | Stage5Outcome::NotChecked => {}
            Stage5Outcome::MissingDc => {
                log_session_debug(
                    logger,
                    &sid,
                    run_idx,
                    &format!("blaming {} for missing messages", hex_bytes(&p.id)),
                );
                blamed.push(p.id);
            }
            Stage5Outcome::MissingDcVectors => {
                log_session_debug(
                    logger,
                    &sid,
                    run_idx,
                    &format!("blaming {} for missing DC mix vectors", hex_bytes(&p.id)),
                );
                blamed.push(p.id);
            }
            Stage5Outcome::NoSlot(msg_hex) => {
                return BlameOutcome::Failed(format!(
                    "blame failed: no slot for message {msg_hex}"
                ));
            }
            Stage5Outcome::BadDcMix => {
                log_session_debug(
                    logger,
                    &sid,
                    run_idx,
                    &format!("blaming {} for bad DC mix", hex_bytes(&p.id)),
                );
                blamed.push(p.id);
            }
        }
    }
    if !blamed.is_empty() {
        return BlameOutcome::Blamed(BlamedIdentities(blamed));
    }

    // Stage 6: All cryptographic checks passed; blame initiators of false
    // failure accusations or peers referencing unknown RS hashes (blame.go:138-189).
    fallback_false_accusation(sid, run_idx, peers, logger)
}

fn fallback_false_accusation(
    sid: [u8; 32],
    run_idx: usize,
    peers: &[BlamePeerSnapshot<'_>],
    logger: Option<&SubsystemLogger>,
) -> BlameOutcome {
    let mut rs_hashes: HashSet<Hash> = HashSet::with_capacity(peers.len());
    for p in peers {
        if let Some(rs) = p.rs
            && let Ok(h) = rs.mix_hash()
        {
            rs_hashes.insert(h);
        }
    }

    let mut blamed = Vec::new();
    for p in peers {
        let Some(rs) = p.rs else {
            continue;
        };
        let Ok(own_hash) = rs.mix_hash() else {
            continue;
        };
        let mut has_session_rs = false;
        let mut blame_reason: Option<&'static str> = None;
        for prev in rs.prev_msgs() {
            // RS referencing itself doesn't count.
            if prev == own_hash {
                continue;
            }
            if !rs_hashes.contains(&prev) {
                blame_reason = Some("referencing unknown RS");
                break;
            }
            has_session_rs = true;
        }
        if blame_reason.is_none() && !has_session_rs {
            blame_reason = Some("false failure accusation");
        }
        if let Some(reason) = blame_reason {
            log_session_debug(
                logger,
                &sid,
                run_idx,
                &format!("blaming {} for {reason}", hex_bytes(&rs.identity)),
            );
            blamed.push(rs.identity);
        }
    }

    if blamed.is_empty() {
        BlameOutcome::Failed("blame failed".to_string())
    } else {
        BlameOutcome::Blamed(BlamedIdentities(blamed))
    }
}
