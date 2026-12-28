// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright 2026 Mark Constable <mc@mixviu.ai>
use crate::{
    Error, disk, items,
    service::Service,
    service_tests::{call, local},
    tests::*,
};
use serde_json::json;
use std::{
    fs,
    os::unix::fs::{PermissionsExt, symlink},
    path::Path,
};

pub(crate) fn archived_stamp(root: &Path) -> String {
    fs::read_dir(root.join("collection"))
        .unwrap()
        .find_map(|entry| {
            entry
                .unwrap()
                .file_name()
                .to_str()?
                .strip_prefix("login.mx.lost-")
                .map(str::to_owned)
        })
        .unwrap()
}

#[test]
fn unlock_restores_into_absent_and_reset_collection() {
    for reset in [false, true] {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        let mut s = Service::new(load(root));
        let files = ["collection/login.mx", "keys/login.key"].map(|path| root.join(path));
        let id = if reset {
            let id = create(&mut s.store);
            assert_eq!(s.handle(&local("prefs"), "secret.reset", &json!({})).0, 0);
            let stamp = archived_stamp(root);
            for dest in &files {
                fs::copy(dest.with_added_extension(format!("lost-{stamp}")), dest).unwrap();
            }
            id
        } else {
            assert_eq!(
                call(&mut s, "secret.unlock", json!({})),
                json!({"unlocked":[]})
            );
            let backup = tempfile::tempdir().unwrap();
            let id = create(&mut load(backup.path()));
            disk::directory(&root.join("keys")).unwrap();
            for (name, dest) in ["collection/login.mx", "keys/login.key"].iter().zip(&files) {
                fs::copy(backup.path().join(name), dest).unwrap();
            }
            id
        };
        assert_eq!(s.store.state(), "absent");
        s.events.clear();
        let reply = call(&mut s, "secret.unlock", json!({"ids":[id]}));
        assert_eq!(reply, json!({"unlocked":[id]}));
        let (topic, props) = s.events.last().unwrap();
        assert_eq!(topic, "secret.props.changed");
        assert_eq!(props["state"], "unlocked");
        assert_eq!(props["item_count"], 1);
    }
}

#[test]
fn unlock_checks_ids_against_replacement_in_locked_and_open_stores() {
    for locked in [false, true] {
        let tmp = tempfile::tempdir().unwrap();
        let backup = tempfile::tempdir().unwrap();
        let root = tmp.path();
        let mut s = Service::new(load(root));
        let old = create(&mut s.store);
        let restored = create(&mut load(backup.path()));
        if locked {
            call(&mut s, "secret.lock", json!({}));
        }
        for path in ["collection/login.mx", "keys/login.key"] {
            fs::copy(backup.path().join(path), root.join(path)).unwrap();
        }
        let search = call(&mut s, "secret.search", json!({"attributes":{}}));
        assert_eq!(
            search[if locked { "locked" } else { "unlocked" }],
            json!([old])
        );
        s.events.clear();
        let request = json!({"ids":[old]});
        let (_, reply) = s.handle(&local("app"), "secret.unlock", &request);
        assert_eq!(reply["error"], "not_found");
        let (topic, props) = s.events.last().unwrap();
        assert_eq!(topic, "secret.props.changed");
        assert_eq!(props["generation"], 1);
        assert_eq!(props["item_count"], 1);
        assert_eq!(props["state"], "unlocked");
        s.events.clear();
        let reply = call(&mut s, "secret.unlock", json!({"ids":[restored]}));
        assert_eq!(reply, json!({"unlocked":[restored]}));
        assert!(s.events.is_empty());
    }
}

#[test]
fn library_unlock_key_loads_a_restored_key_file_collection() {
    let tmp = tempfile::tempdir().unwrap();
    let backup = tempfile::tempdir().unwrap();
    let root = tmp.path();
    let mut store = load(root);
    let id = create(&mut load(backup.path()));
    fs::rename(backup.path().join("keys"), root.join("keys")).unwrap();
    fs::copy(
        backup.path().join("collection/login.mx"),
        root.join("collection/login.mx"),
    )
    .unwrap();
    store.unlock_key().unwrap();
    assert!(store.items().unwrap().contains_key(&id));
}

