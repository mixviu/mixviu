// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright 2026 Mark Constable <mc@mixviu.ai>
use serde_json::json;
use settings::*;
use settingsd::{authority::Authority, store::Store};
use std::collections::BTreeMap;

fn binding() -> Binding {
    Binding {
        instance: "fixture".into(),
        profile: "default".into(),
    }
}
fn authority(dir: &std::path::Path) -> Authority {
    let (store, data) = Store::create(dir, binding(), default_values()).unwrap();
    Authority::new(store, data).unwrap()
}
/// A profile on today's default Mono scheme, omitted from sparse values.
fn default_values() -> registry::Values {
    registry::Values::new()
}
fn effective(values: &registry::Values, path: &str) -> serde_json::Value {
    registry::effective(values, path).unwrap_or_default()
}
fn described<'a>(described: &'a serde_json::Value, path: &str) -> Option<&'a serde_json::Value> {
    described["keys"]
        .as_array()?
        .iter()
        .find(|entry| entry["path"] == path)
}
fn request(authority: &Authority, id: &str, mode: &str) -> ApplyRequest {
    ApplyRequest {
        binding: binding(),
        expected_incarnation: authority.accepted.incarnation.clone(),
        expected_revision: authority.accepted.revision,
        operation_id: id.into(),
        changes: BTreeMap::from([("appearance.mode".into(), json!(mode))]),
        reset: vec![],
        request_digest: None,
    }
}

const EDGE: &str = "shell.edges.top.mode";
const LIGHT: &str = "ced.editor.light";

fn pilot_request(key: &str) -> import::ImportRequest {
    let (group, source, value) = match key {
        EDGE => ("panel_modes", "scenes.modes", json!("pinned")),
        LIGHT => ("ced_light", "ced.session", json!(true)),
        _ => unreachable!(),
    };
    let mut seed = import::ImportRequest {
        binding: binding(),
        group: group.into(),
        source: source.into(),
        changes: BTreeMap::from([(key.into(), value)]),
        seed_ambiguous: Default::default(),
        copy_to_profile: false,
    };
    if key == LIGHT {
        seed.seed_ambiguous.insert(key.into());
    }
    seed
}

#[test]
fn oversized_import_names_leave_the_store_unchanged_and_allow_retry() {
    let dir = tempfile::tempdir().unwrap();
    let mut state = authority(dir.path());
    let primary = dir.path().join("desktop.conf.mix");
    let before = std::fs::read(&primary).unwrap();
    let long = "x".repeat(registry::MAX_KEY_BYTES + 1);
    let mut group = pilot_request(EDGE);
    group.group = "x".repeat(65);
    let mut source = pilot_request(EDGE);
    source.source = long.clone();
    let mut batch = pilot_request(EDGE);
    batch.changes = (0..registry::MAX_BATCH)
        .map(|i| (format!("{long}{i}"), json!("hidden")))
        .collect();
    for (input, limit) in [(batch, "274"), (source, "274"), (group, "64")] {
        let error = state.import(input).unwrap_err();
        assert_eq!(error["status"], "validation_failed");
        assert!(error["hint"].as_str().unwrap().contains(limit));
        assert!(state.accepted.values.is_empty());
        assert_eq!(std::fs::read(&primary).unwrap(), before);
    }
    let result = state.import(pilot_request(EDGE)).unwrap();
    assert_eq!(result["marker"]["imported"], json!([EDGE]));
}

#[test]
fn oversized_reset_selector_cannot_become_a_claim() {
    let dir = tempfile::tempdir().unwrap();
    let mut state = authority(dir.path());
    let mut reset = request(&state, "long-reset", "dark");
    reset.changes.clear();
    let segment = "a".repeat(registry::MAX_KEY_BYTES);
    reset.reset = vec!["ced.*".into(), format!("shell.edges.{segment}.*")];
    let error = state.apply(reset).unwrap_err();
    assert_eq!(error["status"], "validation_failed");
    assert!(error["hint"].as_str().unwrap().contains("274"));
    assert!(state.accepted.values.is_empty());
}

#[test]
fn pilot_imports_only_accept_their_source_and_replay_the_first_seed() {
    let dir = tempfile::tempdir().unwrap();
    let mut state = authority(dir.path());
    for key in [EDGE, LIGHT] {
        let mut wrong = pilot_request(key);
        wrong.source = "other".into();
        let error = state.import(wrong).unwrap_err();
        assert_eq!(error["status"], "validation_failed");
        let first = state.import(pilot_request(key)).unwrap();
        assert_eq!(first["marker"]["imported"], json!([key]));
        let mut retry = pilot_request(key);
        assert_eq!(state.accepted.values[key], retry.changes[key]);
        retry.changes.clear();
        retry.seed_ambiguous.clear();
        assert_eq!(state.import(retry).unwrap(), first);
    }
}

#[test]
fn pilot_imports_keep_choices_defaults_and_resets_after_reopen() {
    for (changes, reset) in [
        (json!({(EDGE):"hidden", (LIGHT):true}), vec![]),
        (json!({(EDGE):null, (LIGHT):false}), vec![]),
        (json!({}), vec![EDGE, LIGHT]),
        (json!({}), vec!["shell.*", "ced.*"]),
    ] {
        let dir = tempfile::tempdir().unwrap();
        let mut state = authority(dir.path());
        let mut edit = request(&state, "before-import", "dark");
        edit.changes = serde_json::from_value(changes).unwrap();
        edit.reset = reset.into_iter().map(String::from).collect();
        state.apply(edit).unwrap();
        drop(state);

        let (store, accepted) = Store::open(dir.path(), &binding()).unwrap();
        let mut state = Authority::new(store, accepted).unwrap();
        for key in [EDGE, LIGHT] {
            let mut seed = pilot_request(key);
            let pending = format!("state.imported.{}", seed.group);
            assert_eq!(state.accepted.values[&pending]["state"], "pending");
            let before = state.accepted.values.get(key).cloned();
            if key == LIGHT && before.is_some() {
                seed.changes.insert(key.into(), json!(false));
            }
            let result = state.import(seed).unwrap();
            assert_eq!(result["marker"]["kept"], json!([key]));
            assert_eq!(state.accepted.values.get(key), before.as_ref());
        }
    }
}

#[test]
fn pilot_ced_light_requires_explicit_opt_in() {
    let dir = tempfile::tempdir().unwrap();
    let mut state = authority(dir.path());
    let mut seed = pilot_request(LIGHT);
    seed.seed_ambiguous.clear();
    let result = state.import(seed).unwrap();
    let refusal = &result["marker"]["refused"][LIGHT];
    assert_eq!(refusal["code"], "ambiguous_requires_opt_in");
    assert!(refusal["hint"].as_str().unwrap().contains("seed_ambiguous"));
    assert!(!state.accepted.values.contains_key(LIGHT));
}

