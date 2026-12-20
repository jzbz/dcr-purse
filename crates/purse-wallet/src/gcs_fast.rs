// Copyright (c) 2026 The dcr-purse developers
// Use of this source code is governed by an ISC license that can be found in
// the LICENSE file.

//! Fast, allocation-free GCS v2 (`blockcf2`) batch filter matcher for
//! discovery and SPV rescan (ADR-0014 R2/R3).
//!
//! `dcroxide_gcs::FilterV2::matches_any` allocates a `Vec<u64>`, hashes every
//! query script sequentially through a streaming `SipHasher24`, and sorts all
//! `Q` reduced values (`O(Q log Q)`) on every block filter. During discovery
//! with R2 batching (`Q` up to 4096) across 50,000+ small block filters
//! (`N` typically 1–64), that spends ~95% of CPU in `SipHasher24` and
//! `quicksort`.
//!
//! [`PreparedFilterScripts`] is mathematically identical to
//! `FilterV2::matches_any(key, data)` for `blockcf2` filters (`B = 19`,
//! `M = 784_931`), while eliminating both bottlenecks:
//!
//! 1. Pre-parses fixed-width scripts (25-byte P2PKH → 4 SipHash words,
//!    23-byte P2SH → 3 SipHash words) once per batch into 2-wide SoA pairs
//!    (8 state registers total — zero register spills on baseline x86_64).
//! 2. For filters with `N <= 128`, decodes the `N` Golomb-Rice values once
//!    into a 1 KiB stack array with two 1024-bit bloom masks; for `129 <= N <= 2048`
//!    (covering virtually all mainnet blocks), decodes into a 16 KiB stack
//!    array with two 4096-bit bloom masks, probing 2 scripts at a time with a
//!    branchless bloom bitmask before binary search.
//! 3. Falls back to `FilterV2::matches_any` for filters with `N > 2048` or
//!    non-`blockcf2` parameters.

use std::collections::{HashMap, HashSet};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Mutex, PoisonError};

use dcroxide_chainhash::Hash;
use dcroxide_gcs::{FilterV2, KEY_SIZE, blockcf2};

use crate::rescan::MainChainFilter;

/// Fast tier-1 stack buffer ceiling (small discovery/rescan blocks).
const SMALL_DECODED_N: usize = 128;

/// Fast tier-2 stack buffer ceiling (covers mainnet blocks averaging ~160
/// filter items as well as large staking/StakeShuffle blocks) before falling
/// back to `FilterV2::matches_any`.
const MAX_DECODED_N: usize = 2048;

const SIP_C0: u64 = 0x736f_6d65_7073_6575;
const SIP_C1: u64 = 0x646f_7261_6e64_6f6d;
const SIP_C2: u64 = 0x6c79_6765_6e65_7261;
const SIP_C3: u64 = 0x7465_6462_7974_6573;

/// Lifetime-free SoA SipHash-2-4 word tables shared by borrowed and owned
/// prepared script sets.
///
/// Uses 2-wide pairs (`2 * 4 = 8` 64-bit state words) so the entire SipHash-2-4
/// compression loop stays 100% resident in x86_64 general-purpose registers
/// without spilling to the stack on baseline x86_64 builds.
#[derive(Clone, Default)]
struct PreparedWords {
    /// 2-wide SoA pairs of 4-word SipHash inputs (scripts of length 24..=31,
    /// covering all 25-byte P2PKH scripts): `block[word_idx][lane]`.
    words4_soa2: Vec<[[u64; 2]; 4]>,
    /// Optional odd remainder 4-word input.
    words4_tail: Option<[u64; 4]>,
    /// 2-wide SoA pairs of 3-word SipHash inputs (scripts of length 16..=23,
    /// covering all 23-byte P2SH scripts): `block[word_idx][lane]`.
    words3_soa2: Vec<[[u64; 2]; 3]>,
    /// Optional odd remainder 3-word input.
    words3_tail: Option<[u64; 3]>,
}

