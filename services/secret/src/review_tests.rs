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
    assert_eq!(s.state(), "unsafe_permissions");
    assert_eq!(s.unlock_key(), Err(Error::Unsafe));
    mode(0o700);
    s.unlock_key().unwrap();
    assert!(s.items().unwrap().contains_key(&id));
}

#[test]
fn unreadable_key_or_uncertain_archive_preserves_spare() {
    for case in ["key", "permissions", "malformed", "unrelated"] {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        create(&mut load(root));
        let disk = disk::Disk::new(root.join("collection"), root.join("keys")).unwrap();
        let lost = disk.dir.join("login.mx.lost-1");
        let key = disk.key_dir.join("login.key");
        match case {
            "key" => fs::write(&key, [0; 7]).unwrap(),
            "permissions" => {
                fs::copy(disk.dir.join("login.mx"), &lost).unwrap();
                fs::set_permissions(&lost, fs::Permissions::from_mode(0o644)).unwrap();
            }
            "malformed" => {
                disk::private(&lost, true).unwrap();
            }
            _ => {
                let other = tempfile::tempdir().unwrap();
                create(&mut load(other.path()));
                fs::copy(other.path().join("collection/login.mx"), &lost).unwrap();
            }
        }
        let original = fs::read(&key).unwrap();
        disk.key_remove().unwrap();
        assert!(!key.exists() && !disk.key_dir.join("login.key.lost-1").exists());
        let spare = fs::read_dir(&disk.key_dir)
            .unwrap()
            .next()
            .unwrap()
            .unwrap()
            .path();
        assert!(fs::read(spare).unwrap() == original);
    }
}

#[tokio::test]
async fn paired_and_passphrase_archives_allow_unlink() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    let mut s = load(root);
    create(&mut s);
    s.reset().unwrap();
    let stamp = archived_stamp(root);
    let archived = root.join(format!("keys/login.key.lost-{stamp}"));
    let original = fs::read(&archived).unwrap();
    create(&mut s);
    let lost = root.join("collection/login.mx.lost-1");
    disk::private(&lost, true).unwrap();
    fs::write(lost, b"MXSECRET\x01\x00\x01").unwrap();
    s.change_protection(Some(pass(1))).await.unwrap();
    assert_eq!(fs::read_dir(root.join("keys")).unwrap().count(), 1);
    assert!(fs::read(archived).unwrap() == original);
}

#[tokio::test]
async fn archive_failure_preserves_commits_and_refuses_disable() {
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path();
    let mut s = load(dir);
    let id = create(&mut s);
    let login = dir.join("collection/login.mx");
    fs::copy(&login, dir.join("collection/login.mx.lost-1")).unwrap();
    disk::FAIL_SYNC_AT.with(|n| n.set(2));
    s.change_protection(Some(pass(1))).await.unwrap();
    let committed = fs::read(&login).unwrap();
    s.lock();
    disk::FAIL_SYNC_AT.with(|n| n.set(1));
    s.unlock_passphrase(pass(1)).await.unwrap();
    assert!(s.items().unwrap().contains_key(&id));
    disk::FAIL_REMOVE.with(|f| f.set(true));
    assert_eq!(s.change_protection(None).await, Err(Error::Io));
    assert!(s.items().unwrap().contains_key(&id));
    disk::FAIL_SYNC_AT.with(|n| n.set(1));
    assert_eq!(s.change_protection(None).await, Err(Error::DirectorySync));
    assert!(dir.join("keys/login.key").exists() && fs::read(login).unwrap() == committed);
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
    let original = fs::read(&login).unwrap();
    assert_eq!(disk.save(b"replacement", false), Err(Error::Busy));
    assert!(fs::read(&login).unwrap() == original);
    drop(disk);
    fs::rename(&login, &backup).unwrap();
    // A matching wrap alone is insufficient. The body must authenticate.
    let damaged = root.join("collection/login.mx.lost-1");
    fs::copy(&backup, &damaged).unwrap();
    let mut bytes = original;
    *bytes.last_mut().unwrap() ^= 1;
    fs::write(damaged, bytes).unwrap();
    let other = tempfile::tempdir().unwrap();
    create(&mut load(other.path()));
    fs::copy(
        other.path().join("collection/login.mx"),
        root.join("collection/login.mx.lost-2"),
    )
    .unwrap();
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
        disk::FAIL_REMOVE.with(|f| f.set(true));
        s.change_protection(Some(pass(1))).await.unwrap();
        if invalid {
            fs::remove_file(&key).unwrap();
            symlink(root.join("missing"), &key).unwrap();
            assert_eq!(s.reset(), Err(Error::Unsafe));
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
    disk::FAIL_REMOVE.with(|f| f.set(true));
    s.change_protection(Some(pass(1))).await.unwrap();
    assert!(key.exists());
    fs::hard_link(&key, root.join("extra")).unwrap();
    let pending = root.join("collection/login.mx.pending");
    fs::create_dir(&pending).unwrap();
    assert_eq!(s.change_protection(None).await, Err(Error::Unsafe));
    let failed = fs::read(&key).unwrap();
    assert!(failed != old);
    fs::remove_dir(pending).unwrap();
    s.change_protection(None).await.unwrap();
    assert!(fs::read(key).unwrap() != failed);
    drop(s);
    assert!(load(root).items().unwrap().contains_key(&id));
}

#[tokio::test]
async fn protection_sync_failures_lock_and_stop_at_each_rename() {
    for (op, step) in [("enable", 1), ("change", 1), ("disable", 1), ("disable", 2)] {
        let tmp = tempfile::tempdir().unwrap();
        let mut s = load(tmp.path());
        let id = create(&mut s);
        if op != "enable" {
            s.change_protection(Some(pass(1))).await.unwrap();
        }
        disk::FAIL_SYNC_AT.with(|n| n.set(step));
        let result = s
            .change_protection((op != "disable").then(|| pass(2)))
            .await;
        assert_eq!(result, Err(Error::DirectorySync));
        assert!(s.fatal() && s.open.is_none());
        drop(s);
        let mut reopened = load(tmp.path());
        if step == 1 {
            reopened
                .unlock_passphrase(pass(if op == "disable" { 1 } else { 2 }))
                .await
                .unwrap();
        }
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
    disk::FAIL_REMOVE.with(|f| f.set(true));
    s.change_protection(Some(pass(1))).await.unwrap();
    assert!(key.exists());
    disk::FAIL_REMOVE.with(|f| f.set(true));
    drop(s);
    let mut s = load(root);
    s.unlock_passphrase(pass(1)).await.unwrap();
    assert!(key.exists() && s.items().unwrap().contains_key(&id));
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
