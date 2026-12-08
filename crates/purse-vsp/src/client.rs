// Copyright (c) 2022-2025 The Decred developers
// Copyright (c) 2026 The dcr-purse developers
// Use of this source code is governed by an ISC license that can be found in
// the LICENSE file.

//! VSP v3 HTTP/HTTPS client (`vspd/client/v4@v4.0.2/client.go`).

use std::sync::Arc;
use std::time::Duration;

use dcroxide_txscript::stdaddr::Address;
use purse_ctx::Ctx;
use purse_errors::AnyError;
use purse_logging::SubsystemLogger;
use rustls::ClientConfig;

use crate::ed25519::{ED25519_PUBKEY_LEN, base64_std_encode, validate_server_signature};
use crate::errors::{VspClientError, go_http_status_text};
use crate::http::{
    DEFAULT_CONNECT_TIMEOUT, DEFAULT_IO_TIMEOUT, DialFn, HttpRequestOptions,
    build_tls_client_config, execute_http, normalize_vsp_url,
};
use crate::types::{
    FeeAddressRequest, FeeAddressResponse, PayFeeRequest, PayFeeResponse, SetVoteChoicesRequest,
    SetVoteChoicesResponse, TicketStatusRequest, TicketStatusResponse, VspInfoResponse,
    decode_error_response_strict,
};

/// Callback that signs a VSP request body using the ticket's commitment address
/// (`Wallet::sign_message`).
pub type SignFn = Arc<dyn Fn(&Ctx, &str, &Address) -> Result<Vec<u8>, AnyError> + Send + Sync>;

/// Configuration for [`VspHttpClient`].
pub struct VspHttpClientConfig {
    /// Base URL of the VSP (e.g. `"https://vsp.example.org"`).
    pub url: String,
    /// Server Ed25519 public key (must be 32 bytes; validated on construction
    /// per Phase 9 OQ5 (a)).
    pub pub_key: Vec<u8>,
    /// Commitment-address message signing callback (used for all POST requests).
    pub sign: SignFn,
    /// Optional custom dialer (e.g. SOCKS5/Tor via `--proxy`).
    pub dialer: Option<DialFn>,
    /// Optional `VSPC` subsystem logger for trace dumps.
    pub log: Option<SubsystemLogger>,
    /// Optional extra CA PEM roots for TLS verification (primarily tests).
    pub extra_ca_pem: Option<Vec<u8>>,
    /// TCP connect timeout (defaults to 30 seconds).
    pub connect_timeout: Duration,
    /// HTTP request/response I/O timeout (defaults to 60 seconds).
    pub io_timeout: Duration,
}

impl VspHttpClientConfig {
    /// Creates a config with default 30 s connect / 60 s I/O timeouts.
    #[must_use]
    pub fn new(url: String, pub_key: Vec<u8>, sign: SignFn) -> Self {
        Self {
            url,
            pub_key,
            sign,
            dialer: None,
            log: None,
            extra_ca_pem: None,
            connect_timeout: DEFAULT_CONNECT_TIMEOUT,
            io_timeout: DEFAULT_IO_TIMEOUT,
        }
    }
}

/// Pure-Rust port of `vspd/client/v4.Client`.
#[derive(Clone)]
pub struct VspHttpClient {
    url: String,
    pub_key: Vec<u8>,
    sign: SignFn,
    dialer: Option<DialFn>,
    log: Option<SubsystemLogger>,
    tls_config: Arc<ClientConfig>,
    connect_timeout: Duration,
    io_timeout: Duration,
}

impl VspHttpClient {
    /// Constructs a validated VSP HTTP client.
    ///
    /// Normalizes `cfg.url` identically to Go `url.Parse(raw).String()` and
    /// validates that `cfg.pub_key` is exactly 32 bytes (OQ5 (a)).
    pub fn new(cfg: VspHttpClientConfig) -> Result<Self, VspClientError> {
        let url = normalize_vsp_url(&cfg.url).map_err(|message| VspClientError::RequestBuild {
            stage: "new request",
            message,
        })?;
        if cfg.pub_key.len() != ED25519_PUBKEY_LEN {
            return Err(VspClientError::InvalidPubKey(format!(
                "vsp pubkey must be {ED25519_PUBKEY_LEN} bytes, got {}",
                cfg.pub_key.len()
            )));
        }
        let tls_config =
            build_tls_client_config(cfg.extra_ca_pem.as_deref()).map_err(|message| {
                VspClientError::RequestBuild {
                    stage: "new request",
                    message,
                }
            })?;
        Ok(Self {
            url,
            pub_key: cfg.pub_key,
            sign: cfg.sign,
            dialer: cfg.dialer,
            log: cfg.log,
            tls_config,
            connect_timeout: cfg.connect_timeout,
            io_timeout: cfg.io_timeout,
        })
    }

    /// Returns the normalized base URL of this VSP client.
    #[must_use]
    pub fn url(&self) -> &str {
        &self.url
    }

    /// Returns the configured 32-byte Ed25519 public key.
    #[must_use]
    pub fn pub_key(&self) -> &[u8] {
        &self.pub_key
    }

    /// `GET /api/v3/vspinfo`.
    pub fn vsp_info(&self, ctx: &Ctx) -> Result<VspInfoResponse, VspClientError> {
        let body = self.do_request(ctx, "GET", "/api/v3/vspinfo", None, None)?;
        VspInfoResponse::from_go_json(&body).map_err(VspClientError::UnmarshalBody)
    }

