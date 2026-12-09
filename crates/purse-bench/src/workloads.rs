// Copyright (c) 2026 The dcr-purse developers
// Use of this source code is governed by an ISC license that can be found in
// the LICENSE file.

//! The workloads, in the order, with the names and on the inputs of the Go
//! side (`tools/oracle/cmd/bench`). Each group draws its inputs from
//! SplitMix64 with a seed of its own, so the two sides build them alike;
//! the `CHECK` lines prove it.

use std::collections::{BTreeMap, HashMap};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

use dcroxide_chaincfg::Params;
use dcroxide_chainhash::Hash;
use dcroxide_txscript::stdaddr::{self, Address};
use dcroxide_txscript::{OP_TADD, SIG_HASH_ALL};
use dcroxide_wire::{MsgBlock, MsgTx, OutPoint, TxIn, TxOut};
use hmac::{Hmac, KeyInit, Mac};
use purse_dcrutil::Amount;
use purse_dcrutil::wif::Wif;
use purse_errors::AnyError;
use purse_hdkeychain::{ExtendedKey, HARDENED_KEY_START, HdVersions};
use purse_snacl::{Argon2idParams, CryptoKey, Limits, OsRandom, RandomSourceError, SecretKey};
use purse_testutil::{SplitMix64, hex};
use purse_txauthor::ChangeSource;
use purse_txrules::fee_for_serialize_size;
use purse_txrules::txsizes::{
    P2PKH_PK_SCRIPT_SIZE, REDEEM_P2PKH_SIG_SCRIPT_SIZE, estimate_serialize_size,
};
use purse_wallet::{
    Cancel, Ctx, FilterProof, GapPolicy, MixMessage, NetworkBackend, OutputSelectionAlgorithm,
    PrevScripts, ProcessRandom, RescanSave, Wallet, verify_message,
};
use sha2::{Digest, Sha256, Sha512};

use crate::harness::Harness;

/// The number of addresses of the 20,000-address workload (200 in smoke
/// mode).
pub fn address_count(smoke: bool) -> u32 {
    if smoke { 200 } else { 20_000 }
}

/// scrypt's `N` for the master-key derivation: snacl's default, 16384
/// (1024 in smoke mode).
pub fn snacl_n(smoke: bool) -> i64 {
    if smoke { 1024 } else { purse_snacl::DEFAULT_N }
}

/// Argon2id's memory in KiB: dcrwallet's 256 MiB (1 MiB in smoke mode).
pub fn argon2_memory(smoke: bool) -> u32 {
    if smoke {
        1024
    } else {
        Argon2idParams::DEFAULT_MEMORY
    }
}

/// The number of different addresses the base58check workloads
/// (`crypto.base58check_encode`, `crypto.base58check_decode`) cycle
/// through: 16,384, as dcroxide's own base58 benchmark draws, far more
/// strings than a branch predictor can learn. Not reduced in smoke mode:
/// drawing them is cheap, so the test suite holds the whole set to Go's.
pub const ADDRESS_SET_SIZE: u32 = 16_384;

/// The number of different extended public keys `hd.xpub_string` and
/// `hd.parse_xpub` cycle through: 16,384, as for the addresses (256 in smoke
/// mode, where each key's derivation runs unoptimised).
pub fn xpub_set_size(smoke: bool) -> u32 {
    if smoke { 256 } else { 16_384 }
}

/// The base58check workloads' inputs: [`ADDRESS_SET_SIZE`] 20-byte hashes
/// drawn from SplitMix64 with a seed of their own, and each hash's
/// base58check string with the version `ver` (with mainnet's P2PKH
/// version, a mainnet address).
pub fn address_set(ver: [u8; 2]) -> (Vec<[u8; 20]>, Vec<String>) {
    let mut rng = SplitMix64(0x6235_3861);
    let hashes: Vec<[u8; 20]> = (0..ADDRESS_SET_SIZE)
        .map(|_| {
            let mut h = [0u8; 20];
            rng.fill(&mut h);
            h
        })
        .collect();
    let strings = hashes
        .iter()
        .map(|h| dcroxide_base58::check_encode(h, ver))
        .collect();
    (hashes, strings)
}

/// The solver's degrees: a small mix, a 64-peer mix and ADR-0010's gate
/// size (4, 8 and 32 in smoke mode).
pub fn mix_degrees(smoke: bool) -> [usize; 3] {
    if smoke { [4, 8, 32] } else { [20, 64, 512] }
}

/// Runs every selected workload.
pub fn run_all<W: Write>(h: &mut Harness<W>) {
    hd(h);
    primitives(h);
    snacl(h);
    kdf(h);
    amounts(h);
    mix(h);
    sign(h);
    createtx(h);
    crate::restore::run(h);
    crate::rpcsync::run_rpcsync(h);
    crate::jsonrpc::run(h);
    crate::spv::run_spv(h);
    crate::grpc::run(h);
}

/// SHA-256 over the lines, each followed by a newline, in hex.
pub fn sha256_lines<S: AsRef<str>>(lines: &[S]) -> String {
    let mut hasher = Sha256::new();
    for l in lines {
        hasher.update(l.as_ref().as_bytes());
        hasher.update(b"\n");
    }
    hex(&hasher.finalize())
}

fn h(i: u32) -> u32 {
    HARDENED_KEY_START | i
}

fn p2pkh(pub_key: &[u8], params: &Params) -> Address {
    stdaddr::new_address_pub_key_hash_ecdsa_secp256k1_v0(&stdaddr::hash160(pub_key), params)
        .expect("a 20-byte hash")
}

/// A random source that serves fixed bytes, for the values the Go side
/// builds with a fixed nonce or salt.
fn fixed(bytes: &[u8]) -> impl FnMut(&mut [u8]) -> Result<(), RandomSourceError> + '_ {
    move |buf: &mut [u8]| {
        buf.copy_from_slice(&bytes[..buf.len()]);
        Ok(())
    }
}

