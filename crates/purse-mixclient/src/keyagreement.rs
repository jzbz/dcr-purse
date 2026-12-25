// Copyright (c) 2026 The dcr-purse developers
// Copyright (c) 2023-2026 The Decred developers
// Use of this source code is governed by an ISC license that can be found in
// the LICENSE file.

//! Hybrid secp256k1 ECDH + `sntrup4591761` post-quantum key agreement for
//! StakeShuffle mixing (`dcrd/mixing@v0.7.5/keyagreement.go`, Spec 12 §4.8–§4.9,
//! §5.9.1).
//!
//! Every random byte consumed from the per-run ChaCha20 PRNG matches Go's
//! `NewKX` and `Encapsulate` byte-for-byte so blame verification by Go peers
//! agrees on every public key and ciphertext.

use std::fmt;
use std::io::{self, Read};

use dcroxide_crypto::blake256;
use dcroxide_dcrec::secp256k1::{PrivateKey, PublicKey};
use dcroxide_mixing::{ChaCha20Prng, rand_vec};
use k256::elliptic_curve::PrimeField;
use k256::elliptic_curve::sec1::{FromSec1Point, ToSec1Point};
use k256::{AffinePoint, ProjectivePoint, Scalar, Sec1Point};
use sntrup4591761::{
    CIPHERTEXT_SIZE, Ciphertext as SntrupCiphertext, PRIVATE_KEY_SIZE, PUBLIC_KEY_SIZE,
    PrivateKey as SntrupPrivateKey, PublicKey as SntrupPublicKey, SHARED_KEY_SIZE,
    SharedKey as SntrupSharedKey, decapsulate, encapsulate, generate_key,
};
use zeroize::{Zeroize, Zeroizing};

/// Post-quantum public key (`sntrup4591761`, 1,218 bytes).
pub type PqPublicKey = [u8; PUBLIC_KEY_SIZE];
/// Post-quantum private key (`sntrup4591761`, 1,600 bytes).
pub type PqPrivateKey = [u8; PRIVATE_KEY_SIZE];
/// Post-quantum ciphertext (`sntrup4591761`, 1,047 bytes).
pub type PqCiphertext = [u8; CIPHERTEXT_SIZE];
/// Post-quantum shared key (`sntrup4591761`, 32 bytes).
pub type PqSharedKey = [u8; SHARED_KEY_SIZE];

/// Decapsulation failure identifying the peer whose ciphertext failed
/// (`dcrd/mixing@v0.7.5/errors.go`: `DecapsulateError`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct DecapsulateError {
    /// Session index of the peer that submitted the failing ciphertext.
    pub submitting_index: u32,
}

impl fmt::Display for DecapsulateError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "decapsulate failure of ciphertext by peer {}",
            self.submitting_index
        )
    }
}

impl std::error::Error for DecapsulateError {}

/// Errors produced by hybrid key agreement.
#[derive(Debug)]
pub enum KeyAgreementError {
    /// Underlying reader failed while drawing randomness.
    Io(io::Error),
    /// ECDH public key count did not match `mcounts.len()`.
    EcdhKeyCountMismatch {
        /// Number of ECDH public keys supplied.
        got: usize,
        /// Number of peers (`mcounts.len()`).
        want: usize,
    },
    /// Ciphertext count did not match `mcounts.len()`.
    CiphertextCountMismatch {
        /// Number of ciphertexts supplied.
        got: usize,
        /// Number of peers (`mcounts.len()`).
        want: usize,
    },
    /// `my_index` out of range for `mcounts`.
    MyIndexOutOfRange {
        /// Supplied `my_index`.
        my_index: u32,
        /// Number of peers.
        peer_count: usize,
    },
    /// `Encapsulate` was not called (or had wrong length) before `shared_secrets`.
    CleartextCountMismatch {
        /// Number of stored PQ cleartexts.
        got: usize,
        /// Number of peers.
        want: usize,
    },
    /// Failed to decapsulate a peer's ciphertext.
    Decapsulate(DecapsulateError),
}