    /// `POST /api/v3/feeaddress`.
    pub fn fee_address(
        &self,
        ctx: &Ctx,
        req: &FeeAddressRequest,
        commitment_addr: &Address,
    ) -> Result<FeeAddressResponse, VspClientError> {
        let req_bytes = req.to_go_json();
        let body = self.do_request(
            ctx,
            "POST",
            "/api/v3/feeaddress",
            Some(commitment_addr),
            Some(&req_bytes),
        )?;
        let parsed =
            FeeAddressResponse::from_go_json(&body).map_err(VspClientError::UnmarshalBody)?;
        if parsed.request != req_bytes {
            return Err(VspClientError::DifferingRequest);
        }
        Ok(parsed)
    }

    /// `POST /api/v3/payfee`.
    pub fn pay_fee(
        &self,
        ctx: &Ctx,
        req: &PayFeeRequest,
        commitment_addr: &Address,
    ) -> Result<PayFeeResponse, VspClientError> {
        let req_bytes = req.to_go_json();
        let body = self.do_request(
            ctx,
            "POST",
            "/api/v3/payfee",
            Some(commitment_addr),
            Some(&req_bytes),
        )?;
        let parsed = PayFeeResponse::from_go_json(&body).map_err(VspClientError::UnmarshalBody)?;
        if parsed.request != req_bytes {
            return Err(VspClientError::DifferingRequest);
        }
        Ok(parsed)
    }

    /// `POST /api/v3/ticketstatus`.
    pub fn ticket_status(
        &self,
        ctx: &Ctx,
        req: &TicketStatusRequest,
        commitment_addr: &Address,
    ) -> Result<TicketStatusResponse, VspClientError> {
        let req_bytes = req.to_go_json();
        let body = self.do_request(
            ctx,
            "POST",
            "/api/v3/ticketstatus",
            Some(commitment_addr),
            Some(&req_bytes),
        )?;
        let parsed =
            TicketStatusResponse::from_go_json(&body).map_err(VspClientError::UnmarshalBody)?;
        if parsed.request != req_bytes {
            return Err(VspClientError::DifferingRequest);
        }
        Ok(parsed)
    }

    /// `POST /api/v3/setvotechoices`.
    pub fn set_vote_choices(
        &self,
        ctx: &Ctx,
        req: &SetVoteChoicesRequest,
        commitment_addr: &Address,
    ) -> Result<SetVoteChoicesResponse, VspClientError> {
        let req_bytes = req.to_go_json();
        let body = self.do_request(
            ctx,
            "POST",
            "/api/v3/setvotechoices",
            Some(commitment_addr),
            Some(&req_bytes),
        )?;
        let parsed =
            SetVoteChoicesResponse::from_go_json(&body).map_err(VspClientError::UnmarshalBody)?;
        if parsed.request != req_bytes {
            return Err(VspClientError::DifferingRequest);
        }
        Ok(parsed)
    }

    /// Low-level HTTP/signature execution matching `vspd/client/v4.Client.do`.
    pub(crate) fn do_request(
        &self,
        ctx: &Ctx,
        method: &'static str,
        path: &str,
        addr: Option<&Address>,
        req_body: Option<&[u8]>,
    ) -> Result<Vec<u8>, VspClientError> {
        let sig_b64 = if let Some(body) = req_body {
            let addr = addr.ok_or_else(|| VspClientError::RequestBuild {
                stage: "sign request",
                message: "missing commitment address for POST".to_string(),
            })?;
            let body_str = std::str::from_utf8(body).map_err(|e| VspClientError::RequestBuild {
                stage: "marshal request",
                message: e.to_string(),
            })?;
            let sig = (self.sign)(ctx, body_str, addr).map_err(VspClientError::SignRequest)?;
            Some(base64_std_encode(&sig))
        } else {
            None
        };

        let full_url = format!("{}{path}", self.url);
        let opts = HttpRequestOptions {
            base_url_for_log: &self.url,
            method,
            full_url: &full_url,
            body: req_body,
            client_signature_b64: sig_b64.as_deref(),
            dialer: self.dialer.as_ref(),
            tls_config: Arc::clone(&self.tls_config),
            connect_timeout: self.connect_timeout,
            io_timeout: self.io_timeout,
            log: self.log.as_ref(),
        };

        let resp = execute_http(ctx, &opts).map_err(|source| VspClientError::Transport {
            method,
            url: full_url,
            source,
        })?;

        if resp.status != 200 {
            let status_text = go_http_status_text(resp.status).to_string();
            if resp.body.is_empty() {
                return Err(VspClientError::HttpStatus {
                    status: resp.status,
                    status_text,
                    body: None,
                });
            }
            if let Ok(api_err) = decode_error_response_strict(&resp.body) {
                return Err(VspClientError::Api(api_err));
            }
            return Err(VspClientError::HttpStatus {
                status: resp.status,
                status_text,
                body: Some(resp.body),
            });
        }

        let sig_hdr = resp.headers.get("vsp-server-signature").map(String::as_str);
        validate_server_signature(sig_hdr, &resp.body, &self.pub_key)
            .map_err(VspClientError::Auth)?;

        Ok(resp.body)
    }
}