fn hd<W: Write>(bench: &mut Harness<W>) {
    let params = dcroxide_chaincfg::mainnet_params();
    let versions = HdVersions {
        private: params.hd_private_key_id,
        public: params.hd_public_key_id,
    };
    let seed: Vec<u8> = (0..32u8).collect();
    let master = ExtendedKey::new_master(&seed, &versions).expect("master");
    let acct = [h(44), h(42), h(0)]
        .into_iter()
        .try_fold(master.clone(), |k, i| k.child(i))
        .expect("account");
    let acct_pub = acct.neuter();
    let acct_pub_string = acct_pub.string();
    let branch_pub = acct_pub.child(0).expect("branch");
    let branch_priv = acct.child(0).expect("branch");

    bench.check("hd.master_pub", hex(master.serialized_pub_key()));
    bench.check("hd.acct_xpub", &*acct_pub_string);
    let h7 = acct.child(h(7)).expect("child");
    bench.check("hd.hardened7_pub", hex(h7.serialized_pub_key()));
    let p7 = branch_priv.child(7).expect("child");
    bench.check("hd.priv7_pub", hex(p7.serialized_pub_key()));
    let c7 = branch_pub.child(7).expect("child");
    bench.check("hd.pub7_pub", hex(c7.serialized_pub_key()));
    bench.check(
        "hd.pub7_script",
        hex(&p2pkh(c7.serialized_pub_key(), &params).payment_script().1),
    );

    let mut ctr = 0u32;
    let mut next = move || {
        ctr = ctr.wrapping_add(1) & 0x7fff_ffff;
        ctr
    };
    bench.bench("hd.master", |n| {
        let mut x = 0u64;
        for _ in 0..n {
            let m = ExtendedKey::new_master(&seed, &versions).expect("master");
            x ^= u64::from(m.serialized_pub_key()[1]);
        }
        x
    });
    bench.bench("hd.hardened_child", |n| {
        let mut x = 0u64;
        for _ in 0..n {
            let c = acct.child(h(next())).expect("child");
            x ^= u64::from(c.serialized_pub_key()[1]);
        }
        x
    });
    bench.bench("hd.priv_child", |n| {
        let mut x = 0u64;
        for _ in 0..n {
            let c = branch_priv.child(next()).expect("child");
            x ^= u64::from(c.serialized_pub_key()[1]);
        }
        x
    });
    bench.bench("hd.pub_child", |n| {
        let mut x = 0u64;
        for _ in 0..n {
            let c = branch_pub.child(next()).expect("child");
            x ^= u64::from(c.serialized_pub_key()[1]);
        }
        x
    });
    bench.bench("hd.address", |n| {
        let mut x = 0u64;
        for _ in 0..n {
            let c = branch_pub.child(next()).expect("child");
            x ^= u64::from(p2pkh(c.serialized_pub_key(), &params).encode().as_bytes()[3]);
        }
        x
    });
    bench.bench("hd.script", |n| {
        let mut x = 0u64;
        for _ in 0..n {
            let c = branch_pub.child(next()).expect("child");
            let (_, s) = p2pkh(c.serialized_pub_key(), &params).payment_script();
            x ^= u64::from(s[5]);
        }
        x
    });

    // The 20,000-address workload: the first addresses of a branch, as
    // dcrwallet derives them for discovery and for the address pool, on one
    // thread.
    let count = address_count(bench.config().smoke);
    let addrs = || -> Vec<String> {
        (0..count)
            .map(|i| {
                let c = branch_pub.child(i).expect("child");
                p2pkh(c.serialized_pub_key(), &params).encode()
            })
            .collect()
    };
    if bench.selected("hd.addr20k") {
        let a = addrs();
        bench.check("hd.addr20k_first", &a[0]);
        bench.check("hd.addr20k_last", &a[a.len() - 1]);
        bench.check("hd.addr20k_sha256", sha256_lines(&a));
    }
    bench.bench_once("hd.addr20k", || addrs().len() as u64);

    // The extended-key workloads cycle through the first keys of the
    // public branch, each a different string, so that neither side's
    // branch predictor replays one string's base58 work.
    if !bench.any_selected(&["hd.xpub_string", "hd.parse_xpub"]) {
        return;
    }
    let count = xpub_set_size(bench.config().smoke);
    let mask = u64::from(count - 1);
    let keys: Vec<ExtendedKey> = (0..count)
        .map(|i| branch_pub.child(i).expect("child"))
        .collect();
    let strings: Vec<String> = keys.iter().map(|k| k.string().to_string()).collect();
    let parsed: Vec<String> = strings
        .iter()
        .zip(&keys)
        .map(|(s, k)| {
            let p = ExtendedKey::new_key_from_string(s, &versions).expect("parse");
            assert_eq!(p.serialized_pub_key(), k.serialized_pub_key(), "{s}");
            hex(p.serialized_pub_key())
        })
        .collect();
    bench.check("hd.xpub_set_count", count);
    bench.check("hd.xpub_set_sha256", sha256_lines(&strings));
    bench.check("hd.xpub_set_parsed_sha256", sha256_lines(&parsed));
    bench.bench("hd.xpub_string", |n| {
        let mut x = 0u64;
        for i in 0..n {
            x ^= u64::from(keys[(i & mask) as usize].string().as_bytes()[5]);
        }
        x
    });
    bench.bench("hd.parse_xpub", |n| {
        let mut x = 0u64;
        for i in 0..n {
            let s = &strings[(i & mask) as usize];
            let k = ExtendedKey::new_key_from_string(s, &versions).expect("parse");
            x ^= u64::from(k.serialized_pub_key()[1]);
        }
        x
    });
}

fn primitives<W: Write>(bench: &mut Harness<W>) {
    let params = dcroxide_chaincfg::mainnet_params();
    let mut rng = SplitMix64(0x7072_696d);
    let key = rng.bytes(32);
    let mut msg = rng.bytes(37);
    let mut pub_key = vec![0x02];
    pub_key.extend_from_slice(&rng.bytes(32));
    let payload = rng.bytes(20);
    let ver = params.pub_key_hash_addr_id;

    let hmac = |msg: &[u8]| {
        let mut mac = Hmac::<Sha512>::new_from_slice(&key).expect("any key length");
        mac.update(msg);
        mac.finalize().into_bytes()
    };
    bench.check("crypto.hmac_sha512", hex(&hmac(&msg)));
    bench.check("crypto.hash160", hex(&stdaddr::hash160(&pub_key)));
    let encoded = dcroxide_base58::check_encode(&payload, ver);
    bench.check("crypto.base58check", &encoded);

    bench.bench("crypto.hmac_sha512", |n| {
        let mut x = 0u64;
        for i in 0..n {
            msg[36] = i as u8;
            x ^= u64::from(hmac(&msg)[0]);
        }
        x
    });
    bench.bench("crypto.hash160", |n| {
        let mut x = 0u64;
        for i in 0..n {
            pub_key[32] = i as u8;
            x ^= u64::from(stdaddr::hash160(&pub_key)[0]);
        }
        x
    });
    // The criterion's rows cycle through ADDRESS_SET_SIZE different
    // addresses (encode: their hashes; decode: their strings).
    if bench.any_selected(&["crypto.base58check_encode", "crypto.base58check_decode"]) {
        let (hashes, strings) = address_set(ver);
        let mask = u64::from(ADDRESS_SET_SIZE - 1);
        let decoded: Vec<String> = strings
            .iter()
            .zip(&hashes)
            .map(|(s, h)| {
                let (p, v) = dcroxide_base58::check_decode(s).expect("decode");
                assert_eq!((&p[..], v), (&h[..], ver), "{s}");
                format!("{}{}", hex(&v), hex(&p))
            })
            .collect();
        bench.check("crypto.base58check_set_count", ADDRESS_SET_SIZE);
        bench.check("crypto.base58check_set_sha256", sha256_lines(&strings));
        bench.check(
            "crypto.base58check_set_decoded_sha256",
            sha256_lines(&decoded),
        );
        bench.bench("crypto.base58check_encode", |n| {
            let mut x = 0u64;
            for i in 0..n {
                let h = &hashes[(i & mask) as usize];
                x ^= u64::from(dcroxide_base58::check_encode(h, ver).as_bytes()[5]);
            }
            x
        });
        bench.bench("crypto.base58check_decode", |n| {
            let mut x = 0u64;
            for i in 0..n {
                let s = &strings[(i & mask) as usize];
                let (p, _) = dcroxide_base58::check_decode(s).expect("decode");
                x ^= u64::from(p[0]);
            }
            x
        });
    }
    // The decode row as it was until 2026-11-21: one string decoded again
    // and again. Held to no criterion; kept so that a session shows what
    // the repetition does to each side.
    bench.bench("crypto.base58check_decode_one", |n| {
        let mut x = 0u64;
        for _ in 0..n {
            let (p, _) = dcroxide_base58::check_decode(&encoded).expect("decode");
            x ^= u64::from(p[0]);
        }
        x
    });
}