#[test]
fn unlock_drops_open_key_for_missing_or_unsafe_key_files() {
    for fault in ["missing key", "missing directory", "unsafe mode"] {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        let mut s = Service::new(load(root));
        create(&mut s.store);
        let login = root.join("collection/login.mx");
        let original = fs::read(&login).unwrap();
        let key_dir = root.join("keys");
        let key = key_dir.join("login.key");
        let saved = fs::read(&key).unwrap();
        let expected = match fault {
            "unsafe mode" => {
                fs::set_permissions(&key, fs::Permissions::from_mode(0o640)).unwrap();
                "unsafe_permissions"
            }
            "missing key" => {
                fs::rename(&key, root.join("saved.key")).unwrap();
                "key_missing"
            }
            _ => {
                fs::rename(&key_dir, root.join("saved")).unwrap();
                "key_missing"
            }
        };
        let (_, reply) = s.handle(&local("app"), "secret.unlock", &json!({}));
        assert_eq!(reply["error"], expected);
        assert!(s.store.open.is_none());
        let (topic, props) = s.events.last().unwrap();
        assert_eq!(topic, "secret.props.changed");
        assert_eq!(props["state"], expected);
        assert!(fs::read(login).unwrap() == original);
        match fault {
            "unsafe mode" => {
                assert!(fs::read(&key).unwrap() == saved);
                assert_eq!(key.metadata().unwrap().permissions().mode() & 0o777, 0o640);
            }
            "missing key" => {
                assert!(!key.exists());
                assert!(fs::read(root.join("saved.key")).unwrap() == saved);
            }
            _ => {
                assert!(!key_dir.exists());
                assert!(fs::read(root.join("saved/login.key")).unwrap() == saved);
            }
        }
    }
}

#[tokio::test]
async fn unlock_keeps_open_passphrase_store_and_detects_replacement() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    let login = root.join("collection/login.mx");
    let mut s = Service::new(load(root));
    let id = create(&mut s.store);
    s.store.change_protection(Some(pass(1))).await.unwrap();
    let backup = fs::read(&login).unwrap();
    let reply = call(&mut s, "secret.unlock", json!({"ids":[id]}));
    assert_eq!(reply, json!({"unlocked":[id]}));
    assert!(s.events.is_empty());
    assert_eq!(
        s.store.unlock_passphrase(pass(1)).await,
        Err(Error::Invalid)
    );
    assert_eq!(s.store.state(), "unlocked");

    s.store.change_protection(Some(pass(2))).await.unwrap();
    fs::write(&login, &backup).unwrap();
    let reply = call(&mut s, "secret.unlock", json!({"ids":[id]}));
    assert!(reply["prompt"].is_string());
    assert_eq!(s.events.last().unwrap().1["state"], "locked");
    assert_eq!(s.events.last().unwrap().1["generation"], 2);
    s.store.unlock_passphrase(pass(1)).await.unwrap();

    s.store.change_protection(Some(pass(2))).await.unwrap();
    fs::write(&login, backup).unwrap();
    s.store.unlock_passphrase(pass(1)).await.unwrap();
    assert!(s.store.items().unwrap().contains_key(&id));
    assert_eq!(s.store.generation(), 2);
}

#[tokio::test]
async fn reset_event_reports_key_count_and_clears_refused_move() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    let mut s = Service::new(load(root));
    create(&mut s.store);
    s.store.change_protection(Some(pass(1))).await.unwrap();
    call(&mut s, "secret.lock", json!({}));
    let (topic, props) = s.events.last().unwrap();
    assert_eq!(topic, "secret.props.changed");
    assert_eq!(props["old_keys"], 1);

    s.store.unlock_passphrase(pass(1)).await.unwrap();
    s.store.change_protection(None).await.unwrap();
    disk::FAIL_MOVE_AT.with(|n| n.set(1));
    s.store.change_protection(Some(pass(1))).await.unwrap();
    assert!(s.store.move_refused);
    assert_eq!(s.store.old_keys, Some(1));
    s.events.clear();
    assert_eq!(s.handle(&local("prefs"), "secret.reset", &json!({})).0, 0);
    let (topic, props) = s.events.last().unwrap();
    assert_eq!(topic, "secret.props.changed");
    assert_eq!(props["state"], "absent");
    assert_eq!(props["key_move"], "ok");
    assert_eq!(props["old_keys"], 2);
}

#[test]
fn absent_verbs_probe_for_restored_store_without_reading() {
    for verb in ["secret.search", "secret.reset", "secret.props.get"] {
        let tmp = tempfile::tempdir().unwrap();
        let backup = tempfile::tempdir().unwrap();
        create(&mut load(backup.path()));
        let mut s = Service::new(load(tmp.path()));
        let login = tmp.path().join("collection/login.mx");
        fs::copy(backup.path().join("collection/login.mx"), &login).unwrap();
        disk::FAIL_READ.with(|v| v.set(true));
        let (rc, reply) = s.handle(&local("prefs"), verb, &json!({"attributes":{}}));
        disk::FAIL_READ.with(|v| v.set(false));
        if verb == "secret.props.get" {
            assert_eq!(rc, 0);
            assert_eq!(reply["state"], "changed");
        } else {
            assert_eq!(rc, 10);
            assert_eq!(reply["error"], "changed");
        }
        let (topic, props) = s.events.last().unwrap();
        assert_eq!(topic, "secret.props.changed");
        assert_eq!(props["state"], "changed");
        assert_eq!(props["item_count"], 0);
        let (_, reply) = s.handle(&local("prefs"), "secret.reset", &json!({}));
        assert_eq!(reply["error"], "changed");
        assert!(login.exists());
    }
}

