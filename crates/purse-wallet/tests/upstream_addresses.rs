// Copyright (c) 2018-2023 The Decred developers
// Copyright (c) 2026 The dcr-purse developers
// Use of this source code is governed by an ISC license that can be found in
// the LICENSE file.

//! Upstream's `wallet/addresses_test.go`, the wallet-level tests:
//! `TestAddresses` (the first five internal and external addresses of
//! upstream's seed through `NewInternalAddress`, `NewExternalAddress`
//! and `KnownAddress`, locked and unlocked, watching-only or not) and
//! `TestAccountIndexes` (the address buffers' last used children and
//! cursors through issuance, `watchHDAddrs` and `markUsedAddress`).
//!
//! Upstream reads the buffers under the wallet's mutex; here
//! [`Wallet::address_buffer_state`] gives the same view. Upstream's
//! `mockNetwork` answers `LoadTxFilter` with no error; the scripted
//! backend does the same when nothing is scripted.

#![allow(
    clippy::arithmetic_side_effects,
    reason = "test code: small counts and indexes"
)]

mod support;

use std::sync::Arc;

use purse_errors::Op;
use purse_wallet::{BranchCursor, Ctx, GapPolicy, ScriptedBackend, Wallet, XpubAddress};
use support::{PRIV_PASS, basic_config, simnet_wallet, test_wallet};

/// Upstream's `seed`.
const SEED: [u8; 32] = [
    0xb4, 0x6b, 0xc6, 0x50, 0x2a, 0x30, 0xbe, 0xb9, 0x2f, 0x0a, 0xeb, 0xc7, 0x76, 0x40, 0x3c, 0x3d,
    0xbf, 0x11, 0xbf, 0xb6, 0x83, 0x05, 0x96, 0x7c, 0x36, 0xda, 0xc9, 0xef, 0x8d, 0x64, 0x15, 0x67,
];

