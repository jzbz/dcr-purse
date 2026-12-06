// Copyright (c) 2026 The dcr-purse developers
// Use of this source code is governed by an ISC license that can be found in
// the LICENSE file.

//! Pure-Rust TLS client configuration over `rustls`, `dcroxide-tlscrypto`, and
//! `dcroxide-gotls` (Phase 6 OQ1, OQ5, OQ7).
//!
//! - Uses `dcroxide_tlscrypto` with TLS 1.3 + the six TLS 1.2 ECDHE AEAD
//!   suites matching dcrwallet's `chain/sync.go:559-567`, `ALL_KX_GROUPS`
//!   (including P-521), and `RPC_SIG_ALGS` (so `dcrd`'s default P-521
//!   self-signed `rpc.cert` verifies cleanly).
//! - **OQ7 (a):** requires explicit `ca_pem` for `wss://` connections (no
//!   implicit OS root-store fallback).
//! - **OQ5 (a):** installs `client_cert_pem` / `client_key_pem` whenever
//!   `client_cert_pem` is non-empty, rather than silently dropping mTLS auth.

use std::net::IpAddr;
use std::sync::Arc;

use dcroxide_gotls::{go_certificate_blocks, go_key_block};
use dcroxide_tlscrypto::{ALL_CIPHER_SUITES, ALL_KX_GROUPS, RPC_SIG_ALGS, default_provider};
use purse_errors::{AnyError, Kind, e, errorf};
use rustls::client::WebPkiServerVerifier;
use rustls::client::danger::{HandshakeSignatureValid, ServerCertVerified, ServerCertVerifier};
use rustls::crypto::CryptoProvider;
use rustls::pki_types::{CertificateDer, ServerName, UnixTime};
use rustls::sign::{CertifiedKey, SingleCertAndKey};
use rustls::{
    CertificateError, ClientConfig, DigitallySignedStruct, RootCertStore, SignatureScheme,
};
use zeroize::Zeroize;

/// TLS client parameters for a `wss://` connection.
#[derive(Clone, Default)]
pub struct TlsOptions {
    /// PEM-encoded CA or self-signed server certificate(s) to trust.
    /// Required for `wss://` under Phase 6 OQ7 (a).
    pub ca_pem: Vec<u8>,
    /// Optional PEM-encoded client certificate chain for `dcrdauthtype=clientcert`.
    pub client_cert_pem: Vec<u8>,
    /// Optional PEM-encoded client private key matching `client_cert_pem`.
    pub client_key_pem: Vec<u8>,
}

impl std::fmt::Debug for TlsOptions {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("TlsOptions")
            .field("ca_pem_len", &self.ca_pem.len())
            .field("client_cert_pem_len", &self.client_cert_pem.len())
            .field("client_key_pem_len", &self.client_key_pem.len())
            .finish()
    }
}

impl Drop for TlsOptions {
    fn drop(&mut self) {
        self.client_key_pem.zeroize();
    }
}

/// Builds a `rustls::ClientConfig` matching dcrwallet's RPC TLS requirements.
pub(crate) fn build_client_config(opts: &TlsOptions) -> Result<Arc<ClientConfig>, AnyError> {
    if opts.ca_pem.is_empty() {
        return Err(e!(
            Kind::Invalid,
            "wss connection requires an explicit CA certificate (OQ7 (a))"
        )
        .into());
    }

    let mut roots = RootCertStore::empty();
    let ca_certs = go_certificate_blocks(&opts.ca_pem)
        .map_err(|err| AnyError::from(e!(Kind::Invalid, err)))?;
    let mut trusted_raw = Vec::with_capacity(ca_certs.len());
    let mut added = 0usize;
    for cert in ca_certs {
        let raw = cert.as_ref().to_vec();
        if roots.add(cert).is_ok() {
            trusted_raw.push(raw);
            added = added.saturating_add(1);
        }
    }
    if added == 0 {
        return Err(e!(
            Kind::Invalid,
            "no valid PEM certificates found in CA bundle"
        )
        .into());
    }

    let mut provider = default_provider();
    provider.cipher_suites = ALL_CIPHER_SUITES.to_vec();
    provider.kx_groups = ALL_KX_GROUPS.to_vec();
    provider.signature_verification_algorithms = RPC_SIG_ALGS;
    let provider = Arc::new(CryptoProvider { ..provider });

    let webpki_verifier =
        WebPkiServerVerifier::builder_with_provider(Arc::new(roots), Arc::clone(&provider))
            .build()
            .map_err(|err| AnyError::from(e!(Kind::Invalid, errorf!("tls verifier: {err}"))))?;
    let verifier = Arc::new(DcrdServerCertVerifier {
        inner: webpki_verifier,
        trusted_raw,
    });

    let builder = ClientConfig::builder_with_provider(provider)
        .with_protocol_versions(&[&rustls::version::TLS13, &rustls::version::TLS12])
        .map_err(|err| AnyError::from(e!(Kind::Invalid, errorf!("tls config: {err}"))))?
        .dangerous()
        .with_custom_certificate_verifier(verifier);

    let config = if !opts.client_cert_pem.is_empty() || !opts.client_key_pem.is_empty() {
        // OQ5 (a): always honor client cert/key when supplied, never silently drop.
        if opts.client_cert_pem.is_empty() || opts.client_key_pem.is_empty() {
            return Err(e!(
                Kind::Invalid,
                "client certificate authentication requires both certificate and private key"
            )
            .into());
        }
        let cert_chain = go_certificate_blocks(&opts.client_cert_pem)
            .map_err(|err| AnyError::from(e!(Kind::Invalid, err)))?;
        let key_der = go_key_block(&opts.client_key_pem)
            .map_err(|err| AnyError::from(e!(Kind::Invalid, err)))?;
        let signing = dcroxide_tlscrypto::sign::load_der(&key_der).map_err(|err| {
            AnyError::from(e!(Kind::Invalid, errorf!("tls client key pair: {err}")))
        })?;
        drop(key_der);
        let certified = CertifiedKey::new(cert_chain, signing);
        certified.keys_match().map_err(|err| {
            AnyError::from(e!(Kind::Invalid, errorf!("tls client key pair: {err}")))
        })?;
        builder.with_client_cert_resolver(Arc::new(SingleCertAndKey::from(certified)))
    } else {
        builder.with_no_client_auth()
    };

    // Spec 15 §5.1.3: no ALPN extension in ClientHello (`alpn_protocols` empty).
    Ok(Arc::new(config))
}

