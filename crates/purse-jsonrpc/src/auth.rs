// SPDX-License-Identifier: ISC
//! Authentication and TLS configuration for the JSON-RPC server (Basic auth
//! SHA-256 constant-time comparison, client-certificate mTLS via
//! `dcroxide-gotls`, and OQ4 refusal of `--noservertls` + `clientcert`).

#![allow(clippy::arithmetic_side_effects)]

use std::sync::Arc;

use dcroxide_gotls::{
    ClientCaPool, GoClientCertVerifier, GoServerConfigs, GoServerOptions, KeyPair,
};
use sha2::{Digest, Sha256};
use zeroize::Zeroize;

/// Authentication mode configured for the JSON-RPC server.
#[derive(Clone)]
pub enum AuthConfig {
    /// HTTP Basic authentication with username and password.
    Basic {
        /// RPC username.
        username: String,
        /// RPC password.
        password: String,
    },
    /// Mutual-TLS client certificate authentication (requires TLS; refused
    /// without TLS per Phase 7 OQ4 (a) / ADR-0012 Rule 6/7).
    ClientCert,
    /// Authentication disabled (only when explicitly configured with empty
    /// credentials and non-`clientcert` mode, matching Go `s.authsha == nil`).
    None,
}

impl std::fmt::Debug for AuthConfig {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Basic { username, .. } => f
                .debug_struct("Basic")
                .field("username", username)
                .field("password", &"<redacted>")
                .finish(),
            Self::ClientCert => f.write_str("ClientCert"),
            Self::None => f.write_str("None"),
        }
    }
}

/// TLS configuration for the JSON-RPC server.
pub struct TlsConfig {
    /// Server TLS configurations built via `dcroxide-gotls`.
    pub configs: Arc<GoServerConfigs>,
}

impl std::fmt::Debug for TlsConfig {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("TlsConfig").finish_non_exhaustive()
    }
}

impl TlsConfig {
    /// Build a Go-compatible JSON-RPC TLS configuration from server cert/key
    /// PEM bytes and an optional client CA PEM pool.
    ///
    /// When `require_client_cert` is true (`--jsonrpcauthtype=clientcert`),
    /// clients must present a valid certificate verified by
    /// [`GoClientCertVerifier`].
    pub fn from_pem(
        cert_pem: &[u8],
        key_pem: &[u8],
        client_ca_pem: Option<&[u8]>,
        require_client_cert: bool,
    ) -> Result<Self, String> {
        let key_pair = KeyPair::from_pem(cert_pem, key_pem)
            .map_err(|e| format!("invalid TLS keypair: {e}"))?;
        let mut pool = ClientCaPool::new();
        if let Some(ca_pem) = client_ca_pem {
            let _ = pool.append_certs_from_pem(ca_pem);
        }
        let verifier = Arc::new(
            GoClientCertVerifier::new(pool)
                .map_err(|e| format!("failed to build client cert verifier: {e}"))?,
        );
        let opts = GoServerOptions::dcrwallet_jsonrpc(&verifier, require_client_cert);
        let configs = GoServerConfigs::new(&key_pair, &opts)
            .map_err(|e| format!("failed to build TLS server configs: {e}"))?;
        Ok(Self {
            configs: Arc::new(configs),
        })
    }
}

/// Result of checking the HTTP `Authorization` header on a request.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AuthCheck {
    /// Request is authorized (or Basic auth is not configured).
    Ok,
    /// `Authorization` header was missing (allowed on `/ws` upgrade so the
    /// client can send the `authenticate` RPC command).
    Missing,
    /// `Authorization` header was present but invalid.
    Invalid,
}

/// Standard base64 encoder (RFC 4648 with `=` padding), matching Go's
/// `base64.StdEncoding.EncodeToString`.
pub(crate) fn base64_std_encode(data: &[u8]) -> String {
    const ALPHABET: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity(data.len().div_ceil(3) * 4);
    for chunk in data.chunks(3) {
        let b0 = chunk[0] as u32;
        let b1 = chunk.get(1).copied().unwrap_or(0) as u32;
        let b2 = chunk.get(2).copied().unwrap_or(0) as u32;
        let n = (b0 << 16) | (b1 << 8) | b2;
        out.push(ALPHABET[((n >> 18) & 0x3f) as usize] as char);
        out.push(ALPHABET[((n >> 12) & 0x3f) as usize] as char);
        if chunk.len() > 1 {
            out.push(ALPHABET[((n >> 6) & 0x3f) as usize] as char);
        } else {
            out.push('=');
        }
        if chunk.len() > 2 {
            out.push(ALPHABET[(n & 0x3f) as usize] as char);
        } else {
            out.push('=');
        }
    }
    out
}

