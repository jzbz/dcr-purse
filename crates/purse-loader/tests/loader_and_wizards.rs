// Copyright (c) 2026 The dcr-purse developers
// Use of this source code is governed by an ISC license that can be found in
// the LICENSE file.

//! Integration tests for `purse-loader`: `Loader` state machine, quirk 36 fix
//! (`mix_split_limit`), `network_dir`/`check_create_dir`, and scripted
//! `--create`, `--createwatchingonly`, and `--createtemp` transcripts.

use std::fs;
use std::io::Cursor;
use std::sync::{Arc, Mutex};

use dcroxide_chaincfg::{mainnet_params, simnet_params, testnet3_params};
use dcroxide_wire::CurrencyNet;
use purse_config::{Brand, Config as DaemonConfig, INSECURE_PUB_PASSPHRASE, SIMULATION_PASSPHRASE};
use purse_ctx::Ctx;
use purse_errors::Kind;
use purse_hdkeychain::ExtendedKey;
use purse_loader::{
    Loader, check_create_dir, create_simulation_wallet_with, create_wallet_with,
    create_watching_only_wallet_with, display_simnet_mining_addrs, network_dir,
};
use purse_prompt::PromptIo;
use purse_seed::walletseed::{RandomSourceError, decode_user_input, encode_mnemonic};
use purse_snacl::Limits;
use purse_store::{STORE_FILE_NAME, Store};
use purse_wallet::{Config as WalletConfig, Wallet};
use tempfile::TempDir;

fn simnet_daemon_cfg(appdata: &std::path::Path) -> DaemonConfig {
    let mut cfg =
        DaemonConfig::defaults(&appdata.to_string_lossy(), Brand::DcrPurse, cfg!(windows));
    cfg.sim_net = true;
    cfg.mix_split_limit = 17;
    cfg
}

fn fixed_rng(seed: [u8; 32]) -> impl FnMut(&mut [u8]) -> Result<(), RandomSourceError> + Send {
    move |buf: &mut [u8]| {
        if buf.len() != seed.len() {
            return Err(RandomSourceError::new("unexpected seed len"));
        }
        buf.copy_from_slice(&seed);
        Ok(())
    }
}

#[test]
fn network_dir_and_check_create_dir_match_go() {
    let tmp = TempDir::new().unwrap();
    assert_eq!(
        network_dir(tmp.path(), &mainnet_params()),
        tmp.path().join("mainnet")
    );
    assert_eq!(
        network_dir(tmp.path(), &testnet3_params()),
        tmp.path().join("testnet3")
    );
    assert_eq!(
        network_dir(tmp.path(), &simnet_params()),
        tmp.path().join("simnet")
    );
    let mut tn2 = testnet3_params();
    tn2.net = CurrencyNet(0x48e7_a065);
    assert_eq!(network_dir(tmp.path(), &tn2), tmp.path().join("testnet2"));

    let sub = tmp.path().join("nested").join("dir");
    check_create_dir(&sub).unwrap();
    assert!(sub.is_dir());

    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        let mode = fs::metadata(&sub).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o700);
    }

    let file = tmp.path().join("not_a_dir");
    fs::write(&file, b"x").unwrap();
    let err = check_create_dir(&file).unwrap_err();
    assert!(err.to_string().contains("is not a directory"), "{err}");
}

