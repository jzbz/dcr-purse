// Copyright (c) 2026 The dcr-purse developers
// Use of this source code is governed by an ISC license that can be found in
// the LICENSE file.

//! Cross-platform (Linux, macOS, Windows) end-to-end backup, verify, and
//! restore tests for `purse-backup` (ADR-0018 Decision item 5 and Open point 7).

use std::fs;
use std::process::Command;

use dcroxide_chaincfg::simnet_params;
use purse_ctx::Ctx;
use purse_loader::Loader;
use purse_store::{BACKUP_RECORD_KEY, BackupInfo, STORE_FILE_NAME, TableId};
use purse_wallet::{Config as WalletConfig, GapPolicy};
use tempfile::TempDir;

fn bin_path() -> &'static str {
    env!("CARGO_BIN_EXE_purse-backup")
}

#[test]
fn live_backup_verify_restore_and_overwrite_refusal() {
    let tmp = TempDir::new().unwrap();
    let live_net_dir = tmp.path().join("live").join("simnet");
    let backups_dir = live_net_dir.join("backups");
    let scratch_dir = tmp.path().join("scratch");
    let restore_dir = tmp.path().join("restored").join("simnet");

    // 1. Create a real wallet, unlock, issue addresses, and take a live
    //    online backup while the store is open (exercises Windows mandatory
    //    region locking under ADR-0018 Open point 7).
    let wcfg = WalletConfig {
        gap_limit: 20,
        ..WalletConfig::default()
    };
    let loader = Loader::new(simnet_params(), live_net_dir.clone(), wcfg);
    let seed = [0x7au8; 32];
    let w = loader
        .create_new_wallet(b"public", b"secret", Some(&seed))
        .unwrap();
    w.unlock(b"secret", None).unwrap();
    let ctx = Ctx::background();
    let addr0 = w.new_external_address(&ctx, 0, GapPolicy::Error).unwrap();
    let addr1 = w.new_external_address(&ctx, 0, GapPolicy::Error).unwrap();

    let backup = w
        .store()
        .backup(
            &backups_dir,
            "live-snap.redb",
            &BackupInfo {
                network: "simnet",
                version: "0.1.0",
                time: 1_780_000_000_000_000_000,
            },
        )
        .expect("live online backup");
    let backup_file = backup.path;
    assert!(backup_file.is_file());

    // 2. `purse-backup verify` succeeds on the live backup while live wallet
    //    stays open.
    let v = Command::new(bin_path())
        .arg("verify")
        .arg("--network")
        .arg("simnet")
        .arg("--scratch")
        .arg(&scratch_dir)
        .arg(&backup_file)
        .output()
        .unwrap();
    let v_out = String::from_utf8_lossy(&v.stdout);
    let v_err = String::from_utf8_lossy(&v.stderr);
    assert!(v.status.success(), "stdout:\n{v_out}\nstderr:\n{v_err}");
    assert!(v_out.contains("network:        simnet"), "{v_out}");
    assert!(v_out.contains("consistency:    passed"), "{v_out}");

    // Wrong network flag fails verification.
    let v_bad_net = Command::new(bin_path())
        .arg("verify")
        .arg("--network=mainnet")
        .arg("--scratch")
        .arg(&scratch_dir)
        .arg(&backup_file)
        .output()
        .unwrap();
    assert_eq!(v_bad_net.status.code(), Some(1));

    // 3. `purse-backup restore` refuses to touch the open live directory.
    let r_live = Command::new(bin_path())
        .arg("restore")
        .arg("--dir")
        .arg(&live_net_dir)
        .arg("--network=simnet")
        .arg(&backup_file)
        .output()
        .unwrap();
    assert_eq!(r_live.status.code(), Some(1));

    // 4. `purse-backup restore` into a fresh directory succeeds, strips the
    //    `backup` meta row, and opens with identical wallet state.
    let r_ok = Command::new(bin_path())
        .arg("restore")
        .arg("--dir")
        .arg(&restore_dir)
        .arg("--network=simnet")
        .arg(&backup_file)
        .output()
        .unwrap();
    let r_out = String::from_utf8_lossy(&r_ok.stdout);
    let r_err = String::from_utf8_lossy(&r_ok.stderr);
    assert!(r_ok.status.success(), "stdout:\n{r_out}\nstderr:\n{r_err}");
    assert!(restore_dir.join(STORE_FILE_NAME).is_file());

    // Restoring a second time into the same (stopped) directory refuses to
    // overwrite existing wallet.redb.
    let r_dup = Command::new(bin_path())
        .arg("restore")
        .arg("--dir")
        .arg(&restore_dir)
        .arg("--network=simnet")
        .arg(&backup_file)
        .output()
        .unwrap();
    assert_eq!(r_dup.status.code(), Some(1));

    // Open restored wallet, verify `backup` meta record was removed, unlock,
    // and check addresses match.
    let restored_loader = Loader::new(simnet_params(), restore_dir.clone(), wcfg);
    let rw = restored_loader.open_existing_wallet(b"public").unwrap();
    rw.unlock(b"secret", None).unwrap();
    let has_backup_row = rw
        .store()
        .view(|tx| -> Result<bool, purse_store::Error> {
            Ok(tx.get_raw(TableId::Meta, BACKUP_RECORD_KEY)?.is_some())
        })
        .unwrap();
    assert!(!has_backup_row, "restore must remove backup meta row");

    let next_addr = rw.new_external_address(&ctx, 0, GapPolicy::Error).unwrap();
    assert_ne!(next_addr.to_string(), addr0.to_string());
    assert_ne!(next_addr.to_string(), addr1.to_string());

    drop(rw);
    restored_loader.unload_wallet().unwrap();

    // 5. Stop the live wallet, make a plain file copy (ADR-0018 B3), and
    //    verify it passes `purse-backup verify` with "no backup record".
    drop(w);
    loader.unload_wallet().unwrap();

    let plain_copy = tmp.path().join("stopped-copy.redb");
    fs::copy(live_net_dir.join(STORE_FILE_NAME), &plain_copy).unwrap();
    let v_plain = Command::new(bin_path())
        .arg("verify")
        .arg("--scratch")
        .arg(&scratch_dir)
        .arg(&plain_copy)
        .output()
        .unwrap();
    let vp_out = String::from_utf8_lossy(&v_plain.stdout);
    assert!(
        v_plain.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&v_plain.stderr)
    );
    assert!(vp_out.contains("plain copy of stopped store"), "{vp_out}");

    // 6. Corrupt a copy of the backup and confirm `purse-backup verify` fails.
    let corrupt_copy = tmp.path().join("corrupt.redb");
    let mut bytes = fs::read(&backup_file).unwrap();
    let mid = bytes.len() / 2;
    bytes[mid] ^= 0xff;
    fs::write(&corrupt_copy, &bytes).unwrap();
    let v_corrupt = Command::new(bin_path())
        .arg("verify")
        .arg("--scratch")
        .arg(&scratch_dir)
        .arg(&corrupt_copy)
        .output()
        .unwrap();
    assert_eq!(v_corrupt.status.code(), Some(1));
}

