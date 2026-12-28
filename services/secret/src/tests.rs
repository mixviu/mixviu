// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright 2026 Mark Constable <mc@mixviu.ai>
use super::*;
use crate::{
    disk::Disk,
    format::{Image, Mode},
};
use serde_json::json;
use std::{
    fs,
    os::unix::fs::{MetadataExt, PermissionsExt},
    path::Path,
};
use zeroize::Zeroizing;

pub fn pass(n: u8) -> Zeroizing<Vec<u8>> {
    Zeroizing::new(vec![n; 16])
}
pub fn load(dir: &Path) -> Store {
    Store::load(dir.join("collection"), dir.join("keys")).unwrap()
}
pub fn body() -> serde_json::Value {
    json!({"label":"sentinel-label","secret":"c3ludGhldGlj",
    "attributes":{"xdg:schema":"sentinel-schema","username":"sentinel-name"},"content_type":"text/plain"})
}
pub fn create(s: &mut Store) -> String {
    items::mutate(s, "secret.item.create", &body()).unwrap().0["id"]
        .as_str()
        .unwrap()
        .into()
}
#[test]
fn first_use_restart_lock_and_missing_key() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path();
    let mut s = load(root);
    assert_eq!(s.state(), "absent");
    let id = create(&mut s);
    assert!(matches!(
        Disk::new(root.join("collection"), root.join("keys")),
        Err(Error::Busy)
    ));
    let key = root.join("keys/login.key");
    let login = root.join("collection/login.mx");
    let original = fs::read(&login).unwrap();
    assert_eq!(original[10], 2);
    assert_eq!(
        u32::from_le_bytes(original[11..15].try_into().unwrap()),
        600_000
    );
    assert_eq!(key.metadata().unwrap().mode() & 0o777, 0o600);
    assert_eq!(
        key.parent().unwrap().metadata().unwrap().mode() & 0o777,
        0o700
    );
    drop(s);
    let mut s = load(root);
    assert!(s.items().unwrap().contains_key(&id));
    crypto::WIPED.with(|v| v.set(false));
    s.lock();
    crypto::WIPED.with(|v| assert!(v.get()));
    assert!(s.open.is_none());
    s.unlock_key().unwrap();
    drop(s);
    let saved = fs::read(&key).unwrap();
    fs::set_permissions(&key, fs::Permissions::from_mode(0o640)).unwrap();
    assert_eq!(load(root).state(), "key_missing");
    fs::set_permissions(&key, fs::Permissions::from_mode(0o600)).unwrap();
    fs::write(&key, [0; 32]).unwrap();
    assert_eq!(load(root).state(), "key_missing");
    fs::remove_file(&key).unwrap();
    let mut s = load(root);
    assert_eq!(s.state(), "key_missing");
    assert!(items::mutate(&mut s, "secret.item.create", &body()).is_err());
    assert!(!key.exists());
    assert!(original == fs::read(&login).unwrap());
    fs::write(&key, saved).unwrap();
    fs::set_permissions(&key, fs::Permissions::from_mode(0o600)).unwrap();
    s.unlock_key().unwrap();
    drop(s);
    fs::set_permissions(&login, fs::Permissions::from_mode(0o644)).unwrap();
    assert!(matches!(
        Store::load(root.join("collection"), root.join("keys")),
        Err(Error::Unsafe)
    ));
}

#[tokio::test]
async fn rotation_retires_master_and_credentials_and_preserves_all_items() {
    let temp = tempfile::tempdir().unwrap();
    let dir = temp.path();
    let mut s = load(dir);
    create(&mut s);
    create(&mut s);
    let originals = s.items().unwrap().clone();
    let attrs = s.table().unwrap().unwrap().clone();
    for n in 1..=3 {
        let old = s.image.as_ref().unwrap();
        let salt = old.salt;
        let generation = old.generation;
        let master = s.open.as_ref().unwrap().0.master.clone();
        let old_key = if n == 1 {
            let mut k = crypto::Key::default();
            k.copy_from_slice(&fs::read(dir.join("keys/login.key")).unwrap());
            k
        } else {
            crypto::derive(pass(n - 1), salt, old.rounds).await.unwrap()
        };
        s.change_protection((n < 3).then(|| pass(n))).await.unwrap();
        let new = Image::parse(fs::read(dir.join("collection/login.mx")).unwrap()).unwrap();
        assert_eq!(new.generation, generation + 1);
        assert!(new.salt != salt);
        assert!(
            new.decrypt(&crypto::Keys::new(master).unwrap().body)
                .is_err()
        );
        assert!(new.unlock(&old_key).is_err());
        drop(s);
        s = load(dir);
        if n < 3 {
            assert!(!dir.join("keys/login.key").exists());
            assert_eq!(s.state(), "locked");
            assert_eq!(s.change_protection(None).await, Err(Error::Locked));
            assert_eq!(
                s.unlock_passphrase(pass(n - 1)).await,
                Err(Error::WrongPassphrase)
            );
            s.unlock_passphrase(pass(n)).await.unwrap();
        } else {
            assert!(s.mode() == Mode::KeyFile);
            assert_eq!(s.unlock_passphrase(pass(2)).await, Err(Error::Invalid));
        }
        assert!(*s.items().unwrap() == originals);
        assert!(s.table().unwrap() == Some(&attrs));
    }
}
#[tokio::test]
async fn corruption_is_distinct_and_never_overwritten() {
    let temp = tempfile::tempdir().unwrap();
    let dir = temp.path();
    let mut s = load(dir);
    create(&mut s);
    s.change_protection(Some(pass(1))).await.unwrap();
    drop(s);
    let file = dir.join("collection/login.mx");
    let mut bytes = fs::read(&file).unwrap();
    *bytes.last_mut().unwrap() ^= 1;
    fs::write(&file, &bytes).unwrap();
    let mut s = load(dir);
    assert_eq!(
        s.unlock_passphrase(pass(2)).await,
        Err(Error::WrongPassphrase)
    );
    assert_eq!(s.unlock_passphrase(pass(1)).await, Err(Error::Tampered));
    assert_eq!(s.state(), "damaged");
    let history = s.history.query(&json!({"limit":2})).unwrap();
    assert_eq!(history["rows"][0]["data"]["outcome"], "wrong_passphrase");
    assert_eq!(history["rows"][1]["data"]["outcome"], "tampered");
    drop(s);
    bytes.pop();
    fs::write(&file, &bytes).unwrap();
    let mut s = load(dir);
    assert_eq!(s.state(), "damaged");
    assert!(items::mutate(&mut s, "secret.item.create", &body()).is_err());
    assert!(fs::read(file).unwrap() == bytes);
}
#[test]
fn dumpable_is_zero() {
    harden().unwrap();
    // SAFETY: read-only prctl without pointer arguments.
    assert_eq!(unsafe { libc::prctl(libc::PR_GET_DUMPABLE, 0, 0, 0, 0) }, 0);
}
#[tokio::test]
async fn pbkdf2_600000() {
    let start = std::time::Instant::now();
    let _key = crypto::derive(
        zeroize::Zeroizing::new(b"synthetic".to_vec()),
        [1; 32],
        600_000,
    )
    .await
    .unwrap();
    println!("PBKDF2 600000 {:?}", start.elapsed());
}