#[test]
fn absent_probe_error_reports_io() {
    let tmp = tempfile::tempdir().unwrap();
    let mut s = Service::new(load(tmp.path()));
    let dir = tmp.path().join("collection");
    fs::rename(&dir, tmp.path().join("held")).unwrap();
    fs::write(&dir, []).unwrap();
    let (_, reply) = s.handle(&local("app"), "secret.search", &json!({"attributes":{}}));
    assert_eq!(reply["error"], "io");
    assert_eq!(s.events.last().unwrap().1["state"], "io");
    fs::remove_file(&dir).unwrap();
    fs::rename(tmp.path().join("held"), dir).unwrap();
}

#[test]
fn failed_reload_publishes_even_when_props_match() {
    let tmp = tempfile::tempdir().unwrap();
    let backup = tempfile::tempdir().unwrap();
    let root = tmp.path();
    create(&mut load(root));
    create(&mut load(backup.path()));
    fs::rename(root.join("keys/login.key"), root.join("saved.key")).unwrap();
    let mut s = Service::new(load(root));
    let before = call(&mut s, "secret.props.get", json!({}));
    assert_eq!(before["state"], "key_missing");
    fs::copy(
        backup.path().join("collection/login.mx"),
        root.join("collection/login.mx"),
    )
    .unwrap();
    s.events.clear();
    let (_, reply) = s.handle(&local("app"), "secret.unlock", &json!({}));
    assert_eq!(reply["error"], "key_missing");
    assert_eq!(s.events, vec![("secret.props.changed".into(), before)]);
}

#[tokio::test]
async fn reload_dismisses_outstanding_prompts_once() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    let login = root.join("collection/login.mx");
    let key = root.join("keys/login.key");
    let mut s = Service::new(load(root));
    let id = create(&mut s.store);
    let key_file_image = fs::read(&login).unwrap();
    let key_bytes = fs::read(&key).unwrap();
    s.store.change_protection(Some(pass(1))).await.unwrap();
    let passphrase_image = fs::read(&login).unwrap();
    s.store.change_protection(Some(pass(2))).await.unwrap();
    s.store.lock();
    let request = json!({"ids":[id]});
    let mut pending: Vec<_> = (0..2)
        .map(|_| call(&mut s, "secret.unlock", request.clone())["prompt"].clone())
        .collect();
    for unlocks in [false, true] {
        if unlocks {
            fs::write(&login, &key_file_image).unwrap();
            disk::private(&key, true).unwrap();
            fs::write(&key, &key_bytes).unwrap();
        } else {
            fs::write(&login, &passphrase_image).unwrap();
        }
        s.events.clear();
        let reply = call(&mut s, "secret.unlock", request.clone());
        for (topic, event) in &s.events {
            if topic == "secret.prompt.done" {
                let pos = pending
                    .iter()
                    .position(|id| *id == event["prompt"])
                    .unwrap();
                pending.swap_remove(pos);
                assert_eq!(event["dismissed"], true);
            }
        }
        assert!(pending.is_empty());
        if unlocks {
            assert_eq!(reply["unlocked"], json!([id]));
            assert!(s.deadline().is_none());
        } else {
            assert!(reply["prompt"].is_string());
            pending.push(reply["prompt"].clone());
        }
    }
}

#[test]
fn key_check_refreshes_zero_and_unknown_archive_counts() {
    for symlink_dir in [false, true] {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        let mut s = Service::new(load(root));
        create(&mut s.store);
        let keys = root.join("keys");
        let saved = root.join("saved");
        fs::copy(keys.join("login.key"), keys.join("login.key.lost-1")).unwrap();
        assert_eq!(call(&mut s, "secret.props.get", json!({}))["old_keys"], 1);
        fs::rename(&keys, &saved).unwrap();
        if symlink_dir {
            symlink(saved, keys).unwrap();
        }
        let (_, reply) = s.handle(&local("app"), "secret.unlock", &json!({}));
        let expected = if symlink_dir {
            "unsafe_permissions"
        } else {
            "key_missing"
        };
        assert_eq!(reply["error"], expected);
        let (_, props) = s.events.last().unwrap();
        assert_eq!(
            props["old_keys"],
            if symlink_dir { json!(null) } else { json!(0) }
        );
    }
}