#[test]
fn loader_lifecycle_callbacks_and_quirk_36_fix() {
    let tmp = TempDir::new().unwrap();
    let db_dir = tmp.path().join("simnet");
    let wcfg = WalletConfig {
        gap_limit: 25,
        account_gap_limit: 12,
        mix_split_limit: 19,
        voting_enabled: true,
        manual_tickets: true,
        ..WalletConfig::default()
    };
    let loader = Loader::new(simnet_params(), db_dir.clone(), wcfg);

    assert!(!loader.wallet_exists().unwrap());
    assert!(loader.loaded_wallet().is_none());

    // Unload before load fails with Kind::Invalid.
    let err = loader.unload_wallet().unwrap_err();
    assert!(err.is_kind(Kind::Invalid), "{err}");
    assert!(err.to_string().contains("wallet is unopened"), "{err}");

    let order = Arc::new(Mutex::new(Vec::<u32>::new()));
    let o1 = Arc::clone(&order);
    loader.run_after_load(move |_w| o1.lock().unwrap().push(1));
    let o2 = Arc::clone(&order);
    loader.run_after_load(move |_w| o2.lock().unwrap().push(2));

    let seed = [0x42u8; 32];
    let w = loader
        .create_new_wallet(b"public", b"secret", Some(&seed))
        .unwrap();
    assert!(loader.wallet_exists().unwrap());
    assert!(loader.loaded_wallet().is_some());
    assert_eq!(*order.lock().unwrap(), vec![1, 2]);

    // OQ6 (a) quirk 36 fix: CreateNewWallet forwards MixSplitLimit!
    assert_eq!(w.mix_split_limit(), 19);
    assert_eq!(w.gap_limit(), 25);
    assert!(w.voting_enabled());
    assert!(w.manual_tickets());

    // Post-load callback executes immediately.
    let o3 = Arc::clone(&order);
    loader.run_after_load(move |w2| {
        assert_eq!(w2.mix_split_limit(), 19);
        o3.lock().unwrap().push(3);
    });
    assert_eq!(*order.lock().unwrap(), vec![1, 2, 3]);

    // Opening while already loaded fails with Kind::Exist.
    let err = loader.open_existing_wallet(b"public").unwrap_err();
    assert!(err.is_kind(Kind::Exist), "{err}");

    // Unload and reopen.
    drop(w);
    loader.unload_wallet().unwrap();
    assert!(loader.loaded_wallet().is_none());

    // Wrong public passphrase fails and closes DB cleanly.
    let err = loader.open_existing_wallet(b"wrong").unwrap_err();
    assert!(err.is_kind(Kind::Passphrase), "{err}");

    // Right public passphrase reopens cleanly.
    let w2 = loader.open_existing_wallet(b"public").unwrap();
    assert_eq!(w2.mix_split_limit(), 19);
    w2.unlock(b"secret", None).unwrap();
    assert!(w2.unlocked());
    drop(w2);
    loader.unload_wallet().unwrap();
}

#[test]
fn loader_watching_only_cleans_up_on_invalid_xpub() {
    let tmp = TempDir::new().unwrap();
    let db_dir = tmp.path().join("simnet");
    let loader = Loader::new(simnet_params(), db_dir.clone(), WalletConfig::default());

    let err = loader
        .create_watching_only_wallet("not-a-valid-xpub", b"public")
        .unwrap_err();
    assert!(!err.to_string().is_empty());
    // Must not leave a broken wallet.redb file behind.
    assert!(!db_dir.join(STORE_FILE_NAME).exists());

    let master = ExtendedKey::new_master(&[0x55u8; 32], &simnet_params()).unwrap();
    let xpub = master.neuter().string();
    let w = loader
        .create_watching_only_wallet(&xpub, b"public")
        .unwrap();
    assert!(w.watching_only());
    drop(w);
    loader.unload_wallet().unwrap();
}

