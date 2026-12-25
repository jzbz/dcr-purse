// Copyright (c) 2026 The dcr-purse developers
// Copyright (c) 2015-2025 The Decred developers
// Use of this source code is governed by an ISC license that can be found in
// the LICENSE file.

//! Binary wire framing for the `--pipetx` child-to-parent IPC stream
//! (`dcrwallet/ipc.go:18-29,77-105`, spec 21 §4.2.1).
//!
//! Each message is encoded as:
//! - byte 0: protocol version `0x01`
//! - byte 1: type string length `T` (`u8`)
//! - bytes `2..2+T`: ASCII message type string (not NUL-terminated)
//! - bytes `2+T..6+T`: payload length `P` (`u32` little-endian)
//! - bytes `6+T..6+T+P`: payload bytes

#![allow(clippy::arithmetic_side_effects)]

use std::io::{self, Read};

/// Pipe IPC wire protocol version (`ipc.go:78`).
pub const PROTOCOL_VERSION: u8 = 1;

/// Type tag for JSON-RPC listener events (`--rpclistenerevents`).
pub const TYPE_JSONRPC_LISTENER: &str = "jsonrpclistener";
/// Type tag for gRPC listener events (`--rpclistenerevents`).
pub const TYPE_GRPC_LISTENER: &str = "grpclistener";
/// Type tag for issued client certificate events (`--issueclientcert`).
pub const TYPE_ISSUED_CLIENT_CERT: &str = "issuedclientcertificate";

/// Outgoing child-to-parent pipe message (spec 21 §4.2.1).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PipeMessage {
    /// Bound JSON-RPC listener address (`net.Listener.Addr().String()`).
    JsonRpcListener(String),
    /// Bound gRPC listener address (`net.Listener.Addr().String()`).
    GrpcListener(String),
    /// Concatenated PEM blocks: `PRIVATE KEY` (PKCS#8) || client `CERTIFICATE` || ephemeral CA `CERTIFICATE`.
    IssuedClientCertificate(Vec<u8>),
}

/// Maximum payload size accepted by [`PipeMessage::decode`] (16 MiB).
const MAX_PIPE_PAYLOAD_LEN: usize = 16 * 1024 * 1024;

impl PipeMessage {
    /// Returns the ASCII type string for this message.
    #[must_use]
    pub const fn type_name(&self) -> &'static str {
        match self {
            Self::JsonRpcListener(_) => TYPE_JSONRPC_LISTENER,
            Self::GrpcListener(_) => TYPE_GRPC_LISTENER,
            Self::IssuedClientCertificate(_) => TYPE_ISSUED_CLIENT_CERT,
        }
    }

    /// Returns the raw payload bytes for this message.
    #[must_use]
    pub fn payload(&self) -> &[u8] {
        match self {
            Self::JsonRpcListener(s) | Self::GrpcListener(s) => s.as_bytes(),
            Self::IssuedClientCertificate(b) => b.as_slice(),
        }
    }

    /// Encodes this message into a single contiguous frame buffer matching
    /// `dcrwallet/ipc.go:75-105`.
    #[must_use]
    pub fn encode(&self) -> Vec<u8> {
        let ty = self.type_name().as_bytes();
        let payload = self.payload();
        let mut buf = Vec::with_capacity(6 + ty.len() + payload.len());
        buf.push(PROTOCOL_VERSION);
        buf.push(u8::try_from(ty.len()).expect("pipe type tag <= 255 bytes"));
        buf.extend_from_slice(ty);
        buf.extend_from_slice(
            &(u32::try_from(payload.len()).expect("payload <= u32::MAX")).to_le_bytes(),
        );
        buf.extend_from_slice(payload);
        buf
    }

    /// Decodes one frame from `reader`, returning `Ok(None)` on clean EOF at
    /// frame boundary.
    pub fn decode(reader: &mut dyn Read) -> io::Result<Option<Self>> {
        let mut head = [0u8; 2];
        match reader.read(&mut head[..1])? {
            0 => return Ok(None),
            1 => {}
            _ => unreachable!(),
        }
        reader.read_exact(&mut head[1..2])?;
        if head[0] != PROTOCOL_VERSION {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                format!("unsupported pipe protocol version {}", head[0]),
            ));
        }
        let type_len = usize::from(head[1]);
        let mut ty = vec![0u8; type_len];
        reader.read_exact(&mut ty)?;
        let ty_str =
            String::from_utf8(ty).map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))?;

        let mut len_bytes = [0u8; 4];
        reader.read_exact(&mut len_bytes)?;
        let payload_len = u32::from_le_bytes(len_bytes) as usize;
        if payload_len > MAX_PIPE_PAYLOAD_LEN {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                format!(
                    "pipe message payload length {payload_len} exceeds max {MAX_PIPE_PAYLOAD_LEN}"
                ),
            ));
        }
        let mut payload = vec![0u8; payload_len];
        reader.read_exact(&mut payload)?;

        match ty_str.as_str() {
            TYPE_JSONRPC_LISTENER => {
                let s = String::from_utf8(payload)
                    .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))?;
                Ok(Some(Self::JsonRpcListener(s)))
            }
            TYPE_GRPC_LISTENER => {
                let s = String::from_utf8(payload)
                    .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))?;
                Ok(Some(Self::GrpcListener(s)))
            }
            TYPE_ISSUED_CLIENT_CERT => Ok(Some(Self::IssuedClientCertificate(payload))),
            other => Err(io::Error::new(
                io::ErrorKind::InvalidData,
                format!("unknown pipe message type {other:?}"),
            )),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Cursor;

    #[test]
    fn jsonrpclistener_matches_spec_21_hex_vector() {
        // Spec 21 §4.2.1 exact hex example for 127.0.0.1:9110.
        let msg = PipeMessage::JsonRpcListener("127.0.0.1:9110".to_string());
        let expected: Vec<u8> = [
            &[0x01, 0x0f][..],
            b"jsonrpclistener",
            &[0x0e, 0x00, 0x00, 0x00],
            b"127.0.0.1:9110",
        ]
        .concat();
        let encoded = msg.encode();
        assert_eq!(encoded, expected);

        let mut cur = Cursor::new(encoded);
        assert_eq!(PipeMessage::decode(&mut cur).unwrap(), Some(msg));
        assert_eq!(PipeMessage::decode(&mut cur).unwrap(), None);
    }

    #[test]
    fn roundtrips_all_three_message_types() {
        let msgs = vec![
            PipeMessage::IssuedClientCertificate(b"KEY\nCERT\nCA\n".to_vec()),
            PipeMessage::GrpcListener("[::1]:9111".to_string()),
            PipeMessage::JsonRpcListener("127.0.0.1:9110".to_string()),
        ];
        let mut wire = Vec::new();
        for m in &msgs {
            wire.extend_from_slice(&m.encode());
        }
        let mut cur = Cursor::new(wire);
        let mut got = Vec::new();
        while let Some(m) = PipeMessage::decode(&mut cur).unwrap() {
            got.push(m);
        }
        assert_eq!(got, msgs);
    }
}