impl fmt::Display for KeyAgreementError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Io(e) => write!(f, "{e}"),
            Self::EcdhKeyCountMismatch { got, want } => {
                write!(
                    f,
                    "ECDH public key count ({got}) must match peer count ({want})"
                )
            }
            Self::CiphertextCountMismatch { got, want } => {
                write!(f, "ciphertext count ({got}) must match peer count ({want})")
            }
            Self::MyIndexOutOfRange {
                my_index,
                peer_count,
            } => write!(
                f,
                "my_index ({my_index}) out of range for peer count ({peer_count})"
            ),
            Self::CleartextCountMismatch { got, want } => write!(
                f,
                "PQ cleartext count ({got}) must match peer count ({want})"
            ),
            Self::Decapsulate(e) => write!(f, "{e}"),
        }
    }
}

impl std::error::Error for KeyAgreementError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Io(e) => Some(e),
            Self::Decapsulate(e) => Some(e),
            _ => None,
        }
    }
}

impl From<io::Error> for KeyAgreementError {
    fn from(e: io::Error) -> Self {
        Self::Io(e)
    }
}

/// Generate a secp256k1 key pair from `r` using the exact retry loop of
/// `dcrd/dcrec/secp256k1/v4@v4.4.1/privkey.go:53-73`: read 32 bytes via
/// `read_exact` and retry until `1 <= scalar < N`.
pub fn generate_secp256k1_from_reader<R: Read>(
    r: &mut R,
) -> Result<(PublicKey, PrivateKey), io::Error> {
    let mut b32 = Zeroizing::new([0u8; 32]);
    loop {
        r.read_exact(&mut *b32)?;
        if let Some(priv_key) = PrivateKey::from_bytes(&b32) {
            let pub_key = priv_key.public_key();
            return Ok((pub_key, priv_key));
        }
    }
}

/// Compute `BLAKE-256(ECDH_x(priv_key, pub_key))` in constant time via `k256`,
/// matching `dcrd/mixing@v0.7.5/keyagreement.go:76-80` (`ecdhSharedKey`) and
/// `secp256k1.GenerateSharedSecret`.
#[must_use]
pub fn ecdh_shared_key(priv_key: &PrivateKey, pub_key: &PublicKey) -> Zeroizing<[u8; 32]> {
    let mut priv_bytes = priv_key.serialize();
    // `PrivateKey` is guaranteed to hold a non-zero scalar in [1, N-1].
    let scalar_opt = Scalar::from_repr_vartime(k256::FieldBytes::from(*priv_bytes));
    priv_bytes.zeroize();
    let scalar = scalar_opt.unwrap_or(Scalar::ONE);

    let compressed = pub_key.serialize_compressed();
    let encoded = Sec1Point::from_bytes(compressed).expect("valid compressed secp256k1 pubkey");
    let affine_opt = AffinePoint::from_sec1_point(&encoded);
    let affine = Option::<AffinePoint>::from(affine_opt).expect("valid secp256k1 curve point");

    // Constant-time scalar multiplication (`ProjectivePoint * Scalar`).
    #[allow(clippy::arithmetic_side_effects)]
    let shared_point = (ProjectivePoint::from(affine) * scalar).to_affine();
    let shared_enc = shared_point.to_sec1_point(true);
    let mut x_bytes = Zeroizing::new([0u8; 32]);
    if let Some(x) = shared_enc.x() {
        x_bytes.copy_from_slice(x.as_slice());
    }
    Zeroizing::new(blake256::sum256(&*x_bytes))
}

/// Adapter letting a `&mut R: io::Read` satisfy [`sntrup4591761::RandomSource`].
struct ReaderSource<'a, R: Read>(&'a mut R);

impl<R: Read> sntrup4591761::RandomSource for ReaderSource<'_, R> {
    type Error = io::Error;

    fn fill(&mut self, buf: &mut [u8]) -> Result<(), io::Error> {
        self.0.read_exact(buf)
    }
}

/// One peer's hybrid key-exchange state (`dcrd/mixing@v0.7.5/keyagreement.go:46-52`).
///
/// Private keys and PQ cleartexts are heap-allocated and wiped on drop.
pub struct Kx {
    /// Compressed secp256k1 ECDH public key.
    pub ecdh_public_key: PublicKey,
    /// secp256k1 ECDH private key (zeroized on drop by `dcroxide-dcrec`).
    pub ecdh_private_key: PrivateKey,
    /// `sntrup4591761` public key (1,218 bytes).
    pub pq_public_key: Box<PqPublicKey>,
    /// `sntrup4591761` private key (1,600 bytes, heap-allocated and wiped on drop).
    pub pq_private_key: SntrupPrivateKey,
    /// Per-peer `sntrup4591761` shared keys produced by [`Self::encapsulate`]
    /// (heap-allocated and wiped on drop).
    pub pq_cleartexts: Vec<SntrupSharedKey>,
}