#[test]
fn wizard_create_new_seed_simnet_transcript_and_state() {
    let tmp = TempDir::new().unwrap();
    let cfg = simnet_daemon_cfg(tmp.path());
    let net_dir = network_dir(tmp.path(), &simnet_params());
    check_create_dir(&net_dir).unwrap();

    let fixed_seed = [0x11u8; 32];
    let now_ts = 1_780_000_000_i64;
    let transcript_in = "myprivpass\nmyprivpass\nno\nno\nOK\nno\n";
    let mut io = PromptIo::buffered(Cursor::new(transcript_in.as_bytes().to_vec()), Vec::new())
        .with_clock(move || now_ts)
        .with_rng(fixed_rng(fixed_seed));

    create_wallet_with(&Ctx::background(), &cfg, &mut io, Limits::default()).unwrap();
    let out = String::from_utf8(io.into_inner().1).unwrap();

    assert!(out.contains("Enter the private passphrase for your new wallet: "));
    assert!(out.contains("Confirm passphrase: "));
    assert!(out.contains(
        "Do you want to add an additional layer of encryption for public data? (n/no/y/yes) [no]: "
    ));
    assert!(
        out.contains("Do you have an existing wallet seed you want to use? (n/no/y/yes) [no]: ")
    );
    assert!(out.contains("Your wallet generation seed is:\n"));
    assert!(out.contains(&format!("\n\nHex: {}\n", "11".repeat(32))));
    assert!(out.contains("Creating the wallet...\n"));
    assert!(out.contains("Mining address for the SLIP0044 coin type: "));
    // New random seed automatically upgrades to SLIP0044, so legacy is NOT shown.
    assert!(!out.contains("Mining address for the legacy coin type: "));
    assert!(out.ends_with("The wallet has been created successfully.\n"));

    // Open created wallet and verify SLIP0044 upgrade, birth state, and unlock.
    let loader = Loader::from_daemon_config(&cfg, net_dir);
    let w = loader
        .open_existing_wallet(INSECURE_PUB_PASSPHRASE.as_bytes())
        .unwrap();
    w.unlock(b"myprivpass", None).unwrap();
    let bs = w.birth_state().unwrap().expect("birth state set");
    assert!(bs.set_from_time);
    assert_eq!(bs.time, now_ts - 86_400);
    drop(w);
    loader.unload_wallet().unwrap();
}

#[test]
fn wizard_create_existing_hex_seed_with_birthday_and_imported_xpub() {
    let tmp = TempDir::new().unwrap();
    let cfg = simnet_daemon_cfg(tmp.path());
    let net_dir = network_dir(tmp.path(), &simnet_params());
    check_create_dir(&net_dir).unwrap();

    let params = simnet_params();
    let imported_master = ExtendedKey::new_master(&[0x77u8; 32], &params).unwrap();
    let imported_xpub = imported_master.neuter().string();

    let seed_hex = "22".repeat(32);
    let transcript_in = format!(
        "privpw\nprivpw\nno\nyes\n{seed_hex}\n4242\nwatchacct\n{}\nno\n",
        imported_xpub.as_str()
    );
    let mut io = PromptIo::buffered(Cursor::new(transcript_in.into_bytes()), Vec::new());

    create_wallet_with(&Ctx::background(), &cfg, &mut io, Limits::default()).unwrap();
    let out = String::from_utf8(io.into_inner().1).unwrap();

    assert!(out.contains("Using birthday block 4242.\n"));
    assert!(out.contains("Importing account \"watchacct\" from extended public key\n"));
    // Imported seed shows BOTH SLIP0044 and legacy simnet mining addresses.
    assert!(out.contains("Mining address for the SLIP0044 coin type: "));
    assert!(out.contains("Mining address for the legacy coin type: "));
    assert!(out.ends_with("The wallet has been created successfully.\n"));

    let loader = Loader::from_daemon_config(&cfg, net_dir);
    let w = loader
        .open_existing_wallet(INSECURE_PUB_PASSPHRASE.as_bytes())
        .unwrap();
    let bs = w.birth_state().unwrap().expect("birth state set");
    assert!(bs.set_from_height);
    assert_eq!(bs.height, 4242);
    let acct_num = w.account_number(b"watchacct").unwrap();
    assert!(acct_num > 0);
    drop(w);
    loader.unload_wallet().unwrap();
}

