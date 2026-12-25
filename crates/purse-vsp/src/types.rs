// Copyright (c) 2020-2025 The Decred developers
// Copyright (c) 2026 The dcr-purse developers
// Use of this source code is governed by an ISC license that can be found in
// the LICENSE file.

//! VSP v3 request and response wire types (`vspd/types/v3@v3.0.0/types.go`),
//! Go-compatible JSON request encoding, Go-permissive 200 response decoding,
//! and strict non-200 [`ErrorResponse`] decoding.

use std::collections::BTreeMap;
use std::fmt;

use zeroize::Zeroize;

use serde_json::{Map, Value};

use crate::ed25519::{base64_std_decode, base64_std_encode};
use crate::errors::{ErrorCode, ErrorResponse};

/// `GET /api/v3/vspinfo` response (`types.VspInfoResponse`).
#[derive(Clone, Debug, Default, PartialEq)]
pub struct VspInfoResponse {
    /// Supported API versions.
    pub api_versions: Vec<i64>,
    /// Server Unix timestamp (seconds).
    pub timestamp: i64,
    /// Server Ed25519 public key bytes.
    pub pub_key: Vec<u8>,
    /// Fee percentage (e.g. `2.5` for 2.5%).
    pub fee_percentage: f64,
    /// Whether the VSP is closed to new tickets.
    pub vsp_closed: bool,
    /// Optional closed banner message.
    pub vsp_closed_msg: String,
    /// Network name (`"mainnet"`, `"testnet3"`, `"simnet"`).
    pub network: String,
    /// `vspd` software version string.
    pub vspd_version: String,
    /// Number of currently voting tickets.
    pub voting: i64,
    /// Number of voted tickets.
    pub voted: i64,
    /// Total voting wallets configured on the VSP.
    pub total_voting_wallets: i64,
    /// Voting wallets currently online.
    pub voting_wallets_online: i64,
    /// Number of expired tickets.
    pub expired: i64,
    /// Number of missed tickets.
    pub missed: i64,
    /// Current VSP best block height.
    pub block_height: u32,
    /// Estimated proportion of network tickets.
    pub network_proportion: f32,
}

/// `POST /api/v3/feeaddress` request (`types.FeeAddressRequest`).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct FeeAddressRequest {
    /// Client Unix timestamp in seconds.
    pub timestamp: i64,
    /// Reversed-hex ticket hash.
    pub ticket_hash: String,
    /// Lowercase hex full serialization of the ticket transaction.
    pub ticket_hex: String,
    /// Lowercase hex full serialization of the parent split transaction.
    pub parent_hex: String,
}

/// `POST /api/v3/feeaddress` response (`types.FeeAddressResponse`).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct FeeAddressResponse {
    /// Server Unix timestamp in seconds.
    pub timestamp: i64,
    /// Network-encoded address to pay the VSP fee to.
    pub fee_address: String,
    /// Fee amount in atoms.
    pub fee_amount: i64,
    /// Unix timestamp when this fee offer expires.
    pub expiration: i64,
    /// Exact request bytes echoed by the server.
    pub request: Vec<u8>,
}

/// `POST /api/v3/payfee` request (`types.PayFeeRequest`).
#[derive(Clone, Default, PartialEq, Eq)]
pub struct PayFeeRequest {
    /// Client Unix timestamp in seconds.
    pub timestamp: i64,
    /// Reversed-hex ticket hash.
    pub ticket_hash: String,
    /// Lowercase hex full serialization of the signed fee transaction.
    pub fee_tx: String,
    /// WIF-encoded voting private key (zeroized on drop and redacted in `Debug`).
    pub voting_key: String,
    /// Agenda ID -> choice ID map (always serialized as `{}` when empty).
    pub vote_choices: BTreeMap<String, String>,
    /// TSpend hash -> `"yes"`/`"no"`/`"abstain"` map.
    pub tspend_policy: BTreeMap<String, String>,
    /// Hex Pi key -> `"yes"`/`"no"`/`"abstain"` map.
    pub treasury_policy: BTreeMap<String, String>,
}

