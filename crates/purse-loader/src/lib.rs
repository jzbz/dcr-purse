// Copyright (c) 2015-2018 The btcsuite developers
// Copyright (c) 2015-2025 The Decred developers
// Copyright (c) 2026 The dcr-purse developers
// Use of this source code is governed by an ISC license that can be found in
// the LICENSE file.

//! Wallet lifecycle loader (`internal/loader/loader.go`) and creation wizards
//! (`walletsetup.go`) over `purse-store` (`wallet.redb`) and `purse-wallet`.
//!
//! # Deliberate divergences from Go dcrwallet
//!
//! - **Store file name (ADR-0003 / ADR-0005 / ADR-0018):** Uses
//!   `wallet.redb` ([`purse_store::STORE_FILE_NAME`]) rather than `wallet.db`
//!   so an accidentally started Go `dcrwallet` against the same directory finds
//!   no database to open.
//! - **Quirk 36 fixed (Phase 8 OQ6 (a)):** [`Loader::create_new_wallet`] passes
//!   `mix_split_limit` through to [`purse_wallet::Wallet::open`] consistently
//!   with [`Loader::open_existing_wallet`] and
//!   [`Loader::create_watching_only_wallet`].
//! - **Prompt EOF safety (Phase 8 OQ5 (a)):** Inherited from `purse-prompt`;
//!   required prompts fail cleanly on EOF while optional `birthday` and
//!   `imported_accounts` prompts still treat clean EOF as default answers.

mod loader;
mod setup;

pub use loader::{DialFn, Loader, wallet_config_from_daemon_config};
pub use setup::{
    check_create_dir, create_simulation_wallet, create_simulation_wallet_with, create_wallet,
    create_wallet_with, create_watching_only_wallet, create_watching_only_wallet_with,
    display_simnet_mining_addrs, network_dir,
};