#[test]
fn key_io_and_special_collection_paths_keep_distinct_faults() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    let id = create(&mut load(root));
    disk::FAIL_KEY_READ.with(|v| v.set(true));
    let mut s = Service::new(load(root));
    let (_, reply) = s.handle(&local("app"), "secret.unlock", &json!({}));
    disk::FAIL_KEY_READ.with(|v| v.set(false));
    assert_eq!(reply["error"], "io");
    assert_eq!(s.store.state(), "io");
    assert_eq!(
        call(&mut s, "secret.unlock", json!({}))["unlocked"],
        json!([id])
    );
    let login = root.join("collection/login.mx");
    let saved = root.join("saved");
    fs::rename(&login, &saved).unwrap();
    symlink(&saved, &login).unwrap();
    let (_, reply) = s.handle(&local("app"), "secret.unlock", &json!({}));
    assert_eq!(reply["error"], "unsafe_permissions");
    fs::remove_file(&login).unwrap();
    fs::create_dir(&login).unwrap();
    let (_, reply) = s.handle(&local("app"), "secret.unlock", &json!({}));
    assert_eq!(reply["error"], "unsafe_permissions");
}

#[test]
fn startup_faults_refuse_writes_and_unlock_reloads_both_files() {
    for (name, state) in [
        ("keys/login.key", "unsafe_permissions"),
        ("collection/login.mx", "unsafe_permissions"),
        ("collection/login.mx", "io"),
        ("collection/login.mx", "damaged"),
        ("keys/login.key", "key_missing"),
    ] {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        let id = create(&mut load(root));
        let file = root.join(name);
        let saved = fs::read(&file).unwrap();
        let mode = |bits| fs::set_permissions(&file, fs::Permissions::from_mode(bits)).unwrap();
        match state {
            "unsafe_permissions" => mode(0o640),
            "io" => disk::FAIL_READ.with(|v| v.set(true)),
            _ => fs::write(&file, [0; 32]).unwrap(),
        }
        let mut s = Service::new(load(root));
        let snapshot = || {
            (
                fs::read(root.join("collection/login.mx")).unwrap(),
                fs::read(root.join("keys/login.key")).unwrap(),
            )
        };
        let before = snapshot();
        assert_eq!(call(&mut s, "secret.props.get", json!({}))["state"], state);
        for verb in ["secret.item.create", "secret.item.get", "secret.unlock"] {
            let code = if state == "damaged" {
                "tampered"
            } else {
                state
            };
            let (_, reply) = s.handle(&local("app"), verb, &body());
            assert_eq!(reply["error"], code);
            if state == "unsafe_permissions" {
                let hint = reply["hint"].as_str().unwrap();
                assert!(hint.contains("0600") && hint.contains("0700"));
                assert_eq!(file.metadata().unwrap().permissions().mode() & 0o777, 0o640);
            }
        }
        assert!(snapshot() == before);
        disk::FAIL_READ.with(|v| v.set(false));
        mode(0o600);
        fs::write(&file, saved).unwrap();
        let reply = call(&mut s, "secret.unlock", json!({"ids":[id]}));
        assert_eq!(reply["unlocked"], json!([id]));
        assert!(s.store.items().unwrap().contains_key(&id));
    }
}

#[tokio::test]
async fn unlock_uses_restored_mode_and_passphrase_retries_real_fault() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    let mut store = load(root);
    let id = create(&mut store);
    let login = root.join("collection/login.mx");
    let first = fs::read(&login).unwrap();
    store.change_protection(Some(pass(1))).await.unwrap();
    let backup = fs::read(&login).unwrap();
    drop(store);
    fs::write(&login, first).unwrap();
    let mut s = Service::new(load(root));
    assert_eq!(s.store.state(), "key_missing");
    assert_eq!(
        s.store.unlock_passphrase(pass(1)).await,
        Err(Error::KeyMissing)
    );
    fs::write(&login, &backup).unwrap();
    let reply = call(&mut s, "secret.unlock", json!({"ids":[id]}));
    assert!(reply["prompt"].is_string());
    drop(s);
    fs::set_permissions(&login, fs::Permissions::from_mode(0o644)).unwrap();
    let mut s = load(root);
    assert_eq!(s.unlock_passphrase(pass(1)).await, Err(Error::Unsafe));
    fs::set_permissions(&login, fs::Permissions::from_mode(0o600)).unwrap();
    fs::write(&login, []).unwrap();
    assert_eq!(s.unlock_passphrase(pass(1)).await, Err(Error::Tampered));
    fs::write(&login, backup).unwrap();
    s.unlock_passphrase(pass(1)).await.unwrap();
    assert!(s.items().unwrap().contains_key(&id));
}