impl fmt::Debug for PayFeeRequest {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("PayFeeRequest")
            .field("timestamp", &self.timestamp)
            .field("ticket_hash", &self.ticket_hash)
            .field("fee_tx", &self.fee_tx)
            .field("voting_key", &"<REDACTED>")
            .field("vote_choices", &self.vote_choices)
            .field("tspend_policy", &self.tspend_policy)
            .field("treasury_policy", &self.treasury_policy)
            .finish()
    }
}

impl Drop for PayFeeRequest {
    fn drop(&mut self) {
        self.voting_key.zeroize();
    }
}

/// `POST /api/v3/payfee` response (`types.PayFeeResponse`).
#[derive(Clone, Default, PartialEq, Eq)]
pub struct PayFeeResponse {
    /// Server Unix timestamp in seconds.
    pub timestamp: i64,
    /// Exact request bytes echoed by the server (zeroized on drop and redacted in `Debug`).
    pub request: Vec<u8>,
}

impl fmt::Debug for PayFeeResponse {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("PayFeeResponse")
            .field("timestamp", &self.timestamp)
            .field("request", &"<REDACTED>")
            .finish()
    }
}

impl Drop for PayFeeResponse {
    fn drop(&mut self) {
        self.request.zeroize();
    }
}

/// `POST /api/v3/setvotechoices` request (`types.SetVoteChoicesRequest`).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct SetVoteChoicesRequest {
    /// Client Unix timestamp in seconds.
    pub timestamp: i64,
    /// Reversed-hex ticket hash.
    pub ticket_hash: String,
    /// Agenda ID -> choice ID map.
    pub vote_choices: BTreeMap<String, String>,
    /// TSpend hash -> policy map.
    pub tspend_policy: BTreeMap<String, String>,
    /// Hex Pi key -> policy map.
    pub treasury_policy: BTreeMap<String, String>,
}

/// `POST /api/v3/setvotechoices` response (`types.SetVoteChoicesResponse`).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct SetVoteChoicesResponse {
    /// Server Unix timestamp in seconds.
    pub timestamp: i64,
    /// Exact request bytes echoed by the server.
    pub request: Vec<u8>,
}

/// `POST /api/v3/ticketstatus` request (`types.TicketStatusRequest`).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct TicketStatusRequest {
    /// Reversed-hex ticket hash.
    pub ticket_hash: String,
}

/// `POST /api/v3/ticketstatus` response (`types.TicketStatusResponse`).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct TicketStatusResponse {
    /// Server Unix timestamp in seconds.
    pub timestamp: i64,
    /// Whether the ticket is confirmed on chain according to the VSP.
    pub ticket_confirmed: bool,
    /// Fee transaction status (`"received"`, `"broadcast"`, `"confirmed"`, `"error"`, or `""`).
    pub fee_tx_status: String,
    /// Reversed-hex fee transaction hash (empty when none).
    pub fee_tx_hash: String,
    /// Alternate signing address (if configured).
    pub alt_sign_address: String,
    /// Stored agenda vote choices on the VSP.
    pub vote_choices: BTreeMap<String, String>,
    /// Stored tspend policies on the VSP.
    pub tspend_policy: BTreeMap<String, String>,
    /// Stored treasury key policies on the VSP.
    pub treasury_policy: BTreeMap<String, String>,
    /// Exact request bytes echoed by the server.
    pub request: Vec<u8>,
}

/// `POST /api/v3/setaltsignaddr` request (`types.SetAltSignAddrRequest`).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct SetAltSignAddrRequest {
    /// Client Unix timestamp in seconds.
    pub timestamp: i64,
    /// Reversed-hex ticket hash.
    pub ticket_hash: String,
    /// Lowercase hex full serialization of the ticket transaction.
    pub ticket_hex: String,
    /// Lowercase hex full serialization of the parent split transaction.
    pub parent_hex: String,
    /// Alternate signing address.
    pub alt_sign_address: String,
}

/// `POST /api/v3/setaltsignaddr` response (`types.SetAltSignAddrResponse`).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct SetAltSignAddrResponse {
    /// Server Unix timestamp in seconds.
    pub timestamp: i64,
    /// Exact request bytes echoed by the server.
    pub request: Vec<u8>,
}

// ---------------------------------------------------------------------------
// Go-exact JSON request encoding (field order + HTML escaping of <, >, &)
// ---------------------------------------------------------------------------

