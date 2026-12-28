// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright 2026 Mark Constable <mc@mixviu.ai>
//! A fresh test process dies by SIGKILL at each write boundary. No unwinding.
use crate::tests::{create, load, pass};
use std::{
    os::unix::process::ExitStatusExt,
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
    if s.state() == "locked" {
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
        "disable" => s.change_protection(None).await.unwrap(),
        _ => panic!("unexpected operation"),
    }
    panic!("missed fault injection")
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
        let status = Command::new(std::env::current_exe().unwrap())
            .args(["--exact", "crash::child"])
            .current_dir(dir)
            .env("SECRET_TEST_OPERATION", op)
            .env("SECRET_TEST_STEP", step.to_string())
            .output()
            .unwrap()
            .status;
        assert_eq!(status.signal(), Some(libc::SIGKILL), "{op} at {step}");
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
