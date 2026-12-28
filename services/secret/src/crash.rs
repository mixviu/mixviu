// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright 2026 Mark Constable <mc@mixviu.ai>
//! A fresh test process dies by SIGKILL at each write boundary. No unwinding.
use crate::tests::{create, load, pass};
use std::{
    fs,
    os::unix::process::ExitStatusExt,
    path::Path,
    process::Command,
    sync::atomic::{AtomicUsize, Ordering},
};
static REMAINING: AtomicUsize = AtomicUsize::new(0);

pub fn checkpoint() {
    if REMAINING.load(Ordering::SeqCst) != 0 && REMAINING.fetch_sub(1, Ordering::SeqCst) == 1 {
        // SAFETY: only this disposable test child is targeted.
        unsafe {
            libc::raise(libc::SIGKILL);
        }
    }
}

#[tokio::test]
async fn child() {
    let Ok(operation) = std::env::var("SECRET_TEST_OPERATION") else {
        return;
    };
    let mut s = load(std::path::Path::new("."));
    if operation == "disable_archive" {
        // Leave cleanup to the pre-commit path under test.
        crate::disk::FAIL_REMOVE.with(|f| f.set(true));
    }
    if s.state() == "locked" && !matches!(operation.as_str(), "reset" | "verify") {
        s.unlock_passphrase(pass(1)).await.unwrap()
    }
    REMAINING.store(
        std::env::var("SECRET_TEST_STEP").unwrap().parse().unwrap(),
        Ordering::SeqCst,
    );
    match operation.as_str() {
        "create" | "append" => {
            create(&mut s);
        }
        "enable" => s.change_protection(Some(pass(1))).await.unwrap(),
        "change" => s.change_protection(Some(pass(2))).await.unwrap(),
        "disable" | "disable_archive" => s.change_protection(None).await.unwrap(),
        "verify" => s.unlock_passphrase(pass(1)).await.unwrap(),
        "reset" => s.reset().unwrap(),
        _ => panic!("unexpected operation"),
    }
    panic!("missed fault injection")
}
fn kill(dir: &Path, op: &str, step: usize) {
    let status = Command::new(std::env::current_exe().unwrap())
        .args(["--exact", "crash::child"])
        .current_dir(dir)
        .env("SECRET_TEST_OPERATION", op)
        .env("SECRET_TEST_STEP", step.to_string())
        .output()
        .unwrap()
        .status;
    assert_eq!(status.signal(), Some(libc::SIGKILL), "{op} at {step}");
}

#[tokio::test]
async fn kill_reset_and_first_use_repair() {
    // Two reset renames and syncs. Repair re-syncs the archived store,
    // moves and syncs its key, then does the ten first-use writes.
    for (op, steps) in [("reset", 4), ("create", 13)] {
        for step in 1..=steps {
            let tmp = tempfile::tempdir().unwrap();
            let dir = tmp.path();
            let old = create(&mut load(dir));
            let login = dir.join("collection/login.mx");
            let key = dir.join("keys/login.key");
            let original = fs::read(&key).unwrap();
            if op == "create" {
                kill(dir, "reset", 1);
            }
            kill(dir, op, step);
            let stamp = crate::review_tests::archived_stamp(dir);
            let archived = dir.join(format!("keys/login.key.lost-{stamp}"));
            assert_eq!(archived.exists(), step >= if op == "reset" { 3 } else { 2 });
            let mut new = load(dir);
            if new.state() == "absent" {
                create(&mut new);
            }
            assert!(fs::read(&key).unwrap() != original);
            new.change_protection(Some(pass(1))).await.unwrap();
            drop(new);
            assert!(!key.exists());
            assert!(fs::read(&archived).unwrap() == original);
            fs::rename(archived, key).unwrap();
            fs::rename(dir.join(format!("collection/login.mx.lost-{stamp}")), login).unwrap();
            assert!(load(dir).items().unwrap().contains_key(&old));
        }
    }
}

#[tokio::test]
async fn kill_passphrase_reset_retires_obsolete_key_first() {
    for step in 1..=4 {
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path();
        let mut s = load(dir);
        let old = create(&mut s);
        crate::disk::FAIL_REMOVE.with(|f| f.set(true));
        s.change_protection(Some(pass(1))).await.unwrap();
        drop(s);
        kill(dir, "reset", step);
        assert!(!dir.join("keys/login.key").exists());
        let login = dir.join("collection/login.mx");
        assert_eq!(login.exists(), step < 3);
        if step >= 3 {
            let stamp = crate::review_tests::archived_stamp(dir);
            fs::rename(dir.join(format!("collection/login.mx.lost-{stamp}")), login).unwrap();
        }
        let mut recovered = load(dir);
        recovered.unlock_passphrase(pass(1)).await.unwrap();
        assert!(recovered.items().unwrap().contains_key(&old));
    }
}