/// Encodes a JSON string matching Go `encoding/json`'s default HTML-safe mode
/// (escapes `<`, `>`, `&`, U+2028, U+2029, and control bytes identically to Go).
pub(crate) fn push_go_json_string(out: &mut String, s: &str) {
    out.push('"');
    for ch in s.chars() {
        match ch {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '<' => out.push_str("\\u003c"),
            '>' => out.push_str("\\u003e"),
            '&' => out.push_str("\\u0026"),
            '\u{2028}' => out.push_str("\\u2028"),
            '\u{2029}' => out.push_str("\\u2029"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if (c as u32) < 0x20 => {
                use std::fmt::Write as _;
                let _ = write!(out, "\\u{:04x}", c as u32);
            }
            c => out.push(c),
        }
    }
    out.push('"');
}

fn push_go_json_string_map(out: &mut String, map: &BTreeMap<String, String>) {
    out.push('{');
    for (idx, (k, v)) in map.iter().enumerate() {
        if idx > 0 {
            out.push(',');
        }
        push_go_json_string(out, k);
        out.push(':');
        push_go_json_string(out, v);
    }
    out.push('}');
}

impl FeeAddressRequest {
    /// Encodes this request identically to Go `encoding/json.Marshal`.
    #[must_use]
    pub fn to_go_json(&self) -> Vec<u8> {
        let mut out = String::with_capacity(128);
        out.push_str("{\"timestamp\":");
        out.push_str(&self.timestamp.to_string());
        out.push_str(",\"tickethash\":");
        push_go_json_string(&mut out, &self.ticket_hash);
        out.push_str(",\"tickethex\":");
        push_go_json_string(&mut out, &self.ticket_hex);
        out.push_str(",\"parenthex\":");
        push_go_json_string(&mut out, &self.parent_hex);
        out.push('}');
        out.into_bytes()
    }
}

impl PayFeeRequest {
    /// Encodes this request identically to Go `encoding/json.Marshal`.
    #[must_use]
    pub fn to_go_json(&self) -> Vec<u8> {
        let mut out = String::with_capacity(256);
        out.push_str("{\"timestamp\":");
        out.push_str(&self.timestamp.to_string());
        out.push_str(",\"tickethash\":");
        push_go_json_string(&mut out, &self.ticket_hash);
        out.push_str(",\"feetx\":");
        push_go_json_string(&mut out, &self.fee_tx);
        out.push_str(",\"votingkey\":");
        push_go_json_string(&mut out, &self.voting_key);
        out.push_str(",\"votechoices\":");
        push_go_json_string_map(&mut out, &self.vote_choices);
        out.push_str(",\"tspendpolicy\":");
        push_go_json_string_map(&mut out, &self.tspend_policy);
        out.push_str(",\"treasurypolicy\":");
        push_go_json_string_map(&mut out, &self.treasury_policy);
        out.push('}');
        out.into_bytes()
    }
}

impl SetVoteChoicesRequest {
    /// Encodes this request identically to Go `encoding/json.Marshal`.
    #[must_use]
    pub fn to_go_json(&self) -> Vec<u8> {
        let mut out = String::with_capacity(192);
        out.push_str("{\"timestamp\":");
        out.push_str(&self.timestamp.to_string());
        out.push_str(",\"tickethash\":");
        push_go_json_string(&mut out, &self.ticket_hash);
        out.push_str(",\"votechoices\":");
        push_go_json_string_map(&mut out, &self.vote_choices);
        out.push_str(",\"tspendpolicy\":");
        push_go_json_string_map(&mut out, &self.tspend_policy);
        out.push_str(",\"treasurypolicy\":");
        push_go_json_string_map(&mut out, &self.treasury_policy);
        out.push('}');
        out.into_bytes()
    }
}

impl TicketStatusRequest {
    /// Encodes this request identically to Go `encoding/json.Marshal`.
    #[must_use]
    pub fn to_go_json(&self) -> Vec<u8> {
        let mut out = String::with_capacity(96);
        out.push_str("{\"tickethash\":");
        push_go_json_string(&mut out, &self.ticket_hash);
        out.push('}');
        out.into_bytes()
    }
}

impl SetAltSignAddrRequest {
    /// Encodes this request identically to Go `encoding/json.Marshal`.
    #[must_use]
    pub fn to_go_json(&self) -> Vec<u8> {
        let mut out = String::with_capacity(192);
        out.push_str("{\"timestamp\":");
        out.push_str(&self.timestamp.to_string());
        out.push_str(",\"tickethash\":");
        push_go_json_string(&mut out, &self.ticket_hash);
        out.push_str(",\"tickethex\":");
        push_go_json_string(&mut out, &self.ticket_hex);
        out.push_str(",\"parenthex\":");
        push_go_json_string(&mut out, &self.parent_hex);
        out.push_str(",\"altsignaddress\":");
        push_go_json_string(&mut out, &self.alt_sign_address);
        out.push('}');
        out.into_bytes()
    }
}

// ---------------------------------------------------------------------------
// Go-permissive response decoding + strict ErrorResponse decoding
// ---------------------------------------------------------------------------

/// Strictly decodes a non-200 HTTP body into [`ErrorResponse`], matching Go's
/// `json.NewDecoder(r).DisallowUnknownFields().Decode(&apiError)`.
pub fn decode_error_response_strict(body: &[u8]) -> Result<ErrorResponse, String> {
    let val: Value = serde_json::from_slice(body).map_err(|e| e.to_string())?;
    if val.is_null() {
        return Ok(ErrorResponse::default());
    }
    let obj = val
        .as_object()
        .ok_or_else(|| "cannot unmarshal non-object into ErrorResponse".to_string())?;
    let mut code = 0i64;
    let mut message = String::new();
    for (k, v) in obj {
        if k.eq_ignore_ascii_case("code") {
            code = decode_opt_i64(Some(v), "code")?;
        } else if k.eq_ignore_ascii_case("message") {
            message = decode_opt_string(Some(v), "message")?;
        } else {
            return Err(format!("json: unknown field \"{k}\""));
        }
    }
    Ok(ErrorResponse {
        code: ErrorCode(code),
        message,
    })
}

fn parse_object(body: &[u8]) -> Result<Map<String, Value>, String> {
    let val: Value = serde_json::from_slice(body).map_err(|e| e.to_string())?;
    match val {
        Value::Object(m) => Ok(m),
        Value::Null => Err("null response body".to_string()),
        _ => Err("cannot unmarshal non-object response body".to_string()),
    }
}

/// Go `encoding/json` matches JSON keys exact-first, then case-insensitively.
fn lookup_field<'a>(obj: &'a Map<String, Value>, exact: &str) -> Option<&'a Value> {
    if let Some(v) = obj.get(exact) {
        return Some(v);
    }
    obj.iter()
        .find(|(k, _)| k.eq_ignore_ascii_case(exact))
        .map(|(_, v)| v)
}