fn snacl<W: Write>(bench: &mut Harness<W>) {
    // The setup derives a key at full cost: skipped when nothing here runs.
    if !bench.any_selected(&[
        "snacl.derive",
        "snacl.seal_32",
        "snacl.open_32",
        "snacl.seal_111",
        "snacl.open_111",
    ]) {
        return;
    }
    let mut rng = SplitMix64(0x736e_6163);
    let pass = b"bench passphrase";
    let salt = rng.bytes(32);
    let n = snacl_n(bench.config().smoke);

    // A master key's stored parameters, made with this salt.
    let sk = SecretKey::new_with(
        pass,
        n,
        purse_snacl::DEFAULT_R,
        purse_snacl::DEFAULT_P,
        &mut fixed(&salt),
        &Limits::DEFAULT,
    )
    .expect("new secret key");
    let marshalled = sk.marshal();
    bench.check("snacl.derive_key", hex(sk.key().as_bytes()));
    bench.bench_once("snacl.derive", || {
        let mut sk = SecretKey::unmarshal(&marshalled).expect("unmarshal");
        sk.derive_key(pass).expect("derive");
        u64::from(sk.key().as_bytes()[0])
    });

    let ck_bytes: [u8; 32] = rng.bytes(32).try_into().expect("32 bytes");
    let ck = CryptoKey::from_bytes(&ck_bytes);
    for size in [32usize, 111] {
        let mut plain = rng.bytes(size);
        let nonce = rng.bytes(24);
        // A box as CryptoKey::encrypt writes it, with a fixed nonce.
        let sealed = ck.encrypt_with(&plain, &mut fixed(&nonce)).expect("seal");
        bench.check(&format!("snacl.sealed_{size}"), hex(&sealed));
        assert_eq!(
            ck.decrypt(&sealed).expect("open").as_bytes(),
            &plain[..],
            "snacl: the box does not open"
        );
        bench.bench(&format!("snacl.seal_{size}"), |n| {
            let mut x = 0u64;
            for i in 0..n {
                plain[0] = i as u8;
                let s = ck.encrypt(&plain).expect("seal");
                x ^= u64::from(s[30]);
            }
            x
        });
        bench.bench(&format!("snacl.open_{size}"), |n| {
            let mut x = 0u64;
            for _ in 0..n {
                let p = ck.decrypt(&sealed).expect("open");
                x ^= u64::from(p.as_bytes()[0]);
            }
            x
        });
    }
}

fn kdf<W: Write>(bench: &mut Harness<W>) {
    let mut rng = SplitMix64(0x6b64_6600);
    let pass = b"bench passphrase";
    for threads in [1u8, 4] {
        let mut params = Argon2idParams {
            salt: [0; 16],
            time: 1,
            memory: argon2_memory(bench.config().smoke),
            threads,
        };
        rng.fill(&mut params.salt);
        let name = format!("kdf.argon2id_t{threads}");
        let derive = || params.derive_key(pass).expect("argon2id");
        if bench.selected(&name) {
            bench.check(&format!("{name}_key"), hex(derive().as_bytes()));
        }
        bench.bench_once(&name, || u64::from(derive().as_bytes()[0]));
    }
}

/// 1,024 amounts in atoms of every magnitude from one atom to the money
/// supply, a quarter of them negative.
pub fn amount_inputs() -> Vec<Amount> {
    let mut rng = SplitMix64(0x616d_6f75);
    (0..1024)
        .map(|_| {
            let digits = 1 + rng.next_u64() % 16;
            let m = 10u64.pow(digits as u32);
            let mut a = (rng.next_u64() % m) as i64;
            if rng.next_u64().is_multiple_of(4) {
                a = -a;
            }
            Amount(a)
        })
        .collect()
}

fn amounts<W: Write>(bench: &mut Harness<W>) {
    let input = amount_inputs();
    let strings: Vec<String> = input.iter().map(ToString::to_string).collect();
    bench.check("dcrutil.amount_strings", sha256_lines(&strings));
    bench.bench("dcrutil.amount_string", |n| {
        let mut x = 0u64;
        for i in 0..n {
            x ^= input[(i % 1024) as usize].to_string().len() as u64;
        }
        x
    });
}

/// The mixing field's modulus, 2^127 − 1.
const P: u128 = (1 << 127) - 1;

/// `a·b mod P` for `a, b < P`: the 254-bit product from 64-bit halves,
/// folded at bit 127 (2^127 ≡ 1).
fn mul_mod(a: u128, b: u128) -> u128 {
    let (a1, a0) = (a >> 64, a & u128::from(u64::MAX));
    let (b1, b0) = (b >> 64, b & u128::from(u64::MAX));
    let mid = a0 * b1 + a1 * b0;
    let (lo, carry) = (a0 * b0).overflowing_add(mid << 64);
    let hi = a1 * b1 + (mid >> 64) + u128::from(carry);
    let s = 2 * hi + (lo >> 127) + (lo & P);
    let s = (s & P) + (s >> 127);
    if s >= P { s - P } else { s }
}

fn add_mod(a: u128, b: u128) -> u128 {
    let s = a + b;
    if s >= P { s - P } else { s }
}

fn sub_mod(a: u128, b: u128) -> u128 {
    if a >= b { a - b } else { a + (P - b) }
}