impl fmt::Debug for Kx {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Kx")
            .field(
                "ecdh_public_key",
                &self.ecdh_public_key.serialize_compressed(),
            )
            .field("pq_public_key_len", &self.pq_public_key.len())
            .field("pq_cleartexts_len", &self.pq_cleartexts.len())
            .finish_non_exhaustive()
    }
}

/// Revealed ECDH public keys of every peer and the ciphertexts each peer
/// created for `my_index` (`dcrd/mixing@v0.7.5/keyagreement.go:114-118`).
#[derive(Clone, Debug)]
pub struct RevealedKeys {
    /// ECDH public keys of all peers in session order.
    pub ecdh_public_keys: Vec<PublicKey>,
    /// Ciphertext `ciphertexts[j]` was encapsulated by peer `j` to `my_index`.
    pub ciphertexts: Vec<PqCiphertext>,
    /// Session index of the local peer.
    pub my_index: u32,
}

/// Pairwise SR and DC shared secrets derived by [`Kx::shared_secrets`]
/// (`dcrd/mixing@v0.7.5/keyagreement.go:122-125`).
///
/// Both outer vectors have length `mcounts[my_index]` (one row per own message),
/// and each inner vector has length `mtot = sum(mcounts)` (one entry per global
/// message slot; the self-slot `(i, own_global_slot(i))` holds empty `Vec`s).
#[derive(Clone, PartialEq, Eq)]
pub struct SharedSecrets {
    /// Slot-reservation secrets: `sr_secrets[own_msg][global_msg]` (32 bytes or
    /// empty at self-slot).
    pub sr_secrets: Vec<Vec<Vec<u8>>>,
    /// XOR DC-net pad vectors: `dc_secrets[own_msg][global_msg]` (`mtot` × 20-byte
    /// elements, or empty at self-slot).
    pub dc_secrets: Vec<Vec<Vec<[u8; 20]>>>,
}

impl fmt::Debug for SharedSecrets {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("SharedSecrets")
            .field("sr_rows", &self.sr_secrets.len())
            .field("dc_rows", &self.dc_secrets.len())
            .finish_non_exhaustive()
    }
}

impl Drop for SharedSecrets {
    fn drop(&mut self) {
        for row in &mut self.sr_secrets {
            for cell in row {
                cell.zeroize();
            }
        }
        for row in &mut self.dc_secrets {
            for vec in row {
                for elem in vec {
                    elem.zeroize();
                }
            }
        }
    }
}

/// Compact XOR-folded DC-net and slot-reservation pads computed for one peer,
/// zeroized automatically on drop.
pub(crate) struct SharedPads {
    pub(crate) sr_secrets: Vec<Vec<Vec<u8>>>,
    pub(crate) dc_pads: Vec<Vec<[u8; 20]>>,
}

impl Drop for SharedPads {
    fn drop(&mut self) {
        for row in &mut self.sr_secrets {
            for cell in row {
                cell.zeroize();
            }
        }
        for row in &mut self.dc_pads {
            for elem in row {
                elem.zeroize();
            }
        }
    }
}

impl Kx {
    /// Generate a mixing identity's ECDH and `sntrup4591761` key pairs from
    /// `csprng` in Go's exact byte order (`dcrd/mixing@v0.7.5/keyagreement.go:56-74`).
    pub fn new<R: Read>(csprng: &mut R) -> Result<Self, KeyAgreementError> {
        let (ecdh_public_key, ecdh_private_key) = generate_secp256k1_from_reader(csprng)?;
        let (pq_pk, pq_sk) = generate_key(&mut ReaderSource(csprng))?;
        Ok(Self {
            ecdh_public_key,
            ecdh_private_key,
            pq_public_key: Box::new(pq_pk.to_bytes()),
            pq_private_key: pq_sk,
            pq_cleartexts: Vec::new(),
        })
    }

