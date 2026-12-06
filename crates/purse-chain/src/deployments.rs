// Copyright (c) 2018 The Decred developers
// Copyright (c) 2026 The dcr-purse developers
// Use of this source code is governed by an ISC license that can be found in
// the LICENSE file.

//! Consensus deployment activation checks ported from dcrwallet's
//! `deployments/deployments.go` at parity pin `54b85b33`.

use std::collections::BTreeMap;

use dcroxide_chaincfg::{Params, VOTE_ID_CHANGE_SUBSIDY_SPLIT, VOTE_ID_CHANGE_SUBSIDY_SPLIT_R2};
use dcroxide_wire::CurrencyNet;
use purse_errors::{AnyError, Kind, e};

/// Retired testnet2 network magic retained by dcrwallet's
/// `deployments.HardcodedDeployment.Active` (spec 09 §12 item 11).
pub const TESTNET2_NET: CurrencyNet = CurrencyNet(0x48e7_a065);

/// Hardcoded activation heights for a consensus deployment across Decred
/// networks (dcrwallet `deployments.HardcodedDeployment`).
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub struct HardcodedDeployment {
    /// Activation height on mainnet (negative if inactive/unknown).
    pub mainnet_activation_height: i32,
    /// Activation height on retired testnet2 (negative if inactive/unknown).
    pub testnet2_activation_height: i32,
    /// Activation height on testnet3 (negative if inactive/unknown).
    pub testnet3_activation_height: i32,
    /// Activation height on simnet (negative if inactive/unknown).
    pub simnet_activation_height: i32,
}

/// DCP0001 — stake difficulty algorithm hard fork.
pub const DCP0001: HardcodedDeployment = HardcodedDeployment {
    mainnet_activation_height: 149_248,
    testnet2_activation_height: 46_128,
    testnet3_activation_height: 0,
    simnet_activation_height: 0,
};

/// DCP0002 — `OP_SHA256` hard fork.
pub const DCP0002: HardcodedDeployment = HardcodedDeployment {
    mainnet_activation_height: 189_568,
    testnet2_activation_height: 151_968,
    testnet3_activation_height: 0,
    simnet_activation_height: 0,
};

/// DCP0003 — relative lock-time (`CSV`) soft fork.
pub const DCP0003: HardcodedDeployment = HardcodedDeployment {
    mainnet_activation_height: 189_568,
    testnet2_activation_height: 151_968,
    testnet3_activation_height: 0,
    simnet_activation_height: 0,
};

impl HardcodedDeployment {
    /// Return whether this deployment is active at `height` on `net`.
    /// Always returns `false` for unrecognized networks (including regnet).
    pub const fn active(&self, height: i32, net: CurrencyNet) -> bool {
        let activation_height = match net.0 {
            x if x == CurrencyNet::MAIN_NET.0 => self.mainnet_activation_height,
            x if x == TESTNET2_NET.0 => self.testnet2_activation_height,
            x if x == CurrencyNet::TEST_NET3.0 => self.testnet3_activation_height,
            x if x == CurrencyNet::SIM_NET.0 => self.simnet_activation_height,
            _ => -1,
        };
        activation_height >= 0 && height >= activation_height
    }
}

/// Consensus agenda deployment status (dcrd `dcrdtypes.AgendaInfo.Status`).
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum AgendaStatus {
    /// Agenda is defined.
    Defined,
    /// Agenda voting has started.
    Started,
    /// Agenda is locked in (activates at the next interval).
    LockedIn,
    /// Agenda failed to activate.
    Failed,
    /// Agenda is active.
    Active,
}

/// Deployment status entry returned by a [`DeploymentsQuerier`] (dcrd
/// `dcrdtypes.AgendaInfo`).
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub struct AgendaInfo {
    /// Current status of the agenda.
    pub status: AgendaStatus,
    /// Height at which the agenda entered `status`.
    pub since: i64,
}

/// Backend capable of querying agenda deployment information (dcrwallet
/// `deployments.Querier`).
pub trait DeploymentsQuerier {
    /// Return the map of agenda vote ID to its current [`AgendaInfo`].
    fn deployments(&self) -> Result<BTreeMap<String, AgendaInfo>, AnyError>;
}

/// Return whether the next block after `height` requires the DCP0010 subsidy
/// split (dcrwallet `deployments.DCP0010Active`).
///
/// Always `true` on simnet, `false` on regnet/unknown networks, and queries
/// `querier` on mainnet and testnet3.
pub fn dcp0010_active(
    height: i32,
    params: &Params,
    querier: Option<&dyn DeploymentsQuerier>,
) -> Result<bool, AnyError> {
    let net = params.net;
    let rcai = params.rule_change_activation_interval as i32;

    if net == CurrencyNet::SIM_NET {
        return Ok(true);
    }
    if net != CurrencyNet::MAIN_NET && net != CurrencyNet::TEST_NET3 {
        return Ok(false);
    }
    let Some(querier) = querier else {
        return Err(e!(Kind::Bug, "DCP0010 activation check requires RPC syncer").into());
    };
    let deps = querier.deployments()?;
    let Some(info) = deps.get(VOTE_ID_CHANGE_SUBSIDY_SPLIT) else {
        return Ok(false);
    };
    Ok(is_locked_in_at_boundary_or_active(*info, height, rcai))
}

/// Return whether the next block after `height` requires the DCP0012 subsidy
/// split (dcrwallet `deployments.DCP0012Active`).
///
/// Queries `querier` on mainnet, testnet3, and simnet; returns `false` on
/// regnet/unknown networks.
pub fn dcp0012_active(
    height: i32,
    params: &Params,
    querier: Option<&dyn DeploymentsQuerier>,
) -> Result<bool, AnyError> {
    let net = params.net;
    let rcai = params.rule_change_activation_interval as i32;

    if net != CurrencyNet::MAIN_NET && net != CurrencyNet::TEST_NET3 && net != CurrencyNet::SIM_NET
    {
        return Ok(false);
    }
    let Some(querier) = querier else {
        return Err(e!(Kind::Bug, "DCP0012 activation check requires RPC syncer").into());
    };
    let deps = querier.deployments()?;
    let Some(info) = deps.get(VOTE_ID_CHANGE_SUBSIDY_SPLIT_R2) else {
        return Ok(false);
    };
    Ok(is_locked_in_at_boundary_or_active(*info, height, rcai))
}

/// Go's `d.Status == lockedinStatus && height == int32(d.Since)+rcai-1 || d.Status == activeStatus`.
fn is_locked_in_at_boundary_or_active(info: AgendaInfo, height: i32, rcai: i32) -> bool {
    match info.status {
        AgendaStatus::Active => true,
        AgendaStatus::LockedIn => {
            let boundary = (info.since as i32).wrapping_add(rcai).wrapping_sub(1);
            height == boundary
        }
        AgendaStatus::Defined | AgendaStatus::Started | AgendaStatus::Failed => false,
    }
}
