// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright 2026 Mark Constable <mc@mixviu.ai>
use crate::{
    Error, disk, items,
    service::Service,
    service_tests::{call, local},
    tests::*,
};
use serde_json::json;
use std::{fs, os::unix::fs::symlink};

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
    let stamp = fs::read_dir(root.join("collection"))
        .unwrap()
        .find_map(|entry| {
            entry
                .unwrap()
                .file_name()
                .to_str()?
                .strip_prefix("login.mx.lost-")
                .map(str::to_owned)
        })
        .unwrap();
    let new = create(&mut s.store);
    assert!(saved != fs::read(&key).unwrap());
    drop(s);
    let archive = tempfile::tempdir().unwrap();
    let dest = archive.path();
    drop(load(dest));
    disk::directory(&dest.join("keys")).unwrap();
    fs::rename(
        root.join(format!("keys/login.key.lost-{stamp}")),
        dest.join("keys/login.key"),
    )
    .unwrap();
    fs::rename(
        root.join(format!("collection/login.mx.lost-{stamp}")),
        dest.join("collection/login.mx"),
    )
    .unwrap();
    assert!(load(dest).items().unwrap().contains_key(&old));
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
    let proposed = crate::crypto::Key::default();
    assert_eq!(disk.key_write(&proposed), Err(Error::Busy));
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
}

#[tokio::test]
async fn obsolete_key_cleanup_retries_after_successful_unlock() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    let mut s = load(root);
    let id = create(&mut s);
    let key = root.join("keys/login.key");
    let extra = root.join("extra");
    disk::FAIL_REMOVE.with(|f| f.set(true));
    s.change_protection(Some(pass(1))).await.unwrap();
    assert!(key.exists());
    // The private-file check refuses to unlink a multiply linked file.
    fs::hard_link(&key, &extra).unwrap();
    drop(s);
    let mut s = load(root);
    s.unlock_passphrase(pass(1)).await.unwrap();
    assert!(key.exists() && s.items().unwrap().contains_key(&id));
    fs::remove_file(extra).unwrap();
    s.lock();
    s.unlock_passphrase(pass(1)).await.unwrap();
    assert!(!key.exists());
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
        disk::FAIL_SYNC_AT.with(|n| n.set(step));
        let reply = if reset {
            s.handle(&local("prefs"), "secret.reset", &json!({}))
        } else {
            s.handle(&local("app"), "secret.item.create", &body())
        };
        assert_eq!(reply.1["error"], "directory_sync");
        assert!(s.store.fatal() && s.store.open.is_none());
        assert_eq!(s.store.unlock_key(), Err(Error::DirectorySync));
    }
}

#[test]
fn startup_discards_pending_key_only() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    let id = create(&mut load(root));
    let pending = root.join("keys/login.key.pending");
    disk::private(&pending, true).unwrap();
    assert!(load(root).items().unwrap().contains_key(&id));
    assert!(!pending.exists());
}

#[test]
fn external_store_or_key_change_refuses_write_without_overwrite() {
    for (path, expected) in [
        ("collection/login.mx", Error::Tampered),
        ("keys/login.key", Error::KeyMissing),
    ] {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        let mut s = load(root);
        create(&mut s);
        let path = root.join(path);
        let mut bytes = fs::read(&path).unwrap();
        *bytes.last_mut().unwrap() ^= 1;
        fs::write(&path, bytes).unwrap();
        let snapshot = || {
            (
                fs::read(root.join("collection/login.mx")).unwrap(),
                fs::read(root.join("keys/login.key")).unwrap(),
            )
        };
        let before = snapshot();
        assert_eq!(
            items::mutate(&mut s, "secret.item.create", &body()).unwrap_err(),
            expected
        );
        assert!(s.open.is_none() && snapshot() == before);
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
    for name in ["app", "mcp-123-abcd", "portald"] {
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
