// Copyright (c) 2014-2015 The btcsuite developers
// Copyright (c) 2015-2025 The Decred developers
// Copyright (c) 2026 The dcr-purse developers
// Use of this source code is governed by an ISC license that can be found in
// the LICENSE file.

//! Wallet creation wizards and directory setup (`walletsetup.go`).

use std::fs;
use std::io::{self, BufRead, Write};
use std::path::{Path, PathBuf};

use dcroxide_chaincfg::{Params, simnet_params};
use dcroxide_wire::CurrencyNet;
use purse_config::{Config as DaemonConfig, INSECURE_PUB_PASSPHRASE, SIMULATION_PASSPHRASE};
use purse_ctx::Ctx;
use purse_errors::{AnyError, Kind, Op, e};
use purse_prompt::{
    BirthdayChoice, PromptError, PromptIo, birthday, hd_public_key, imported_accounts,
    private_pass, public_pass, seed,
};
use purse_seed::walletseed::{
    OsRandom, RECOMMENDED_SEED_LEN, RandomSource, encode_mnemonic, generate_random_seed_with,
};
use purse_snacl::Limits;
use purse_store::{BirthState, STORE_FILE_NAME, Store};
use purse_udb::addrmgr::{ChainParams, EXTERNAL_BRANCH, hd_keys_from_seed};
use purse_wallet::{ProcessRandom, create, create_watch_only, hd_to_address};

use crate::loader::{Loader, create_dir_0700};

/// Seconds in one day (`86_400`), used for new wallet birthday buffer.
const SECONDS_PER_DAY: i64 = 86_400;

/// Legacy testnet2 network magic (`0x48e7a065`).
const TESTNET2_NET: CurrencyNet = CurrencyNet(0x48e7_a065);

/// Returns `<data_dir>/<net>` for the given chain parameters (Go's
/// `walletsetup.go:networkDir`).
#[must_use]
pub fn network_dir(data_dir: &Path, params: &Params) -> PathBuf {
    let netname = if params.net == TESTNET2_NET {
        "testnet2"
    } else if params.net == CurrencyNet::TEST_NET3 {
        "testnet3"
    } else {
        params.name
    };
    data_dir.join(netname)
}

/// Ensures `path` exists and is a directory, creating it with mode `0700` on
/// Unix if missing (Go's `walletsetup.go:checkCreateDir`).
///
/// # Errors
///
/// Matches Go's exact error strings (`cannot create directory: ...`,
/// `error checking directory: ...`, `path '...' is not a directory`).
pub fn check_create_dir(path: &Path) -> Result<(), AnyError> {
    match fs::metadata(path) {
        Ok(meta) => {
            if !meta.is_dir() {
                return Err(AnyError::new(format!(
                    "path '{}' is not a directory",
                    path.display()
                )));
            }
            Ok(())
        }
        Err(err) if err.kind() == io::ErrorKind::NotFound => create_dir_0700(path)
            .map_err(|e_io| AnyError::new(format!("cannot create directory: {e_io}"))),
        Err(err) => Err(AnyError::new(format!("error checking directory: {err}"))),
    }
}

/// Writes the simnet mining addresses derived from `seed` to `writer` (Go's
/// `walletsetup.go:displaySimnetMiningAddrs`).
///
/// When `imported` is `false`, only the SLIP0044 coin type address is shown
/// because newly generated wallets automatically upgrade to SLIP0044.
///
/// # Errors
///
/// Returns key derivation or I/O errors.
pub fn display_simnet_mining_addrs<W: Write>(
    writer: &mut W,
    seed: &[u8],
    imported: bool,
) -> Result<(), AnyError> {
    let params = simnet_params();
    let chain = ChainParams::from(&params);
    let mut keys = hd_keys_from_seed(seed, &chain)?;
    keys.coin_type_legacy.zero();
    keys.coin_type_slip0044.zero();

    let entries: &[(&str, &purse_hdkeychain::ExtendedKey)] = if imported {
        &[
            ("SLIP0044", &keys.account0_slip0044),
            ("legacy", &keys.account0_legacy),
        ]
    } else {
        &[("SLIP0044", &keys.account0_slip0044)]
    };

    writeln!(writer).map_err(io_err)?;
    writeln!(
        writer,
        "NOTE: only start the wallet after at least 2 blocks (i.e. blocks at heights 1"
    )
    .map_err(io_err)?;
    writeln!(
        writer,
        "and 2) have been mined in the backing dcrd node, otherwise account and address"
    )
    .map_err(io_err)?;
    writeln!(writer, "discovery may not work correctly.").map_err(io_err)?;
    writeln!(writer).map_err(io_err)?;

    for &(ct, acct_key_priv) in entries {
        let xpub = acct_key_priv.neuter();
        let branch = xpub.child(EXTERNAL_BRANCH).map_err(AnyError::foreign)?;
        let child = branch.child(0).map_err(AnyError::foreign)?;
        let addr = hd_to_address(&child, &params);
        writeln!(writer, "Mining address for the {ct} coin type: {addr}").map_err(io_err)?;
    }

    writeln!(writer).map_err(io_err)?;
    writer.flush().map_err(io_err)?;

    keys.account0_legacy.zero();
    keys.account0_slip0044.zero();
    Ok(())
}