fn decode_opt_i64(val: Option<&Value>, field: &str) -> Result<i64, String> {
    match val {
        None | Some(Value::Null) => Ok(0),
        Some(Value::Number(n)) => n
            .as_i64()
            .ok_or_else(|| format!("invalid int64 for field {field}")),
        Some(_) => Err(format!("expected int64 for field {field}")),
    }
}

fn decode_opt_u32(val: Option<&Value>, field: &str) -> Result<u32, String> {
    match val {
        None | Some(Value::Null) => Ok(0),
        Some(Value::Number(n)) => n
            .as_u64()
            .and_then(|u| u32::try_from(u).ok())
            .ok_or_else(|| format!("invalid uint32 for field {field}")),
        Some(_) => Err(format!("expected uint32 for field {field}")),
    }
}

fn decode_opt_f64(val: Option<&Value>, field: &str) -> Result<f64, String> {
    match val {
        None | Some(Value::Null) => Ok(0.0),
        Some(Value::Number(n)) => n
            .as_f64()
            .ok_or_else(|| format!("invalid float64 for field {field}")),
        Some(_) => Err(format!("expected float64 for field {field}")),
    }
}

fn decode_opt_bool(val: Option<&Value>, field: &str) -> Result<bool, String> {
    match val {
        None | Some(Value::Null) => Ok(false),
        Some(Value::Bool(b)) => Ok(*b),
        Some(_) => Err(format!("expected bool for field {field}")),
    }
}