impl PreparedWords {
    fn from_iter<'a, I>(iter: I) -> (Self, Vec<(usize, &'a [u8])>)
    where
        I: IntoIterator<Item = (usize, &'a [u8])>,
    {
        let mut w4_buf: Vec<[u64; 4]> = Vec::new();
        let mut w3_buf: Vec<[u64; 3]> = Vec::new();
        let mut other: Vec<(usize, &'a [u8])> = Vec::new();

        for (idx, s) in iter {
            let len = s.len();
            if len == 0 {
                continue;
            }
            if (24..=31).contains(&len) {
                w4_buf.push([
                    read_le_u64(&s[0..8]),
                    read_le_u64(&s[8..16]),
                    read_le_u64(&s[16..24]),
                    tail_word(len, &s[24..]),
                ]);
            } else if (16..=23).contains(&len) {
                w3_buf.push([
                    read_le_u64(&s[0..8]),
                    read_le_u64(&s[8..16]),
                    tail_word(len, &s[16..]),
                ]);
            } else {
                other.push((idx, s));
            }
        }

        let (w4_pairs, w4_rem) = w4_buf.as_chunks::<2>();
        let mut words4_soa2 = Vec::with_capacity(w4_pairs.len());
        for c in w4_pairs {
            words4_soa2.push([
                [c[0][0], c[1][0]],
                [c[0][1], c[1][1]],
                [c[0][2], c[1][2]],
                [c[0][3], c[1][3]],
            ]);
        }
        let words4_tail = w4_rem.first().copied();

        let (w3_pairs, w3_rem) = w3_buf.as_chunks::<2>();
        let mut words3_soa2 = Vec::with_capacity(w3_pairs.len());
        for c in w3_pairs {
            words3_soa2.push([[c[0][0], c[1][0]], [c[0][1], c[1][1]], [c[0][2], c[1][2]]]);
        }
        let words3_tail = w3_rem.first().copied();

        (
            Self {
                words4_soa2,
                words4_tail,
                words3_soa2,
                words3_tail,
            },
            other,
        )
    }

    #[inline]
    fn is_words_empty(&self) -> bool {
        self.words4_soa2.is_empty()
            && self.words4_tail.is_none()
            && self.words3_soa2.is_empty()
            && self.words3_tail.is_none()
    }

    #[inline]
    #[allow(clippy::too_many_arguments, reason = "hot monomorphized bloom prober")]
    fn probe_words_bloom<const WORDS: usize, const MASK: usize, const SHIFT: u32>(
        &self,
        iv0: u64,
        iv1: u64,
        iv2: u64,
        iv3: u64,
        modulus_nm: u64,
        m0: &[u64; WORDS],
        m1: &[u64; WORDS],
        fvals: &[u64],
        sorted: bool,
    ) -> bool {
        for block in &self.words4_soa2 {
            let [h0, h1] = siphash24_2x4(iv0, iv1, iv2, iv3, block);
            if check_terms2::<WORDS, MASK, SHIFT>(h0, h1, modulus_nm, m0, m1, fvals, sorted) {
                return true;
            }
        }
        if let Some(ref w) = self.words4_tail {
            let h = siphash24_1x4(iv0, iv1, iv2, iv3, w);
            if check_term_bloom::<WORDS, MASK, SHIFT>(
                fast_reduce(h, modulus_nm),
                m0,
                m1,
                fvals,
                sorted,
            ) {
                return true;
            }
        }
        for block in &self.words3_soa2 {
            let [h0, h1] = siphash24_2x3(iv0, iv1, iv2, iv3, block);
            if check_terms2::<WORDS, MASK, SHIFT>(h0, h1, modulus_nm, m0, m1, fvals, sorted) {
                return true;
            }
        }
        if let Some(ref w) = self.words3_tail {
            let h = siphash24_1x3(iv0, iv1, iv2, iv3, w);
            if check_term_bloom::<WORDS, MASK, SHIFT>(
                fast_reduce(h, modulus_nm),
                m0,
                m1,
                fvals,
                sorted,
            ) {
                return true;
            }
        }
        false
    }
}

/// Decodes the canonical CompactSize varint prefix of `bytes` when it matches
/// `n` (`1..=MAX_DECODED_N`), returning the remaining Golomb-Rice bitstream.
#[inline]
fn strip_canonical_varint_n(bytes: &[u8], n: usize) -> Option<&[u8]> {
    if n < 0xfd {
        if bytes.len() > 1 && usize::from(bytes[0]) == n {
            Some(&bytes[1..])
        } else {
            None
        }
    } else if n <= 0xffff {
        if bytes.len() > 3
            && bytes[0] == 0xfd
            && usize::from(u16::from_le_bytes([bytes[1], bytes[2]])) == n
        {
            Some(&bytes[3..])
        } else {
            None
        }
    } else {
        None
    }
}

/// Pre-parsed query script set for matching against many `FilterV2` filters.
pub struct PreparedFilterScripts<'a> {
    /// Original slice retained for fallback on large/non-blockcf2 filters.
    raw: &'a [&'a [u8]],
    words: PreparedWords,
    /// Any other non-empty scripts (`1..=15` or `>= 32` bytes).
    other: Vec<&'a [u8]>,
}

