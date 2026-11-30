// Copyright (c) 2013-2016 The btcsuite developers
// Copyright (c) 2015-2025 The Decred developers
// Copyright (c) 2026 The dcr-purse developers
// Use of this source code is governed by an ISC license that can be found in
// the LICENSE file.

//! Hash and message signing and message verification
//! (`wallet/wallet.go:1975-2063`; spec 06 §5.12): `SignHashes`,
//! `SignMessage` and the package function `VerifyMessage`.

use dcroxide_chainhash::hash_b;
use dcroxide_dcrec::secp256k1::ecdsa::{self, Error as EcdsaError};
use dcroxide_dcrec::secp256k1::{PublicKey, ReducedPrivateKey};
use dcroxide_txscript::stdaddr::{
    Address, AddressParamsV0, hash160, new_address_pub_key_hash_ecdsa_secp256k1_v0,
};
use dcroxide_wire::write_var_int;
use purse_errors::{AnyError, Op, e};
use purse_store::ReadTx;

use crate::Wallet;

/// The prefix written before every signed message (`wallet/wallet.go:2011`,
/// `:2041`), as a variable-length string.
pub const SIGNED_MESSAGE_MAGIC: &str = "Decred Signed Message:\n";

/// The text returned where the address manager's key for an address
/// reduces to zero and Go would sign with it (QK-0682, as `purse-txauthor`
/// refuses such a key; `docs/PARITY.md`, `purse-wallet` signing).
pub const ZERO_KEY_TEXT: &str = "invalid privkey";

/// The size of a compact signature: the recovery code, then R and S.
const COMPACT_SIG_SIZE: usize = 65;

/// The lowest and highest compact signature recovery codes dcrd accepts
/// (`ecdsa/signature.go:868-871`): 27, plus 4 for a compressed key, plus
/// the two bits of the public key recovery code.
const MIN_RECOVERY_CODE: u8 = 27;
const MAX_RECOVERY_CODE: u8 = 34;

/// The secp256k1 group order N, big-endian.
const GROUP_ORDER: [u8; 32] = [
    0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xfe,
    0xba, 0xae, 0xdc, 0xe6, 0xaf, 0x48, 0xa0, 0x3b, 0xbf, 0xd2, 0x5e, 0x8c, 0xd0, 0x36, 0x41, 0x41,
];

/// Go's `wire.WriteVarString(&buf, 0, s)`: the length as a variable-length
/// integer, then the bytes.
fn write_var_string(buf: &mut Vec<u8>, s: &str) {
    write_var_int(buf, u64::try_from(s.len()).unwrap_or(u64::MAX));
    buf.extend_from_slice(s.as_bytes());
}

/// The hash a message is signed and verified over
/// (`wallet/wallet.go:2010-2013`, `:2040-2043`): BLAKE-256 of
/// [`SIGNED_MESSAGE_MAGIC`] and the message, each written as a
/// variable-length string.
pub fn message_hash(msg: &str) -> [u8; 32] {
    let mut buf = Vec::with_capacity(
        SIGNED_MESSAGE_MAGIC
            .len()
            .saturating_add(msg.len())
            .saturating_add(10),
    );
    write_var_string(&mut buf, SIGNED_MESSAGE_MAGIC);
    write_var_string(&mut buf, msg);
    hash_b(&buf)
}

/// The 32 bytes dcrd's `ecdsa.Sign` signs for a hash of any length (spec 24
/// quirk Q-31; spec 06 §5.12 step 2): the first 32 bytes of a longer hash,
/// a shorter one left-padded with zeros. Both the RFC 6979 nonce
/// (`secp256k1/v4@v4.4.1/nonce.go:132-141`) and the signed scalar
/// (`ModNScalar.SetByteSlice`, `modnscalar.go:360-368`) read the hash this
/// way, so `Sign(key, h)` is `Sign(key, normalize_hash(h))`, and dcroxide's
/// `ecdsa::sign`, which takes exactly 32 bytes, signs the result.
pub fn normalize_hash(hash: &[u8]) -> [u8; 32] {
    let mut out = [0u8; 32];
    let used = &hash[..hash.len().min(32)];
    let start = 32usize.saturating_sub(used.len());
    out[start..].copy_from_slice(used);
    out
}

/// Big-endian `a + b` of two 256-bit values, the carry out of the top byte
/// dropped (never set where it is called: R + N below P).
fn add_256(a: &[u8; 32], b: &[u8; 32]) -> [u8; 32] {
    let mut out = [0u8; 32];
    let mut carry = 0u16;
    for i in (0..32).rev() {
        let sum = u16::from(a[i])
            .wrapping_add(u16::from(b[i]))
            .wrapping_add(carry);
        let [low, high] = sum.to_le_bytes();
        out[i] = low;
        carry = u16::from(high);
    }
    out
}