/// The coefficients, constant term first, of (F − 1)·∏(x − r) over
/// `degree` distinct roots from SplitMix64 (the leading coefficient
/// `mixing.Coefficients` gives every polynomial the client solves), and the
/// roots in ascending order.
pub fn mix_instance(degree: usize) -> (Vec<u128>, Vec<u128>) {
    let mut rng = SplitMix64(0x6d69_7800 + degree as u64);
    let mut roots = Vec::with_capacity(degree);
    let mut seen = std::collections::BTreeSet::new();
    while roots.len() < degree {
        let hi = u128::from(rng.next_u64());
        let lo = u128::from(rng.next_u64());
        let v = ((hi << 64) | lo) & P;
        if v == P || !seen.insert(v) {
            continue;
        }
        roots.push(v);
    }
    let mut poly = vec![1u128];
    for &r in &roots {
        let mut next = vec![0u128; poly.len() + 1];
        for (i, &c) in poly.iter().enumerate() {
            next[i + 1] = add_mod(next[i + 1], c);
            next[i] = sub_mod(next[i], mul_mod(c, r));
        }
        poly = next;
    }
    for c in &mut poly {
        *c = mul_mod(*c, P - 1);
    }
    roots.sort_unstable();
    (poly, roots)
}

fn mix<W: Write>(bench: &mut Harness<W>) {
    for degree in mix_degrees(bench.config().smoke) {
        let name = format!("mix.roots_{degree}");
        if !bench.selected(&name) {
            continue;
        }
        let (coeffs, roots) = mix_instance(degree);
        // The CHECK covers the instance both sides solve; each side holds
        // its own solver's roots to it (the Go side in `checkRoots`).
        let lines: Vec<String> = roots.iter().map(|r| format!("{r:x}")).collect();
        bench.check(&format!("{name}_sha256"), sha256_lines(&lines));
        assert_eq!(
            purse_mixsolver::roots(&coeffs).as_ref(),
            Ok(&roots),
            "{name}: the solver's roots"
        );
        bench.bench_once(&name, || {
            purse_mixsolver::roots(&coeffs).expect("roots").len() as u64
        });
    }
}

/// The number of P2PKH inputs of the transactions the three `sign.tx_*`
/// workloads sign: 1, 2 and 16 (1, 2 and 4 in smoke mode, where the
/// wallet's code runs unoptimised).
pub fn sign_input_counts(smoke: bool) -> [usize; 3] {
    if smoke { [1, 2, 4] } else { [1, 2, 16] }
}

/// The number of hashes `sign.hashes_4` signs in one `SignHashes` call.
pub const SIGN_HASH_COUNT: usize = 4;

/// The public passphrase of the signing workloads' wallet (dcrwallet's
/// `InsecurePubPassphrase`).
const SIGN_PUB_PASS: &[u8] = b"public";
/// Its private passphrase.
const SIGN_PRIV_PASS: &[u8] = b"private";
/// The fee each input of a signed transaction pays, in atoms.
const SIGN_FEE_PER_INPUT: i64 = 10_000;

/// A directory of the process's own under the system's temporary
/// directory, removed with everything in it when dropped.
struct TempDir(PathBuf);