impl<'a> PreparedFilterScripts<'a> {
    /// Pre-parses `data` once for repeated matching across many block filters.
    #[must_use]
    pub fn new(data: &'a [&'a [u8]]) -> Self {
        let (words, other_pairs) = PreparedWords::from_iter(data.iter().copied().enumerate());
        let other = other_pairs.into_iter().map(|(_, s)| s).collect();
        Self {
            raw: data,
            words,
            other,
        }
    }

    /// Returns `true` when there are no non-empty query scripts.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.words.is_words_empty() && self.other.is_empty()
    }

    /// Returns whether any prepared script matches `filter` under `key`.
    ///
    /// Produces the exact same result as `filter.matches_any(key, data)` for
    /// all `blockcf2` filters (`B = 19`, `M = 784_931`).
    #[must_use]
    pub fn matches_v2(&self, filter: &FilterV2, key: [u8; KEY_SIZE]) -> bool {
        if self.is_empty() || filter.n() == 0 {
            return false;
        }
        let n = filter.n() as usize;
        if filter.b() == blockcf2::B
            && n <= MAX_DECODED_N
            && let Some(bitstream) = strip_canonical_varint_n(filter.bytes(), n)
        {
            if n <= SMALL_DECODED_N {
                return matches_v2_small(
                    &self.words,
                    self.other.iter().copied(),
                    n,
                    bitstream,
                    key,
                );
            }
            return matches_v2_large(&self.words, self.other.iter().copied(), n, bitstream, key);
        }
        filter.matches_any(key, self.raw)
    }
}

/// Owned, `'static` counterpart to [`PreparedFilterScripts`] that can be cached
/// inside `Arc` across rescan chunks and steady-state tip blocks without
/// cloning or re-packing watched filter scripts.
#[derive(Clone, Default)]
pub struct OwnedPreparedFilterScripts {
    raw: Vec<Vec<u8>>,
    words: PreparedWords,
    other_indices: Vec<usize>,
}

impl OwnedPreparedFilterScripts {
    /// Pre-parses `scripts` once into an owned reusable matcher.
    #[must_use]
    pub fn new(scripts: &[Vec<u8>]) -> Self {
        let raw: Vec<Vec<u8>> = scripts.iter().filter(|s| !s.is_empty()).cloned().collect();
        let (words, other_pairs) =
            PreparedWords::from_iter(raw.iter().map(Vec::as_slice).enumerate());
        let other_indices = other_pairs.into_iter().map(|(idx, _)| idx).collect();
        Self {
            raw,
            words,
            other_indices,
        }
    }

    /// Returns `true` when there are no non-empty query scripts.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.words.is_words_empty() && self.other_indices.is_empty()
    }

    /// Returns the number of non-empty scripts prepared in this matcher.
    #[must_use]
    pub fn len(&self) -> usize {
        self.raw.len()
    }

    /// Returns whether any prepared script matches `filter` under `key`.
    #[must_use]
    pub fn matches_v2(&self, filter: &FilterV2, key: [u8; KEY_SIZE]) -> bool {
        if self.is_empty() || filter.n() == 0 {
            return false;
        }
        let n = filter.n() as usize;
        if filter.b() == blockcf2::B
            && n <= MAX_DECODED_N
            && let Some(bitstream) = strip_canonical_varint_n(filter.bytes(), n)
        {
            let other_iter = self
                .other_indices
                .iter()
                .map(|&idx| self.raw[idx].as_slice());
            if n <= SMALL_DECODED_N {
                return matches_v2_small(&self.words, other_iter, n, bitstream, key);
            }
            return matches_v2_large(&self.words, other_iter, n, bitstream, key);
        }
        let refs: Vec<&[u8]> = self.raw.iter().map(Vec::as_slice).collect();
        filter.matches_any(key, &refs)
    }
}

#[inline]
fn matches_v2_small<'a, I>(
    words: &PreparedWords,
    other: I,
    n: usize,
    bitstream: &[u8],
    key: [u8; KEY_SIZE],
) -> bool
where
    I: IntoIterator<Item = &'a [u8]>,
{
    let mut reader = FastBitReader::new(bitstream);
    let mut vals = [0u64; SMALL_DECODED_N];
    let mut decoded = 0usize;
    let mut val = 0u64;
    let mut m0 = [0u64; 16];
    let mut m1 = [0u64; 16];
    let mut sorted = true;

    while decoded < n {
        let Some(q) = reader.read_unary() else {
            break;
        };
        let Some(rem) = reader.read_19_bits() else {
            break;
        };
        let delta = (q << blockcf2::B) | rem;
        let next_val = val.wrapping_add(delta);
        if decoded > 0 && next_val < val {
            sorted = false;
        }
        val = next_val;
        vals[decoded] = val;
        let b0 = (val as usize) & 1023;
        let b1 = ((val >> 10) as usize) & 1023;
        m0[b0 >> 6] |= 1u64 << (b0 & 63);
        m1[b1 >> 6] |= 1u64 << (b1 & 63);
        decoded = decoded.saturating_add(1);
    }
    if decoded == 0 {
        return false;
    }
    let fvals = &vals[..decoded];
    let modulus_nm = (n as u64).wrapping_mul(blockcf2::M);
    let k0 = read_le_u64(&key[0..8]);
    let k1 = read_le_u64(&key[8..16]);
    let iv0 = k0 ^ SIP_C0;
    let iv1 = k1 ^ SIP_C1;
    let iv2 = k0 ^ SIP_C2;
    let iv3 = k1 ^ SIP_C3;

    if words
        .probe_words_bloom::<16, 1023, 10>(iv0, iv1, iv2, iv3, modulus_nm, &m0, &m1, fvals, sorted)
    {
        return true;
    }
    for s in other {
        let h = siphash24_bytes(iv0, iv1, iv2, iv3, s);
        if check_term_bloom::<16, 1023, 10>(fast_reduce(h, modulus_nm), &m0, &m1, fvals, sorted) {
            return true;
        }
    }
    false
}