/// Go's text for an error of dcrd's `ecdsa.RecoverCompact` on `sig`
/// (`secp256k1/v4@v4.4.1/ecdsa/signature.go:855-997`), where dcroxide's
/// `recover_compact` returns the kind alone (spec 24 §8).
///
/// dcroxide returns `ErrPointNotOnCurve` for both of dcrd's uses of the
/// kind: an x coordinate (R, or R + N with the overflow bit) that is on no
/// point, and a recovered key that is the point at infinity. The x
/// coordinate is checked again here to choose dcrd's text.
pub fn recover_compact_error_text(err: EcdsaError, sig: &[u8]) -> String {
    match err {
        EcdsaError::SigInvalidLen => format!(
            "malformed signature: wrong size: {} != {COMPACT_SIG_SIZE}",
            sig.len()
        ),
        EcdsaError::SigInvalidRecoveryCode => format!(
            "invalid signature: public key recovery code {} is not in the valid range [{MIN_RECOVERY_CODE}, {MAX_RECOVERY_CODE}]",
            sig.first().copied().unwrap_or_default()
        ),
        EcdsaError::SigRTooBig => "invalid signature: R >= group order".to_owned(),
        EcdsaError::SigRIsZero => "invalid signature: R is 0".to_owned(),
        EcdsaError::SigSTooBig => "invalid signature: S >= group order".to_owned(),
        EcdsaError::SigSIsZero => "invalid signature: S is 0".to_owned(),
        EcdsaError::SigOverflowsPrime => "invalid signature: signature R + N >= P".to_owned(),
        EcdsaError::PointNotOnCurve if x_has_point(sig) => {
            "invalid signature: recovered pubkey is the point at infinity".to_owned()
        }
        EcdsaError::PointNotOnCurve => "invalid signature: not for a valid curve point".to_owned(),
        // The DER parser's kinds, which recover_compact never returns.
        other => other.kind_name().to_owned(),
    }
}

/// Whether the x coordinate a well-formed compact signature names (R, plus
/// N when the overflow bit of its recovery code is set) is that of a curve
/// point: a compressed key with it parses.
fn x_has_point(sig: &[u8]) -> bool {
    let (Some(&code), Some(r)) = (sig.first(), sig.get(1..33)) else {
        return false;
    };
    let Ok(r) = <[u8; 32]>::try_from(r) else {
        return false;
    };
    let overflow = code.wrapping_sub(MIN_RECOVERY_CODE) & 2 != 0;
    let x = if overflow {
        add_256(&r, &GROUP_ORDER)
    } else {
        r
    };
    let mut compressed = [0u8; 33];
    compressed[0] = 0x02;
    compressed[1..].copy_from_slice(&x);
    PublicKey::parse(&compressed).is_ok()
}

/// Go's `VerifyMessage` (`wallet/wallet.go:2036-2063`; spec 06 §5.12): whether
/// `sig`, a compact signature, is a signature of `msg` by the key of the
/// pay-to-pubkey-hash address `addr` on the network of `params`.
///
/// The key recovered from the signature is hashed in the form its
/// recovery code names (compressed or uncompressed), and the P2PKH
/// address of that hash is compared with `addr` **as strings**, so a
/// pay-to-pubkey or script address, or an address of another network,
/// never verifies (spec 06 Q22). A well-formed signature by another key
/// gives `Ok(false)`.
///
/// # Errors
///
/// Under the operation `wallet.VerifyMessage`, with no kind, dcrd's text
/// for every failure of `RecoverCompact` (a signature that is not 65
/// bytes, a recovery code outside 27 to 34, R or S zero or not below the
/// group order, R + N not below the field prime, an x coordinate on no
/// point; [`recover_compact_error_text`]).
pub fn verify_message(
    msg: &str,
    addr: &Address,
    sig: &[u8],
    params: &dyn AddressParamsV0,
) -> Result<bool, AnyError> {
    const OP: Op = Op::new("wallet.VerifyMessage");
    let hash = message_hash(msg);
    let (pub_key, was_compressed) = ecdsa::recover_compact(sig, &hash)
        .map_err(|err| AnyError::from(e!(OP, recover_compact_error_text(err, sig))))?;
    let pk_hash = if was_compressed {
        hash160(&pub_key.serialize_compressed())
    } else {
        hash160(&pub_key.serialize_uncompressed())
    };
    let address = new_address_pub_key_hash_ecdsa_secp256k1_v0(&pk_hash, params)
        .map_err(|err| AnyError::from(e!(OP, AnyError::foreign(err))))?;
    Ok(address.encode() == addr.encode())
}