#[test]
fn unsafe_key_directory_is_distinct_and_recoverable() {
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path();
    let keys = dir.join("keys");
    disk::directory(&keys).unwrap();
    let mode = |bits| fs::set_permissions(&keys, fs::Permissions::from_mode(bits)).unwrap();
    let mut s = Service::new(load(dir));
    mode(0o755);
    let (_, reply) = s.handle(&local("app"), "secret.item.create", &body());
    assert_eq!(reply["error"], "unsafe_permissions");
    mode(0o700);
    let id = create(&mut s.store);
    drop(s);
    mode(0o755);
    let mut s = load(dir);
    let check = key_check(dir);
    assert_eq!(s.state(), "unsafe_permissions");
    assert_eq!(s.unlock_key(), Err(Error::Unsafe));
    check();
    mode(0o700);
    s.unlock_key().unwrap();
    assert!(s.items().unwrap().contains_key(&id));
}

#[tokio::test]
async fn wrong_key_at_reset_keeps_both_keys_for_recovery() {
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path();
    let old = create(&mut load(dir));
    let key = dir.join("keys/login.key");
    let right = fs::read(&key).unwrap();
    fs::write(&key, [1; 32]).unwrap();
    let mut s = load(dir);
    assert_eq!(s.state(), "key_missing");
    s.reset().unwrap();
    let stamp = archived_stamp(dir);
    assert!(fs::read(dir.join(format!("keys/login.key.lost-{stamp}"))).unwrap() == [1; 32]);
    disk::private(&key, true).unwrap();
    fs::write(&key, &right).unwrap();
    let check = key_check(dir);
    create(&mut s);
    assert!(fs::read(&key).unwrap() == right);
    s.change_protection(Some(pass(1))).await.unwrap();
    check();
    assert!(!key.exists());
    recover_archive(dir, &old);
}

#[tokio::test]
async fn retirement_sync_failure_is_fatal_and_reports_commit() {
    for op in ["enable", "verify", "disable"] {
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path();
        let mut s = load(dir);
        let id = create(&mut s);
        let check = key_check(dir);
        if op == "enable" {
            disk::FAIL_SYNC_AT.with(|n| n.set(2));
        } else {
            disk::FAIL_MOVE_AT.with(|n| n.set(1));
        }
        // The protection change has already committed in all three cases.
        s.change_protection(Some(pass(1))).await.unwrap();
        check();
        if op != "enable" {
            disk::FAIL_SYNC_AT.with(|n| n.set(1));
            let result = if op == "verify" {
                s.lock();
                s.unlock_passphrase(pass(1)).await
            } else {
                s.change_protection(None).await
            };
            assert_eq!(result, Err(Error::DirectorySync));
            check();
        }
        assert!(s.fatal() && s.open.is_none());
        assert_eq!(
            s.unlock_passphrase(pass(1)).await,
            Err(Error::DirectorySync)
        );
        assert!(!dir.join("keys/login.key").exists());
        drop(s);
        let mut s = load(dir);
        s.unlock_passphrase(pass(1)).await.unwrap();
        assert!(s.items().unwrap().contains_key(&id));
    }
}

#[test]
fn reset_create_and_recover_lost_pair() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    let mut s = Service::new(load(root));
    let old = create(&mut s.store);
    let login = root.join("collection/login.mx");
    let key = root.join("keys/login.key");
    let saved = fs::read(&key).unwrap();
    assert_eq!(s.handle(&local("prefs"), "secret.reset", &json!({})).0, 0);
    assert!(!login.exists() && !key.exists());
    let stamp = archived_stamp(root);
    assert!(fs::read(root.join(format!("keys/login.key.lost-{stamp}"))).unwrap() == saved);
    let new = create(&mut s.store);
    assert!(saved != fs::read(&key).unwrap());
    drop(s);
    recover_archive(root, &old);
    assert!(load(root).items().unwrap().contains_key(&new));
}