#[inline(never)]
fn matches_v2_large<'a, I>(
    words: &PreparedWords,
    other: I,
    n: usize,
    bitstream: &[u8],
    key: [u8; KEY_SIZE],
) -> bool
where
    I: IntoIterator<Item = &'a [u8]>,
{
    let mut reader = FastBitReader::new(bitstream);
    let mut vals = [0u64; MAX_DECODED_N];
    let mut decoded = 0usize;
    let mut val = 0u64;
    let mut m0 = [0u64; 64];
    let mut m1 = [0u64; 64];
    let mut sorted = true;

    while decoded < n {
        let Some(q) = reader.read_unary() else {
            break;
        };
        let Some(rem) = reader.read_19_bits() else {
            break;
        };
        let delta = (q << blockcf2::B) | rem;
        let next_val = val.wrapping_add(delta);
        if decoded > 0 && next_val < val {
            sorted = false;
        }
        val = next_val;
        vals[decoded] = val;
        let b0 = (val as usize) & 4095;
        let b1 = ((val >> 12) as usize) & 4095;
        m0[b0 >> 6] |= 1u64 << (b0 & 63);
        m1[b1 >> 6] |= 1u64 << (b1 & 63);
        decoded = decoded.saturating_add(1);
    }
    if decoded == 0 {
        return false;
    }
    let fvals = &vals[..decoded];
    let modulus_nm = (n as u64).wrapping_mul(blockcf2::M);
    let k0 = read_le_u64(&key[0..8]);
    let k1 = read_le_u64(&key[8..16]);
    let iv0 = k0 ^ SIP_C0;
    let iv1 = k1 ^ SIP_C1;
    let iv2 = k0 ^ SIP_C2;
    let iv3 = k1 ^ SIP_C3;

    if words
        .probe_words_bloom::<64, 4095, 12>(iv0, iv1, iv2, iv3, modulus_nm, &m0, &m1, fvals, sorted)
    {
        return true;
    }
    for s in other {
        let h = siphash24_bytes(iv0, iv1, iv2, iv3, s);
        if check_term_bloom::<64, 4095, 12>(fast_reduce(h, modulus_nm), &m0, &m1, fvals, sorted) {
            return true;
        }
    }
    false
}

/// Matches a slice of `MainChainFilter`s against `data_refs` in parallel
/// across available CPU cores (ADR-0014 R3), optionally skipping blocks
/// already present in `skip_cache`, and appends matching block hashes in exact
/// block order.
pub fn match_cfilters_v2_into(
    filters: &[MainChainFilter],
    skip_cache: Option<&HashMap<Hash, HashSet<Vec<u8>>>>,
    data_refs: &[&[u8]],
    out: &mut Vec<Hash>,
) {
    if filters.is_empty() || data_refs.is_empty() {
        return;
    }
    let prepared = PreparedFilterScripts::new(data_refs);
    if prepared.is_empty() {
        return;
    }

    if filters.len() < 128 {
        for cf in filters {
            if cf.filter.n() > 0
                && skip_cache.is_none_or(|c| !c.contains_key(&cf.block_hash))
                && prepared.matches_v2(&cf.filter, cf.key)
            {
                out.push(cf.block_hash);
            }
        }
        return;
    }

    let workers = std::thread::available_parallelism()
        .map(std::num::NonZeroUsize::get)
        .unwrap_or(1)
        .min(filters.len());
    // Fine-grained dynamic work-stealing chunks so workers balance across
    // sparse early-chain blocks (N ~ 5) and dense late-chain blocks (N ~ 400).
    let chunk_size = filters
        .len()
        .div_ceil(workers.saturating_mul(8))
        .clamp(64, 1024);
    let prepared_ref = &prepared;
    let chunks: Vec<&[MainChainFilter]> = filters.chunks(chunk_size).collect();
    let results: Vec<Mutex<Vec<Hash>>> =
        (0..chunks.len()).map(|_| Mutex::new(Vec::new())).collect();
    let next_idx = AtomicUsize::new(0);
    let work = || {
        loop {
            let idx = next_idx.fetch_add(1, Ordering::Relaxed);
            let Some(&chunk) = chunks.get(idx) else {
                break;
            };
            let mut local = Vec::new();
            for cf in chunk {
                if cf.filter.n() > 0
                    && skip_cache.is_none_or(|c| !c.contains_key(&cf.block_hash))
                    && prepared_ref.matches_v2(&cf.filter, cf.key)
                {
                    local.push(cf.block_hash);
                }
            }
            *results[idx].lock().unwrap_or_else(PoisonError::into_inner) = local;
        }
    };
    std::thread::scope(|s| {
        for _ in 1..workers.min(chunks.len()) {
            let _ = std::thread::Builder::new()
                .name("wallet-gcs-match".into())
                .spawn_scoped(s, work);
        }
        work();
    });
    for slot in results {
        out.extend(slot.into_inner().unwrap_or_else(PoisonError::into_inner));
    }
}