#[test]
fn wizard_create_existing_mnemonic_custom_pubpass_and_optional_eof() {
    let tmp = TempDir::new().unwrap();
    let cfg = simnet_daemon_cfg(tmp.path());
    let net_dir = network_dir(tmp.path(), &simnet_params());
    check_create_dir(&net_dir).unwrap();

    let seed_bytes = [0x33u8; 32];
    let mnem = encode_mnemonic(&seed_bytes);
    // Input ends right after birthday date — EOF at optional ImportedAccounts
    // must succeed with default (no imported accounts).
    let transcript_in = format!(
        "privpw\nprivpw\nyes\npubpw\npubpw\nyes\n{}\n\n2020-01-01\n",
        mnem.as_str()
    );
    let now_ts = 1_780_000_000_i64;
    let mut io = PromptIo::buffered(Cursor::new(transcript_in.into_bytes()), Vec::new())
        .with_clock(move || now_ts);

    create_wallet_with(&Ctx::background(), &cfg, &mut io, Limits::default()).unwrap();
    let out = String::from_utf8(io.into_inner().1).unwrap();
    assert!(out.contains("Using birthday time 2020-01-01 00:00:00 +0000 UTC.\n"));
    assert!(out.ends_with("The wallet has been created successfully.\n"));

    let loader = Loader::from_daemon_config(&cfg, net_dir);
    // Default "public" must fail because a custom public passphrase was set.
    let err = loader
        .open_existing_wallet(INSECURE_PUB_PASSPHRASE.as_bytes())
        .unwrap_err();
    assert!(err.is_kind(Kind::Passphrase), "{err}");

    let w = loader.open_existing_wallet(b"pubpw").unwrap();
    let bs = w.birth_state().unwrap().expect("birth state");
    assert!(bs.set_from_time);
    assert_eq!(bs.time, 1_577_836_800); // 2020-01-01 00:00:00 UTC
    drop(w);
    loader.unload_wallet().unwrap();
}

#[test]
fn wizard_create_fails_on_required_eof_and_unexpected_xpub_eof() {
    let tmp = TempDir::new().unwrap();
    let cfg = simnet_daemon_cfg(tmp.path());
    let net_dir = network_dir(tmp.path(), &simnet_params());
    check_create_dir(&net_dir).unwrap();

    // Empty EOF on private passphrase fails cleanly (OQ5 (a)).
    let mut io = PromptIo::buffered(Cursor::new(Vec::<u8>::new()), Vec::new());
    let err = create_wallet_with(&Ctx::background(), &cfg, &mut io, Limits::default()).unwrap_err();
    assert_eq!(err.to_string(), "EOF");
    assert!(!net_dir.join(STORE_FILE_NAME).exists());

    // UnexpectedEof after entering an imported account name without xpub.
    let seed_hex = "44".repeat(32);
    let transcript_in = format!("privpw\nprivpw\nno\nyes\n{seed_hex}\nno\nwatchacct\n");
    let mut io = PromptIo::buffered(Cursor::new(transcript_in.into_bytes()), Vec::new());
    let err = create_wallet_with(&Ctx::background(), &cfg, &mut io, Limits::default()).unwrap_err();
    assert_eq!(err.to_string(), "unexpected EOF");
    assert!(!net_dir.join(STORE_FILE_NAME).exists());
}

#[test]
fn wizard_create_watching_only_and_cleanup() {
    let tmp = TempDir::new().unwrap();
    let cfg = simnet_daemon_cfg(tmp.path());
    let net_dir = network_dir(tmp.path(), &simnet_params());
    check_create_dir(&net_dir).unwrap();

    // Invalid xpub cleans up wallet.redb.
    let mut bad_io = PromptIo::buffered(Cursor::new(b"bogus\nno\n".to_vec()), Vec::new());
    assert!(create_watching_only_wallet_with(&cfg, &mut bad_io, Limits::default()).is_err());
    assert!(!net_dir.join(STORE_FILE_NAME).exists());

    // Valid xpub succeeds.
    let master = ExtendedKey::new_master(&[0x66u8; 32], &simnet_params()).unwrap();
    let xpub = master.neuter().string();
    let mut io = PromptIo::buffered(
        Cursor::new(format!("{}\nno\n", xpub.as_str()).into_bytes()),
        Vec::new(),
    );
    create_watching_only_wallet_with(&cfg, &mut io, Limits::default()).unwrap();
    let out = String::from_utf8(io.into_inner().1).unwrap();
    assert!(out.contains("Enter HD wallet public key: "));
    assert!(out.ends_with("The watching only wallet has been created successfully.\n"));

    let store = Arc::new(Store::open(&net_dir.join(STORE_FILE_NAME)).unwrap());
    let w = Wallet::open(
        store,
        simnet_params(),
        INSECURE_PUB_PASSPHRASE.as_bytes(),
        WalletConfig::default(),
        Box::new(purse_wallet::ProcessRandom),
        Limits::default(),
    )
    .unwrap();
    assert!(w.watching_only());
}