/// Converts a parsed URL host (DNS name or IP literal without brackets) into a
/// rustls `ServerName`. IP literals produce `ServerName::IpAddress`, for which
/// rustls omits the SNI extension while still verifying the peer's IP SAN.
pub(crate) fn server_name_for_host(host: &str) -> Result<ServerName<'static>, AnyError> {
    if let Ok(ip) = host.parse::<IpAddr>() {
        return Ok(ServerName::IpAddress(ip.into()));
    }
    ServerName::try_from(host.to_owned())
        .map_err(|err| AnyError::from(e!(Kind::Invalid, errorf!("invalid TLS server name: {err}"))))
}

/// Server certificate verifier matching Go `crypto/x509` for `dcrd`'s
/// self-signed `rpc.cert`.
///
/// `dcrd/certgen` generates self-signed `rpc.cert` files with `IsCA = true`.
/// Standard `rustls-webpki` rejects any end-entity certificate with
/// `BasicConstraints.isCA = true` (`CaUsedAsEndEntity`), whereas Go's
/// `crypto/x509` accepts a trusted root certificate used directly as a
/// self-signed server certificate (still checking SAN/hostname and proving
/// private-key possession via the TLS handshake signature).
#[derive(Debug)]
struct DcrdServerCertVerifier {
    inner: Arc<WebPkiServerVerifier>,
    trusted_raw: Vec<Vec<u8>>,
}

impl ServerCertVerifier for DcrdServerCertVerifier {
    fn verify_server_cert(
        &self,
        end_entity: &CertificateDer<'_>,
        intermediates: &[CertificateDer<'_>],
        server_name: &ServerName<'_>,
        ocsp_response: &[u8],
        now: UnixTime,
    ) -> Result<ServerCertVerified, rustls::Error> {
        match self.inner.verify_server_cert(
            end_entity,
            intermediates,
            server_name,
            ocsp_response,
            now,
        ) {
            Ok(verified) => Ok(verified),
            Err(err) => {
                // Only fall back when the server presented the EXACT DER bytes
                // of a certificate explicitly configured in `ca_pem` AND the
                // sole rejection was `CaUsedAsEndEntity` (dcrd self-signed cert).
                let is_ca_end_entity = matches!(
                    &err,
                    rustls::Error::InvalidCertificate(CertificateError::Other(other))
                        if format!("{other:?}").contains("CaUsedAsEndEntity")
                );
                let is_pinned = self
                    .trusted_raw
                    .iter()
                    .any(|raw| raw.as_slice() == end_entity.as_ref());
                if is_ca_end_entity && is_pinned {
                    let ee = webpki::EndEntityCert::try_from(end_entity).map_err(|_| {
                        rustls::Error::InvalidCertificate(CertificateError::BadEncoding)
                    })?;
                    ee.verify_is_valid_for_subject_name(server_name)
                        .map_err(|_| {
                            rustls::Error::InvalidCertificate(CertificateError::NotValidForName)
                        })?;
                    return Ok(ServerCertVerified::assertion());
                }
                Err(err)
            }
        }
    }

    fn verify_tls12_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, rustls::Error> {
        self.inner.verify_tls12_signature(message, cert, dss)
    }

    fn verify_tls13_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, rustls::Error> {
        self.inner.verify_tls13_signature(message, cert, dss)
    }

    fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
        self.inner.supported_verify_schemes()
    }
}