#[test]
fn unused_design_context_is_refused_before_profile_write() {
    let dir = tempfile::tempdir().unwrap();
    let mut state = authority(dir.path());
    let good = design::EMBEDDED_DEFAULT_SOURCE;
    let needle = "when: { scheme: \"forest\", mode: \"light\" },";
    assert_eq!(good.matches(needle).count(), 1);
    let (before_source, after) = good.split_once(needle).unwrap();
    let pairs = "semantics: {\n          pairs: {";
    assert!(after.find(pairs).unwrap() < after.find("when:").unwrap());
    let bad = format!("{before_source}{needle}{}", after.replacen(pairs, &format!("{pairs} base: {{ surface: \"palette.background.1\", foreground: \"missing.write-control\" }},"), 1));
    let before = std::fs::read(dir.path().join("desktop.conf.mix")).unwrap();
    let revision = state.accepted.revision;
    let mut edit = request(&state, "invalid-context-source", "dark");
    edit.changes.insert("appearance.source".into(), json!(bad));
    assert!(state.validate(&edit).is_err());
    assert!(state.apply(edit).is_err());
    assert_eq!(state.accepted.revision, revision);
    assert_eq!(
        std::fs::read(dir.path().join("desktop.conf.mix")).unwrap(),
        before
    );
    let mut valid = request(&state, "valid-context-source", "dark");
    valid
        .changes
        .insert("appearance.source".into(), json!(good));
    assert!(state.apply(valid).is_ok(), "valid-source negative control");
    assert_ne!(state.accepted.revision, revision);
}

#[test]
fn retired_top_panel_writes_are_described_and_refused_atomically() {
    let dir = tempfile::tempdir().unwrap();
    let mut state = authority(dir.path());
    let catalogue = settingsd::service::dispatch(&mut state, "settings.describe", "{}").unwrap();
    for key in [
        "shell.panels.<panel>.enabled",
        "shell.panels.<panel>.edge",
        "shell.panels.<panel>.opacity",
    ] {
        assert_eq!(
            described(&catalogue, key).unwrap()["inactive_captures"]["top"]["write"],
            "refused"
        );
    }
    let before = state.accepted.values.clone();
    let revision = state.accepted.revision;
    for (key, value) in [
        ("shell.panels.top.enabled", json!(true)),
        ("shell.panels.top.edge", json!("bottom")),
        ("shell.panels.top.opacity", json!(0.5)),
        ("shell.panels.top.enabled", serde_json::Value::Null),
    ] {
        let mut edit = request(&state, "dead-panel-write", "light");
        edit.changes.insert(key.into(), value);
        assert_eq!(
            state.validate(&edit).unwrap_err()["diagnostics"][0]["code"],
            "retired_key"
        );
        assert_eq!(
            state.apply(edit).unwrap_err()["diagnostics"][0]["code"],
            "retired_key"
        );
        assert_eq!(state.accepted.values, before);
        assert_eq!(state.accepted.revision, revision);
    }
    for reset in ["shell.panels.top.enabled", "shell.panels.top.*"] {
        let mut edit = request(&state, "dead-panel-reset", "light");
        edit.reset.push(reset.into());
        assert_eq!(
            state.validate(&edit).unwrap_err()["diagnostics"][0]["code"],
            "retired_key"
        );
        assert_eq!(
            state.apply(edit).unwrap_err()["diagnostics"][0]["code"],
            "retired_key"
        );
        assert_eq!(state.accepted.values, before);
        assert_eq!(state.accepted.revision, revision);
    }
}

fn historical_panel_values() -> registry::Values {
    registry::Values::from([
        ("shell.panels.top.enabled".into(), json!(true)),
        ("shell.panels.top.edge".into(), json!("bottom")),
        ("shell.panels.top.opacity".into(), json!(0.4)),
        ("shell.panels.bottom.enabled".into(), json!(false)),
        ("appearance.scheme".into(), json!("studio")),
    ])
}

#[test]
fn broad_and_global_resets_skip_retired_values_without_resurrection() {
    for (index, reset) in ["shell.panels.*", "shell.*", "*"].into_iter().enumerate() {
        let dir = tempfile::tempdir().unwrap();
        let (store, data) =
            Store::create(dir.path(), binding(), historical_panel_values()).unwrap();
        let mut state = Authority::new(store, data).unwrap();
        let old: registry::Values = state
            .accepted
            .values
            .iter()
            .filter(|(k, _)| registry::retired_panel_key(k))
            .map(|(k, v)| (k.clone(), v.clone()))
            .collect();
        let mut edit = request(&state, &format!("broad-{index}"), "light");
        edit.changes.clear();
        edit.reset = vec![reset.into()];
        state.validate(&edit).unwrap();
        settingsd::service::dispatch(
            &mut state,
            "settings.reset",
            &serde_json::to_string(&edit).unwrap(),
        )
        .unwrap();
        for (key, value) in old {
            assert_eq!(state.accepted.values[&key], value);
        }
        assert!(
            !state
                .accepted
                .values
                .contains_key("shell.panels.bottom.enabled")
        );
        assert!(
            !state
                .accepted
                .values
                .contains_key("shell.panels.top.autohide")
        );
        drop(state);
        let (store, data) = Store::open(dir.path(), &binding()).unwrap();
        let mut state = Authority::new(store, data).unwrap();
        let benign = request(&state, "after-reset", "light");
        state.apply(benign).unwrap();
    }
    let dir = tempfile::tempdir().unwrap();
    let mut state = authority(dir.path());
    let mut edit = request(&state, "empty-global", "light");
    edit.changes.clear();
    edit.reset = vec!["*".into()];
    state.apply(edit).unwrap();
    assert!(
        !state
            .accepted
            .values
            .keys()
            .any(|k| registry::retired_panel_key(k))
    );
}