/// Format `"Basic " + base64(username + ":" + password)` matching Go
/// `httpBasicAuth` (`server.go:186-200`).
pub(crate) fn http_basic_auth(username: &str, password: &str) -> String {
    let mut login = String::with_capacity(username.len() + 1 + password.len());
    login.push_str(username);
    login.push(':');
    login.push_str(password);
    let mut out = String::from("Basic ");
    out.push_str(&base64_std_encode(login.as_bytes()));
    out
}

/// Constant-time 32-byte equality comparison.
fn ct_eq_32(a: &[u8; 32], b: &[u8; 32]) -> bool {
    let mut diff = 0u8;
    for (x, y) in a.iter().zip(b.iter()) {
        diff |= core::hint::black_box(*x ^ *y);
    }
    core::hint::black_box(diff) == 0
}

/// Precomputed SHA-256 authenticator for HTTP Basic and WebSocket
/// `authenticate` checks.
#[derive(Clone)]
pub(crate) struct BasicAuthenticator {
    auth_sha: Option<[u8; 32]>,
}

impl std::fmt::Debug for BasicAuthenticator {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("BasicAuthenticator")
            .field("enabled", &self.auth_sha.is_some())
            .finish()
    }
}

impl BasicAuthenticator {
    /// Build an authenticator from [`AuthConfig`] and whether TLS is active.
    ///
    /// Returns an error if [`AuthConfig::ClientCert`] is requested without TLS
    /// (Phase 7 OQ4 (a), preventing Q5's silent unauthenticated server).
    pub(crate) fn new(auth: &AuthConfig, has_tls: bool) -> Result<Self, String> {
        match auth {
            AuthConfig::ClientCert => {
                if !has_tls {
                    return Err(
                        "clientcert authentication requires TLS (cannot combine --noservertls with clientcert)"
                            .to_string(),
                    );
                }
                Ok(Self { auth_sha: None })
            }
            AuthConfig::Basic { username, password } => {
                if !username.is_empty() && !password.is_empty() {
                    let mut hdr = http_basic_auth(username, password);
                    let digest: [u8; 32] = Sha256::digest(hdr.as_bytes()).into();
                    hdr.zeroize();
                    Ok(Self {
                        auth_sha: Some(digest),
                    })
                } else {
                    Ok(Self { auth_sha: None })
                }
            }
            AuthConfig::None => Ok(Self { auth_sha: None }),
        }
    }

    /// Whether HTTP Basic auth is enabled (`s.authsha != nil` in Go).
    pub(crate) fn is_basic_enabled(&self) -> bool {
        self.auth_sha.is_some()
    }

    /// Check the value of the HTTP `Authorization` header in constant time.
    pub(crate) fn check_header(&self, header_value: Option<&str>) -> AuthCheck {
        let Some(expected) = &self.auth_sha else {
            return AuthCheck::Ok;
        };
        let Some(val) = header_value else {
            return AuthCheck::Missing;
        };
        let actual: [u8; 32] = Sha256::digest(val.as_bytes()).into();
        if ct_eq_32(&actual, expected) {
            AuthCheck::Ok
        } else {
            AuthCheck::Invalid
        }
    }

    /// Check a WebSocket `authenticate` command's `(username, passphrase)`.
    /// Returns `false` when Basic auth is disabled (matching Go
    /// `server.go:328-330`).
    pub(crate) fn check_user_pass(&self, username: &str, passphrase: &str) -> bool {
        let Some(expected) = &self.auth_sha else {
            return false;
        };
        let mut hdr = http_basic_auth(username, passphrase);
        let actual: [u8; 32] = Sha256::digest(hdr.as_bytes()).into();
        hdr.zeroize();
        ct_eq_32(&actual, expected)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn debug_redacts_rpc_password_and_digest() {
        let cfg = AuthConfig::Basic {
            username: "rpcuser".to_string(),
            password: "super-secret-rpc-password".to_string(),
        };
        let cfg_dbg = format!("{cfg:?}");
        assert!(!cfg_dbg.contains("super-secret-rpc-password"));
        assert!(cfg_dbg.contains("<redacted>"));

        let auth = BasicAuthenticator::new(&cfg, true).expect("build auth");
        let auth_dbg = format!("{auth:?}");
        assert!(auth_dbg.contains("enabled: true"));
        assert!(!auth_dbg.contains("auth_sha"));
    }
}