impl Wallet {
    /// The address manager's private key for `addr`, in one read
    /// transaction (Go's `PrivateKey` call inside a `View`).
    fn message_key(&self, addr: &Address) -> Result<ReducedPrivateKey, AnyError> {
        self.store().view(|rtx: &ReadTx| {
            let mut r = rtx;
            self.manager().private_key(&mut r, addr)
        })
    }

    /// Go's `SignHashes` (`wallet/wallet.go:1975-2004`; spec 06 §5.12): the
    /// DER signature of each hash, in order, by the private key of `addr`,
    /// and that key's compressed public key.
    ///
    /// Each hash is signed as given: dcrd's `ecdsa.Sign` accepts a hash of
    /// any length, signing its first 32 bytes or, shorter, the hash
    /// left-padded with zeros ([`normalize_hash`], spec 24 quirk Q-31), and
    /// so does this. Signing is RFC 6979 deterministic and draws nothing.
    /// The key is wiped when this returns.
    ///
    /// # Errors
    ///
    /// The address manager's, **unwrapped**, as Go returns them (kind
    /// `Locked` for a derived address of a locked wallet or account,
    /// `Crypto` for an imported key while locked (QK-0040), `NotExist`
    /// for an address the wallet does not hold, `invalid operation: no
    /// private key for P2SH address` for a script address, and the store's).
    /// A key that reduces to zero is refused with [`ZERO_KEY_TEXT`] when
    /// there is a hash to sign, where Go signs with it (QK-0682); with no
    /// hash it returns no signature and the point at infinity's encoding,
    /// as Go does.
    pub fn sign_hashes(
        &self,
        hashes: &[Vec<u8>],
        addr: &Address,
    ) -> Result<(Vec<Vec<u8>>, Vec<u8>), AnyError> {
        let key = self.message_key(addr)?;
        let pub_key = key.public_point().serialize_compressed().to_vec();
        if hashes.is_empty() {
            return Ok((Vec::new(), pub_key));
        }
        let ReducedPrivateKey::Key(priv_key) = &key else {
            return Err(purse_errors::new(ZERO_KEY_TEXT));
        };
        let sigs = hashes
            .iter()
            .map(|hash| ecdsa::sign(priv_key, &normalize_hash(hash)).serialize())
            .collect();
        Ok((sigs, pub_key))
    }

    /// Go's `SignMessage` (`wallet/wallet.go:2006-2032`; spec 06 §5.12): the
    /// compact signature of [`message_hash`]`(msg)` by the private key of
    /// `addr`, its recovery code marking the key compressed. RFC 6979
    /// deterministic; draws nothing. The key is wiped when this returns.
    ///
    /// # Errors
    ///
    /// The address manager's (as [`Wallet::sign_hashes`]) under the
    /// operation `wallet.SignMessage`; a key that reduces to zero, where
    /// Go signs with it, [`ZERO_KEY_TEXT`] under the same operation
    /// (QK-0682).
    pub fn sign_message(&self, msg: &str, addr: &Address) -> Result<Vec<u8>, AnyError> {
        const OP: Op = Op::new("wallet.SignMessage");
        let hash = message_hash(msg);
        let key = self
            .message_key(addr)
            .map_err(|err| AnyError::from(e!(OP, err)))?;
        let ReducedPrivateKey::Key(priv_key) = &key else {
            return Err(e!(OP, ZERO_KEY_TEXT).into());
        };
        Ok(ecdsa::sign_compact(priv_key, &hash, true).to_vec())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn normalize_truncates_and_pads() {
        assert_eq!(normalize_hash(&[]), [0u8; 32]);
        let mut one = [0u8; 32];
        one[31] = 7;
        assert_eq!(normalize_hash(&[7]), one);
        let long: Vec<u8> = (0u8..64).collect();
        let mut first: [u8; 32] = [0; 32];
        first.copy_from_slice(&long[..32]);
        assert_eq!(normalize_hash(&long), first);
        assert_eq!(normalize_hash(&first), first);
    }

    #[test]
    fn add_256_carries() {
        let mut a = [0u8; 32];
        a[31] = 0xff;
        let mut b = [0u8; 32];
        b[31] = 1;
        let mut want = [0u8; 32];
        want[30] = 1;
        assert_eq!(add_256(&a, &b), want);
    }

    #[test]
    fn message_hash_writes_var_strings() {
        // The preimage: 0x17, the 23-byte magic, 0x02, "hi".
        let mut pre = vec![23u8];
        pre.extend_from_slice(SIGNED_MESSAGE_MAGIC.as_bytes());
        pre.extend_from_slice(&[2, b'h', b'i']);
        assert_eq!(message_hash("hi"), hash_b(&pre));
    }
}