#[test]
fn default_verify_uses_unique_private_scratch_ignoring_planted_tmp_entry() {
    let tmp = TempDir::new().unwrap();
    let live_net_dir = tmp.path().join("live").join("simnet");
    let backups_dir = live_net_dir.join("backups");

    let wcfg = WalletConfig {
        gap_limit: 20,
        ..WalletConfig::default()
    };
    let loader = Loader::new(simnet_params(), live_net_dir, wcfg);
    let seed = [0x6bu8; 32];
    let w = loader
        .create_new_wallet(b"public", b"secret", Some(&seed))
        .unwrap();
    let backup = w
        .store()
        .backup(
            &backups_dir,
            "snap.redb",
            &BackupInfo {
                network: "simnet",
                version: "0.1.0",
                time: 1_780_000_000_000_000_000,
            },
        )
        .expect("backup");
    let backup_file = backup.path;

    let fake_tmp = tmp.path().join("fake-tmp");
    fs::create_dir_all(&fake_tmp).unwrap();

    // Plant a regular file at the legacy fixed path `<tmp>/purse-backup-verify`.
    let planted = fake_tmp.join("purse-backup-verify");
    fs::write(&planted, b"planted").unwrap();

    let v = Command::new(bin_path())
        .arg("verify")
        .arg("--network=simnet")
        .arg(&backup_file)
        .env("TMPDIR", &fake_tmp)
        .env("TEMP", &fake_tmp)
        .env("TMP", &fake_tmp)
        .output()
        .unwrap();
    let v_out = String::from_utf8_lossy(&v.stdout);
    let v_err = String::from_utf8_lossy(&v.stderr);
    assert!(
        v.status.success(),
        "default verify must ignore planted fixed tmp entry; stdout:\n{v_out}\nstderr:\n{v_err}"
    );
    assert_eq!(fs::read(&planted).unwrap(), b"planted");

    // Unique per-invocation scratch directory must be removed on exit.
    let leftover: Vec<String> = fs::read_dir(&fake_tmp)
        .unwrap()
        .flatten()
        .map(|e| e.file_name().to_string_lossy().into_owned())
        .filter(|n| n.starts_with("purse-backup-verify-"))
        .collect();
    assert!(
        leftover.is_empty(),
        "per-invocation scratch dir leaked: {leftover:?}"
    );

    #[cfg(unix)]
    {
        fs::remove_file(&planted).unwrap();
        let canary_dir = tmp.path().join("canary-target");
        fs::create_dir_all(&canary_dir).unwrap();
        let canary = canary_dir.join(".verify-canary");
        fs::write(&canary, b"keep").unwrap();
        std::os::unix::fs::symlink(&canary_dir, &planted).unwrap();

        let v2 = Command::new(bin_path())
            .arg("verify")
            .arg("--network=simnet")
            .arg(&backup_file)
            .env("TMPDIR", &fake_tmp)
            .env("TEMP", &fake_tmp)
            .env("TMP", &fake_tmp)
            .output()
            .unwrap();
        assert!(
            v2.status.success(),
            "default verify failed with planted symlink: {}",
            String::from_utf8_lossy(&v2.stderr)
        );
        assert!(canary.exists(), "planted symlink target was swept");

        // Explicit --scratch pointing to a symlink must be refused.
        let v_link = Command::new(bin_path())
            .arg("verify")
            .arg("--network=simnet")
            .arg("--scratch")
            .arg(&planted)
            .arg(&backup_file)
            .output()
            .unwrap();
        assert_eq!(v_link.status.code(), Some(1));
        assert!(canary.exists(), "explicit --scratch symlink was swept");
    }

    drop(w);
    loader.unload_wallet().unwrap();
}