#[inline(always)]
fn read_le_u64(b: &[u8]) -> u64 {
    let mut arr = [0u8; 8];
    arr.copy_from_slice(b);
    u64::from_le_bytes(arr)
}

#[inline(always)]
fn tail_word(total_len: usize, tail: &[u8]) -> u64 {
    let mut b = ((total_len as u64) & 0xff) << 56;
    for (i, &byte) in tail.iter().enumerate() {
        b |= u64::from(byte) << (i << 3);
    }
    b
}

#[inline(always)]
#[allow(
    clippy::arithmetic_side_effects,
    reason = "product of two u64 values fits in u128"
)]
fn fast_reduce(x: u64, n: u64) -> u64 {
    ((u128::from(x) * u128::from(n)) >> 64) as u64
}

#[inline(always)]
fn check_exact(term: u64, fvals: &[u64], sorted: bool) -> bool {
    if fvals.len() <= 16 || !sorted {
        fvals.contains(&term)
    } else {
        fvals.binary_search(&term).is_ok()
    }
}

#[inline(always)]
fn check_term_bloom<const WORDS: usize, const MASK: usize, const SHIFT: u32>(
    term: u64,
    m0: &[u64; WORDS],
    m1: &[u64; WORDS],
    fvals: &[u64],
    sorted: bool,
) -> bool {
    let b0 = (term as usize) & MASK;
    let b1 = ((term >> SHIFT) as usize) & MASK;
    if ((m0[b0 >> 6] >> (b0 & 63)) & (m1[b1 >> 6] >> (b1 & 63)) & 1) == 0 {
        return false;
    }
    check_exact(term, fvals, sorted)
}

#[inline(always)]
fn check_terms2<const WORDS: usize, const MASK: usize, const SHIFT: u32>(
    h0: u64,
    h1: u64,
    modulus_nm: u64,
    m0: &[u64; WORDS],
    m1: &[u64; WORDS],
    fvals: &[u64],
    sorted: bool,
) -> bool {
    let t0 = fast_reduce(h0, modulus_nm);
    let t1 = fast_reduce(h1, modulus_nm);
    let b00 = (t0 as usize) & MASK;
    let b01 = ((t0 >> SHIFT) as usize) & MASK;
    let b10 = (t1 as usize) & MASK;
    let b11 = ((t1 >> SHIFT) as usize) & MASK;
    let p0 = (m0[b00 >> 6] >> (b00 & 63)) & (m1[b01 >> 6] >> (b01 & 63)) & 1;
    let p1 = (m0[b10 >> 6] >> (b10 & 63)) & (m1[b11 >> 6] >> (b11 & 63)) & 1;
    if (p0 | p1) != 0 {
        if p0 != 0 && check_exact(t0, fvals, sorted) {
            return true;
        }
        if p1 != 0 && check_exact(t1, fvals, sorted) {
            return true;
        }
    }
    false
}

/// MSB-first word-buffered Golomb-Rice bit reader matching `dcroxide-gcs`.
struct FastBitReader<'a> {
    bytes: &'a [u8],
    /// Left-aligned unread bits; all low `(64 - bits)` bits are zero.
    buf: u64,
    /// Number of valid bits currently in `buf` (`0..=64`).
    bits: u32,
}

impl<'a> FastBitReader<'a> {
    #[inline(always)]
    fn new(bytes: &'a [u8]) -> Self {
        Self {
            bytes,
            buf: 0,
            bits: 0,
        }
    }

