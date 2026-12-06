// Copyright (c) 2026 The dcr-purse developers
// Use of this source code is governed by an ISC license that can be found in
// the LICENSE file.

//! Standard RFC 4648 Base64 encoding (with `=` padding) for WebSocket upgrade
//! headers and HTTP Basic authentication.

const ALPHABET: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";

/// Encodes `input` using the standard Base64 alphabet with `=` padding.
#[must_use]
pub(crate) fn encode(input: &[u8]) -> String {
    let mut out = Vec::with_capacity(input.len().div_ceil(3).saturating_mul(4));
    let (chunks, rem) = input.as_chunks::<3>();
    for &[b0, b1, b2] in chunks {
        out.push(ALPHABET[usize::from(b0 >> 2)]);
        out.push(ALPHABET[usize::from(((b0 & 0x03) << 4) | (b1 >> 4))]);
        out.push(ALPHABET[usize::from(((b1 & 0x0f) << 2) | (b2 >> 6))]);
        out.push(ALPHABET[usize::from(b2 & 0x3f)]);
    }
    match rem {
        [b0] => {
            out.push(ALPHABET[usize::from(b0 >> 2)]);
            out.push(ALPHABET[usize::from((b0 & 0x03) << 4)]);
            out.push(b'=');
            out.push(b'=');
        }
        [b0, b1] => {
            out.push(ALPHABET[usize::from(b0 >> 2)]);
            out.push(ALPHABET[usize::from(((b0 & 0x03) << 4) | (b1 >> 4))]);
            out.push(ALPHABET[usize::from((b1 & 0x0f) << 2)]);
            out.push(b'=');
        }
        _ => {}
    }
    String::from_utf8(out).expect("base64 alphabet is ASCII")
}

#[cfg(test)]
mod tests {
    use super::encode;

    #[test]
    fn rfc4648_vectors() {
        assert_eq!(encode(b""), "");
        assert_eq!(encode(b"f"), "Zg==");
        assert_eq!(encode(b"fo"), "Zm8=");
        assert_eq!(encode(b"foo"), "Zm9v");
        assert_eq!(encode(b"foob"), "Zm9vYg==");
        assert_eq!(encode(b"fooba"), "Zm9vYmE=");
        assert_eq!(encode(b"foobar"), "Zm9vYmFy");
        assert_eq!(encode(b"user:pass"), "dXNlcjpwYXNz");
    }
}