fn decode_opt_string(val: Option<&Value>, field: &str) -> Result<String, String> {
    match val {
        None | Some(Value::Null) => Ok(String::new()),
        Some(Value::String(s)) => Ok(s.clone()),
        Some(_) => Err(format!("expected string for field {field}")),
    }
}

fn decode_opt_b64_bytes(val: Option<&Value>, field: &str) -> Result<Vec<u8>, String> {
    match val {
        None | Some(Value::Null) => Ok(Vec::new()),
        Some(Value::String(s)) => {
            base64_std_decode(s).map_err(|e| format!("invalid base64 for field {field}: {e}"))
        }
        Some(_) => Err(format!("expected base64 string for field {field}")),
    }
}

fn decode_opt_i64_vec(val: Option<&Value>, field: &str) -> Result<Vec<i64>, String> {
    match val {
        None | Some(Value::Null) => Ok(Vec::new()),
        Some(Value::Array(arr)) => {
            let mut out = Vec::with_capacity(arr.len());
            for item in arr {
                out.push(decode_opt_i64(Some(item), field)?);
            }
            Ok(out)
        }
        Some(_) => Err(format!("expected array for field {field}")),
    }
}

fn decode_opt_string_map(
    val: Option<&Value>,
    field: &str,
) -> Result<BTreeMap<String, String>, String> {
    match val {
        None | Some(Value::Null) => Ok(BTreeMap::new()),
        Some(Value::Object(map)) => {
            let mut out = BTreeMap::new();
            for (k, v) in map {
                out.insert(k.clone(), decode_opt_string(Some(v), field)?);
            }
            Ok(out)
        }
        Some(_) => Err(format!("expected object for field {field}")),
    }
}

impl VspInfoResponse {
    /// Decodes a 200 `/api/v3/vspinfo` JSON body with Go's permissive rules.
    pub fn from_go_json(body: &[u8]) -> Result<Self, String> {
        let obj = parse_object(body)?;
        Ok(Self {
            api_versions: decode_opt_i64_vec(lookup_field(&obj, "apiversions"), "apiversions")?,
            timestamp: decode_opt_i64(lookup_field(&obj, "timestamp"), "timestamp")?,
            pub_key: decode_opt_b64_bytes(lookup_field(&obj, "pubkey"), "pubkey")?,
            fee_percentage: decode_opt_f64(lookup_field(&obj, "feepercentage"), "feepercentage")?,
            vsp_closed: decode_opt_bool(lookup_field(&obj, "vspclosed"), "vspclosed")?,
            vsp_closed_msg: decode_opt_string(lookup_field(&obj, "vspclosedmsg"), "vspclosedmsg")?,
            network: decode_opt_string(lookup_field(&obj, "network"), "network")?,
            vspd_version: decode_opt_string(lookup_field(&obj, "vspdversion"), "vspdversion")?,
            voting: decode_opt_i64(lookup_field(&obj, "voting"), "voting")?,
            voted: decode_opt_i64(lookup_field(&obj, "voted"), "voted")?,
            total_voting_wallets: decode_opt_i64(
                lookup_field(&obj, "totalvotingwallets"),
                "totalvotingwallets",
            )?,
            voting_wallets_online: decode_opt_i64(
                lookup_field(&obj, "votingwalletsonline"),
                "votingwalletsonline",
            )?,
            expired: decode_opt_i64(lookup_field(&obj, "expired"), "expired")?,
            missed: decode_opt_i64(lookup_field(&obj, "missed"), "missed")?,
            block_height: decode_opt_u32(lookup_field(&obj, "blockheight"), "blockheight")?,
            network_proportion: decode_opt_f64(
                lookup_field(&obj, "estimatednetworkproportion"),
                "estimatednetworkproportion",
            )? as f32,
        })
    }