#[test]
fn historical_panel_values_survive_seed_cache_recovery_and_receipt_replay() {
    let dir = tempfile::tempdir().unwrap();
    let (mut store, initial) =
        Store::create(dir.path(), binding(), historical_panel_values()).unwrap();
    let mut old = ApplyRequest {
        binding: binding(),
        expected_incarnation: initial.incarnation.clone(),
        expected_revision: initial.revision,
        operation_id: "old-panel-save".into(),
        changes: BTreeMap::from([("shell.panels.top.opacity".into(), json!(0.4))]),
        reset: vec![],
        request_digest: None,
    };
    let mut accepted = initial.clone();
    accepted.revision = Revision(2);
    accepted.receipts.push(Receipt {
        operation_id: old.operation_id.clone(),
        request_digest: old.digest().unwrap(),
        incarnation: accepted.incarnation.clone(),
        revision: accepted.revision,
        outcome: Outcome::Changed,
    });
    accepted.seal().unwrap();
    store.commit(&initial, &accepted).unwrap();
    drop(store);
    // Seed/open restores sealed state directly, never as an apply batch.
    let (store, data) = Store::seed(dir.path(), binding(), true).unwrap();
    assert_eq!(data.values, initial.values);
    let cache = settingsd::mirror::Cache::of(&data, "source").unwrap();
    let mut mirror = Authority::mirror(&cache).unwrap();
    assert_eq!(mirror.accepted.values, data.values);
    let mut state = Authority::new(store, data).unwrap();
    assert_eq!(state.apply(old.clone()).unwrap()["replayed"], true);
    old.operation_id = "new-panel-save".into();
    old.expected_revision = state.accepted.revision;
    assert_eq!(
        state.apply(old).unwrap_err()["diagnostics"][0]["code"],
        "retired_key"
    );
    let restored_snapshot = state.snapshot_v3().unwrap().expand().unwrap();
    assert_eq!(restored_snapshot.values, state.accepted.values);
    let benign = request(&state, "after-upgrade", "light");
    state.validate(&benign).unwrap();
    state.apply(benign).unwrap();
    mirror
        .adopt(
            &settingsd::mirror::Cache::of(&state.accepted, "source").unwrap(),
            &Default::default(),
        )
        .unwrap();
    assert_eq!(mirror.accepted.values, state.accepted.values);
    drop(state);
    std::fs::write(dir.path().join("desktop.conf.mix"), "{ interrupted").unwrap();
    let (store, data) = Store::open(dir.path(), &binding()).unwrap();
    assert!(store.restored);
    assert_eq!(data.values["shell.panels.top.opacity"], json!(0.4));
    let mut state = Authority::new(store, data).unwrap();
    let benign = request(&state, "after-backup-restore", "light");
    state.apply(benign).unwrap();
    let fresh = tempfile::tempdir().unwrap();
    let (_, data) = Store::seed(fresh.path(), binding(), true).unwrap();
    assert!(
        data.values.is_empty(),
        "first boot never materialises a default top-panel batch"
    );
}

#[test]
fn backdrop_import_and_interrupted_import_replay_do_not_resubmit_history() {
    let dir = tempfile::tempdir().unwrap();
    drop(Store::create(dir.path(), binding(), historical_panel_values()).unwrap());
    let path = dir.path().join("wallpaper-import.conf.mix");
    let text = "{schema:1,default:{colour:\"#123456\",image:\"/home/user/walls/example.jpg\"}}";
    std::fs::write(&path, text).unwrap();
    settingsd::migration::import_backdrop(dir.path(), &binding(), &path).unwrap();
    // Simulate a crash before rename: source and committed receipt both exist.
    std::fs::write(&path, text).unwrap();
    assert_eq!(
        settingsd::migration::import_backdrop(dir.path(), &binding(), &path).unwrap()["replayed"],
        true
    );
    let (_, data) = Store::open(dir.path(), &binding()).unwrap();
    assert_eq!(data.values["shell.panels.top.opacity"], json!(0.4));
    assert_eq!(
        data.values["wallpaper.image"],
        json!("/home/user/walls/example.jpg")
    );
}

#[test]
fn values_read_session_scale_density_and_motion_on_the_same_revision() {
    let dir = tempfile::tempdir().unwrap();
    let mut state = authority(dir.path());
    let mut edit = request(&state, "ui-settings", "dark");
    edit.changes = BTreeMap::from([
        ("accessibility.text_scale".into(), json!(1.25)),
        ("appearance.density".into(), json!("compact")),
        ("accessibility.reduced_motion".into(), json!(true)),
    ]);
    state.apply(edit).unwrap();
    let body = settingsd::service::dispatch(
        &mut state,
        "settings.get",
        &json!({"binding":binding(),"view":"values"}).to_string(),
    )
    .unwrap();
    assert_eq!(body["revision"], json!(state.accepted.revision));
    let values = &body["values"];
    assert_eq!(values["accessibility.text_scale"], 1.25);
    assert_eq!(values["appearance.density"], "compact");
    assert_eq!(values["accessibility.reduced_motion"], true);
}

#[test]
fn round2_old_composer_family_loads_and_allows_later_writes() {
    let dir = tempfile::tempdir().unwrap();
    drop(authority(dir.path()));
    // Reproduce an intact format-4 record authored before the monospace
    // restriction; it migrates on open.
    let mut old = settingsd::format4::Record::initial(binding(), Desktop::default()).unwrap();
    old.desktop.email.composer.font.family = Some("Inter".into());
    old.seal().unwrap();
    let bytes = strict::to_string_pretty(&old).unwrap();
    std::fs::write(dir.path().join("desktop.conf.mix"), &bytes).unwrap();
    std::fs::write(dir.path().join("desktop.previous.conf.mix"), &bytes).unwrap();
    let (store, data) = Store::open(dir.path(), &binding()).unwrap();
    assert!(!store.restored);
    assert!(store.migrated);
    assert!(!data.values.contains_key("email.composer.font.family"));
    data.check(&binding()).unwrap();
    let mut state = Authority::new(store, data).unwrap();
    state
        .apply(request(&state, "after-font-reset", "light"))
        .unwrap();
    for (id, path, value) in [
        ("bad-font", "email.composer.font.family", json!("Inter")),
        (
            "bad-surface",
            "email.composer",
            json!({"font":{"family":"Inter"}}),
        ),
        (
            "bad-group",
            "email",
            json!({"composer":{"font":{"family":"Inter"}}}),
        ),
    ] {
        let mut edit = request(&state, id, "dark");
        edit.changes = BTreeMap::from([(path.into(), value)]);
        assert_eq!(
            state.apply(edit).unwrap_err()["status"],
            "validation_failed"
        );
    }
    drop(state);
    let (_, reopened) = Store::open(dir.path(), &binding()).unwrap();
    assert!(!reopened.values.contains_key("email.composer.font.family"));
    assert_eq!(reopened.values["appearance.mode"], "light");
}