impl TempDir {
    fn new(name: &str) -> TempDir {
        let dir = std::env::temp_dir().join(format!("{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("create the wallet's directory");
        TempDir(dir)
    }

    fn path(&self) -> &Path {
        &self.0
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// The P2PKH script paying the 20-byte hash `hash` on `params`.
fn p2pkh_script(hash: &[u8], params: &Params) -> Vec<u8> {
    let hash: [u8; 20] = hash.try_into().expect("a 20-byte hash");
    stdaddr::new_address_pub_key_hash_ecdsa_secp256k1_v0(&hash, params)
        .expect("a 20-byte hash")
        .payment_script()
        .1
}

/// A transaction spending output 0 of each of the first `n` funding
/// transactions (hash and value), paying half of their value to `payee`
/// and the rest, less [`SIGN_FEE_PER_INPUT`] per input, to `change`. Its
/// signature scripts are empty.
fn sign_spend(funding: &[(Hash, i64)], n: usize, payee: &[u8], change: &[u8]) -> MsgTx {
    let params = dcroxide_chaincfg::simnet_params();
    let mut tx = MsgTx::default();
    let mut total = 0i64;
    for &(hash, value) in &funding[..n] {
        tx.tx_in.push(TxIn {
            previous_out_point: OutPoint {
                hash,
                index: 0,
                tree: 0,
            },
            sequence: u32::MAX,
            value_in: value,
            block_height: 0,
            block_index: u32::MAX,
            signature_script: Vec::new(),
        });
        total += value;
    }
    let pay = total / 2;
    tx.tx_out.push(TxOut {
        value: pay,
        version: 0,
        pk_script: p2pkh_script(payee, &params),
    });
    tx.tx_out.push(TxOut {
        value: total - pay - SIGN_FEE_PER_INPUT * n as i64,
        version: 0,
        pk_script: p2pkh_script(change, &params),
    });
    tx
}

/// The signing workloads (ADR-0014's Phase 4 row, "signing"): dcrwallet's
/// `Wallet.SignTransaction` over transactions spending 1, 2 and 16 P2PKH
/// outputs the wallet holds, `CreateSignature` of one input, `SignHashes`
/// of four hashes, `SignMessage` and `VerifyMessage`, through
/// purse-wallet against the Go side's upstream wallet package.
///
/// The fixture, built outside every timed loop on both sides alike: a
/// simnet wallet (whose scrypt cost is negligible; signing does not
/// depend on the network) created from the bytes 0 to 31 in a store on
/// disk under the temporary directory, opened and unlocked; the first 16
/// (4 in smoke mode) external addresses of account 0; and for each, an
/// unmined transaction paying it, recorded with `AddTransaction`. Its
/// previous outpoint and its value are drawn from SplitMix64. The store
/// is removed at the end.
fn sign<W: Write>(bench: &mut Harness<W>) {
    let counts = sign_input_counts(bench.config().smoke);
    let tx_names: Vec<String> = counts.iter().map(|n| format!("sign.tx_{n}")).collect();
    let mut names: Vec<&str> = tx_names.iter().map(String::as_str).collect();
    names.extend([
        "sign.create_signature",
        "sign.hashes_4",
        "sign.message",
        "sign.verify_message",
    ]);
    if !bench.any_selected(&names) {
        return;
    }
    let params = dcroxide_chaincfg::simnet_params();
    let seed: Vec<u8> = (0..32u8).collect();
    // Declared first, so dropped last: after the wallet and its store.
    let dir = TempDir::new("purse-bench-sign");
    let store = purse_store::Store::create(&dir.path().join("wallet.redb")).expect("create");
    purse_wallet::create(
        &store,
        &params,
        SIGN_PUB_PASS,
        SIGN_PRIV_PASS,
        Some(&seed),
        &mut OsRandom,
        &Limits::DEFAULT,
    )
    .expect("create the wallet");
    let wallet = Wallet::open(
        Arc::new(store),
        params.clone(),
        SIGN_PUB_PASS,
        purse_wallet::Config {
            gap_limit: 20,
            relay_fee: Amount(100_000),
            ..purse_wallet::Config::default()
        },
        Box::new(OsRandom),
        Limits::DEFAULT,
    )
    .expect("open the wallet");
    wallet.unlock(SIGN_PRIV_PASS, None).expect("unlock");
    let ctx = Ctx::background();
    let max = counts[2];
    let addrs: Vec<Address> = (0..max)
        .map(|_| {
            wallet
                .new_external_address(&ctx, 0, GapPolicy::Error)
                .expect("address")
                .address()
                .clone()
        })
        .collect();
    let scripts: Vec<Vec<u8>> = addrs.iter().map(|a| a.payment_script().1).collect();

    let mut rng = SplitMix64(0x7369_676e);
    let payee = rng.bytes(20);
    let change = rng.bytes(20);
    let mut funding = Vec::with_capacity(max);
    let mut funding_hex = Vec::with_capacity(max);
    for (i, script) in scripts.iter().enumerate() {
        let mut prev = [0u8; 32];
        rng.fill(&mut prev);
        let value = 100_000_000 + (rng.next_u64() % 100_000_000) as i64;
        let mut tx = MsgTx::default();
        tx.tx_in.push(TxIn {
            previous_out_point: OutPoint {
                hash: Hash(prev),
                index: i as u32,
                tree: 0,
            },
            sequence: u32::MAX,
            value_in: value + SIGN_FEE_PER_INPUT,
            block_height: 0,
            block_index: u32::MAX,
            signature_script: vec![0x51],
        });
        tx.tx_out.push(TxOut {
            value,
            version: 0,
            pk_script: script.clone(),
        });
        wallet
            .add_transaction(&ctx, &tx)
            .expect("record a funding transaction");
        funding_hex.push(hex(&tx.serialize()));
        funding.push((tx.tx_hash(), value));
    }
    let addr_strings: Vec<String> = addrs.iter().map(Address::encode).collect();
    bench.check("sign.addresses_sha256", sha256_lines(&addr_strings));
    bench.check("sign.funding_sha256", sha256_lines(&funding_hex));

    // SignTransaction: the wallet's keys and the previous scripts the store
    // holds (no supplied script, key or redeem script), SigHashAll. Each
    // call starts from empty signature scripts, as the CHECK's did.
    let prev = PrevScripts::new();
    let keys: BTreeMap<String, Wif> = BTreeMap::new();
    let redeem: HashMap<String, Vec<u8>> = HashMap::new();
    let sign_all = |tx: &mut MsgTx| {
        for input in &mut tx.tx_in {
            input.signature_script.clear();
        }
        let (errs, res) = wallet.sign_transaction(tx, SIG_HASH_ALL, &prev, &keys, &redeem);
        assert!(errs.is_empty(), "SignTransaction: {errs:?}");
        res.expect("SignTransaction");
    };
    for (&n, name) in counts.iter().zip(&tx_names) {
        let mut tx = sign_spend(&funding, n, &payee, &change);
        sign_all(&mut tx);
        bench.check(
            &format!("{name}_sha256"),
            hex(&Sha256::digest(tx.serialize())),
        );
        bench.bench(name, |k| {
            let mut x = 0u64;
            for _ in 0..k {
                sign_all(&mut tx);
                x ^= u64::from(tx.tx_in[0].signature_script[5]);
            }
            x
        });
    }

    // CreateSignature: the last input of the two-input transaction.
    let tx2 = sign_spend(&funding, counts[1], &payee, &change);
    let idx = counts[1] - 1;
    let create = || {
        wallet
            .create_signature(&tx2, idx as u32, &addrs[idx], SIG_HASH_ALL, &scripts[idx])
            .expect("CreateSignature")
    };
    let (sig, pub_key) = create();
    bench.check(
        "sign.create_signature",
        format!("{}:{}", hex(&sig), hex(&pub_key)),
    );
    bench.bench("sign.create_signature", |k| {
        let mut x = 0u64;
        for _ in 0..k {
            x ^= u64::from(create().0[5]);
        }
        x
    });

    // SignHashes: SIGN_HASH_COUNT drawn 32-byte hashes, by the first
    // address's key.
    let hashes: Vec<Vec<u8>> = (0..SIGN_HASH_COUNT).map(|_| rng.bytes(32)).collect();
    let (sigs, pub_key) = wallet.sign_hashes(&hashes, &addrs[0]).expect("SignHashes");
    let mut lines: Vec<String> = sigs.iter().map(|s| hex(s)).collect();
    lines.push(hex(&pub_key));
    bench.check("sign.hashes_sha256", sha256_lines(&lines));
    bench.bench("sign.hashes_4", |k| {
        let mut x = 0u64;
        for _ in 0..k {
            let (sigs, _) = wallet.sign_hashes(&hashes, &addrs[0]).expect("SignHashes");
            x ^= u64::from(sigs[0][5]);
        }
        x
    });

    // SignMessage and VerifyMessage: a drawn message, the first address.
    let msg = format!("purse-bench {}", hex(&rng.bytes(16)));
    let sig = wallet.sign_message(&msg, &addrs[0]).expect("SignMessage");
    let verified = verify_message(&msg, &addrs[0], &sig, &params).expect("VerifyMessage");
    bench.check("sign.message", hex(&sig));
    bench.check("sign.verify_message", verified);
    bench.bench("sign.message", |k| {
        let mut x = 0u64;
        for _ in 0..k {
            let s = wallet.sign_message(&msg, &addrs[0]).expect("SignMessage");
            x ^= u64::from(s[1]);
        }
        x
    });
    bench.bench("sign.verify_message", |k| {
        let mut x = 0u64;
        for _ in 0..k {
            let ok = verify_message(&msg, &addrs[0], &sig, &params).expect("VerifyMessage");
            assert!(ok, "VerifyMessage");
            x ^= u64::from(ok);
        }
        x
    });
    drop(wallet);
    drop(dir);
}

const CREATETX_RELAY_FEE: Amount = Amount(10_000);
const CREATETX_POOL_VALUE: i64 = 1_000_000_000;
const CREATETX_MULTI_VALUE: i64 = 100_000_000;
const CREATETX_PAY_AMOUNT: i64 = 100_000;
const CREATETX_ALL_PAY_AMOUNT: i64 = 50_000_000;

/// The number of unspent outputs in the `createtx.*` UTXO pool (32 in smoke
/// mode, 200 in measure mode).
pub fn createtx_pool_size(smoke: bool) -> usize {
    if smoke { 32 } else { 200 }
}

/// The input count for `createtx.unsigned_all` and `createtx.send_<N>`
/// (4 in smoke mode, 16 in measure mode).
pub fn createtx_multi_inputs(smoke: bool) -> usize {
    if smoke { 4 } else { 16 }
}

/// Fixed P2PKH change source so `NewUnsignedTransaction` writes nothing to
/// the database across calibrated repetitions.
struct FixedChangeSource {
    script: Vec<u8>,
}

impl ChangeSource for FixedChangeSource {
    fn script(&mut self) -> Result<(Vec<u8>, u16), AnyError> {
        Ok((self.script.clone(), 0))
    }

    fn script_size(&self) -> i64 {
        self.script.len() as i64
    }
}

/// Minimal in-memory `NetworkBackend` for `createtx.*`: `publish_transactions`
/// and `load_tx_filter` succeed without I/O, and `capture` can be enabled
/// outside timed loops to inspect the published transaction bytes.
struct BenchBackend {
    capture: AtomicBool,
    last: Mutex<Option<MsgTx>>,
}

impl BenchBackend {
    fn new(capture: bool) -> Arc<Self> {
        Arc::new(Self {
            capture: AtomicBool::new(capture),
            last: Mutex::new(None),
        })
    }

    fn set_capture(&self, on: bool) {
        self.capture.store(on, Ordering::Relaxed);
        if !on {
            *self.last.lock().expect("last") = None;
        }
    }

    fn take_last(&self) -> Option<MsgTx> {
        self.last.lock().expect("last").take()
    }
}

impl NetworkBackend for BenchBackend {
    fn blocks(&self, _ctx: &Ctx, _block_hashes: &[Hash]) -> Result<Vec<MsgBlock>, AnyError> {
        unreachable!("createtx bench backend: unexpected blocks call")
    }

    fn cfilters_v2(
        &self,
        _ctx: &Ctx,
        _block_hashes: &[Hash],
    ) -> Result<Vec<FilterProof>, AnyError> {
        unreachable!("createtx bench backend: unexpected cfilters_v2 call")
    }

    fn publish_transactions(&self, _ctx: &Ctx, txs: &[MsgTx]) -> Result<(), AnyError> {
        if self.capture.load(Ordering::Relaxed)
            && let Some(last) = txs.last()
        {
            *self.last.lock().expect("last") = Some(last.clone());
        }
        Ok(())
    }

    fn publish_mix_messages(&self, _ctx: &Ctx, _msgs: &[MixMessage]) -> Result<(), AnyError> {
        unreachable!("createtx bench backend: unexpected publish_mix_messages call")
    }

    fn load_tx_filter(
        &self,
        _ctx: &Ctx,
        _reload: bool,
        _addrs: &[Address],
        _outpoints: &[OutPoint],
    ) -> Result<(), AnyError> {
        Ok(())
    }

    fn rescan(
        &self,
        _ctx: &Ctx,
        _blocks: &[Hash],
        _save: &mut RescanSave<'_>,
    ) -> Result<(), AnyError> {
        unreachable!("createtx bench backend: unexpected rescan call")
    }

    fn stake_difficulty(&self, _ctx: &Ctx) -> Result<Amount, AnyError> {
        unreachable!("createtx bench backend: unexpected stake_difficulty call")
    }

    fn synced(&self, _ctx: &Ctx) -> (bool, i32) {
        (true, 0)
    }

    fn wrap_context(&self, ctx: &Ctx) -> (Ctx, Cancel) {
        ctx.with_cancel()
    }
}

fn open_createtx_wallet(
    db_path: &Path,
    seed: &[u8],
    params: &Params,
    backend: Arc<BenchBackend>,
) -> Wallet {
    let store = purse_store::Store::create(db_path).expect("create");
    purse_wallet::create(
        &store,
        params,
        SIGN_PUB_PASS,
        SIGN_PRIV_PASS,
        Some(seed),
        &mut OsRandom,
        &Limits::DEFAULT,
    )
    .expect("create the wallet");
    let wallet = Wallet::open(
        Arc::new(store),
        params.clone(),
        SIGN_PUB_PASS,
        purse_wallet::Config {
            gap_limit: 20,
            relay_fee: CREATETX_RELAY_FEE,
            ..purse_wallet::Config::default()
        },
        Box::new(OsRandom),
        Limits::DEFAULT,
    )
    .expect("open the wallet");
    wallet.unlock(SIGN_PRIV_PASS, None).expect("unlock");
    wallet.set_network_backend(Some(backend));
    wallet
}

fn record_createtx_funding(
    ctx: &Ctx,
    wallet: &Wallet,
    rng: &mut SplitMix64,
    index: u32,
    value: i64,
    script: &[u8],
) -> (Hash, String) {
    let mut prev = [0u8; 32];
    rng.fill(&mut prev);
    let mut tx = MsgTx::default();
    tx.tx_in.push(TxIn {
        previous_out_point: OutPoint {
            hash: Hash(prev),
            index,
            tree: 0,
        },
        sequence: u32::MAX,
        value_in: value + CREATETX_RELAY_FEE.0,
        block_height: 0,
        block_index: u32::MAX,
        signature_script: vec![0x51],
    });
    tx.tx_out.push(TxOut {
        value,
        version: 0,
        pk_script: script.to_vec(),
    });
    wallet.add_transaction(ctx, &tx).expect("record funding tx");
    let tx_hex = hex(&tx.serialize());
    (tx.tx_hash(), tx_hex)
}

/// Transaction-creation workloads (`createtx.*`, ADR-0014 Phase 4 row):
/// `NewUnsignedTransaction` (default 1-input selection over a 200-UTXO pool
/// and `OutputSelectionAlgorithm::All` sweeping 16 UTXOs), end-to-end
/// `SendOutputs` (1 input from 200 UTXOs and 16 inputs from 16 UTXOs), and
/// end-to-end `SendOutputsToTreasury` (`OP_TADD` v3 with treasury change).
fn createtx<W: Write>(bench: &mut Harness<W>) {
    let smoke = bench.config().smoke;
    let pool_size = createtx_pool_size(smoke);
    let multi_n = createtx_multi_inputs(smoke);
    let send_multi_name = format!("createtx.send_{multi_n}");
    let names = [
        "createtx.unsigned_1",
        "createtx.unsigned_all",
        "createtx.send_1",
        send_multi_name.as_str(),
        "createtx.send_treasury",
    ];
    if !bench.any_selected(&names) {
        return;
    }

    let ctx = Ctx::background();
    let params = dcroxide_chaincfg::simnet_params();
    let seed: Vec<u8> = (0..32u8).collect();
    let dir = TempDir::new("purse-bench-createtx");

    let pool_backend = BenchBackend::new(false);
    let w_pool = open_createtx_wallet(
        &dir.path().join("pool.redb"),
        &seed,
        &params,
        Arc::clone(&pool_backend),
    );
    let multi_backend = BenchBackend::new(false);
    let w_multi = open_createtx_wallet(
        &dir.path().join("multi.redb"),
        &seed,
        &params,
        Arc::clone(&multi_backend),
    );
    let exact_backend = BenchBackend::new(true);
    let w_exact = open_createtx_wallet(
        &dir.path().join("exact.redb"),
        &seed,
        &params,
        Arc::clone(&exact_backend),
    );

    let mut all_addrs = Vec::with_capacity(multi_n * 2 + 1);
    let mut pool_scripts = Vec::with_capacity(multi_n);
    for _ in 0..multi_n {
        let a = w_pool
            .new_external_address(&ctx, 0, GapPolicy::Error)
            .expect("pool addr")
            .address()
            .clone();
        pool_scripts.push(a.payment_script().1);
        all_addrs.push(a.encode());
    }
    let mut multi_scripts = Vec::with_capacity(multi_n);
    for _ in 0..multi_n {
        let a = w_multi
            .new_external_address(&ctx, 0, GapPolicy::Error)
            .expect("multi addr")
            .address()
            .clone();
        multi_scripts.push(a.payment_script().1);
        all_addrs.push(a.encode());
    }
    let exact_addr = w_exact
        .new_external_address(&ctx, 0, GapPolicy::Error)
        .expect("exact addr")
        .address()
        .clone();
    let exact_script = exact_addr.payment_script().1;
    all_addrs.push(exact_addr.encode());

    let mut rng = SplitMix64(0x6372_6561);
    let payee = rng.bytes(20);
    let fixed_change = rng.bytes(20);
    let payee_script = p2pkh_script(&payee, &params);
    let mut change_src = FixedChangeSource {
        script: p2pkh_script(&fixed_change, &params),
    };

    let mut funding_hex = Vec::with_capacity(pool_size + multi_n + 1);
    for i in 0..pool_size {
        let (_, h) = record_createtx_funding(
            &ctx,
            &w_pool,
            &mut rng,
            i as u32,
            CREATETX_POOL_VALUE,
            &pool_scripts[i % multi_n],
        );
        funding_hex.push(h);
    }
    for (i, script) in multi_scripts.iter().enumerate() {
        let (_, h) = record_createtx_funding(
            &ctx,
            &w_multi,
            &mut rng,
            i as u32,
            CREATETX_MULTI_VALUE,
            script,
        );
        funding_hex.push(h);
    }
    let (_, h_exact) = record_createtx_funding(
        &ctx,
        &w_exact,
        &mut rng,
        0,
        CREATETX_MULTI_VALUE,
        &exact_script,
    );
    funding_hex.push(h_exact);

    bench.check("createtx.addresses_sha256", sha256_lines(&all_addrs));
    bench.check("createtx.funding_sha256", sha256_lines(&funding_hex));

    // Deterministic end-to-end cross-checks on the 1-UTXO wallet:
    // (1) SendOutputs with exact fee (no change);
    // (2) SendOutputsToTreasury (1 UTXO, no change shuffle).
    let exact_template = [TxOut {
        value: 1,
        version: 0,
        pk_script: payee_script.clone(),
    }];
    let exact_fee = fee_for_serialize_size(
        CREATETX_RELAY_FEE,
        estimate_serialize_size(
            &[REDEEM_P2PKH_SIG_SCRIPT_SIZE],
            &exact_template,
            P2PKH_PK_SCRIPT_SIZE,
        ),
    );
    let exact_pay_outs = [TxOut {
        value: CREATETX_MULTI_VALUE - exact_fee.0,
        version: 0,
        pk_script: payee_script.clone(),
    }];
    let exact_hash = w_exact
        .send_outputs(&ctx, &exact_pay_outs, 0, 0, 0)
        .expect("exact SendOutputs");
    let exact_tx = exact_backend
        .take_last()
        .expect("exact SendOutputs published");
    assert_eq!(exact_tx.tx_hash(), exact_hash);
    bench.check(
        "createtx.send_exact_sha256",
        hex(&Sha256::digest(exact_tx.serialize())),
    );
    w_exact
        .abandon_transaction(&exact_hash)
        .expect("abandon exact tx");

    let tadd_outs = [TxOut {
        value: CREATETX_PAY_AMOUNT,
        version: 0,
        pk_script: vec![OP_TADD],
    }];
    let exact_tadd_hash = w_exact
        .send_outputs_to_treasury(&ctx, &tadd_outs, 0, 0, 0)
        .expect("exact SendOutputsToTreasury");
    let exact_tadd_tx = exact_backend
        .take_last()
        .expect("exact SendOutputsToTreasury published");
    assert_eq!(exact_tadd_tx.tx_hash(), exact_tadd_hash);
    bench.check(
        "createtx.send_treasury_exact_sha256",
        hex(&Sha256::digest(exact_tadd_tx.serialize())),
    );

    // 1. createtx.unsigned_1: NewUnsignedTransaction (Default) over pool_size UTXOs.
    let pay_outs = [TxOut {
        value: CREATETX_PAY_AMOUNT,
        version: 0,
        pk_script: payee_script.clone(),
    }];
    let atx1 = w_pool
        .new_unsigned_transaction(
            &pay_outs,
            CREATETX_RELAY_FEE,
            0,
            0,
            OutputSelectionAlgorithm::Default,
            Some(&mut change_src),
            None,
            &mut ProcessRandom,
        )
        .expect("unsigned_1");
    assert_eq!(atx1.tx.tx_in.len(), 1);
    assert_eq!(atx1.tx.tx_out.len(), 2);
    let chg1 = atx1.tx.tx_out[atx1.change_index as usize].value;
    bench.check(
        "createtx.unsigned_1_summary",
        format!(
            "in={},out={},total_in={},change={chg1}",
            atx1.tx.tx_in.len(),
            atx1.tx.tx_out.len(),
            atx1.total_input.0,
        ),
    );
    bench.bench("createtx.unsigned_1", |k| {
        let mut x = 0u64;
        for _ in 0..k {
            let a = w_pool
                .new_unsigned_transaction(
                    &pay_outs,
                    CREATETX_RELAY_FEE,
                    0,
                    0,
                    OutputSelectionAlgorithm::Default,
                    Some(&mut change_src),
                    None,
                    &mut ProcessRandom,
                )
                .expect("unsigned_1");
            x ^= (a.total_input.0 as u64) ^ (a.tx.tx_out.len() as u64);
        }
        x
    });

    // 2. createtx.unsigned_all: NewUnsignedTransaction (All) sweeping multi_n UTXOs.
    let all_outs = [TxOut {
        value: CREATETX_ALL_PAY_AMOUNT,
        version: 0,
        pk_script: payee_script.clone(),
    }];
    let atx_all = w_multi
        .new_unsigned_transaction(
            &all_outs,
            CREATETX_RELAY_FEE,
            0,
            0,
            OutputSelectionAlgorithm::All,
            Some(&mut change_src),
            None,
            &mut ProcessRandom,
        )
        .expect("unsigned_all");
    assert_eq!(atx_all.tx.tx_in.len(), multi_n);
    assert_eq!(atx_all.tx.tx_out.len(), 2);
    let chg_all = atx_all.tx.tx_out[atx_all.change_index as usize].value;
    bench.check(
        "createtx.unsigned_all_summary",
        format!(
            "in={},out={},total_in={},change={chg_all}",
            atx_all.tx.tx_in.len(),
            atx_all.tx.tx_out.len(),
            atx_all.total_input.0,
        ),
    );
    bench.bench("createtx.unsigned_all", |k| {
        let mut x = 0u64;
        for _ in 0..k {
            let a = w_multi
                .new_unsigned_transaction(
                    &all_outs,
                    CREATETX_RELAY_FEE,
                    0,
                    0,
                    OutputSelectionAlgorithm::All,
                    Some(&mut change_src),
                    None,
                    &mut ProcessRandom,
                )
                .expect("unsigned_all");
            x ^= (a.total_input.0 as u64) ^ (a.tx.tx_in.len() as u64);
        }
        x
    });

    // 3. createtx.send_1: full end-to-end SendOutputs (1 input from pool_size UTXOs).
    pool_backend.set_capture(true);
    let h1 = w_pool
        .send_outputs(&ctx, &pay_outs, 0, 0, 0)
        .expect("send_1");
    let tx1 = pool_backend.take_last().expect("send_1 published");
    assert_eq!(tx1.tx_in.len(), 1);
    assert_eq!(tx1.tx_out.len(), 2);
    bench.check(
        "createtx.send_1_shape",
        format!(
            "v{}:in={},out={}",
            tx1.version,
            tx1.tx_in.len(),
            tx1.tx_out.len()
        ),
    );
    w_pool.abandon_transaction(&h1).expect("abandon send_1");
    pool_backend.set_capture(false);

    bench.bench_with_teardown(
        "createtx.send_1",
        || {
            let h = w_pool
                .send_outputs(&ctx, &pay_outs, 0, 0, 0)
                .expect("send_1");
            let x = u64::from(h.0[0]);
            (h, x)
        },
        |h| w_pool.abandon_transaction(&h).expect("abandon send_1"),
    );

    // 4. createtx.send_16 (send_4 in smoke): full end-to-end SendOutputs using all multi_n inputs.
    let multi_pay = ((multi_n - 1) as i64) * CREATETX_MULTI_VALUE + CREATETX_ALL_PAY_AMOUNT;
    let multi_pay_outs = [TxOut {
        value: multi_pay,
        version: 0,
        pk_script: payee_script,
    }];
    multi_backend.set_capture(true);
    let hm = w_multi
        .send_outputs(&ctx, &multi_pay_outs, 0, 0, 0)
        .expect("send_multi");
    let txm = multi_backend.take_last().expect("send_multi published");
    assert_eq!(txm.tx_in.len(), multi_n);
    assert_eq!(txm.tx_out.len(), 2);
    bench.check(
        &format!("{send_multi_name}_shape"),
        format!(
            "v{}:in={},out={}",
            txm.version,
            txm.tx_in.len(),
            txm.tx_out.len()
        ),
    );
    w_multi
        .abandon_transaction(&hm)
        .expect("abandon send_multi");
    multi_backend.set_capture(false);

    bench.bench_with_teardown(
        &send_multi_name,
        || {
            let h = w_multi
                .send_outputs(&ctx, &multi_pay_outs, 0, 0, 0)
                .expect("send_multi");
            let x = u64::from(h.0[0]);
            (h, x)
        },
        |h| w_multi.abandon_transaction(&h).expect("abandon send_multi"),
    );

    // 5. createtx.send_treasury: full end-to-end SendOutputsToTreasury (v3 OP_TADD + change).
    pool_backend.set_capture(true);
    let ht = w_pool
        .send_outputs_to_treasury(&ctx, &tadd_outs, 0, 0, 0)
        .expect("send_treasury");
    let txt = pool_backend.take_last().expect("send_treasury published");
    assert_eq!(txt.version, 3);
    assert_eq!(txt.tx_in.len(), 1);
    assert_eq!(txt.tx_out.len(), 2);
    bench.check(
        "createtx.send_treasury_shape",
        format!(
            "v{}:in={},out={}",
            txt.version,
            txt.tx_in.len(),
            txt.tx_out.len()
        ),
    );
    w_pool
        .abandon_transaction(&ht)
        .expect("abandon send_treasury");
    pool_backend.set_capture(false);

    bench.bench_with_teardown(
        "createtx.send_treasury",
        || {
            let h = w_pool
                .send_outputs_to_treasury(&ctx, &tadd_outs, 0, 0, 0)
                .expect("send_treasury");
            let x = u64::from(h.0[0]);
            (h, x)
        },
        |h| {
            w_pool
                .abandon_transaction(&h)
                .expect("abandon send_treasury")
        },
    );

    drop(w_exact);
    drop(w_multi);
    drop(w_pool);
    drop(dir);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mul_mod_agrees_with_small_cases() {
        assert_eq!(mul_mod(P - 1, P - 1), 1);
        assert_eq!(mul_mod(2, P - 1), P - 2);
        assert_eq!(mul_mod(1 << 126, 2), 1);
        assert_eq!(mul_mod(12345, 67890), 12345 * 67890);
        let mut rng = SplitMix64(7);
        for _ in 0..1000 {
            let a = (u128::from(rng.next_u64()) << 64 | u128::from(rng.next_u64())) % P;
            let b = (u128::from(rng.next_u64()) << 64 | u128::from(rng.next_u64())) % P;
            // (a·b)·1 = a·b, and a·b = b·a, and a·(b+1) = a·b + a.
            assert_eq!(mul_mod(a, b), mul_mod(b, a));
            assert_eq!(mul_mod(a, add_mod(b, 1)), add_mod(mul_mod(a, b), a));
        }
    }

    #[test]
    fn address_set_is_distinct_valid_addresses() {
        let params = dcroxide_chaincfg::mainnet_params();
        let (hashes, strings) = address_set(params.pub_key_hash_addr_id);
        assert!(ADDRESS_SET_SIZE.is_power_of_two());
        assert_eq!(strings.len(), ADDRESS_SET_SIZE as usize);
        let distinct: std::collections::BTreeSet<&String> = strings.iter().collect();
        assert_eq!(distinct.len(), strings.len());
        // Each string is the mainnet P2PKH address of its hash, as stdaddr
        // writes it, and decodes as one.
        for (s, h) in strings.iter().zip(&hashes) {
            let a = stdaddr::new_address_pub_key_hash_ecdsa_secp256k1_v0(h, &params)
                .expect("a 20-byte hash");
            assert_eq!(a.encode(), *s);
            assert_eq!(stdaddr::decode_address(s, &params), Ok(a), "{s}");
        }
    }

    #[test]
    fn xpub_set_sizes_are_powers_of_two() {
        assert!(xpub_set_size(false).is_power_of_two());
        assert!(xpub_set_size(true).is_power_of_two());
    }

    #[test]
    fn mix_instances_solve() {
        for degree in [1, 2, 5, 20] {
            let (coeffs, roots) = mix_instance(degree);
            assert_eq!(coeffs.len(), degree + 1);
            assert_eq!(coeffs[degree], P - 1);
            assert_eq!(purse_mixsolver::roots(&coeffs), Ok(roots));
        }
    }
}