    /// Encodes a `VspInfoResponse` as JSON (used by mock servers and tests).
    #[must_use]
    pub fn to_go_json(&self) -> Vec<u8> {
        serde_json::json!({
            "apiversions": self.api_versions,
            "timestamp": self.timestamp,
            "pubkey": base64_std_encode(&self.pub_key),
            "feepercentage": self.fee_percentage,
            "vspclosed": self.vsp_closed,
            "vspclosedmsg": self.vsp_closed_msg,
            "network": self.network,
            "vspdversion": self.vspd_version,
            "voting": self.voting,
            "voted": self.voted,
            "totalvotingwallets": self.total_voting_wallets,
            "votingwalletsonline": self.voting_wallets_online,
            "expired": self.expired,
            "missed": self.missed,
            "blockheight": self.block_height,
            "estimatednetworkproportion": self.network_proportion,
        })
        .to_string()
        .into_bytes()
    }
}

impl FeeAddressResponse {
    /// Decodes a 200 `/api/v3/feeaddress` JSON body with Go's permissive rules.
    pub fn from_go_json(body: &[u8]) -> Result<Self, String> {
        let obj = parse_object(body)?;
        Ok(Self {
            timestamp: decode_opt_i64(lookup_field(&obj, "timestamp"), "timestamp")?,
            fee_address: decode_opt_string(lookup_field(&obj, "feeaddress"), "feeaddress")?,
            fee_amount: decode_opt_i64(lookup_field(&obj, "feeamount"), "feeamount")?,
            expiration: decode_opt_i64(lookup_field(&obj, "expiration"), "expiration")?,
            request: decode_opt_b64_bytes(lookup_field(&obj, "request"), "request")?,
        })
    }
}

impl PayFeeResponse {
    /// Decodes a 200 `/api/v3/payfee` JSON body with Go's permissive rules.
    pub fn from_go_json(body: &[u8]) -> Result<Self, String> {
        let obj = parse_object(body)?;
        Ok(Self {
            timestamp: decode_opt_i64(lookup_field(&obj, "timestamp"), "timestamp")?,
            request: decode_opt_b64_bytes(lookup_field(&obj, "request"), "request")?,
        })
    }
}

impl SetVoteChoicesResponse {
    /// Decodes a 200 `/api/v3/setvotechoices` JSON body with Go's permissive rules.
    pub fn from_go_json(body: &[u8]) -> Result<Self, String> {
        let obj = parse_object(body)?;
        Ok(Self {
            timestamp: decode_opt_i64(lookup_field(&obj, "timestamp"), "timestamp")?,
            request: decode_opt_b64_bytes(lookup_field(&obj, "request"), "request")?,
        })
    }
}

impl TicketStatusResponse {
    /// Decodes a 200 `/api/v3/ticketstatus` JSON body with Go's permissive rules.
    pub fn from_go_json(body: &[u8]) -> Result<Self, String> {
        let obj = parse_object(body)?;
        Ok(Self {
            timestamp: decode_opt_i64(lookup_field(&obj, "timestamp"), "timestamp")?,
            ticket_confirmed: decode_opt_bool(
                lookup_field(&obj, "ticketconfirmed"),
                "ticketconfirmed",
            )?,
            fee_tx_status: decode_opt_string(lookup_field(&obj, "feetxstatus"), "feetxstatus")?,
            fee_tx_hash: decode_opt_string(lookup_field(&obj, "feetxhash"), "feetxhash")?,
            alt_sign_address: decode_opt_string(
                lookup_field(&obj, "altsignaddress"),
                "altsignaddress",
            )?,
            vote_choices: decode_opt_string_map(lookup_field(&obj, "votechoices"), "votechoices")?,
            tspend_policy: decode_opt_string_map(
                lookup_field(&obj, "tspendpolicy"),
                "tspendpolicy",
            )?,
            treasury_policy: decode_opt_string_map(
                lookup_field(&obj, "treasurypolicy"),
                "treasurypolicy",
            )?,
            request: decode_opt_b64_bytes(lookup_field(&obj, "request"), "request")?,
        })
    }
}

impl SetAltSignAddrResponse {
    /// Decodes a 200 `/api/v3/setaltsignaddr` JSON body with Go's permissive rules.
    pub fn from_go_json(body: &[u8]) -> Result<Self, String> {
        let obj = parse_object(body)?;
        Ok(Self {
            timestamp: decode_opt_i64(lookup_field(&obj, "timestamp"), "timestamp")?,
            request: decode_opt_b64_bytes(lookup_field(&obj, "request"), "request")?,
        })
    }
}