    #[inline(always)]
    #[allow(
        clippy::arithmetic_side_effects,
        reason = "guards ensure self.bits <= 32 before 32-bit load and <= 56 before 8-bit load"
    )]
    fn refill(&mut self) {
        if self.bits <= 32 && self.bytes.len() >= 4 {
            let w =
                u32::from_be_bytes([self.bytes[0], self.bytes[1], self.bytes[2], self.bytes[3]]);
            self.buf |= u64::from(w) << (32 - self.bits);
            self.bits += 32;
            self.bytes = &self.bytes[4..];
        }
        while self.bits <= 56 && !self.bytes.is_empty() {
            self.buf |= u64::from(self.bytes[0]) << (56 - self.bits);
            self.bits += 8;
            self.bytes = &self.bytes[1..];
        }
    }

    #[inline(always)]
    #[allow(
        clippy::arithmetic_side_effects,
        reason = "ones < self.bits <= 64 guarantees consume = ones + 1 <= self.bits"
    )]
    fn read_unary(&mut self) -> Option<u64> {
        let mut q: u64 = 0;
        loop {
            self.refill();
            if self.bits == 0 {
                return None;
            }
            let ones = self.buf.leading_ones();
            if ones < self.bits {
                let consume = ones + 1;
                q = q.wrapping_add(u64::from(ones));
                self.buf = if consume == 64 {
                    0
                } else {
                    self.buf << consume
                };
                self.bits -= consume;
                return Some(q);
            }
            q = q.wrapping_add(u64::from(self.bits));
            self.buf = 0;
            self.bits = 0;
        }
    }

    #[inline(always)]
    #[allow(
        clippy::arithmetic_side_effects,
        reason = "guard ensures self.bits >= B (19)"
    )]
    fn read_19_bits(&mut self) -> Option<u64> {
        const B: u32 = blockcf2::B as u32;
        self.refill();
        if self.bits < B {
            return None;
        }
        let rem = self.buf >> (64 - B);
        self.buf <<= B;
        self.bits -= B;
        Some(rem)
    }
}

#[inline(always)]
fn sipround(v0: &mut u64, v1: &mut u64, v2: &mut u64, v3: &mut u64) {
    *v0 = v0.wrapping_add(*v1);
    *v1 = v1.rotate_left(13);
    *v1 ^= *v0;
    *v0 = v0.rotate_left(32);
    *v2 = v2.wrapping_add(*v3);
    *v3 = v3.rotate_left(16);
    *v3 ^= *v2;
    *v0 = v0.wrapping_add(*v3);
    *v3 = v3.rotate_left(21);
    *v3 ^= *v0;
    *v2 = v2.wrapping_add(*v1);
    *v1 = v1.rotate_left(17);
    *v1 ^= *v2;
    *v2 = v2.rotate_left(32);
}

#[inline(always)]
fn sipround2(v0: &mut [u64; 2], v1: &mut [u64; 2], v2: &mut [u64; 2], v3: &mut [u64; 2]) {
    v0[0] = v0[0].wrapping_add(v1[0]);
    v0[1] = v0[1].wrapping_add(v1[1]);
    v1[0] = v1[0].rotate_left(13);
    v1[1] = v1[1].rotate_left(13);
    v1[0] ^= v0[0];
    v1[1] ^= v0[1];
    v0[0] = v0[0].rotate_left(32);
    v0[1] = v0[1].rotate_left(32);

    v2[0] = v2[0].wrapping_add(v3[0]);
    v2[1] = v2[1].wrapping_add(v3[1]);
    v3[0] = v3[0].rotate_left(16);
    v3[1] = v3[1].rotate_left(16);
    v3[0] ^= v2[0];
    v3[1] ^= v2[1];

    v0[0] = v0[0].wrapping_add(v3[0]);
    v0[1] = v0[1].wrapping_add(v3[1]);
    v3[0] = v3[0].rotate_left(21);
    v3[1] = v3[1].rotate_left(21);
    v3[0] ^= v0[0];
    v3[1] ^= v0[1];

    v2[0] = v2[0].wrapping_add(v1[0]);
    v2[1] = v2[1].wrapping_add(v1[1]);
    v1[0] = v1[0].rotate_left(17);
    v1[1] = v1[1].rotate_left(17);
    v1[0] ^= v2[0];
    v1[1] ^= v2[1];
    v2[0] = v2[0].rotate_left(32);
    v2[1] = v2[1].rotate_left(32);
}

#[inline(always)]
fn siphash24_2x4(iv0: u64, iv1: u64, iv2: u64, iv3: u64, block: &[[u64; 2]; 4]) -> [u64; 2] {
    let mut v0 = [iv0, iv0];
    let mut v1 = [iv1, iv1];
    let mut v2 = [iv2, iv2];
    let mut v3 = [iv3, iv3];

    for m in block {
        v3[0] ^= m[0];
        v3[1] ^= m[1];
        sipround2(&mut v0, &mut v1, &mut v2, &mut v3);
        sipround2(&mut v0, &mut v1, &mut v2, &mut v3);
        v0[0] ^= m[0];
        v0[1] ^= m[1];
    }
    v2[0] ^= 0xff;
    v2[1] ^= 0xff;
    sipround2(&mut v0, &mut v1, &mut v2, &mut v3);
    sipround2(&mut v0, &mut v1, &mut v2, &mut v3);
    sipround2(&mut v0, &mut v1, &mut v2, &mut v3);
    sipround2(&mut v0, &mut v1, &mut v2, &mut v3);
    [v0[0] ^ v1[0] ^ v2[0] ^ v3[0], v0[1] ^ v1[1] ^ v2[1] ^ v3[1]]
}