/// Interactive `--create` wallet creation wizard (Go's
/// `walletsetup.go:createWallet`).
///
/// # Errors
///
/// Returns prompt, cancellation, wallet creation, or unload errors.
pub fn create_wallet<R: BufRead, W: Write>(
    ctx: &Ctx,
    cfg: &DaemonConfig,
    io: &mut PromptIo<R, W>,
) -> Result<(), AnyError> {
    create_wallet_with(ctx, cfg, io, Limits::default())
}

/// [`create_wallet`] with configurable scrypt [`Limits`] (for tests).
///
/// # Errors
///
/// Same as [`create_wallet`].
pub fn create_wallet_with<R: BufRead, W: Write>(
    ctx: &Ctx,
    cfg: &DaemonConfig,
    io: &mut PromptIo<R, W>,
    limits: Limits,
) -> Result<(), AnyError> {
    let params = cfg.active_net().chain_params();
    let db_dir = network_dir(Path::new(&cfg.app_data_dir.value), &params);
    let loader = Loader::from_daemon_config(cfg, db_dir).with_limits(limits);

    let priv_pass = private_pass(io, cfg.pass.as_bytes()).map_err(prompt_err)?;
    check_ctx(ctx)?;

    let pub_pass = public_pass(
        io,
        &priv_pass,
        INSECURE_PUB_PASSPHRASE.as_bytes(),
        cfg.wallet_pass.as_bytes(),
    )
    .map_err(prompt_err)?;
    check_ctx(ctx)?;

    let (seed_bytes, imported) = seed(io).map_err(prompt_err)?;
    check_ctx(ctx)?;

    // Optional prompts after seed: clean EOF assumes default answers so
    // scripted input (e.g. tmux simnet scripts) continues working.
    let mut birth_state = if imported {
        match birthday(io) {
            Ok(BirthdayChoice::Time(ts)) => Some(BirthState {
                time: ts,
                set_from_time: true,
                ..BirthState::default()
            }),
            Ok(BirthdayChoice::Height(height)) => Some(BirthState {
                height,
                set_from_height: true,
                ..BirthState::default()
            }),
            Ok(BirthdayChoice::None) | Err(PromptError::Eof) => None,
            Err(err) => return Err(prompt_err(err)),
        }
    } else {
        Some(BirthState {
            time: io.now_unix().saturating_sub(SECONDS_PER_DAY),
            set_from_time: true,
            ..BirthState::default()
        })
    };
    if birth_state.is_none() {
        birth_state = Some(BirthState {
            set_from_height: true,
            ..BirthState::default()
        });
    }
    let birth_state = birth_state.unwrap_or_default();
    check_ctx(ctx)?;

    let imported_accts = match imported_accounts(io, &params) {
        Ok(accts) => accts,
        Err(PromptError::Eof) => Vec::new(),
        Err(err) => return Err(prompt_err(err)),
    };
    check_ctx(ctx)?;

    io.println("Creating the wallet...").map_err(prompt_err)?;
    let wallet = loader.create_new_wallet(&pub_pass, &priv_pass, Some(seed_bytes.as_bytes()))?;

    if !imported {
        wallet.upgrade_to_slip0044_coin_type()?;
    }

    for (name, xpub) in &imported_accts {
        wallet.import_xpub_account(ctx, name.as_bytes(), xpub)?;
    }

    if cfg.sim_net {
        display_simnet_mining_addrs(io.writer_mut(), seed_bytes.as_bytes(), imported)?;
    }

    wallet.set_birth_state(&birth_state)?;

    // Drop our Arc<Wallet> before unloading so Store::close runs synchronously.
    drop(wallet);
    loader.unload_wallet()?;

    io.println("The wallet has been created successfully.")
        .map_err(prompt_err)?;
    Ok(())
}

/// Non-interactive `--createtemp` simnet wallet creation wizard (Go's
/// `walletsetup.go:createSimulationWallet`).
///
/// Generates a random 32-byte seed, writes its 33-word PGP mnemonic to
/// `<net_dir>/seed` (mode `0644` on Unix), and initializes `<net_dir>/wallet.redb`
/// with private passphrase `"password"` and public passphrase `"public"`.
///
/// # Errors
///
/// Returns seed generation, file write, store creation, or wallet creation
/// errors.
pub fn create_simulation_wallet<W: Write>(
    cfg: &DaemonConfig,
    writer: &mut W,
) -> Result<(), AnyError> {
    let mut rng = OsRandom;
    create_simulation_wallet_with(cfg, writer, &mut rng, Limits::default())
}