#[test]
fn missing_store_reuses_key_and_refuses_unusable_key() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    let mut s = load(root);
    let old = create(&mut s);
    drop(s);
    let login = root.join("collection/login.mx");
    let key = root.join("keys/login.key");
    let saved = fs::read(&key).unwrap();
    let backup = root.join("old");
    let disk = disk::Disk::new(root.join("collection"), root.join("keys")).unwrap();
    let check = key_check(root);
    let proposed = crate::crypto::Key::default();
    assert_eq!(disk.key_write(&proposed), Err(Error::Busy));
    check();
    let original = fs::read(&login).unwrap();
    assert_eq!(disk.save(b"replacement", false), Err(Error::Busy));
    check();
    assert!(fs::read(&login).unwrap() == original);
    drop(disk);
    fs::rename(&login, &backup).unwrap();
    create(&mut load(root));
    assert!(fs::read(&key).unwrap() == saved);
    fs::rename(&backup, &login).unwrap();
    assert!(load(root).items().unwrap().contains_key(&old));
    fs::remove_file(&login).unwrap();
    fs::write(&key, [1; 31]).unwrap();
    let mut s = load(root);
    assert!(matches!(
        items::mutate(&mut s, "secret.item.create", &body()),
        Err(Error::KeyMissing)
    ));
    assert!(fs::read(&key).unwrap() == [1; 31] && !login.exists());
    fs::remove_file(&key).unwrap();
    symlink(root.join("missing"), &key).unwrap();
    assert!(matches!(
        items::mutate(&mut s, "secret.item.create", &body()),
        Err(Error::KeyMissing)
    ));
    assert!(key.is_symlink() && !login.exists());
}

#[tokio::test]
async fn passphrase_reset_archives_leftovers_and_rejects_links_before_moving() {
    for invalid in [false, true] {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        let mut s = load(root);
        create(&mut s);
        let key = root.join("keys/login.key");
        let check = key_check(root);
        disk::FAIL_MOVE_AT.with(|n| n.set(1));
        s.change_protection(Some(pass(1))).await.unwrap();
        check();
        if invalid {
            fs::rename(&key, root.join("keys/login.key.lost-1")).unwrap();
            symlink(root.join("missing"), &key).unwrap();
            assert_eq!(s.reset(), Err(Error::Unsafe));
            check();
            assert!(key.is_symlink() && root.join("collection/login.mx").exists());
            fs::remove_file(&key).unwrap();
            fs::write(&key, [1; 7]).unwrap();
        }
        let leftover = fs::read(&key).unwrap();
        s.reset().unwrap();
        assert!(!key.exists());
        let stamp = archived_stamp(root);
        assert!(fs::read(root.join(format!("keys/login.key.lost-{stamp}"))).unwrap() == leftover);
        create(&mut s);
        assert!(fs::read(key).unwrap() != leftover);
    }
}

#[tokio::test]
async fn disable_retries_after_failed_cleanup_and_failed_save() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    let mut s = load(root);
    let id = create(&mut s);
    let key = root.join("keys/login.key");
    let old = fs::read(&key).unwrap();
    let check = key_check(root);
    disk::FAIL_MOVE_AT.with(|n| n.set(1));
    s.change_protection(Some(pass(1))).await.unwrap();
    check();
    disk::FAIL_MOVE_AT.with(|n| n.set(1));
    assert_eq!(s.change_protection(None).await, Err(Error::Io));
    check();
    assert!(key.exists());
    fs::hard_link(&key, root.join("extra")).unwrap();
    let pending = root.join("collection/login.mx.pending");
    fs::create_dir(&pending).unwrap();
    assert_eq!(s.change_protection(None).await, Err(Error::Unsafe));
    check();
    let installed = key_check(root);
    let failed = fs::read(&key).unwrap();
    assert!(failed != old);
    fs::remove_dir(pending).unwrap();
    s.change_protection(None).await.unwrap();
    assert!(fs::read(key).unwrap() != failed);
    installed();
    drop(s);
    assert!(load(root).items().unwrap().contains_key(&id));
}

#[tokio::test]
async fn protection_sync_failures_lock_and_stop_at_each_rename() {
    for (op, step) in [("enable", 1), ("change", 1), ("disable", 1), ("disable", 2)] {
        let tmp = tempfile::tempdir().unwrap();
        let mut s = load(tmp.path());
        let id = create(&mut s);
        let check = key_check(tmp.path());
        if op != "enable" {
            s.change_protection(Some(pass(1))).await.unwrap();
        }
        disk::FAIL_SYNC_AT.with(|n| n.set(step));
        let result = s
            .change_protection((op != "disable").then(|| pass(2)))
            .await;
        assert_eq!(result, Err(Error::DirectorySync));
        check();
        let installed = key_check(tmp.path());
        assert!(s.fatal() && s.open.is_none());
        drop(s);
        let mut reopened = load(tmp.path());
        if step == 1 {
            reopened
                .unlock_passphrase(pass(if op == "disable" { 1 } else { 2 }))
                .await
                .unwrap();
        }
        installed();
        assert!(reopened.items().unwrap().contains_key(&id));
    }
}