#[tokio::test]
async fn kill_archive_move_on_verify_enable_and_disable() {
    let backup = tempfile::tempdir().unwrap();
    let mut protected = load(backup.path());
    let restored = create(&mut protected);
    protected.change_protection(Some(pass(1))).await.unwrap();
    let passphrase_copy = backup.path().join("collection/login.mx");
    for op in ["verify", "enable", "disable_archive"] {
        for step in 1..=3 {
            let tmp = tempfile::tempdir().unwrap();
            let dir = tmp.path();
            let old = create(&mut load(dir));
            let login = dir.join("collection/login.mx");
            let key = dir.join("keys/login.key");
            let original = fs::read(&key).unwrap();
            let saved = dir.join("saved");
            fs::copy(&login, &saved).unwrap();
            kill(dir, "reset", 1);
            let stamp = crate::review_tests::archived_stamp(dir);
            let archived = dir.join(format!("keys/login.key.lost-{stamp}"));
            let (source, expected) = if op == "enable" {
                (&saved, &old)
            } else {
                (&passphrase_copy, &restored)
            };
            fs::copy(source, &login).unwrap();
            // Enable writes its new image before the three archive checkpoints.
            kill(dir, op, step + if op == "enable" { 5 } else { 0 });
            assert_eq!(archived.exists(), step >= 2);
            assert_eq!(key.exists(), step == 1);
            let mut live = load(dir);
            live.unlock_passphrase(pass(1)).await.unwrap();
            assert!(live.items().unwrap().contains_key(expected));
            drop(live);
            assert!(!key.exists() && fs::read(&archived).unwrap() == original);
            fs::rename(archived, key).unwrap();
            fs::rename(dir.join(format!("collection/login.mx.lost-{stamp}")), login).unwrap();
            assert!(load(dir).items().unwrap().contains_key(&old));
        }
    }
}

#[tokio::test]
async fn damaged_archive_recovers_with_saved_key_and_undamaged_copy() {
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path();
    let old = create(&mut load(dir));
    let login = dir.join("collection/login.mx");
    let key = dir.join("keys/login.key");
    let original = fs::read(&key).unwrap();
    let backup = fs::read(&login).unwrap();
    kill(dir, "reset", 1);
    let stamp = crate::review_tests::archived_stamp(dir);
    let lost = dir.join(format!("collection/login.mx.lost-{stamp}"));
    let mut damaged = backup.clone();
    *damaged.last_mut().unwrap() ^= 1;
    fs::write(&lost, damaged).unwrap();
    let mut live = load(dir);
    create(&mut live);
    assert!(fs::read(&key).unwrap() == original);
    live.change_protection(Some(pass(1))).await.unwrap();
    drop(live);
    assert!(!key.exists());
    let spare = fs::read_dir(dir.join("keys"))
        .unwrap()
        .next()
        .unwrap()
        .unwrap()
        .path();
    assert!(
        spare
            .file_name()
            .unwrap()
            .to_str()
            .unwrap()
            .starts_with("login.key.lost-")
    );
    assert_ne!(spare, dir.join(format!("keys/login.key.lost-{stamp}")));
    assert!(fs::read(&spare).unwrap() == original);
    fs::write(&lost, backup).unwrap();
    fs::rename(spare, key).unwrap();
    fs::rename(lost, login).unwrap();
    assert!(load(dir).items().unwrap().contains_key(&old));
}

async fn exercise(op: &str, steps: usize) {
    for step in 1..=steps {
        let temp = tempfile::tempdir().unwrap();
        let dir = temp.path();
        let mut s = load(dir);
        if op != "create" {
            create(&mut s);
        }
        if matches!(op, "change" | "disable") {
            s.change_protection(Some(pass(1))).await.unwrap()
        }
        let old = s.generation();
        drop(s);
        kill(dir, op, step);
        let mut recovered = load(dir);
        let committed = step
            >= if matches!(op, "create" | "disable") {
                9
            } else {
                4
            };
        assert_eq!(
            recovered.generation(),
            old + u64::from(committed),
            "{op} at {step}"
        );
        if op == "create" && !committed {
            assert_eq!(recovered.state(), "absent");
            let key = dir.join("keys/login.key");
            let prior = std::fs::read(&key).ok();
            assert_eq!(prior.is_some(), step >= 4);
            create(&mut recovered);
            if let Some(bytes) = prior {
                assert!(std::fs::read(&key).unwrap() == bytes);
            }
        }
        if recovered.state() == "locked" {
            let n = if op == "change" && committed { 2 } else { 1 };
            recovered.unlock_passphrase(pass(n)).await.unwrap();
            assert!(!dir.join("keys/login.key").exists());
        }
        assert_eq!(recovered.state(), "unlocked");
        assert_eq!(
            recovered.items().unwrap().len(),
            1 + usize::from(op == "append" && committed)
        );
        assert!(
            recovered
                .items()
                .unwrap()
                .values()
                .all(|i| i.secret.as_slice() == b"synthetic")
        );
    }
}
#[tokio::test]
async fn kill_first_use() {
    exercise("create", 10).await
}
#[tokio::test]
async fn kill_write() {
    exercise("append", 5).await
}
#[tokio::test]
async fn kill_enable() {
    exercise("enable", 7).await
}
#[tokio::test]
async fn kill_change() {
    exercise("change", 5).await
}
#[tokio::test]
async fn kill_disable() {
    exercise("disable", 10).await
}