#[inline(always)]
fn siphash24_2x3(iv0: u64, iv1: u64, iv2: u64, iv3: u64, block: &[[u64; 2]; 3]) -> [u64; 2] {
    let mut v0 = [iv0, iv0];
    let mut v1 = [iv1, iv1];
    let mut v2 = [iv2, iv2];
    let mut v3 = [iv3, iv3];

    for m in block {
        v3[0] ^= m[0];
        v3[1] ^= m[1];
        sipround2(&mut v0, &mut v1, &mut v2, &mut v3);
        sipround2(&mut v0, &mut v1, &mut v2, &mut v3);
        v0[0] ^= m[0];
        v0[1] ^= m[1];
    }
    v2[0] ^= 0xff;
    v2[1] ^= 0xff;
    sipround2(&mut v0, &mut v1, &mut v2, &mut v3);
    sipround2(&mut v0, &mut v1, &mut v2, &mut v3);
    sipround2(&mut v0, &mut v1, &mut v2, &mut v3);
    sipround2(&mut v0, &mut v1, &mut v2, &mut v3);
    [v0[0] ^ v1[0] ^ v2[0] ^ v3[0], v0[1] ^ v1[1] ^ v2[1] ^ v3[1]]
}

#[inline(always)]
fn siphash24_1x4(iv0: u64, iv1: u64, iv2: u64, iv3: u64, words: &[u64; 4]) -> u64 {
    let mut v0 = iv0;
    let mut v1 = iv1;
    let mut v2 = iv2;
    let mut v3 = iv3;

    for &m in words {
        v3 ^= m;
        sipround(&mut v0, &mut v1, &mut v2, &mut v3);
        sipround(&mut v0, &mut v1, &mut v2, &mut v3);
        v0 ^= m;
    }
    v2 ^= 0xff;
    sipround(&mut v0, &mut v1, &mut v2, &mut v3);
    sipround(&mut v0, &mut v1, &mut v2, &mut v3);
    sipround(&mut v0, &mut v1, &mut v2, &mut v3);
    sipround(&mut v0, &mut v1, &mut v2, &mut v3);
    v0 ^ v1 ^ v2 ^ v3
}

#[inline(always)]
fn siphash24_1x3(iv0: u64, iv1: u64, iv2: u64, iv3: u64, words: &[u64; 3]) -> u64 {
    let mut v0 = iv0;
    let mut v1 = iv1;
    let mut v2 = iv2;
    let mut v3 = iv3;

    for &m in words {
        v3 ^= m;
        sipround(&mut v0, &mut v1, &mut v2, &mut v3);
        sipround(&mut v0, &mut v1, &mut v2, &mut v3);
        v0 ^= m;
    }
    v2 ^= 0xff;
    sipround(&mut v0, &mut v1, &mut v2, &mut v3);
    sipround(&mut v0, &mut v1, &mut v2, &mut v3);
    sipround(&mut v0, &mut v1, &mut v2, &mut v3);
    sipround(&mut v0, &mut v1, &mut v2, &mut v3);
    v0 ^ v1 ^ v2 ^ v3
}