#[test]
fn prune_unsafe_old_segments_without_following_links() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    drop(load(root));
    let dir = root.join("collection/history");
    let linked = dir.join("linked.jsonl");
    let public = dir.join("public.jsonl");
    let target = root.join("target");
    for path in [&linked, &public, &target] {
        disk::private(path, true)
            .unwrap()
            .set_modified(std::time::UNIX_EPOCH)
            .unwrap();
    }
    fs::hard_link(&linked, root.join("extra")).unwrap();
    fs::set_permissions(&public, fs::Permissions::from_mode(0o644)).unwrap();
    let link = dir.join("link.jsonl");
    symlink(&target, &link).unwrap();
    let s = load(root);
    assert_eq!(s.history.status(), "ok");
    assert!(!public.exists() && !linked.exists());
    assert!(target.exists() && link.is_symlink() && root.join("extra").exists());
}

#[test]
fn duplicate_delete_once_and_bounded_registered_caller() {
    let tmp = tempfile::tempdir().unwrap();
    let mut s = Service::new(load(tmp.path()));
    let id = create(&mut s.store);
    let request = json!({"ids":[id,id],"from":"forged"});
    call(&mut s, "secret.item.delete", request);
    assert!(s.store.items().unwrap().is_empty());
    assert_eq!(s.store.generation(), 2);
    assert_eq!(s.events[0].1["ids"], json!([id]));
    let name = "a".repeat(127);
    let long = format!("{name}éxxx");
    s.handle(&local(&long), "secret.props.get", &json!({}));
    let rows = call(&mut s, "secret.history", json!({"limit":2}));
    assert_eq!(rows["rows"][0]["data"]["principal"]["from"], "app");
    assert_eq!(rows["rows"][1]["data"]["principal"]["from"], name);
}

#[tokio::test]
async fn history_outage_preserves_startup_reads_commits_and_lifecycle() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    let dir = root.join("collection");
    disk::directory(&dir).unwrap();
    let blocked = dir.join("history");
    fs::write(&blocked, []).unwrap();
    let mut s = Service::new(load(root));
    assert_eq!(
        call(&mut s, "secret.props.get", json!({}))["history"],
        "degraded"
    );
    let unavailable = call(&mut s, "secret.history", json!({}));
    assert_eq!(unavailable, json!({"rows":[],"history":"degraded"}));
    let id = call(&mut s, "secret.item.create", body())["id"].clone();
    let check = key_check(root);
    drop(s);
    let mut s = Service::new(load(root));
    assert!(
        call(&mut s, "secret.item.get", json!({"ids":[id]}))["items"][0]["secret"]
            == "c3ludGhldGlj"
    );
    s.store.change_protection(Some(pass(1))).await.unwrap();
    s.store.lock();
    assert_eq!(
        s.store.unlock_passphrase(pass(2)).await,
        Err(Error::WrongPassphrase)
    );
    check();
    s.store.unlock_passphrase(pass(1)).await.unwrap();
    assert!(s.store.items().unwrap().contains_key(id.as_str().unwrap()));
    fs::remove_file(&blocked).unwrap();
    assert_eq!(call(&mut s, "secret.props.get", json!({}))["history"], "ok");
    let rows = call(&mut s, "secret.history", json!({}));
    assert_eq!(rows["rows"][0]["kind"], "gap");
    assert_eq!(rows["rows"][0]["data"]["reason"], "write_failure");
    assert_eq!(rows["rows"][1]["data"]["verb"], "secret.props.get");
    assert!(s.events.iter().any(|(_, v)| v["history"] == "ok"));
    fs::rename(&blocked, dir.join("saved")).unwrap();
    fs::write(&blocked, []).unwrap();
    call(&mut s, "secret.item.delete", json!({"ids":[id]}));
    assert!(s.store.items().unwrap().is_empty());
    assert_eq!(s.events.last().unwrap().1["history"], "degraded");
    check();
}

#[tokio::test]
async fn obsolete_key_cleanup_retries_after_successful_unlock() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    let mut s = load(root);
    let id = create(&mut s);
    let key = root.join("keys/login.key");
    let check = key_check(root);
    disk::FAIL_MOVE_AT.with(|n| n.set(1));
    s.change_protection(Some(pass(1))).await.unwrap();
    check();
    assert!(key.exists());
    let mut service = Service::new(s);
    let props = call(&mut service, "secret.props.get", json!({}));
    assert_eq!(props["old_keys"], 0);
    assert_eq!(props["key_move"], "refused");
    disk::FAIL_MOVE_AT.with(|n| n.set(1));
    drop(service);
    let mut s = load(root);
    s.unlock_passphrase(pass(1)).await.unwrap();
    check();
    assert!(key.exists() && s.items().unwrap().contains_key(&id));
    assert!(s.move_refused);
    s.lock();
    s.unlock_passphrase(pass(1)).await.unwrap();
    check();
    assert!(!key.exists());
    let mut service = Service::new(s);
    let props = call(&mut service, "secret.props.get", json!({}));
    assert_eq!(props["old_keys"], 1);
    assert_eq!(props["key_move"], "ok");
    let name = root.join("keys/login.key.lost-42");
    symlink(root.join("collection/login.mx"), &name).unwrap();
    service.store.reset().unwrap();
    create(&mut service.store);
    service.store.reset().unwrap();
    let props = call(&mut service, "secret.props.get", json!({}));
    assert_eq!(props["old_keys"], 2);
}

