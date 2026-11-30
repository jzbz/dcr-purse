// SPDX-License-Identifier: ISC
//! Message verification fuzz target: `purse_wallet::verify_message` over
//! arbitrary signatures and messages on the four networks.
//!
//! The signature and message of `verifymessage` come from RPC clients, and
//! dcroxide's `recover_compact` reports only an error kind, which the wallet
//! turns into dcrd's text (`recover_compact_error_text`). Nothing may panic,
//! and every outcome is checked against the signature's own fields, in the
//! order dcrd's `RecoverCompact` checks them
//! (`secp256k1/v4@v4.4.1/ecdsa/signature.go:855-997`):
//!
//! - a signature that is not 65 bytes gives the wrong-size text;
//! - a recovery code outside 27 to 34 gives the code text, naming it;
//! - then R not below the group order, R zero, S not below the group
//!   order, S zero, and (with the overflow bit of the code) R + N not below
//!   the field prime, each its own text;
//! - a signature that passes all of these gives either one of dcrd's two
//!   point texts or a verdict, and a verdict is `false` for an address no
//!   key hashes to and `true` for the P2PKH address of the key
//!   `recover_compact` recovers, hashed in the form the code names.
//!
//! Every error is under `wallet.VerifyMessage: `.
//!
//! The first byte picks the network and how many of the following bytes are
//! the message; up to the next 70 bytes are the signature, so that inputs
//! both shorter and longer than 65 bytes reach the length check and
//! mutation reaches every other check of `recover_compact`.

#![no_main]

use dcroxide_chaincfg::Params;
use dcroxide_dcrec::secp256k1::ecdsa;
use dcroxide_txscript::stdaddr::{hash160, new_address_pub_key_hash_ecdsa_secp256k1_v0};
use libfuzzer_sys::fuzz_target;
use purse_wallet::{message_hash, normalize_hash, verify_message};

/// The secp256k1 group order N, big-endian.
const N: [u8; 32] = [
    0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xfe,
    0xba, 0xae, 0xdc, 0xe6, 0xaf, 0x48, 0xa0, 0x3b, 0xbf, 0xd2, 0x5e, 0x8c, 0xd0, 0x36, 0x41, 0x41,
];

/// P - N, the field prime less the group order, big-endian: R + N >= P
/// exactly when R >= P - N.
const P_MINUS_N: [u8; 32] = [
    0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0x01, 0x45, 0x51, 0x23, 0x19, 0x50, 0xb7, 0x5f,
    0xc4, 0x40, 0x2d, 0xa1, 0x72, 0x2f, 0xc9, 0xba, 0xee,
];

fn network(b: u8) -> Params {
    match b % 4 {
        0 => dcroxide_chaincfg::mainnet_params(),
        1 => dcroxide_chaincfg::testnet3_params(),
        2 => dcroxide_chaincfg::simnet_params(),
        _ => dcroxide_chaincfg::regnet_params(),
    }
}

/// dcrd's text for `sig` when one of the checks before the curve point
/// fails, in dcrd's order; `None` when all of them pass.
fn expected_field_text(sig: &[u8]) -> Option<String> {
    if sig.len() != 65 {
        return Some(format!(
            "malformed signature: wrong size: {} != 65",
            sig.len()
        ));
    }
    let code = sig[0];
    if !(27..=34).contains(&code) {
        return Some(format!(
            "invalid signature: public key recovery code {code} is not in the valid range [27, 34]"
        ));
    }
    let r: [u8; 32] = sig[1..33].try_into().expect("32 bytes");
    let s: [u8; 32] = sig[33..65].try_into().expect("32 bytes");
    let text = if r >= N {
        "invalid signature: R >= group order"
    } else if r == [0; 32] {
        "invalid signature: R is 0"
    } else if s >= N {
        "invalid signature: S >= group order"
    } else if s == [0; 32] {
        "invalid signature: S is 0"
    } else if (code - 27) & 2 != 0 && r >= P_MINUS_N {
        "invalid signature: signature R + N >= P"
    } else {
        return None;
    };
    Some(text.to_owned())
}

fuzz_target!(|data: &[u8]| {
    let Some((&mode, rest)) = data.split_first() else {
        return;
    };
    let params = network(mode);
    let msg_len = usize::from(mode >> 2).min(rest.len());
    let (msg, rest) = rest.split_at(msg_len);
    let msg = String::from_utf8_lossy(msg);
    let sig = &rest[..rest.len().min(70)];
    // An address no signature can verify for: the hash of 33 zero bytes.
    let nobody =
        new_address_pub_key_hash_ecdsa_secp256k1_v0(&hash160(&[0; 33]), &params).expect("p2pkh");
    let expected = expected_field_text(sig);
    match verify_message(&msg, &nobody, sig, &params) {
        Ok(verified) => {
            assert_eq!(expected, None, "a verdict for a signature dcrd refuses");
            assert!(!verified, "a signature verified for the hash of no key");
            // The recovered key's own address verifies, hashed in the form
            // the recovery code names.
            let (key, compressed) =
                ecdsa::recover_compact(sig, &message_hash(&msg)).expect("recover_compact agrees");
            let hash = if compressed {
                hash160(&key.serialize_compressed())
            } else {
                hash160(&key.serialize_uncompressed())
            };
            let own = new_address_pub_key_hash_ecdsa_secp256k1_v0(&hash, &params).expect("p2pkh");
            assert!(
                verify_message(&msg, &own, sig, &params).expect("same signature, same outcome"),
                "a signature not verified for its recovered key's address"
            );
        }
        Err(err) => {
            let text = err.render(":: ");
            let detail = text
                .strip_prefix("wallet.VerifyMessage: ")
                .unwrap_or_else(|| panic!("not under the operation: {text}"));
            match expected {
                Some(want) => assert_eq!(detail, want),
                None => assert!(
                    detail == "invalid signature: not for a valid curve point"
                        || detail == "invalid signature: recovered pubkey is the point at infinity",
                    "{text}"
                ),
            }
        }
    }
    let _ = normalize_hash(sig);
});
