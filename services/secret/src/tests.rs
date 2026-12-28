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
pub fn kept_keys(dir: &Path) -> Vec<crypto::Key> {
    let keys = dir.join("keys");
    if !keys.exists() {
        return Vec::new();
    }
    let mut found = Vec::new();
    for entry in fs::read_dir(keys).unwrap() {
        let entry = entry.unwrap();
        let name = entry.file_name();
        let name = name.to_str().unwrap();
        let lost = name.strip_prefix("login.key.lost-");
        let saved = lost.is_some_and(|s| s.parse::<u64>().is_ok());
        if entry.file_type().unwrap().is_file() && (name == "login.key" || saved) {
            let bytes = Zeroizing::new(fs::read(entry.path()).unwrap());
            if let Ok(key) = bytes.as_slice().try_into() {
                found.push(Zeroizing::new(key));
            }
        }
    }
    found
}

// Compare bytes across a fault, regardless of which names the keys now have.
pub fn key_check(dir: &Path) -> impl Fn() + '_ {
    let before = kept_keys(dir);
    move || {
        let after = kept_keys(dir);
        assert!(before.iter().all(|key| after.contains(key)));
    }
}

pub fn recover_archive(dir: &Path, id: &str) {
    let stamp = crate::review_tests::archived_stamp(dir);
    let archived = dir.join(format!("collection/login.mx.lost-{stamp}"));
    let live = Image::parse(fs::read(dir.join("collection/login.mx")).unwrap()).unwrap();
    let keys = kept_keys(dir);
    if live.mode == Mode::Passphrase {
        assert!(keys.iter().all(|key| live.unlock(key).is_err()));
    }
    assert!(keys.iter().any(|key| {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        let disk = Disk::new(root.join("collection"), root.join("keys")).unwrap();
        disk.save(&fs::read(&archived).unwrap(), false).unwrap();
        disk.key_write(key).unwrap();
        drop(disk);
        load(root).items().is_ok_and(|items| items.contains_key(id))
    }));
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
fn system_unit_requires_desk_user_session_paths_and_unlimited_retries() {
    let unit = include_str!("../units/secret@.service");
    assert!(
        unit.lines()
            .any(|line| line == "ExecStart=@{prefix}/bin/mixd run secret --require-broker-unit")
    );
    let (dependencies, service) = unit.split_once("[Service]").unwrap();
    assert!(dependencies.lines().any(|l| l == "StartLimitIntervalSec=0"));
    for directive in [
        "User=mix",
        "EnvironmentFile=@{etc}/session/%i.env",
        "Restart=on-failure",
        "RestartSec=1",
        "RestartSteps=5",
        "RestartMaxDelaySec=15",
    ] {
        assert!(service.lines().any(|l| l == directive), "{directive}");
    }
}

#[test]
fn broker_unit_flag_requires_an_instanced_system_cgroup_v2_path() {
    let required = super::broker_unit_requested(&["--require-broker-unit".into()]).unwrap();
    let system_unit = "/system.slice/system-secret.slice/secret@5.service";
    for (text, allowed) in [
        (format!("0::{system_unit}\n"), true),
        (format!("1:name=systemd:{system_unit}\n"), false),
        (format!("0::/\n1:name=systemd:{system_unit}\n"), false),
        (
            "0::/user.slice/user-1000.slice/user@1000.service/app.slice/secret@5.service\n".into(),
            false,
        ),
    ] {
        let result = crate::bus_loop::broker_unit_requirement(required, || {
            Ok(bus::unit_peer::system_instance(&text, None))
        });
        if allowed {
            assert_eq!(result.unwrap(), Some("5"), "{text}");
        } else {
            assert!(
                result
                    .unwrap_err()
                    .to_string()
                    .contains("caller's cgroup v2 path"),
                "{text}"
            );
        }
    }

    let required = super::broker_unit_requested(&[]).unwrap();
    assert_eq!(
        crate::bus_loop::broker_unit_requirement::<()>(required, || panic!(
            "unexpected cgroup check"
        ))
        .unwrap(),
        None
    );
    assert!(super::broker_unit_requested(&["--require-broker".into()]).is_err());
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
    assert_eq!(load(root).state(), "unsafe_permissions");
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
    assert_eq!(load(root).state(), "unsafe_permissions");
}

#[tokio::test]
async fn rotation_retires_master_and_credentials_and_preserves_all_items() {
    let temp = tempfile::tempdir().unwrap();
    let dir = temp.path();
    let mut s = load(dir);
    create(&mut s);
    create(&mut s);
    let originals = s.items().unwrap().clone();
    let check = key_check(dir);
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
        check();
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
            assert!(kept_keys(dir).iter().all(|key| new.unlock(key).is_err()));
            assert!(!dir.join("keys/login.key").exists());
            assert_eq!(s.state(), "locked");
            assert_eq!(s.change_protection(None).await, Err(Error::Locked));
            assert_eq!(
                s.unlock_passphrase(pass(n - 1)).await,
                Err(Error::WrongPassphrase)
            );
            check();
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
    let check = key_check(dir);
    let original = fs::read(&file).unwrap();
    let mut bytes = original.clone();
    *bytes.last_mut().unwrap() ^= 1;
    fs::write(&file, &bytes).unwrap();
    let mut s = load(dir);
    assert_eq!(
        s.unlock_passphrase(pass(2)).await,
        Err(Error::WrongPassphrase)
    );
    check();
    assert_eq!(s.unlock_passphrase(pass(1)).await, Err(Error::Tampered));
    check();
    assert_eq!(s.state(), "damaged");
    let history = s.history.query(&json!({"limit":2})).unwrap();
    assert_eq!(history["rows"][0]["data"]["outcome"], "wrong_passphrase");
    assert_eq!(history["rows"][1]["data"]["outcome"], "tampered");
    let mut service = crate::service::Service::new(s);
    let caller = crate::service_tests::local("app");
    let (_, reply) = service.handle(&caller, "secret.unlock", &json!({}));
    assert_eq!(reply["error"], "tampered");
    assert_eq!(service.store.state(), "damaged");
    assert_eq!(
        service.store.unlock_passphrase(pass(1)).await,
        Err(Error::Tampered)
    );
    fs::write(&file, original).unwrap();
    let reply = crate::service_tests::call(&mut service, "secret.unlock", json!({}));
    assert!(reply["prompt"].is_string());
    drop(service);
    bytes.pop();
    fs::write(&file, &bytes).unwrap();
    let mut s = load(dir);
    assert_eq!(s.state(), "damaged");
    assert!(items::mutate(&mut s, "secret.item.create", &body()).is_err());
    assert!(fs::read(file).unwrap() == bytes);
    check();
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