    /// Generate a [`Kx`] directly from a [`ChaCha20Prng`].
    pub fn from_prng(prng: &mut ChaCha20Prng) -> Result<Self, KeyAgreementError> {
        let (kx, _) = Self::from_prng_counting(prng)?;
        Ok(kx)
    }

    /// Generate a [`Kx`] from a [`ChaCha20Prng`], returning both the key pair
    /// and the exact number of keystream bytes consumed (used to restore the
    /// exact post-keygen stream offset before every `encapsulate` pass, fixing
    /// Spec 12 Quirk `Q3` / OQ2 (a)).
    pub fn from_prng_counting(prng: &mut ChaCha20Prng) -> Result<(Self, usize), KeyAgreementError> {
        struct CountingPrngReader<'a> {
            prng: &'a mut ChaCha20Prng,
            consumed: usize,
        }
        impl Read for CountingPrngReader<'_> {
            fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
                self.prng.read(buf);
                self.consumed = self.consumed.saturating_add(buf.len());
                Ok(buf.len())
            }
        }
        let mut reader = CountingPrngReader { prng, consumed: 0 };
        let kx = Self::new(&mut reader)?;
        Ok((kx, reader.consumed))
    }

    /// Advance a [`ChaCha20Prng`] forward by `bytes` keystream bytes.
    pub(crate) fn advance_prng(prng: &mut ChaCha20Prng, mut bytes: usize) {
        let mut scratch = [0u8; 256];
        while bytes > 0 {
            let step = bytes.min(scratch.len());
            prng.read(&mut scratch[..step]);
            bytes = bytes.saturating_sub(step);
        }
        scratch.zeroize();
    }

    /// Encapsulate a `sntrup4591761` shared key to every peer's PQ public key
    /// (including own position), storing cleartexts in `self.pq_cleartexts`
    /// (`dcrd/mixing@v0.7.5/keyagreement.go:96-110`).
    pub fn encapsulate<R: Read>(
        &mut self,
        prng: &mut R,
        pubkeys: &[&PqPublicKey],
    ) -> Result<Vec<PqCiphertext>, KeyAgreementError> {
        let mut cts = Vec::with_capacity(pubkeys.len());
        self.pq_cleartexts.clear();
        self.pq_cleartexts.reserve(pubkeys.len());
        for pk in pubkeys {
            let sntrup_pk = SntrupPublicKey::from_bytes(**pk);
            let (ct, sk) = encapsulate(&mut ReaderSource(prng), &sntrup_pk)?;
            cts.push(ct.to_bytes());
            self.pq_cleartexts.push(sk);
        }
        Ok(cts)
    }

    /// Encapsulate directly from a [`ChaCha20Prng`].
    pub fn encapsulate_prng(
        &mut self,
        prng: &mut ChaCha20Prng,
        pubkeys: &[&PqPublicKey],
    ) -> Result<Vec<PqCiphertext>, KeyAgreementError> {
        struct PrngReader<'a>(&'a mut ChaCha20Prng);
        impl Read for PrngReader<'_> {
            fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
                self.0.read(buf);
                Ok(buf.len())
            }
        }
        self.encapsulate(&mut PrngReader(prng), pubkeys)
    }

    /// Derive the pairwise SR and DC shared secrets for `mcounts[k.my_index]`
    /// mixes (`dcrd/mixing@v0.7.5/keyagreement.go:130-237`).
    ///
    /// Matches Go's exact self-pair handling (`peer == my_index && mcount == 1`
    /// skips decapsulation; for `mcount > 1` the self ciphertext is decapsulated
    /// and XORed once without double-XORing `pq_cleartexts[my_index]`) and
    /// `seedCounter` / `nonce` swap rules.
    pub fn shared_secrets(
        &self,
        k: &RevealedKeys,
        sid: &[u8],
        mcounts: &[u32],
    ) -> Result<SharedSecrets, KeyAgreementError> {
        let peer_count = mcounts.len();
        if k.ecdh_public_keys.len() != peer_count {
            return Err(KeyAgreementError::EcdhKeyCountMismatch {
                got: k.ecdh_public_keys.len(),
                want: peer_count,
            });
        }
        if k.ciphertexts.len() != peer_count {
            return Err(KeyAgreementError::CiphertextCountMismatch {
                got: k.ciphertexts.len(),
                want: peer_count,
            });
        }
        let my_idx = k.my_index as usize;
        if my_idx >= peer_count {
            return Err(KeyAgreementError::MyIndexOutOfRange {
                my_index: k.my_index,
                peer_count,
            });
        }
        if self.pq_cleartexts.len() != peer_count {
            return Err(KeyAgreementError::CleartextCountMismatch {
                got: self.pq_cleartexts.len(),
                want: peer_count,
            });
        }

        let mcount = mcounts[my_idx];
        let mtot: u32 = mcounts.iter().copied().sum();
        let mtot_usize = mtot as usize;

        let mut sr_secrets = vec![vec![Vec::new(); mtot_usize]; mcount as usize];
        let mut dc_secrets = vec![vec![Vec::new(); mtot_usize]; mcount as usize];

        let sid_len = sid.len();
        let key_end = sid_len.saturating_add(32);
        let total_len = key_end.saturating_add(4);
        let mut preimage = Zeroizing::new(vec![0u8; total_len]);
        preimage[..sid_len].copy_from_slice(sid);

        // Precompute each peer's 32-byte pairwise PQ+ECDH shared key once
        // instead of repeating `sntrup4591761::decapsulate` + `ecdh_shared_key`
        // `mcount` times when mixing multiple outputs in one session.
        let mut peer_shared_keys: Vec<Option<Zeroizing<[u8; 32]>>> = Vec::with_capacity(peer_count);
        if mcount > 0 {
            for peer_usize in 0..peer_count {
                let peer = peer_usize as u32;
                if peer == k.my_index && mcount == 1 {
                    peer_shared_keys.push(None);
                    continue;
                }

                let ct = SntrupCiphertext::from_bytes(k.ciphertexts[peer_usize]);
                let (pq_sk, ok) = decapsulate(&ct, &self.pq_private_key);
                if ok.unwrap_u8() != 1 {
                    return Err(KeyAgreementError::Decapsulate(DecapsulateError {
                        submitting_index: peer,
                    }));
                }

                let mut shared_key =
                    ecdh_shared_key(&self.ecdh_private_key, &k.ecdh_public_keys[peer_usize]);
                for (dst, &src) in shared_key.iter_mut().zip(pq_sk.as_bytes().iter()) {
                    *dst ^= src;
                }
                if peer != k.my_index {
                    for (dst, &src) in shared_key
                        .iter_mut()
                        .zip(self.pq_cleartexts[peer_usize].as_bytes().iter())
                    {
                        *dst ^= src;
                    }
                }
                peer_shared_keys.push(Some(shared_key));
            }
        }

        for i in 0..mcount {
            let mut m = 0usize;
            for (peer_usize, &peer_mcount) in mcounts.iter().enumerate() {
                let peer = peer_usize as u32;
                let Some(shared_key) = &peer_shared_keys[peer_usize] else {
                    m = m.saturating_add(1);
                    continue;
                };

                preimage[sid_len..key_end].copy_from_slice(&**shared_key);

                for j in 0..peer_mcount {
                    if k.my_index == peer && j == i {
                        m = m.saturating_add(1);
                        continue;
                    }

                    let (seed_counter, nonce) =
                        if k.my_index > peer || (k.my_index == peer && j > i) {
                            (j, i)
                        } else {
                            (i, j)
                        };
                    preimage[key_end..total_len].copy_from_slice(&seed_counter.to_le_bytes());

                    let mut prng_seed = Zeroizing::new(blake256::sum256(&preimage));
                    let mut prng = ChaCha20Prng::new(&*prng_seed, nonce);
                    prng_seed.zeroize();

                    sr_secrets[i as usize][m] = prng.next_bytes(32);
                    dc_secrets[i as usize][m] = rand_vec(mtot, &mut prng);
                    m = m.saturating_add(1);
                }
            }
        }

        Ok(SharedSecrets {
            sr_secrets,
            dc_secrets,
        })
    }

    /// Compute SR shared secrets and (when `compute_dc` is true) pre-folded
    /// DC-net XOR pads without materializing the `O(mtot^3)` 3D `dc_secrets`
    /// matrix (RV-030).
    pub(crate) fn shared_pads(
        &self,
        k: &RevealedKeys,
        sid: &[u8],
        mcounts: &[u32],
        compute_dc: bool,
    ) -> Result<SharedPads, KeyAgreementError> {
        let peer_count = mcounts.len();
        if k.ecdh_public_keys.len() != peer_count {
            return Err(KeyAgreementError::EcdhKeyCountMismatch {
                got: k.ecdh_public_keys.len(),
                want: peer_count,
            });
        }
        if k.ciphertexts.len() != peer_count {
            return Err(KeyAgreementError::CiphertextCountMismatch {
                got: k.ciphertexts.len(),
                want: peer_count,
            });
        }
        let my_idx = k.my_index as usize;
        if my_idx >= peer_count {
            return Err(KeyAgreementError::MyIndexOutOfRange {
                my_index: k.my_index,
                peer_count,
            });
        }
        if self.pq_cleartexts.len() != peer_count {
            return Err(KeyAgreementError::CleartextCountMismatch {
                got: self.pq_cleartexts.len(),
                want: peer_count,
            });
        }

        let mcount = mcounts[my_idx];
        let mut peer_shared_keys: Vec<Option<Zeroizing<[u8; 32]>>> = Vec::with_capacity(peer_count);
        if mcount > 0 {
            for peer_usize in 0..peer_count {
                let peer = peer_usize as u32;
                if peer == k.my_index && mcount == 1 {
                    peer_shared_keys.push(None);
                    continue;
                }

                let ct = SntrupCiphertext::from_bytes(k.ciphertexts[peer_usize]);
                let (pq_sk, ok) = decapsulate(&ct, &self.pq_private_key);
                if ok.unwrap_u8() != 1 {
                    return Err(KeyAgreementError::Decapsulate(DecapsulateError {
                        submitting_index: peer,
                    }));
                }

                let mut shared_key =
                    ecdh_shared_key(&self.ecdh_private_key, &k.ecdh_public_keys[peer_usize]);
                for (dst, &src) in shared_key.iter_mut().zip(pq_sk.as_bytes().iter()) {
                    *dst ^= src;
                }
                if peer != k.my_index {
                    for (dst, &src) in shared_key
                        .iter_mut()
                        .zip(self.pq_cleartexts[peer_usize].as_bytes().iter())
                    {
                        *dst ^= src;
                    }
                }
                peer_shared_keys.push(Some(shared_key));
            }
        }

        Ok(self.derive_pads_from_shared_keys(
            &peer_shared_keys,
            k.my_index,
            sid,
            mcounts,
            compute_dc,
        ))
    }

    /// Compute SR shared secrets and optional pre-folded DC-net XOR pads using
    /// already-recovered per-peer `sntrup4591761` cleartexts (used by blame
    /// Stage 4 after Stage 2 has verified every peer's ciphertexts against
    /// their recovered PRNGs, avoiding `n^2` redundant decapsulations).
    pub(crate) fn shared_pads_from_cleartexts(
        &self,
        ecdh_public_keys: &[PublicKey],
        my_index: u32,
        peer_pq_cleartexts: &[&SntrupSharedKey],
        sid: &[u8],
        mcounts: &[u32],
        compute_dc: bool,
    ) -> Result<SharedPads, KeyAgreementError> {
        let peer_count = mcounts.len();
        if ecdh_public_keys.len() != peer_count {
            return Err(KeyAgreementError::EcdhKeyCountMismatch {
                got: ecdh_public_keys.len(),
                want: peer_count,
            });
        }
        if peer_pq_cleartexts.len() != peer_count {
            return Err(KeyAgreementError::CiphertextCountMismatch {
                got: peer_pq_cleartexts.len(),
                want: peer_count,
            });
        }
        let my_idx = my_index as usize;
        if my_idx >= peer_count {
            return Err(KeyAgreementError::MyIndexOutOfRange {
                my_index,
                peer_count,
            });
        }
        if self.pq_cleartexts.len() != peer_count {
            return Err(KeyAgreementError::CleartextCountMismatch {
                got: self.pq_cleartexts.len(),
                want: peer_count,
            });
        }

        let mcount = mcounts[my_idx];
        let mut peer_shared_keys: Vec<Option<Zeroizing<[u8; 32]>>> = Vec::with_capacity(peer_count);
        if mcount > 0 {
            for peer_usize in 0..peer_count {
                let peer = peer_usize as u32;
                if peer == my_index && mcount == 1 {
                    peer_shared_keys.push(None);
                    continue;
                }
                let mut shared_key =
                    ecdh_shared_key(&self.ecdh_private_key, &ecdh_public_keys[peer_usize]);
                for (dst, &src) in shared_key
                    .iter_mut()
                    .zip(peer_pq_cleartexts[peer_usize].as_bytes().iter())
                {
                    *dst ^= src;
                }
                if peer != my_index {
                    for (dst, &src) in shared_key
                        .iter_mut()
                        .zip(self.pq_cleartexts[peer_usize].as_bytes().iter())
                    {
                        *dst ^= src;
                    }
                }
                peer_shared_keys.push(Some(shared_key));
            }
        }

        Ok(
            self.derive_pads_from_shared_keys(
                &peer_shared_keys,
                my_index,
                sid,
                mcounts,
                compute_dc,
            ),
        )
    }

    fn derive_pads_from_shared_keys(
        &self,
        peer_shared_keys: &[Option<Zeroizing<[u8; 32]>>],
        my_index: u32,
        sid: &[u8],
        mcounts: &[u32],
        compute_dc: bool,
    ) -> SharedPads {
        let my_idx = my_index as usize;
        let mcount = mcounts[my_idx];
        let mtot: u32 = mcounts.iter().copied().sum();
        let mtot_usize = mtot as usize;

        let mut sr_secrets = vec![vec![Vec::new(); mtot_usize]; mcount as usize];
        let mut dc_pads = if compute_dc {
            vec![vec![[0u8; 20]; mtot_usize]; mcount as usize]
        } else {
            Vec::new()
        };

        let sid_len = sid.len();
        let key_end = sid_len.saturating_add(32);
        let total_len = key_end.saturating_add(4);
        let mut preimage = Zeroizing::new(vec![0u8; total_len]);
        preimage[..sid_len].copy_from_slice(sid);

        let mut tmp_msg = Zeroizing::new([0u8; 20]);
        for i in 0..mcount {
            let mut m = 0usize;
            for (peer_usize, &peer_mcount) in mcounts.iter().enumerate() {
                let peer = peer_usize as u32;
                let Some(shared_key) = &peer_shared_keys[peer_usize] else {
                    m = m.saturating_add(1);
                    continue;
                };

                preimage[sid_len..key_end].copy_from_slice(&**shared_key);

                for j in 0..peer_mcount {
                    if my_index == peer && j == i {
                        m = m.saturating_add(1);
                        continue;
                    }

                    let (seed_counter, nonce) = if my_index > peer || (my_index == peer && j > i) {
                        (j, i)
                    } else {
                        (i, j)
                    };
                    preimage[key_end..total_len].copy_from_slice(&seed_counter.to_le_bytes());

                    let mut prng_seed = Zeroizing::new(blake256::sum256(&preimage));
                    let mut prng = ChaCha20Prng::new(&*prng_seed, nonce);
                    prng_seed.zeroize();

                    sr_secrets[i as usize][m] = prng.next_bytes(32);
                    if compute_dc {
                        let pads = &mut dc_pads[i as usize];
                        for slot_pad in pads.iter_mut() {
                            prng.read(&mut *tmp_msg);
                            for (dst, &src) in slot_pad.iter_mut().zip(tmp_msg.iter()) {
                                *dst ^= src;
                            }
                        }
                    }
                    m = m.saturating_add(1);
                }
            }
        }

        SharedPads {
            sr_secrets,
            dc_pads,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn shared_secrets_debug_redacts_material() {
        let s = SharedSecrets {
            sr_secrets: vec![vec![vec![0xAB; 32]]],
            dc_secrets: vec![vec![vec![[0xCD; 20]]]],
        };
        let dbg = format!("{s:?}");
        assert!(dbg.contains("sr_rows: 1"));
        assert!(dbg.contains("dc_rows: 1"));
        assert!(!dbg.contains("171")); // 0xAB
        assert!(!dbg.contains("205")); // 0xCD
    }
}