/// Upstream's `expectedAddr`: address, HASH160, branch, public key.
type Expected = (&'static str, &'static str, u32, &'static str);

const INTERNAL: [Expected; 5] = [
    (
        "SsrFKd8aX4KHabWSQfbmEaDv3BJCpSH2ySj",
        "f032b89ec075ab2847e2ec186ad000be16cf354b",
        1,
        "03d1ad44eeac8eb59e9598f7e530a1cbe2c1684c0aa5f45ab24d33d38a2102dd1a",
    ),
    (
        "SsW4roiFKWkbbhiAeEV5byet1pLKAP4xRks",
        "12d5a8e19b9a070d6d5e6e425b593c2c137285e3",
        1,
        "02cbcf5c1aa84bf8e6d04412d867eccbaa6cc12ebb792f3f1eaf4d2887f8e884f3",
    ),
    (
        "SscaK4A6V94dawc6ZBRCGUxPjdf7um1GJgD",
        "5a38638f09937214b07481c656d0c9c73020f8bf",
        1,
        "0392735a0eee9026425556ef5c5ae23ad3e54598132a1ca0d74dbcac7bfe31bfa4",
    ),
    (
        "Ssm4BeTKgwKGTqNR63WiGtP1FJaKCRJsN1S",
        "b73edb8f32957800e2e3b9424c3b659acac51b7f",
        1,
        "037c1e500884c6c3cb044390b52525d324fd67c031fdd9a47d742d0323fe5de73f",
    ),
    (
        "SssBoVxTkCUb6xs7vph3BHdPmki3weVvRsF",
        "fa8073fcb670ba7312a1ef0d908cfb05c59b70b9",
        1,
        "0327540e546f9cfac45f51699e2656732727507971060641ead554d78eeea88aa6",
    ),
];

const EXTERNAL: [Expected; 5] = [
    (
        "SsfPTmZmaXGkXfcNGjftRPmoGGCqtNPCHKx",
        "791376f67fb3becf392b071d25d7c99c82139ee3",
        0,
        "031634efb3e83c834a82cdc898000f85215a09dc742d5b3b82ace7221ca1bb0938",
    ),
    (
        "SsXhSHBiaEan7Ls36bvhLspZ3LC1NKzuwQz",
        "24b8b3d89f987bf3cd80a8c16d9368d683217fa4",
        0,
        "0280beb72c6ef42ce3133fd6d340fd5bedcfccaded5a6eabb6d2430e3958bf7c85",
    ),
    (
        "SspSfaWDNwc9TA31Q9iR2jot2eV1hk2ix6U",
        "dc67b3d95adb1789efe4aa73607d8a8c57eee2bb",
        0,
        "03b120e0e073a12a1957680251a1562c5c6e30e547797fb5411107eac19699f601",
    ),
    (
        "SsrSYTB9MQQ1czAfPmWE66ZFqv7NrwzqfQT",
        "f252015c8e0059c21cae623704d8588d12ca5c74",
        0,
        "0350822c9bd61f524f4d68fa605e850c34c5e8ccc9b5cf278782131c1e21dd261b",
    ),
    (
        "SsqBcGBre8SZrG61cd5M5e2GaMJbK2CMdEa",
        "e486d22d1244becac5a30b38dda1c8c4c1b3bdeb",
        0,
        "031c494068c9c454bef7de35fa4717f21c07dec4471bd8500650b133d57e49a81d",
    ),
];

fn hex(b: &[u8]) -> String {
    b.iter().map(|x| format!("{x:02x}")).collect()
}

type NewAddr = fn(&Wallet, &Ctx, u32, GapPolicy) -> Result<XpubAddress, purse_errors::AnyError>;

/// Upstream's `testKnownAddresses`.
fn known_addresses(
    prefix: &str,
    unlock: bool,
    watching_only: bool,
    new: NewAddr,
    want: &[Expected],
) {
    let w = test_wallet(
        dcroxide_chaincfg::simnet_params(),
        basic_config(),
        Some(&SEED),
    );
    if unlock {
        w.unlock(PRIV_PASS, None).expect("unlock");
    }
    if watching_only {
        w.manager()
            .convert_to_watching_only(w.store())
            .unwrap_or_else(|e| panic!("{prefix}: failed to convert wallet to watching only: {e}"));
    }
    let ctx = Ctx::background();
    for (i, (addr, hash, branch, pub_key)) in want.iter().enumerate() {
        let a = new(&w, &ctx, 0, GapPolicy::default())
            .unwrap_or_else(|e| panic!("{prefix}: failed to generate address: {e}"));
        let ka = w.known_address(a.address()).expect("known address");
        assert_eq!(ka.account_name(), b"default", "{prefix} {i}");
        assert_eq!(ka.to_string(), *addr, "{prefix} {i}");
        assert_eq!(
            hex(&ka.pub_key_hash().expect("P2PKH")),
            *hash,
            "{prefix} {i}"
        );
        let (_, b, _) = ka.path().expect("BIP0044 address");
        assert_eq!(b, *branch, "{prefix} {i}");
        assert_eq!(hex(ka.pub_key().expect("P2PKH")), *pub_key, "{prefix} {i}");
        // The issued address carries the same values.
        assert_eq!(a.to_string(), *addr);
        assert_eq!(hex(a.pub_key_hash()), *hash);
        assert_eq!(hex(a.pub_key()), *pub_key);
        assert_eq!(a.path(), (0, *branch, u32::try_from(i).unwrap()));
    }
}

/// Upstream's `TestAddresses` (`wallet/addresses_test.go:186`).
#[test]
fn test_addresses() {
    for unlock in [false, true] {
        for watching_only in [false, true] {
            known_addresses(
                "testInternalAddresses",
                unlock,
                watching_only,
                Wallet::new_internal_address,
                &INTERNAL,
            );
            known_addresses(
                "testExternalAddresses",
                unlock,
                watching_only,
                Wallet::new_external_address,
                &EXTERNAL,
            );
        }
    }
}

fn next_addresses(w: &Wallet, n: usize) {
    for _ in 0..n {
        w.new_external_address(&Ctx::background(), 0, GapPolicy::default())
            .expect("next address");
    }
}

fn watch_future_addresses(w: &Wallet) {
    let n = w.network_backend().expect("backend");
    w.watch_hd_addrs(&Ctx::background(), false, &*n)
        .expect("watchHDAddrs");
}

fn use_address(w: &Wallet, child: u32) {
    let addr = w.address_at_idx(0, 0, child).expect("address");
    w.store()
        .update(|tx| -> Result<(), purse_errors::AnyError> {
            let ma = w.manager().address(tx, addr.address())?;
            w.mark_used_address(&Op::new(""), tx, &ma)
        })
        .expect("mark used");
    watch_future_addresses(w);
}

/// Upstream's `TestAccountIndexes` (`wallet/addresses_test.go:219`).
#[test]
fn test_account_indexes() {
    let w = simnet_wallet();
    w.set_network_backend(Some(Arc::new(ScriptedBackend::default())));
    const NONE: u32 = u32::MAX;
    type Step = Option<Box<dyn Fn(&Wallet)>>;
    let steps: Vec<(Step, [(u32, u32); 2])> = vec![
        (None, [(NONE, 0), (NONE, 0)]),
        (
            Some(Box::new(|w| next_addresses(w, 1))),
            [(NONE, 1), (NONE, 0)],
        ),
        (
            Some(Box::new(|w| next_addresses(w, 19))),
            [(NONE, 20), (NONE, 0)],
        ),
        (
            Some(Box::new(watch_future_addresses)),
            [(NONE, 20), (NONE, 0)],
        ),
        (Some(Box::new(|w| use_address(w, 10))), [(10, 9), (NONE, 0)]),
        (
            Some(Box::new(|w| next_addresses(w, 1))),
            [(10, 10), (NONE, 0)],
        ),
        (
            Some(Box::new(|w| next_addresses(w, 10))),
            [(10, 20), (NONE, 0)],
        ),
        (Some(Box::new(|w| use_address(w, 30))), [(30, 0), (NONE, 0)]),
        (Some(Box::new(|w| use_address(w, 31))), [(31, 0), (NONE, 0)]),
    ];
    for (i, (f, want)) in steps.iter().enumerate() {
        if let Some(f) = f {
            f(&w);
        }
        let [ext, int] = w.address_buffer_state(0).expect("account 0");
        let got = |s: BranchCursor| (s.last_used, s.cursor);
        assert_eq!(got(ext), want[0], "{i}: external last index and cursor");
        assert_eq!(got(int), want[1], "{i}: internal last index and cursor");
    }
}