#[test]
fn directory_sync_failure_is_fatal_after_every_rename() {
    for (existing, reset, step) in [
        (false, false, 1),
        (false, false, 2),
        (true, false, 1),
        (true, true, 1),
        (true, true, 2),
    ] {
        let tmp = tempfile::tempdir().unwrap();
        let mut s = Service::new(load(tmp.path()));
        if existing {
            create(&mut s.store);
        }
        let check = key_check(tmp.path());
        disk::FAIL_SYNC_AT.with(|n| n.set(step));
        let reply = if reset {
            s.handle(&local("prefs"), "secret.reset", &json!({}))
        } else {
            s.handle(&local("app"), "secret.item.create", &body())
        };
        check();
        assert_eq!(reply.1["error"], "directory_sync");
        assert!(s.store.fatal() && s.store.open.is_none());
        assert_eq!(s.store.unlock_key(), Err(Error::DirectorySync));
        if !reset && (existing || step == 2) {
            drop(s);
            assert_eq!(load(tmp.path()).state(), "unlocked");
        }
    }
}

#[test]
fn startup_discards_pending_key_only() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    let id = create(&mut load(root));
    let pending = root.join("keys/login.key.pending");
    disk::private(&pending, true).unwrap();
    let other = ["keys", "collection"].map(|d| root.join(d).join("login.pending"));
    for file in &other {
        disk::private(file, true).unwrap();
    }
    assert!(load(root).items().unwrap().contains_key(&id));
    assert!(!pending.exists());
    assert!(other.iter().all(|p| p.exists()));
}

#[test]
fn external_store_or_key_change_refuses_write_without_overwrite() {
    for path in ["collection/login.mx", "keys/login.key"] {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        let mut s = Service::new(load(root));
        let id = create(&mut s.store);
        let path = root.join(path);
        let original = fs::read(&path).unwrap();
        let mut bytes = original.clone();
        *bytes.last_mut().unwrap() ^= 1;
        fs::write(&path, bytes).unwrap();
        let snapshot = || {
            (
                fs::read(root.join("collection/login.mx")).unwrap(),
                fs::read(root.join("keys/login.key")).unwrap(),
            )
        };
        let before = snapshot();
        let check = key_check(root);
        let (_, reply) = s.handle(&local("app"), "secret.item.create", &body());
        assert_eq!(reply["error"], "changed");
        assert!(reply["hint"].as_str().unwrap().contains("secret.unlock"));
        assert_eq!(s.store.state(), "changed");
        assert_eq!(s.events.last().unwrap().1["item_count"], 0);
        check();
        assert!(s.store.open.is_none() && snapshot() == before);
        fs::write(path, original).unwrap();
        let reply = call(&mut s, "secret.unlock", json!({"ids":[id]}));
        assert_eq!(reply["unlocked"], json!([id]));
    }
}

#[test]
fn open_store_refuses_unprivileged_reset_and_hides_agent_labels() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    let mut s = Service::new(load(root));
    let id = create(&mut s.store);
    let before = fs::read(root.join("collection/login.mx")).unwrap();
    let key = fs::read(root.join("keys/login.key")).unwrap();
    for name in ["app", "mcp-123-abcd", "portald", "portald-secrets"] {
        assert_eq!(
            s.handle(&local(name), "secret.reset", &json!({})).1["error"],
            "forbidden"
        );
    }
    assert!(s.store.open.is_some());
    assert!(before == fs::read(root.join("collection/login.mx")).unwrap());
    assert!(key == fs::read(root.join("keys/login.key")).unwrap());
    let request = json!({"id":id});
    assert!(call(&mut s, "secret.item.info", request.clone())["label"] == "sentinel-label");
    for name in ["mcp-123-abcd", "mcp-s-example-abcd"] {
        let (rc, info) = s.handle(&local(name), "secret.item.info", &request);
        assert_eq!(rc, 0);
        assert!(info["label"] == "" && info["locked"] == false);
    }
}