#[inline]
fn siphash24_bytes(iv0: u64, iv1: u64, iv2: u64, iv3: u64, data: &[u8]) -> u64 {
    let mut v0 = iv0;
    let mut v1 = iv1;
    let mut v2 = iv2;
    let mut v3 = iv3;

    let (chunks, rem) = data.as_chunks::<8>();
    for chunk in chunks {
        let m = u64::from_le_bytes(*chunk);
        v3 ^= m;
        sipround(&mut v0, &mut v1, &mut v2, &mut v3);
        sipround(&mut v0, &mut v1, &mut v2, &mut v3);
        v0 ^= m;
    }
    let last = tail_word(data.len(), rem);
    v3 ^= last;
    sipround(&mut v0, &mut v1, &mut v2, &mut v3);
    sipround(&mut v0, &mut v1, &mut v2, &mut v3);
    v0 ^= last;

    v2 ^= 0xff;
    sipround(&mut v0, &mut v1, &mut v2, &mut v3);
    sipround(&mut v0, &mut v1, &mut v2, &mut v3);
    sipround(&mut v0, &mut v1, &mut v2, &mut v3);
    sipround(&mut v0, &mut v1, &mut v2, &mut v3);
    v0 ^ v1 ^ v2 ^ v3
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Lcg(u64);

    impl Lcg {
        fn next_u64(&mut self) -> u64 {
            self.0 = self
                .0
                .wrapping_mul(6_364_136_223_846_793_005)
                .wrapping_add(1_442_695_040_888_963_407);
            self.0
        }

        fn fill(&mut self, buf: &mut [u8]) {
            for b in buf.iter_mut() {
                *b = (self.next_u64() >> 32) as u8;
            }
        }
    }

    #[test]
    fn fast_matches_v2_equals_dcroxide_gcs_across_randomized_inputs() {
        let mut rng = Lcg(0x0123_4567_89ab_cdef);

        // Cover empty, small, tier-1 boundary (128), CompactSize 1->3 byte
        // boundary (252, 253), tier-2 boundary (2048), and fallback (>2048) N,
        // across all script length classes (0, 1..=15, 16..=23, 24..=31, >=32).
        let n_cases = [
            0usize, 1, 2, 7, 8, 16, 17, 63, 64, 127, 128, 129, 200, 252, 253, 512, 1024, 2048, 2049,
        ];
        let q_cases = [0usize, 1, 3, 4, 5, 7, 8, 9, 12, 13, 17, 64];

        for &n in &n_cases {
            for trial in 0..8 {
                let mut key = [0u8; KEY_SIZE];
                rng.fill(&mut key);

                let mut entries = Vec::with_capacity(n);
                for i in 0..n {
                    let len = match (i + trial) % 5 {
                        0 => 25,
                        1 => 23,
                        2 => 1 + (i % 15),
                        3 => 24 + (i % 8),
                        _ => 32 + (i % 20),
                    };
                    let mut item = vec![0u8; len];
                    rng.fill(&mut item);
                    entries.push(item);
                }
                let entry_refs: Vec<&[u8]> = entries.iter().map(Vec::as_slice).collect();
                let filter =
                    FilterV2::new(blockcf2::B, blockcf2::M, key, &entry_refs).expect("build");

                for &q in &q_cases {
                    // 1. Random non-member queries (including empty entries).
                    let mut queries = Vec::with_capacity(q);
                    for i in 0..q {
                        let len = match (i + trial) % 6 {
                            0 => 25,
                            1 => 23,
                            2 => 0,
                            3 => 1 + (i % 15),
                            4 => 24 + (i % 8),
                            _ => 32 + (i % 25),
                        };
                        let mut item = vec![0u8; len];
                        rng.fill(&mut item);
                        queries.push(item);
                    }
                    let q_refs: Vec<&[u8]> = queries.iter().map(Vec::as_slice).collect();
                    let prepared = PreparedFilterScripts::new(&q_refs);
                    let owned = OwnedPreparedFilterScripts::new(&queries);
                    let expected = filter.matches_any(key, &q_refs);
                    assert_eq!(
                        prepared.matches_v2(&filter, key),
                        expected,
                        "miss mismatch for n={n} q={q} trial={trial}"
                    );
                    assert_eq!(
                        owned.matches_v2(&filter, key),
                        expected,
                        "owned miss mismatch for n={n} q={q} trial={trial}"
                    );

                    // 2. Inject an actual member at a deterministic position.
                    if n > 0 && q > 0 {
                        let hit_idx = (trial + q) % n;
                        let pos = trial % q;
                        queries[pos] = entries[hit_idx].clone();
                        let q_refs: Vec<&[u8]> = queries.iter().map(Vec::as_slice).collect();
                        let prepared = PreparedFilterScripts::new(&q_refs);
                        let owned = OwnedPreparedFilterScripts::new(&queries);
                        assert!(
                            prepared.matches_v2(&filter, key),
                            "missed injected member for n={n} q={q} trial={trial}"
                        );
                        assert!(
                            owned.matches_v2(&filter, key),
                            "owned missed injected member for n={n} q={q} trial={trial}"
                        );
                        assert_eq!(
                            prepared.matches_v2(&filter, key),
                            filter.matches_any(key, &q_refs)
                        );
                    }
                }
            }
        }
    }

    #[test]
    fn fast_matches_v2_matches_dcroxide_gcs_on_truncated_bitstreams() {
        let mut rng = Lcg(0xfeed_face_cafe_beef);
        let mut key = [0u8; KEY_SIZE];
        rng.fill(&mut key);

        let mut entries = Vec::new();
        for _ in 0..12 {
            let mut item = vec![0u8; 25];
            rng.fill(&mut item);
            entries.push(item);
        }
        let refs: Vec<&[u8]> = entries.iter().map(Vec::as_slice).collect();
        let full = FilterV2::new(blockcf2::B, blockcf2::M, key, &refs).expect("build");
        let full_bytes = full.bytes();

        for trunc_len in 0..=full_bytes.len() {
            let Ok(f) = FilterV2::from_bytes(blockcf2::B, blockcf2::M, &full_bytes[..trunc_len])
            else {
                continue;
            };
            for e in &entries {
                let q = [e.as_slice()];
                let prepared = PreparedFilterScripts::new(&q);
                assert_eq!(
                    prepared.matches_v2(&f, key),
                    f.matches_any(key, &q),
                    "truncated len {trunc_len}"
                );
            }
            let prepared_all = PreparedFilterScripts::new(&refs);
            assert_eq!(
                prepared_all.matches_v2(&f, key),
                f.matches_any(key, &refs),
                "truncated all len {trunc_len}"
            );
        }
    }
}
