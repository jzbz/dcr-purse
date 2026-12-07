// Copyright (c) 2026 The dcr-purse developers
// Copyright (c) 2015-2025 The Decred developers
// Use of this source code is governed by an ISC license that can be found in
// the LICENSE file.

//! Active network parameters and port tables (`internal/netparams/params.go`,
//! spec 21 §6.2).

use dcroxide_chaincfg::{Params, mainnet_params, simnet_params, testnet3_params};

/// Active network selected by `--testnet`, `--simnet`, or default mainnet.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ActiveNet {
    /// Decred mainnet (`mainnet`).
    MainNet,
    /// Decred testnet3 (`testnet3`).
    TestNet3,
    /// Decred simnet (`simnet`).
    SimNet,
}

impl ActiveNet {
    /// Builds a fresh `dcroxide_chaincfg::Params` for this network.
    #[must_use]
    pub fn chain_params(self) -> Params {
        match self {
            Self::MainNet => mainnet_params(),
            Self::TestNet3 => testnet3_params(),
            Self::SimNet => simnet_params(),
        }
    }

    /// Network name used for `logs/<name>/`, `<appdata>/<name>/`, and SPV
    /// `peers.json` (spec 21 §6.2).
    #[must_use]
    pub const fn name(self) -> &'static str {
        match self {
            Self::MainNet => "mainnet",
            Self::TestNet3 => "testnet3",
            Self::SimNet => "simnet",
        }
    }

    /// Default dcrd JSON-RPC client port (`JSONRPCClientPort`).
    #[must_use]
    pub const fn json_rpc_client_port(self) -> &'static str {
        match self {
            Self::MainNet => "9109",
            Self::TestNet3 => "19109",
            Self::SimNet => "19556",
        }
    }

    /// Default wallet JSON-RPC server port (`JSONRPCServerPort`).
    #[must_use]
    pub const fn json_rpc_server_port(self) -> &'static str {
        match self {
            Self::MainNet => "9110",
            Self::TestNet3 => "19110",
            Self::SimNet => "19557",
        }
    }

    /// Default wallet gRPC server port (`GRPCServerPort`).
    #[must_use]
    pub const fn grpc_server_port(self) -> &'static str {
        match self {
            Self::MainNet => "9111",
            Self::TestNet3 => "19111",
            Self::SimNet => "19558",
        }
    }

    /// Default P2P port used to normalize `--spvconnect` (`Params.DefaultPort`).
    #[must_use]
    pub const fn default_p2p_port(self) -> &'static str {
        match self {
            Self::MainNet => "9108",
            Self::TestNet3 => "19108",
            Self::SimNet => "18555",
        }
    }
}
