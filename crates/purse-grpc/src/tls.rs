// Copyright (c) 2015-2025 The Decred developers
// Copyright (c) 2026 The dcr-purse developers
// Use of this source code is governed by an ISC license that can be found in
// the LICENSE file.

//! Go-compatible mutual TLS configuration and async `tokio-rustls` acceptor
//! over `dcroxide-gotls` (`GoServerConfigs`, `GoServerOptions::dcrwallet_grpc`,
//! `GoClientCertVerifier`, ADR-0004, spec 19 §5.1.1, spec 20 §4.1).

use std::io;
use std::pin::Pin;
use std::sync::Arc;
use std::task::{Context, Poll};
use std::time::Duration;

use dcroxide_gotls::{
    ClientCaPool, GoClientCertVerifier, GoServerConfigs, GoServerOptions, HelloFacts, KeyPair,
};
use rustls::ServerConfig;
use tokio::io::{AsyncRead, AsyncWrite, AsyncWriteExt, ReadBuf};
use tokio::net::TcpStream;
use tokio_rustls::LazyConfigAcceptor;
use tokio_rustls::server::TlsStream;

/// Maximum raw TLS ClientHello bytes captured for `HelloFacts::parse`.
const MAX_HELLO_CAPTURE: usize = 32 * 1024;

/// Built Go-compatible gRPC TLS server configuration (`h2` ALPN, TLS 1.2+,
/// mandatory verified client certificate via `GoClientCertVerifier`).
#[derive(Clone)]
pub struct GrpcTlsConfig {
    configs: Arc<GoServerConfigs>,
    fallback: Arc<ServerConfig>,
}

impl GrpcTlsConfig {
    /// Parses server `cert_pem` / `key_pem` and optional `client_ca_pem` into a
    /// Go-compatible gRPC mTLS configuration (`dcrwallet` `rpcserver.go:272-322`).
    ///
    /// Returns `(config, any_ca_added)`. When `client_ca_pem` is `None` or
    /// contains no valid PEM certificates, `any_ca_added` is `false` and an
    /// empty client CA pool is installed (matching Go: the listener still
    /// starts if the file existed, rejecting every client certificate).
    ///
    /// # Errors
    ///
    /// Returns a descriptive error if the server key pair cannot be parsed or
    /// the TLS configurations cannot be constructed.
    pub fn from_pem(
        cert_pem: &[u8],
        key_pem: &[u8],
        client_ca_pem: Option<&[u8]>,
    ) -> Result<(Self, bool), String> {
        let key_pair = KeyPair::from_pem(cert_pem, key_pem)
            .map_err(|err| format!("load server TLS key pair: {err}"))?;

        let mut pool = ClientCaPool::new();
        let added = match client_ca_pem {
            Some(pem) if !pem.is_empty() => pool.append_certs_from_pem(pem),
            _ => false,
        };
        let verifier = Arc::new(GoClientCertVerifier::new(pool)?);
        let opts = GoServerOptions::dcrwallet_grpc(&verifier);
        let configs = GoServerConfigs::new(&key_pair, &opts)
            .map_err(|err| format!("build gRPC TLS server configs: {err}"))?;
        let fallback = configs
            .configs()
            .next()
            .cloned()
            .ok_or_else(|| "GoServerConfigs produced no configurations".to_string())?;
        Ok((
            Self {
                configs: Arc::new(configs),
                fallback,
            },
            added,
        ))
    }

    /// Completes an inbound mTLS handshake on `tcp` within `handshake_timeout`,
    /// applying Go's per-ClientHello suite/group selection, ALPN `http/1.1`
    /// fallback, and grpc-go's post-handshake ALPN enforcement
    /// (`GoServerConfigs::after_handshake`).
    ///
    /// # Errors
    ///
    /// Returns an `io::Error` if the handshake times out, fails TLS/client-cert
    /// verification, is refused by Go's version/ALPN rules, or negotiates no
    /// application protocol.
    pub async fn accept(
        &self,
        tcp: TcpStream,
        handshake_timeout: Duration,
    ) -> io::Result<TlsStream<HelloTap<TcpStream>>> {
        let configs = Arc::clone(&self.configs);
        let fallback = Arc::clone(&self.fallback);
        tokio::time::timeout(handshake_timeout, async move {
            let tap = HelloTap::new(tcp);
            let acceptor = LazyConfigAcceptor::new(rustls::server::Acceptor::default(), tap);
            let start = acceptor.await?;
            let captured = start.io.captured();

            let selected = if let Some(facts) = HelloFacts::parse(captured) {
                match configs.choose(&facts) {
                    Ok(cfg) => cfg,
                    Err(refusal) => {
                        return Err(io::Error::other(format!(
                            "TLS handshake refused: {}",
                            refusal.text
                        )));
                    }
                }
            } else {
                fallback
            };

            let mut tls_tap = start.into_stream(selected).await?;
            if let Err(msg) = configs.after_handshake(tls_tap.get_ref().1) {
                // Mirror grpc-go's ServerHandshake close_notify on missing ALPN.
                let _ = tls_tap.shutdown().await;
                return Err(io::Error::other(msg));
            }

            // Free the temporary ClientHello capture buffer now that handshake completed.
            tls_tap.get_mut().0.finish_capture();
            Ok(tls_tap)
        })
        .await
        .map_err(|_| io::Error::new(io::ErrorKind::TimedOut, "TLS handshake timed out"))?
    }
}

/// Transparent `AsyncRead`/`AsyncWrite` wrapper that copies the opening
/// ClientHello bytes so `dcroxide_gotls::HelloFacts::parse` can inspect them
/// without altering the byte stream seen by `rustls::server::Acceptor`.
pub struct HelloTap<S> {
    inner: S,
    captured: Vec<u8>,
    capturing: bool,
}

impl<S> HelloTap<S> {
    fn new(inner: S) -> Self {
        Self {
            inner,
            captured: Vec::with_capacity(512),
            capturing: true,
        }
    }

    fn captured(&self) -> &[u8] {
        &self.captured
    }

    fn finish_capture(&mut self) {
        self.capturing = false;
        self.captured = Vec::new();
    }
}

impl<S: AsyncRead + Unpin> AsyncRead for HelloTap<S> {
    fn poll_read(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &mut ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        let before = buf.filled().len();
        let poll = Pin::new(&mut self.inner).poll_read(cx, buf);
        if self.capturing
            && let Poll::Ready(Ok(())) = &poll
        {
            let new_bytes = &buf.filled()[before..];
            let rem = MAX_HELLO_CAPTURE.saturating_sub(self.captured.len());
            let take = new_bytes.len().min(rem);
            if take > 0 {
                self.captured.extend_from_slice(&new_bytes[..take]);
            }
        }
        poll
    }
}

impl<S: AsyncWrite + Unpin> AsyncWrite for HelloTap<S> {
    fn poll_write(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &[u8],
    ) -> Poll<io::Result<usize>> {
        Pin::new(&mut self.inner).poll_write(cx, buf)
    }

    fn poll_flush(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.inner).poll_flush(cx)
    }

    fn poll_shutdown(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.inner).poll_shutdown(cx)
    }
}