/// [`create_simulation_wallet`] with injectable seed RNG and scrypt [`Limits`].
///
/// # Errors
///
/// Same as [`create_simulation_wallet`].
pub fn create_simulation_wallet_with<W: Write, R: RandomSource + ?Sized>(
    cfg: &DaemonConfig,
    writer: &mut W,
    seed_rng: &mut R,
    limits: Limits,
) -> Result<(), AnyError> {
    let priv_pass = SIMULATION_PASSPHRASE.as_bytes();
    let pub_pass = INSECURE_PUB_PASSPHRASE.as_bytes();
    let params = cfg.active_net().chain_params();

    let seed_bytes = generate_random_seed_with(RECOMMENDED_SEED_LEN, seed_rng)
        .map_err(|err| AnyError::new(err.to_string()))?;
    let net_dir = network_dir(Path::new(&cfg.app_data_dir.value), &params);

    let seed_str = encode_mnemonic(seed_bytes.as_bytes());
    let seed_path = net_dir.join("seed");
    write_seed_file_0644(&seed_path, seed_str.as_str().as_bytes())?;

    let db_path = net_dir.join(STORE_FILE_NAME);
    writeln!(writer, "Creating the wallet...").map_err(io_err)?;
    writer.flush().map_err(io_err)?;

    let store = Store::create(&db_path).map_err(|err| AnyError::from(err.to_purse_error()))?;
    let mut wallet_rng = ProcessRandom;
    if let Err(err) = create(
        &store,
        &params,
        pub_pass,
        priv_pass,
        Some(seed_bytes.as_bytes()),
        &mut wallet_rng,
        &limits,
    ) {
        drop(store);
        return Err(err);
    }
    store
        .close()
        .map_err(|err| AnyError::from(err.to_purse_error()))?;

    writeln!(writer, "The wallet has been created successfully.").map_err(io_err)?;
    writer.flush().map_err(io_err)?;
    Ok(())
}

/// Interactive `--createwatchingonly` wizard (Go's
/// `walletsetup.go:createWatchingOnlyWallet`).
///
/// # Errors
///
/// Returns prompt, store creation, or watch-only wallet creation errors. On
/// `create_watch_only` failure, removes the newly created store file.
pub fn create_watching_only_wallet<R: BufRead, W: Write>(
    cfg: &DaemonConfig,
    io: &mut PromptIo<R, W>,
) -> Result<(), AnyError> {
    create_watching_only_wallet_with(cfg, io, Limits::default())
}

/// [`create_watching_only_wallet`] with configurable scrypt [`Limits`].
///
/// # Errors
///
/// Same as [`create_watching_only_wallet`].
pub fn create_watching_only_wallet_with<R: BufRead, W: Write>(
    cfg: &DaemonConfig,
    io: &mut PromptIo<R, W>,
    limits: Limits,
) -> Result<(), AnyError> {
    let pub_key_string = hd_public_key(io).map_err(prompt_err)?;
    let pub_pass = public_pass(
        io,
        &[],
        INSECURE_PUB_PASSPHRASE.as_bytes(),
        cfg.wallet_pass.as_bytes(),
    )
    .map_err(prompt_err)?;

    let params = cfg.active_net().chain_params();
    let net_dir = network_dir(Path::new(&cfg.app_data_dir.value), &params);
    let db_path = net_dir.join(STORE_FILE_NAME);

    io.println("Creating the wallet...").map_err(prompt_err)?;
    let store = Store::create(&db_path).map_err(|err| AnyError::from(err.to_purse_error()))?;
    let mut wallet_rng = ProcessRandom;
    if let Err(err) = create_watch_only(
        &store,
        &params,
        pub_key_string.as_bytes(),
        &pub_pass,
        &mut wallet_rng,
        &limits,
    ) {
        drop(store);
        if let Err(rm_err) = fs::remove_file(&db_path) {
            let _ = io.println(&rm_err.to_string());
        }
        return Err(err);
    }

    store
        .close()
        .map_err(|err| AnyError::from(err.to_purse_error()))?;
    io.println("The watching only wallet has been created successfully.")
        .map_err(prompt_err)?;
    Ok(())
}

fn check_ctx(ctx: &Ctx) -> Result<(), AnyError> {
    if ctx.is_done() {
        return Err(AnyError::new("context canceled"));
    }
    Ok(())
}

fn prompt_err(err: PromptError) -> AnyError {
    match err {
        PromptError::Io(io_e) => e!(Op::new("prompt"), Kind::Io, io_e.to_string()).into(),
        other => AnyError::new(other.to_string()),
    }
}

fn io_err(err: io::Error) -> AnyError {
    e!(Op::new("walletsetup"), Kind::Io, err.to_string()).into()
}

fn write_seed_file_0644(path: &Path, data: &[u8]) -> Result<(), AnyError> {
    let mut opts = fs::OpenOptions::new();
    opts.write(true).create(true).truncate(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt as _;
        opts.mode(0o644);
    }
    let mut file = opts.open(path).map_err(io_err)?;
    file.write_all(data).map_err(io_err)?;
    file.flush().map_err(io_err)?;
    Ok(())
}
