// Copyright (c) 2026 The dcr-purse developers
// Use of this source code is governed by an ISC license that can be found in
// the LICENSE file.

//! StakeShuffle (CoinShuffle++ / DiceMix Light) mixing client for `dcr-purse`,
//! mirroring `github.com/decred/dcrd/mixing@v0.7.5` (`keyagreement.go` and
//! `mixclient/`) over [`dcroxide_mixing`], [`sntrup4591761`], and
//! [`purse_mixsolver`].
//!
//! All secret material (ECDH private keys, post-quantum private keys,
//! cleartexts, seeds) is wiped on drop via [`zeroize`], and slot/output
//! membership checks run in constant time.

#![forbid(unsafe_code)]

pub mod blame;
pub mod client;
pub mod coinjoin;
pub mod keyagreement;
pub mod limits;
pub mod pool;

pub use blame::BlamedIdentities;
pub use client::{
    Client, ClientError, MixWallet, PAIRING_VERSION, PAIRING_VERSION_TESTNET, StageDeadlines,
    TestHookContext, TestHookFn, TestHooks,
};
pub use coinjoin::{
    CoinJoin, CoinJoinError, CoinJoinSigner, GenFunc, MSIZE, const_time_slot_search,
    constant_time_output_search, secrets_commitment, validate_merged_coinjoin,
    validate_merged_coinjoin_all_blamed,
};
pub use dcroxide_mixing::{
    ChaCha20Prng, F, FieldInt, MAX_MCOUNT, MAX_MIX_AMOUNT, MAX_MIX_TX_SERIALIZE_SIZE, MAX_MTOT,
    MAX_PEERS, MIN_PEERS, MixBlockChain, MixError, MixMessage, PR_FLAG_CAN_SOLVE_ROOTS, PoolError,
    PoolMessage, SCRIPT_CLASS_P2PKH_V0, SEED_SIZE, max_expiry,
};
pub use keyagreement::{
    DecapsulateError, KeyAgreementError, Kx, PqCiphertext, PqPrivateKey, PqPublicKey, PqSharedKey,
    RevealedKeys, SharedSecrets, ecdh_shared_key, generate_secp256k1_from_reader,
};
pub use limits::{
    CoinJoinSize, EST_REDEEM_P2PKH_V0_INPUT_SIZE, P2PKH_V0_PK_SCRIPT_SIZE,
    REDEEM_P2PKH_V0_SIG_SCRIPT_SIZE, SizeLimitError, estimate_input_size, estimate_output_size,
    estimate_p2pkh_v0_serialize_size, size_limit_prs,
};
pub use pool::{MixPool, ReceiveError, ReceiveKind, StageMessages};