#[test]
fn validate_reports_its_base_and_rejects_stale_editors_without_writing() {
    let dir = tempfile::tempdir().unwrap();
    let mut state = authority(dir.path());
    let candidate = request(&state, "candidate", "light");
    assert_eq!(state.validate(&candidate).unwrap()["revision"], "1");
    assert!(state.accepted.receipts.is_empty());
    state.apply(request(&state, "winner", "light")).unwrap();
    assert_eq!(
        state.validate(&candidate).unwrap_err()["status"],
        "conflict"
    );
    assert_eq!(state.accepted.receipts.len(), 1);
}
#[test]
fn validate_fences_before_rejecting_reserved_operation_ids() {
    let dir = tempfile::tempdir().unwrap();
    let mut state = authority(dir.path());
    let mut edit = request(&state, "design-reserved", "light");
    edit.binding.instance = "other".into();
    assert_eq!(state.validate(&edit).unwrap_err()["status"], "wrong_target");
    edit.binding = binding();
    edit.expected_revision = Revision(0);
    assert_eq!(state.validate(&edit).unwrap_err()["status"], "conflict");
    edit.expected_revision = state.accepted.revision;
    assert_eq!(state.validate(&edit).unwrap_err()["path"], "operation_id");
    state.role = settingsd::authority::Role::Mirror {
        node: "example".into(),
    };
    assert_eq!(
        state.validate(&edit).unwrap_err()["status"],
        "authority_unreachable"
    );
}
#[test]
fn pinned_source_and_snapshot_survive_restart_and_valid_tampering_fails_closed() {
    let dir = tempfile::tempdir().unwrap();
    let state = authority(dir.path());
    assert_eq!(
        state.snapshot.source_digest,
        source_digest(&state.accepted.embedded_source)
    );
    let before = state.snapshot.clone();
    drop(state);
    let (store, data) = Store::open(dir.path(), &binding()).unwrap();
    let state = Authority::new(store, data).unwrap();
    assert_eq!(state.snapshot, before);
    drop(state);
    let path = dir.path().join("desktop.conf.mix");
    let mut value: serde_json::Value =
        strict::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
    value["values"]["appearance.mode"] = json!("light");
    let tampered = strict::to_string_pretty(&value).unwrap();
    std::fs::write(&path, &tampered).unwrap();
    assert!(Store::open(dir.path(), &binding()).is_err());
    assert_eq!(std::fs::read_to_string(path).unwrap(), tampered);
}
#[test]
fn missing_primary_with_backup_requires_visible_recovery() {
    let dir = tempfile::tempdir().unwrap();
    let mut state = authority(dir.path());
    state.apply(request(&state, "change", "light")).unwrap();
    drop(state);
    let path = dir.path().join("desktop.conf.mix");
    std::fs::remove_file(&path).unwrap();
    let files = || {
        std::fs::read_dir(dir.path())
            .unwrap()
            .map(|entry| {
                let entry = entry.unwrap();
                (
                    entry.file_name(),
                    (
                        std::fs::read(entry.path()).unwrap(),
                        entry.metadata().unwrap().modified().unwrap(),
                    ),
                )
            })
            .collect::<BTreeMap<_, _>>()
    };
    let before = files();
    let root_mtime = std::fs::metadata(dir.path()).unwrap().modified().unwrap();
    let backup = std::fs::read(dir.path().join("desktop.previous.conf.mix")).unwrap();
    let error = Store::open(dir.path(), &binding())
        .err()
        .unwrap()
        .to_string();
    assert!(
        error.contains("accepted primary unavailable")
            && error.contains("explicit recovery required"),
        "lost-primary diagnostic: {error}"
    );
    assert!(!path.exists());
    assert_eq!(
        std::fs::read(dir.path().join("desktop.previous.conf.mix")).unwrap(),
        backup
    );
    assert_eq!(
        files(),
        before,
        "lost-primary refusal, including check_root, writes nothing"
    );
    assert_eq!(
        std::fs::metadata(dir.path()).unwrap().modified().unwrap(),
        root_mtime
    );
}
#[test]
fn session_seed_is_idempotent_and_never_recreates_lost_or_foreign_state() {
    let parent = tempfile::tempdir().unwrap();
    let root = parent.path().join("profile");
    assert!(Store::seed(&root, binding(), false).is_err());
    assert!(
        !root.exists(),
        "automatic startup cannot create a missing profile"
    );
    let (store, accepted) = Store::seed(&root, binding(), true).unwrap();
    let initial = std::fs::read(root.join("desktop.conf.mix")).unwrap();
    assert!(
        Store::seed(&root, binding(), false).is_err(),
        "active writer must exclude seed"
    );
    drop(store);
    let (store, again) = Store::seed(&root, binding(), false).unwrap();
    assert_eq!(again.incarnation, accepted.incarnation);
    assert_eq!(
        std::fs::read(root.join("desktop.conf.mix")).unwrap(),
        initial
    );
    drop(store);
    let foreign = Binding {
        instance: "other".into(),
        ..binding()
    };
    assert!(Store::seed(&root, foreign, false).is_err());
    assert_eq!(
        std::fs::read(root.join("desktop.conf.mix")).unwrap(),
        initial
    );
    std::fs::remove_file(root.join("desktop.conf.mix")).unwrap();
    assert!(Store::seed(&root, binding(), false).is_err());
    assert!(
        Store::seed(&root, binding(), true).is_err(),
        "a retained lock forbids recreating an established missing primary even with the creation flag"
    );
    assert!(!root.join("desktop.conf.mix").exists());
    std::fs::rename(&root, parent.path().join("detached")).unwrap();
    assert!(Store::seed(&root, binding(), false).is_err());
    assert!(
        !root.exists(),
        "a whole missing directory must remain visibly missing"
    );
}
#[test]
fn directory_or_lock_replacement_fences_the_existing_writer() {
    let parent = tempfile::tempdir().unwrap();
    let root = parent.path().join("profile");
    let mut state = authority(&root);
    let req = request(&state, "detached", "light");
    std::fs::rename(&root, parent.path().join("detached")).unwrap();
    std::fs::create_dir(&root).unwrap();
    assert_eq!(state.apply(req).unwrap_err()["status"], "outcome_unknown");
    assert!(!root.join("desktop.conf.mix").exists());
    assert_eq!(state.accepted.revision, Revision(1));
    let other = parent.path().join("other");
    let mut state = authority(&other);
    std::fs::remove_file(other.join("writer.lock")).unwrap();
    std::fs::write(other.join("writer.lock"), "").unwrap();
    let req = request(&state, "replaced-lock", "light");
    assert_eq!(state.apply(req).unwrap_err()["status"], "outcome_unknown");
    assert_eq!(state.accepted.revision, Revision(1));
}
#[test]
fn canonical_request_digest_ignores_object_key_order_but_binds_fences() {
    let dir = tempfile::tempdir().unwrap();
    let state = authority(dir.path());
    let mut first = request(&state, "canonical", "light");
    first.changes.insert(
        "apps.term".into(),
        serde_json::from_str(r#"{"mode":"light","contrast":"normal"}"#).unwrap(),
    );
    let mut second = first.clone();
    second.changes.insert(
        "apps.term".into(),
        serde_json::from_str(r#"{"contrast":"normal","mode":"light"}"#).unwrap(),
    );
    assert_eq!(first.digest().unwrap(), second.digest().unwrap());
    second.expected_revision = Revision(2);
    assert_ne!(first.digest().unwrap(), second.digest().unwrap());
}
#[test]
fn public_machine_fixtures_exercise_dispatch_and_restartable_float_settings() {
    // The public spec's batches (docs/docs/spec/settings/authority.spec.mix)
    // in contract 1.0.0's key names.
    let fixture = json!({
        "binding": {"instance": "example", "profile": "default"},
        "batches": [
            {"name":"appearance_layout","changes":{"appearance.mode":"light","accessibility.text_scale":1.1,"shell.panels.bottom.thickness":56}},
            {"name":"unknown_field","changes":{"appearance.typo":"dark"},"expected":"validation_failed"},
            {"name":"invalid_layout","changes":{"appearance.mode":"light","shell.panels.bottom.thickness":999},"expected":"validation_failed"},
            {"name":"keymap","changes":{"keymaps.dopus.nav.parent":["Ctrl+U"],"keymaps.dopus.file.delete":[]}},
            {"name":"invalid_chord","changes":{"keymaps.dopus.nav.back":["Hyper+X"]},"expected":"validation_failed"},
            {"name":"terminal","changes":{"terminal.padding":8.0,"terminal.focus.ring":"neutral","terminal.env.term":"xterm-kitty"}},
            {"name":"invalid_padding","changes":{"terminal.padding":3},"expected":"validation_failed"},
            {"name":"email","changes":{"email.accounts":[{"id":"acct-1","name":"Home","url":"https://mail.example.org","email":"me@example.org"}],"email.default_account":"acct-1","email.mail.page_size":50.0}},
            {"name":"email_password","changes":{"email.accounts":[{"id":"acct-1","name":"Home","url":"https://mail.example.org","email":"me@example.org","password":"never"}]},"expected":"validation_failed"},
            {"name":"invalid_default_account","changes":{"email.default_account":"acct-missing"},"expected":"validation_failed"},
            {"name":"reset_app","changes":{},"reset":["apps.term.*"]}
        ]
    });
    let binding: Binding = serde_json::from_value(fixture["binding"].clone()).unwrap();
    let dir = tempfile::tempdir().unwrap();
    let (store, accepted) = Store::create(dir.path(), binding.clone(), default_values()).unwrap();
    let mut state = Authority::new(store, accepted).unwrap();
    assert_eq!(
        settingsd::service::dispatch(&mut state, "settings.describe", "").unwrap()["version"],
        CONTRACT_VERSION
    );
    for batch in fixture["batches"].as_array().unwrap() {
        let req = json!({"binding":binding,"expected_incarnation":state.accepted.incarnation,"expected_revision":state.accepted.revision,
            "operation_id":batch["name"],"changes":batch["changes"],"reset":batch.get("reset").cloned().unwrap_or(json!([]))});
        let body = serde_json::to_string(&req).unwrap();
        let before = std::fs::read(dir.path().join("desktop.conf.mix")).unwrap();
        let validation = settingsd::service::dispatch(&mut state, "settings.validate", &body);
        let result = settingsd::service::dispatch(
            &mut state,
            if batch["name"] == "reset_app" {
                "settings.reset"
            } else {
                "settings.apply"
            },
            &body,
        );
        if let Some(expected) = batch.get("expected") {
            assert_eq!(validation.unwrap_err()["status"], *expected);
            assert_eq!(result.unwrap_err()["status"], *expected);
            assert_eq!(
                std::fs::read(dir.path().join("desktop.conf.mix")).unwrap(),
                before
            );
        } else {
            assert_eq!(validation.unwrap()["status"], "valid");
            let receipt = result.unwrap()["receipt"].clone();
            let status = settingsd::service::dispatch(
                &mut state,
                "settings.status",
                &json!({"binding":binding,"operation_id":batch["name"]}).to_string(),
            )
            .unwrap();
            assert_eq!(status["receipt"], receipt);
        }
    }
    // The format-4 projection the authority holds of the values.
    let snapshot = serde_json::to_value(&state.snapshot).unwrap();
    assert_eq!(snapshot["desktop"]["ui"]["text_scale"], 1.1);
    assert_eq!(
        snapshot["desktop"]["terminal"],
        json!({"focus":{"ring":"neutral"},"env":{"term":"xterm-kitty"}})
    );
    assert_eq!(snapshot["desktop"]["email"]["default_account"], "acct-1");
    assert_eq!(
        snapshot["desktop"]["email"]["mail"],
        json!({"page_size":50})
    );
    drop(state);
    let (store, accepted) = Store::open(dir.path(), &binding).unwrap();
    let restored = Authority::new(store, accepted).unwrap();
    assert_eq!(serde_json::to_value(restored.snapshot).unwrap(), snapshot);
}
#[test]
fn describe_lists_every_terminal_field_and_the_values_carry_them() {
    let dir = tempfile::tempdir().unwrap();
    let mut state = authority(dir.path());
    let catalogue = settingsd::service::dispatch(&mut state, "settings.describe", "").unwrap();
    for path in [
        "terminal.font.family",
        "terminal.font.size",
        "terminal.font.weight",
        "terminal.padding",
        "terminal.scrollback.lines",
        "terminal.scroll.speed",
        "terminal.border.width",
        "terminal.cursor.shape",
        "terminal.cursor.blink",
        "terminal.focus.ring",
        "terminal.focus.strength",
        "terminal.mouse.copy_on_select",
        "terminal.clipboard.osc52_read",
        "terminal.env.term",
    ] {
        assert!(described(&catalogue, path).is_some(), "{path}");
    }
    assert_eq!(
        described(&catalogue, "terminal.padding").unwrap()["domain"]["enum"],
        json!([1, 2, 4, 8, 16])
    );
    let mut apply = ApplyRequest {
        binding: binding(),
        expected_incarnation: state.accepted.incarnation.clone(),
        expected_revision: state.accepted.revision,
        operation_id: "terminal".into(),
        changes: BTreeMap::from([
            ("terminal.padding".into(), json!(4)),
            ("terminal.cursor.blink".into(), json!(true)),
        ]),
        reset: vec![],
        request_digest: None,
    };
    state.apply(apply.clone()).unwrap();
    let read = settingsd::service::dispatch(
        &mut state,
        "settings.get",
        &json!({"binding":binding(),"prefix":"terminal"}).to_string(),
    )
    .unwrap();
    assert_eq!(read["values"]["terminal.padding"], 4);
    assert_eq!(read["values"]["terminal.cursor.blink"], true);
    // A reset of the group returns the profile to the default bytes.
    apply.operation_id = "terminal-reset".into();
    apply.expected_revision = state.accepted.revision;
    apply.changes.clear();
    apply.reset = vec!["terminal.*".into()];
    state.apply(apply).unwrap();
    assert!(state.snapshot.desktop.terminal.is_default());
    assert!(
        !state
            .accepted
            .values
            .keys()
            .any(|k| k.starts_with("terminal."))
    );
}
#[test]
fn email_accounts_apply_reach_the_values_and_never_take_a_password() {
    let dir = tempfile::tempdir().unwrap();
    let mut state = authority(dir.path());
    let catalogue = settingsd::service::dispatch(&mut state, "settings.describe", "").unwrap();
    for path in [
        "email.accounts",
        "email.default_account",
        "email.mail.page_size",
        "email.mail.mark_read_on_open",
        "email.mail.confirm_delete",
    ] {
        assert!(described(&catalogue, path).is_some(), "{path}");
    }
    let account = json!({"id":"acct-1","name":"Home","url":"https://mail.example.org",
        "email":"me@example.org"});
    let request = |state: &Authority, id: &str, changes: serde_json::Value| {
        json!({"binding":binding(),"expected_incarnation":state.accepted.incarnation,
            "expected_revision":state.accepted.revision,"operation_id":id,"changes":changes})
        .to_string()
    };
    // An account carrying a password is refused, nothing is written, and the
    // published snapshot never sees it.
    let mut leaky = account.clone();
    leaky["password"] = json!("hunter2");
    let before = std::fs::read(dir.path().join("desktop.conf.mix")).unwrap();
    let body = request(&state, "leak", json!({"email.accounts":[leaky]}));
    for command in ["settings.validate", "settings.apply"] {
        let refused = settingsd::service::dispatch(&mut state, command, &body).unwrap_err();
        assert_eq!(refused["status"], "validation_failed", "{command}");
    }
    assert_eq!(
        std::fs::read(dir.path().join("desktop.conf.mix")).unwrap(),
        before
    );
    assert!(state.snapshot.desktop.email.is_default());
    // So is one with a password in its URL's userinfo, and the refusal does
    // not repeat it.
    let mut userinfo = account.clone();
    userinfo["url"] = json!("https://me:hunter2@mail.example.org");
    let body = request(&state, "userinfo", json!({"email.accounts":[userinfo]}));
    for command in ["settings.validate", "settings.apply"] {
        let refused = settingsd::service::dispatch(&mut state, command, &body).unwrap_err();
        assert_eq!(refused["status"], "validation_failed", "{command}");
        assert!(!refused.to_string().contains("hunter2"), "{refused}");
    }
    assert_eq!(
        std::fs::read(dir.path().join("desktop.conf.mix")).unwrap(),
        before
    );
    let body = request(
        &state,
        "email",
        json!({"email.accounts":[account],"email.default_account":"acct-1",
            "email.mail.page_size":50.0}),
    );
    settingsd::service::dispatch(&mut state, "settings.apply", &body).unwrap();
    let read = settingsd::service::dispatch(
        &mut state,
        "settings.get",
        &json!({"binding":binding(),"prefix":"email"}).to_string(),
    )
    .unwrap();
    let accounts = &read["values"]["email.accounts"];
    assert_eq!(accounts.as_array().unwrap().len(), 1);
    assert_eq!(accounts[0]["id"], "acct-1");
    assert_eq!(accounts[0]["url"], "https://mail.example.org");
    assert_eq!(read["values"]["email.default_account"], "acct-1");
    assert_eq!(read["values"]["email.mail.page_size"], 50);
    let text = std::fs::read_to_string(dir.path().join("desktop.conf.mix")).unwrap();
    assert!(!text.contains("hunter2") && !text.contains("password"));
    // It survives a restart, and a reset of the group returns the defaults.
    drop(state);
    let (store, accepted) = Store::open(dir.path(), &binding()).unwrap();
    let mut state = Authority::new(store, accepted).unwrap();
    assert_eq!(
        settings::email::from_snapshot(&state.snapshot).accounts[0].id,
        "acct-1"
    );
    let body = json!({"binding":binding(),"expected_incarnation":state.accepted.incarnation,
        "expected_revision":state.accepted.revision,"operation_id":"email-reset",
        "changes":{},"reset":["email.*"]})
    .to_string();
    settingsd::service::dispatch(&mut state, "settings.reset", &body).unwrap();
    assert!(state.snapshot.desktop.email.is_default());
}
#[test]
fn the_values_view_is_the_default_and_the_0_8_views_are_gone() {
    let dir = tempfile::tempdir().unwrap();
    let mut state = authority(dir.path());
    let mut read = |body: serde_json::Value| {
        settingsd::service::dispatch(&mut state, "settings.get", &body.to_string())
    };
    let omitted = read(json!({"binding":binding()})).unwrap();
    let explicit = read(json!({"binding":binding(),"view":"values"})).unwrap();
    assert_eq!(omitted, explicit, "values is the default view");
    for key in ["incarnation", "revision", "binding", "values", "resolved"] {
        assert!(omitted.get(key).is_some(), "{key}");
    }
    assert_eq!(omitted["values"]["appearance.scheme"], "mono");
    // Contract 1.0.0 has no `full` or `summary` view and no snapshot schema
    // field; an unknown view is refused, as any unknown field is.
    for body in [
        json!({"binding":binding(),"view":"full"}),
        json!({"binding":binding(),"view":"summary"}),
        json!({"binding":binding(),"view":"deltas"}),
        json!({"binding":binding(),"schema":2}),
    ] {
        assert!(read(body.clone()).is_err(), "{body}");
    }
}
#[test]
fn the_snapshot_view_is_schema_3_and_expands_to_the_accepted_snapshot() {
    let dir = tempfile::tempdir().unwrap();
    let mut state = authority(dir.path());
    let read = settingsd::service::dispatch(
        &mut state,
        "settings.get",
        &json!({"binding":binding(),"view":"snapshot"}).to_string(),
    )
    .unwrap();
    assert_eq!(read["snapshot"]["schema"], 3);
    assert_eq!(
        read["snapshot"]["designs"].as_object().unwrap().len(),
        1,
        "the default contexts share one design"
    );
    let expanded = settings::compact::decode(read["snapshot"].clone()).unwrap();
    assert_eq!(expanded.values, default_values());
    assert_eq!(expanded.effective, state.snapshot.effective);
    assert_eq!(expanded.revision, state.snapshot.revision);
}
#[test]
fn the_default_snapshot_stays_within_the_wire_and_expanded_size_limits() {
    let dir = tempfile::tempdir().unwrap();
    let mut state = authority(dir.path());
    let read = settingsd::service::dispatch(
        &mut state,
        "settings.get",
        &json!({"binding":binding(),"view":"snapshot"}).to_string(),
    )
    .unwrap();
    let expanded = settings::compact::decode(read["snapshot"].clone()).unwrap();
    let wire = serde_json::to_vec(&read["snapshot"]).unwrap().len();
    let bytes = expanded.encoded_len().unwrap();
    assert!(
        wire <= MAX_SNAPSHOT_BYTES + settings::compact::MAX_OVERHEAD_BYTES,
        "wire snapshot {wire} exceeds limit {}",
        MAX_SNAPSHOT_BYTES + settings::compact::MAX_OVERHEAD_BYTES
    );
    assert!(
        bytes <= MAX_SNAPSHOT_BYTES,
        "expanded snapshot {bytes} exceeds limit {MAX_SNAPSHOT_BYTES}"
    );
}
#[test]
fn lost_reply_and_later_edit_return_original_receipt_before_revision_conflict() {
    let dir = tempfile::tempdir().unwrap();
    let mut authority = authority(dir.path());
    let first = request(&authority, "first", "light");
    assert_eq!(
        authority.apply(first.clone()).unwrap()["receipt"]["revision"],
        "2"
    );
    let second = request(&authority, "second", "dark");
    authority.apply(second).unwrap();
    let retry = authority.apply(first.clone()).unwrap();
    assert_eq!(retry["receipt"]["revision"], "2");
    assert_eq!(retry["replayed"], true);
    assert_eq!(authority.accepted.revision, Revision(3));
    let mut reused = first;
    reused
        .changes
        .insert("appearance.mode".into(), json!("dark"));
    assert_eq!(
        authority.apply(reused).unwrap_err()["status"],
        "operation_id_reused"
    );
}
#[test]
fn no_op_skips_store_writes_and_persists_its_receipt_with_the_next_change() {
    let dir = tempfile::tempdir().unwrap();
    let mut state = authority(dir.path());
    state.apply(request(&state, "seed", "light")).unwrap();
    let files = ["desktop.conf.mix", "desktop.previous.conf.mix"].map(|name| dir.path().join(name));
    // Give existing files an old timestamp so even coarse mtime resolution
    // detects an atomic replacement during the no-op.
    for path in &files {
        std::fs::File::options()
            .write(true)
            .open(path)
            .unwrap()
            .set_modified(std::time::UNIX_EPOCH + std::time::Duration::from_secs(1))
            .unwrap();
    }
    let stored = files.each_ref().map(|path| {
        (
            std::fs::read(path).unwrap(),
            std::fs::metadata(path).unwrap().modified().unwrap(),
        )
    });
    let before = state.snapshot.clone();
    let req = request(&state, "noop", "light");
    assert_eq!(state.apply(req.clone()).unwrap()["status"], "unchanged");
    assert_eq!(state.snapshot, before);
    assert_eq!(state.accepted.revision, Revision(2));
    assert_eq!(state.apply(req.clone()).unwrap()["replayed"], true);
    for (path, (bytes, modified)) in files.iter().zip(&stored) {
        assert_eq!(&std::fs::read(path).unwrap(), bytes);
        assert_eq!(
            std::fs::metadata(path).unwrap().modified().unwrap(),
            *modified
        );
    }
    state.apply(request(&state, "next-change", "dark")).unwrap();
    drop(state);
    let (store, data) = Store::open(dir.path(), &binding()).unwrap();
    let mut restored = Authority::new(store, data).unwrap();
    assert_eq!(restored.apply(req).unwrap()["replayed"], true);
    assert_eq!(restored.accepted.revision, Revision(3));
    assert_eq!(
        restored.status(&binding(), Some("never-seen")).unwrap()["status"],
        "unknown_operation"
    );
}
#[test]
fn invalid_batch_conflicting_editor_and_wrong_target_preserve_accepted_bytes() {
    let dir = tempfile::tempdir().unwrap();
    let mut state = authority(dir.path());
    let before = std::fs::read(dir.path().join("desktop.conf.mix")).unwrap();
    let mut bad = request(&state, "bad", "light");
    bad.changes
        .insert("shell.panels.bottom.thickness".into(), json!(999));
    assert_eq!(state.apply(bad).unwrap_err()["status"], "validation_failed");
    assert_eq!(
        std::fs::read(dir.path().join("desktop.conf.mix")).unwrap(),
        before
    );
    let winner = request(&state, "winner", "light");
    let loser = request(&state, "loser", "light");
    state.apply(winner).unwrap();
    assert_eq!(state.apply(loser).unwrap_err()["status"], "conflict");
    let mut wrong = request(&state, "wrong", "dark");
    wrong.binding.instance = "other".into();
    assert_eq!(state.apply(wrong).unwrap_err()["status"], "wrong_target");
    assert_eq!(state.accepted.revision, Revision(2));
}
#[test]
fn bad_request_digest_and_reset_conflict_are_rejected() {
    let dir = tempfile::tempdir().unwrap();
    let mut state = authority(dir.path());
    let mut wrong = request(&state, "digest", "light");
    wrong.request_digest = Some("forged".into());
    assert!(state.apply(wrong).is_err());
    let mut wrong = request(&state, "overlap", "light");
    wrong.reset.push("appearance.mode".into());
    assert!(state.apply(wrong).is_err());
    assert_eq!(state.accepted.receipts.len(), 0);
}
#[test]
fn receipt_eviction_is_unknown_not_invented_expiry_order() {
    let dir = tempfile::tempdir().unwrap();
    let mut state = authority(dir.path());
    for n in 0..=MAX_RECEIPTS {
        let req = request(&state, &format!("noop-{n}"), "dark");
        state.apply(req).unwrap();
    }
    assert_eq!(state.accepted.receipts.len(), MAX_RECEIPTS);
    assert_eq!(state.accepted.revision, Revision(1));
    assert_eq!(
        state.status(&binding(), Some("noop-0")).unwrap()["status"],
        "unknown_operation"
    );
    drop(state);
    let (store, data) = Store::open(dir.path(), &binding()).unwrap();
    assert!(
        data.receipts.is_empty(),
        "no real commit persisted the no-ops"
    );
    let mut restored = Authority::new(store, data).unwrap();
    let retry = request(&restored, "noop-1", "dark");
    assert_eq!(restored.apply(retry).unwrap()["replayed"], false);
}
#[test]
fn corrupt_primary_is_preserved_and_backup_restore_fences_old_history() {
    let dir = tempfile::tempdir().unwrap();
    let mut state = authority(dir.path());
    let old_incarnation = state.accepted.incarnation.clone();
    let change = request(&state, "change", "light");
    state.apply(change).unwrap();
    drop(state);
    std::fs::write(dir.path().join("desktop.conf.mix"), "{ incomplete").unwrap();
    let (store, data) = Store::open(dir.path(), &binding()).unwrap();
    assert!(store.restored);
    assert_ne!(data.incarnation, old_incarnation);
    assert_eq!(effective(&data.values, "appearance.mode"), "dark");
    assert!(data.receipts.is_empty());
    assert!(std::fs::read_dir(dir.path()).unwrap().any(|f| {
        f.unwrap()
            .file_name()
            .to_string_lossy()
            .starts_with("corrupt-")
    }));
}
#[test]
fn newer_schema_never_falls_back_over_user_data() {
    let dir = tempfile::tempdir().unwrap();
    let mut state = authority(dir.path());
    let change = request(&state, "change", "light");
    state.apply(change).unwrap();
    drop(state);
    let path = dir.path().join("desktop.conf.mix");
    let mut value: serde_json::Value =
        strict::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
    value["schema"] = json!(2);
    value["future_field"] = json!({"new":"keep"});
    let future = strict::to_string_pretty(&value).unwrap();
    std::fs::write(&path, &future).unwrap();
    assert!(Store::open(dir.path(), &binding()).is_err());
    assert_eq!(std::fs::read_to_string(path).unwrap(), future);
}
#[test]
fn intact_shape_or_compiler_changes_fail_without_automatic_backup_regression() {
    let dir = tempfile::tempdir().unwrap();
    let mut state = authority(dir.path());
    state.apply(request(&state, "change", "light")).unwrap();
    let mut accepted = state.accepted.clone();
    drop(state);
    let path = dir.path().join("desktop.conf.mix");
    let mut value: serde_json::Value =
        strict::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
    value["future_field"] = json!("requires-migration");
    let future = strict::to_string_pretty(&value).unwrap();
    std::fs::write(&path, &future).unwrap();
    assert!(Store::open(dir.path(), &binding()).is_err());
    assert_eq!(std::fs::read_to_string(&path).unwrap(), future);
    // Valid integrity but unavailable/changed compiler interpretation is also
    // a migration error, not evidence that an old backup should replace it.
    accepted.embedded_source = "{ requires_new_compiler: true }".into();
    accepted.seal().unwrap();
    let sealed = strict::to_string_pretty(&accepted).unwrap();
    std::fs::write(&path, &sealed).unwrap();
    assert!(Store::open(dir.path(), &binding()).is_err());
    assert_eq!(std::fs::read_to_string(&path).unwrap(), sealed);
    accepted.embedded_source = EMBEDDED_DEFAULT_SOURCE.into();
    accepted.effective_digest = "0".repeat(64);
    accepted.seal().unwrap();
    let drift = strict::to_string_pretty(&accepted).unwrap();
    std::fs::write(&path, &drift).unwrap();
    assert!(Store::open(dir.path(), &binding()).is_err());
    assert_eq!(std::fs::read_to_string(&path).unwrap(), drift);
}
/// The design revision advances for a key whose registry domains include
/// paint, text or layout (§2.2): format 4's `appearance` and `apps`, and now
/// density and the text scale; not for the shell, motion or export gates.
#[test]
fn the_design_revision_follows_the_registry_domains() {
    let dir = tempfile::tempdir().unwrap();
    let mut state = authority(dir.path());
    for (n, (path, value, design)) in [
        ("appearance.mode", json!("light"), true),
        ("window.style", json!("win11"), true),
        ("apps.term.scheme", json!("ocean"), true),
        ("appearance.density", json!("compact"), true),
        ("accessibility.text_scale", json!(1.25), true),
        ("shell.panels.bottom.thickness", json!(56), false),
        ("accessibility.reduced_motion", json!(true), false),
        ("appearance.export_desktop", json!(false), false),
    ]
    .into_iter()
    .enumerate()
    {
        let before = state.accepted.design_revision;
        let mut edit = request(&state, &format!("user-design-{n}"), "dark");
        edit.changes = BTreeMap::from([(path.into(), value)]);
        assert_eq!(state.apply(edit).unwrap()["status"], "changed", "{path}");
        let advanced = state.accepted.design_revision != before;
        assert_eq!(advanced, design, "{path}");
    }
}

#[test]
fn registry_13_keeps_old_sizes_and_refuses_display_only_names() {
    let dir = tempfile::tempdir().unwrap();
    let mut state = authority(dir.path());
    let mut edit = request(&state, "legacy-size", "dark");
    edit.changes
        .insert("tune.style.tabs_studio_close_radius".into(), json!(7.5));
    edit.changes
        .insert("tune.style.icon_button".into(), json!(38));
    state.apply(edit).unwrap();
    let file = dir.path().join("desktop.conf.mix");
    let before = std::fs::read(&file).unwrap();
    for name in ["control_corner", "control_radius", "control"] {
        let mut edit = request(&state, "unsupported-size", "light");
        let path = format!("tune.style.{name}");
        edit.changes
            .insert(path.clone(), json!(if name == "control" { 32 } else { 7 }));
        let err = state.apply(edit).unwrap_err();
        assert_eq!(err["diagnostics"][0]["path"], path);
        assert_eq!(err["diagnostics"][0]["code"], "unknown_tunable");
        assert!(err["hint"].as_str().unwrap().contains("icon_button"));
        assert_eq!(std::fs::read(&file).unwrap(), before);
    }
    let mut edit = request(&state, "integer-radius", "light");
    edit.changes
        .insert("tune.style.field_radius".into(), json!(7));
    for err in [
        state.validate(&edit).unwrap_err(),
        state.apply(edit).unwrap_err(),
    ] {
        assert_eq!(err["diagnostics"][0]["code"], "incompatible_tune");
        assert!(
            err["hint"]
                .as_str()
                .unwrap()
                .contains("appearance.roundness")
        );
    }
    assert_eq!(std::fs::read(&file).unwrap(), before);
    drop(state);
    let (store, record) = Store::open(dir.path(), &binding()).unwrap();
    assert!(!store.restored);
    assert_eq!(record.registry_version, 13);
    assert_eq!(record.values["tune.style.icon_button"], json!(38.0));
    let old = &record.values["tune.style.tabs_studio_close_radius"];
    assert_eq!(*old, json!(7.5));
    let tunes = registry::usable_tunes([("tune.style.tabs_studio_close_radius", old)]);
    assert_eq!(tunes.accepted["style.control_radius"], 8);
    let tunes = registry::usable_tunes([("tune.style.field_radius", &json!(7))]);
    assert_eq!(tunes.accepted["style.control_radius"], 7);
}