#[test]
fn wizard_create_simulation_wallet_writes_seed_and_opens() {
    let tmp = TempDir::new().unwrap();
    let cfg = simnet_daemon_cfg(tmp.path());
    let net_dir = network_dir(tmp.path(), &simnet_params());
    check_create_dir(&net_dir).unwrap();

    let fixed_seed = [0x99u8; 32];
    let mut rng = fixed_rng(fixed_seed);
    let mut out = Vec::new();
    create_simulation_wallet_with(&cfg, &mut out, &mut rng, Limits::default()).unwrap();
    let out_str = String::from_utf8(out).unwrap();
    assert_eq!(
        out_str,
        "Creating the wallet...\nThe wallet has been created successfully.\n"
    );

    // Seed file contains the exact 33-word mnemonic decoding back to fixed_seed.
    let seed_text = fs::read_to_string(net_dir.join("seed")).unwrap();
    let decoded = decode_user_input(&seed_text).unwrap();
    assert_eq!(decoded.as_bytes(), &fixed_seed);

    // Wallet opens with "public" and unlocks with "password".
    let loader = Loader::from_daemon_config(&cfg, net_dir);
    let w = loader
        .open_existing_wallet(INSECURE_PUB_PASSPHRASE.as_bytes())
        .unwrap();
    w.unlock(SIMULATION_PASSPHRASE.as_bytes(), None).unwrap();
    assert!(w.unlocked());

    // Verify display_simnet_mining_addrs output matches deterministic derivation.
    let mut mining_out = Vec::new();
    display_simnet_mining_addrs(&mut mining_out, &fixed_seed, true).unwrap();
    let mining_str = String::from_utf8(mining_out).unwrap();
    assert!(mining_str.contains("Mining address for the SLIP0044 coin type: S"));
    assert!(mining_str.contains("Mining address for the legacy coin type: S"));

    drop(w);
    loader.unload_wallet().unwrap();
}

#[test]
fn loader_attaches_dialer_on_every_load_and_before_callbacks() {
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, Ordering};

    let tmp = TempDir::new().unwrap();
    let dialer: purse_loader::DialFn = Arc::new(|_ctx, _addr| {
        Err(std::io::Error::new(
            std::io::ErrorKind::ConnectionRefused,
            "test proxy dialer",
        ))
    });
    let loader = Loader::new(
        simnet_params(),
        tmp.path().to_path_buf(),
        WalletConfig::default(),
    )
    .with_limits(Limits::DEFAULT)
    .with_dialer(dialer);

    let saw_dialer_in_cb = Arc::new(AtomicBool::new(false));
    let saw_bg = Arc::clone(&saw_dialer_in_cb);
    loader.run_after_load(move |w| {
        saw_bg.store(w.dialer().is_some(), Ordering::SeqCst);
    });

    // 1. create_new_wallet attaches dialer before run_after_load executes.
    let w1 = loader
        .create_new_wallet(b"pub", b"priv", Some(&[0x51u8; 32]))
        .expect("create");
    assert!(w1.dialer().is_some(), "created wallet must carry dialer");
    assert!(
        saw_dialer_in_cb.load(Ordering::SeqCst),
        "dialer must be attached before run_after_load callbacks run"
    );
    drop(w1);
    loader.unload_wallet().expect("unload 1");

    // 2. Reopening via open_existing_wallet retains the dialer.
    let w2 = loader.open_existing_wallet(b"pub").expect("reopen 1");
    assert!(w2.dialer().is_some(), "reopened wallet must carry dialer");
    drop(w2);
    loader.unload_wallet().expect("unload 2");

    let w3 = loader.open_existing_wallet(b"pub").expect("reopen 2");
    assert!(
        w3.dialer().is_some(),
        "second reopened wallet must carry dialer"
    );
    drop(w3);
    loader.unload_wallet().expect("unload 3");
}
