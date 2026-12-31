// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright 2026 Mark Constable <mc@mixviu.ai>
use super::*;
use settings::import::{ImportRefusal, ImportRequest, Marker, PREFIX};
use std::collections::{BTreeMap, BTreeSet};

// Room for 64 maximum-length keys with refusals, at most 1/64 of the store.
const MAX_MARKER_BYTES: usize = 32 * 1024;

/// Each migration slice registers its sole source and the registry patterns
/// it owns. Its importer maps the old keys to these paths before calling.
/// Register the group one release before its importer so explicit defaults
/// and resets can be captured ahead of the cutover.
pub(super) struct Group {
    name: &'static str,
    source: &'static str,
    paths: &'static [&'static str],
    ambiguous: &'static [&'static str],
}

pub(super) const GROUPS: &[Group] = &[
    Group {
        name: "panel_modes",
        source: "scenes.modes",
        paths: &["shell.edges.<edge>.mode"],
        ambiguous: &[],
    },
    Group {
        name: "ced_light",
        source: "ced.session",
        paths: &["ced.editor.light"],
        ambiguous: &["ced.editor.light"],
    },
];

fn marker_key(group: &Group) -> String {
    format!("{PREFIX}{}", group.name)
}

fn marker(value: &Value) -> Result<Marker, Value> {
    serde_json::from_value(value.clone())
        .map_err(|e| json!({"status":"storage_failed","message":e.to_string()}))
}

pub(super) fn check_names<'a>(mut names: impl Iterator<Item = &'a String>) -> Result<(), Value> {
    if names.any(|name| name.len() > registry::MAX_KEY_BYTES) {
        return Err(json!({
            "status":"validation_failed",
            "message":"A name in this batch is too long",
            "hint":format!("Use settings names, reset selectors and source names of at most {} bytes", registry::MAX_KEY_BYTES)
        }));
    }
    Ok(())
}

fn checked_marker(key: &str, marker: Marker) -> Result<Value, Value> {
    // Measure with the store's escaping and indentation, including the key.
    // The wrapper also covers the separator beside other settings.
    let value = json!(marker);
    let entry = BTreeMap::from([("values", BTreeMap::from([(key, &value)]))]);
    let bytes = crate::store::encode(&entry)
        .map_err(|e| json!({"status":"storage_failed","message":e.to_string()}))?;
    if bytes.len() > MAX_MARKER_BYTES {
        return Err(json!({
            "status":"validation_failed",
            "message":"The import record for this group would be too large",
            "hint":"Import records are limited to 32 KiB. Use shorter names or fewer keys."
        }));
    }
    Ok(value)
}

/// The bytes `text` takes between its quotes in the store, whose encoder
/// escapes more than JSON does (`$`, for one).
fn stored_len(text: &str) -> usize {
    let encoded = |text: &str| crate::store::encode(&text).map_or(usize::MAX, |bytes| bytes.len());
    encoded(text).saturating_sub(encoded(""))
}

fn refusal(code: &str, hint: &str) -> ImportRefusal {
    // Some registry diagnostics quote the supplied value or field name.
    // Keep a useful instruction instead of a fragment of that input.
    let code = if stored_len(code) <= 32 {
        code
    } else {
        "validation_failed"
    };
    let hint = if stored_len(hint) <= 128 {
        hint
    } else {
        "Check the value against settings.describe for this key"
    };
    ImportRefusal {
        code: code.into(),
        hint: hint.into(),
    }
}

fn covers(selector: &str, path: &str) -> bool {
    selector == "*"
        || selector == path
        || selector
            .strip_suffix('*')
            .is_some_and(|prefix| prefix.ends_with('.') && path.starts_with(prefix))
}

impl Group {
    fn owns(&self, path: &str) -> bool {
        registry::lookup(path).is_ok_and(|matched| {
            matches!(
                matched.def.class,
                registry::Class::Stored | registry::Class::Applied
            ) && self.paths.contains(&matched.def.path)
                && !registry::retired_panel_key(path)
        })
    }

    fn claims(&self, path: &str) -> bool {
        if path == "*" {
            return true;
        }
        let Some(prefix) = path.strip_suffix(".*") else {
            return self.owns(path);
        };
        self.paths.iter().any(|pattern| {
            let mut parts = pattern.split('.');
            for segment in prefix.split('.') {
                let Some(part) = parts.next() else {
                    return false;
                };
                if matches!(part, "<action>" | "<desktop_id>") {
                    return true;
                }
                if part != segment && !registry::placeholder_ok(part, segment) {
                    return false;
                }
            }
            parts.next().is_some()
        })
    }
}

pub(super) fn record_claims(
    before: &registry::Values,
    next: &mut registry::Values,
    request: &ApplyRequest,
    groups: &[Group],
) -> Result<(), Value> {
    for group in groups {
        let key = marker_key(group);
        let mut claims = match before.get(&key).map(marker).transpose()? {
            Some(Marker::Completed { .. }) => continue,
            Some(Marker::Pending { claims }) => claims,
            None => BTreeSet::new(),
        };
        let mut changed = false;
        for path in request.changes.keys().chain(&request.reset) {
            if group.claims(path) && !claims.iter().any(|old| covers(old, path)) {
                claims.retain(|old| !covers(path, old));
                claims.insert(path.clone());
                changed = true;
            }
        }
        if changed {
            let value = checked_marker(&key, Marker::Pending { claims })?;
            next.insert(key, value);
        }
    }
    Ok(())
}

impl Authority {
    pub fn import(&mut self, request: ImportRequest) -> Result<Value, Value> {
        self.import_with_groups(request, GROUPS)
            .map_err(import_hint)
    }

    fn import_answer(&self, marker: &Value) -> Value {
        json!({"status":"completed","marker":marker,"revision":self.accepted.revision,
            "publication_pending":self.published != Some(self.accepted.revision) || !self.board.is_current()})
    }

    fn import_with_groups(
        &mut self,
        request: ImportRequest,
        groups: &[Group],
    ) -> Result<Value, Value> {
        self.target(&request.binding)?;
        self.writable()?;
        if self.recovering() {
            return Err(
                json!({"status":"outcome_unknown","message":"Recovery required before importing"}),
            );
        }
        if !registry::scoped_id(&request.group) {
            return Err(json!({
                "status":"validation_failed",
                "message":"Not a valid import group name",
                "hint":"Use a registered group of 1–64 ASCII letters, digits, dashes or underscores"
            }));
        }
        check_names(
            std::iter::once(&request.source)
                .chain(request.changes.keys())
                .chain(&request.seed_ambiguous),
        )?;
        if request.changes.len() > registry::MAX_BATCH
            || !request
                .seed_ambiguous
                .iter()
                .all(|key| request.changes.contains_key(key))
        {
            return Err(
                json!({"status":"validation_failed","message":"Import accepts at most 64 changes and opt-ins for keys in that batch"}),
            );
        }
        let group = groups
            .iter()
            .find(|group| group.name == request.group && group.source == request.source)
            .ok_or_else(
                || json!({"status":"validation_failed","message":"Unknown import group or source"}),
            )?;
        let key = marker_key(group);
        let claims = match self.accepted.values.get(&key).map(marker).transpose()? {
            Some(Marker::Completed { .. }) => {
                return Ok(self.import_answer(&self.accepted.values[&key]));
            }
            Some(Marker::Pending { claims }) => claims,
            None => BTreeSet::new(),
        };
        if request.binding.profile != session::DEFAULT_PROFILE
            && !request.changes.is_empty()
            && !request.copy_to_profile
        {
            return Err(
                json!({"status":"validation_failed","message":"Set copy_to_profile to explicitly copy a legacy source into this profile"}),
            );
        }

        let skipped = request.changes.is_empty();
        let mut changes = registry::Values::new();
        let mut kept = Vec::new();
        let mut refused = BTreeMap::new();
        for (path, value) in request.changes {
            if !group.owns(&path) {
                refused.insert(
                    path,
                    refusal(
                        "outside_group",
                        "Use a destination registered for this group",
                    ),
                );
            } else if self.accepted.values.contains_key(&path)
                || claims.iter().any(|claim| covers(claim, &path))
            {
                kept.push(path);
            } else if group
                .ambiguous
                .iter()
                .any(|selector| covers(selector, &path))
                && !request.seed_ambiguous.contains(&path)
            {
                refused.insert(path, refusal("ambiguous_requires_opt_in", "Add this key to seed_ambiguous only after confirming that it should be seeded"));
            } else if value.is_null() {
                refused.insert(
                    path,
                    refusal(
                        "no_seed_value",
                        "Supply a value or omit this key from the import",
                    ),
                );
            } else {
                match registry::check_value(&path, &value) {
                    Ok(value) => {
                        changes.insert(path, value);
                    }
                    Err(error) => {
                        refused.insert(path, refusal(&error.code, &error.message));
                    }
                }
            }
        }
        // Validate coupled fields together. A failed batch leaves the group
        // eligible for a corrected request.
        let mut values =
            registry::apply(&self.accepted.values, &changes, &[]).map_err(diagnostics)?;
        let completed = checked_marker(
            &key,
            Marker::Completed {
                source: request.source,
                imported: changes.into_keys().collect(),
                kept,
                refused,
                skipped,
            },
        )?;
        values.insert(key, completed.clone());
        self.commit_values(canonical(values), None)?;
        Ok(self.import_answer(&completed))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{
        path::Path,
        sync::{Arc, Barrier, Mutex},
    };

    const TEST_GROUPS: &[Group] = &[Group {
        name: "fixture",
        source: "fixture-v1",
        paths: &[
            "window.gaps",
            "input.mouse.speed",
            "input.mouse.acceleration",
            "input.mouse.natural_scroll",
            "keymaps.<app>.<action>",
        ],
        ambiguous: &["input.mouse.natural_scroll"],
    }];
    const KEY: &str = "state.imported.fixture";

    fn binding(profile: &str) -> Binding {
        Binding {
            instance: "example".into(),
            profile: profile.into(),
        }
    }

    fn create(path: &Path, binding: Binding) -> Authority {
        let (store, accepted) = Store::create(path, binding, registry::Values::new()).unwrap();
        Authority::new(store, accepted).unwrap()
    }

    fn request(binding: Binding) -> ImportRequest {
        ImportRequest {
            binding,
            group: "fixture".into(),
            source: "fixture-v1".into(),
            changes: [
                ("window.gaps".into(), json!(8)),
                ("input.mouse.speed".into(), json!(70)),
            ]
            .into_iter()
            .collect(),
            seed_ambiguous: BTreeSet::new(),
            copy_to_profile: false,
        }
    }

    fn apply(
        authority: &mut Authority,
        id: String,
        changes: registry::Values,
        reset: Vec<String>,
    ) -> Result<Value, Value> {
        authority.apply_with_groups(
            ApplyRequest {
                binding: authority.accepted.binding.clone(),
                expected_incarnation: authority.accepted.incarnation.clone(),
                expected_revision: authority.accepted.revision,
                operation_id: id,
                changes,
                reset,
                request_digest: None,
            },
            TEST_GROUPS,
        )
    }

    #[test]
    fn a_refusal_bounds_registry_diagnostics_that_quote_input() {
        let dir = tempfile::tempdir().unwrap();
        let mut authority = create(dir.path(), binding("default"));
        let mut input = request(binding("default"));
        let path = "keymaps.example.open";
        input.changes.insert(path.into(), json!(["é".repeat(512)]));
        let result = authority.import_with_groups(input, TEST_GROUPS).unwrap();
        let error = &result["marker"]["refused"][path];
        assert_eq!(error["code"], "validation_failed");
        let hint = error["hint"].as_str().unwrap();
        assert!(!hint.is_empty() && hint.len() <= 128);
        assert!(!hint.contains('é'));
    }

    #[test]
    fn a_refusal_is_bounded_by_the_bytes_it_stores() {
        let kept = refusal("bad", &"a".repeat(128));
        assert_eq!((kept.code.as_str(), kept.hint.len()), ("bad", 128));
        // Each is short enough as text, and too long once it is escaped.
        for c in ["\u{1}", "\"", "\\", "$"] {
            let hint = c.repeat(65);
            let refused = refusal(&c.repeat(17), &hint);
            assert_eq!(refused.code, "validation_failed");
            assert!(refused.hint.starts_with("Check the value"), "{hint:?}");
        }
    }

    #[test]
    fn pending_claims_share_one_budget_across_batches() {
        let dir = tempfile::tempdir().unwrap();
        let mut authority = create(dir.path(), binding("default"));
        // The fixture has an open family, unlike the two fixed pilot groups.
        let app = "a".repeat(64);
        for batch in 0..4 {
            let reset = (0..registry::MAX_BATCH)
                .map(|i| {
                    let action = batch * registry::MAX_BATCH + i;
                    format!("keymaps.{app}.{action:064}")
                })
                .collect();
            let before = authority.accepted.revision;
            let id = format!("claims-{batch}");
            let result = apply(&mut authority, id, registry::Values::new(), reset);
            if batch < 3 {
                result.unwrap();
            } else {
                assert_eq!(result.unwrap_err()["status"], "validation_failed");
                assert_eq!(authority.accepted.revision, before);
            }
        }
    }

    #[test]
    fn a_full_batch_of_longest_keys_fits_but_escaping_cannot_exceed_the_budget() {
        let dir = tempfile::tempdir().unwrap();
        let mut authority = create(dir.path(), binding("default"));
        let mut input = request(binding("default"));
        input.changes = (0..registry::MAX_BATCH)
            .map(|i| (format!("{i:02}{}", "$".repeat(272)), json!(true)))
            .collect();
        let error = authority
            .import_with_groups(input, TEST_GROUPS)
            .unwrap_err();
        assert_eq!(error["status"], "validation_failed");
        assert!(!authority.accepted.values.contains_key(KEY));

        let mut input = request(binding("default"));
        input.changes = (0..registry::MAX_BATCH)
            .map(|i| {
                let path = format!("apps_startup.place.{i:0247}.desktop");
                assert_eq!(path.len(), registry::MAX_KEY_BYTES);
                assert!(registry::lookup(&path).is_ok());
                (path, json!(true))
            })
            .collect();
        let result = authority.import_with_groups(input, TEST_GROUPS).unwrap();
        let refused = result["marker"]["refused"].as_object().unwrap();
        assert_eq!(refused.len(), registry::MAX_BATCH);
        let entry = json!({"values":authority.accepted.values});
        let bytes = crate::store::encode(&entry).unwrap();
        assert!(bytes.len() < MAX_MARKER_BYTES);
    }

    #[test]
    fn retries_survive_a_lost_reply_restart_and_receipt_eviction() {
        let dir = tempfile::tempdir().unwrap();
        let binding = binding("default");
        let mut authority = create(dir.path(), binding.clone());
        let first = authority
            .import_with_groups(request(binding.clone()), TEST_GROUPS)
            .unwrap();
        let revision = authority.accepted.revision;
        assert_eq!(
            first["marker"]["imported"],
            json!(["input.mouse.speed", "window.gaps"])
        );
        assert_eq!(
            first,
            authority
                .import_with_groups(request(binding.clone()), TEST_GROUPS)
                .unwrap()
        );
        assert_eq!(revision, authority.accepted.revision);
        drop(authority);

        let (store, accepted) = Store::open(dir.path(), &binding).unwrap();
        let mut authority = Authority::new(store, accepted).unwrap();
        let receipt = authority
            .read(ReadRequest {
                binding: binding.clone(),
                view: View::Values,
                prefix: None,
                prefixes: None,
                keys: Some(vec![KEY.into()]),
            })
            .unwrap();
        assert_eq!(receipt["values"][KEY], first["marker"]);
        assert_eq!(
            first,
            authority
                .import_with_groups(request(binding.clone()), TEST_GROUPS)
                .unwrap()
        );

        // Reset the imported values, then turn the ordinary dedup cache over.
        apply(
            &mut authority,
            "reset".into(),
            registry::Values::new(),
            vec!["*".into()],
        )
        .unwrap();
        for n in 0..=settings::MAX_RECEIPTS {
            apply(
                &mut authority,
                format!("later-{n}"),
                registry::Values::new(),
                Vec::new(),
            )
            .unwrap();
        }
        assert!(
            !authority
                .accepted
                .receipts
                .iter()
                .any(|receipt| receipt.operation_id == "reset")
        );
        let replay = authority
            .import_with_groups(request(binding), TEST_GROUPS)
            .unwrap();
        assert_eq!(first["marker"], replay["marker"]);
        assert_eq!(replay["revision"], json!(authority.accepted.revision));
        assert!(!authority.accepted.values.contains_key("window.gaps"));
        assert!(
            apply(
                &mut authority,
                "delete-marker".into(),
                registry::Values::new(),
                vec![KEY.into()]
            )
            .is_err()
        );
    }

    #[test]
    fn serialising_two_imports_keeps_the_first_outcome() {
        let dir = tempfile::tempdir().unwrap();
        let binding = binding("default");
        let authority = Arc::new(Mutex::new(create(dir.path(), binding.clone())));
        let barrier = Arc::new(Barrier::new(2));
        let results = std::thread::scope(|scope| {
            let run = |value| {
                let mut input = request(binding.clone());
                input.changes.insert("window.gaps".into(), json!(value));
                let barrier = barrier.clone();
                let authority = authority.clone();
                scope.spawn(move || {
                    barrier.wait();
                    authority
                        .lock()
                        .unwrap()
                        .import_with_groups(input, TEST_GROUPS)
                        .unwrap()
                })
            };
            let left = run(8);
            let right = run(12);
            [left.join().unwrap(), right.join().unwrap()]
        });
        assert_eq!(results[0], results[1]);
        assert_eq!(authority.lock().unwrap().accepted.revision, Revision(2));
    }

    #[test]
    fn explicit_defaults_resets_and_existing_values_are_kept_after_reopen() {
        let dir = tempfile::tempdir().unwrap();
        let binding = binding("default");
        let mut authority = create(dir.path(), binding.clone());
        apply(
            &mut authority,
            "choices".into(),
            registry::Values::from([
                ("input.mouse.speed".into(), json!(57)),
                ("window.gaps".into(), json!(12)),
            ]),
            vec!["input.mouse.acceleration".into()],
        )
        .unwrap();
        assert!(!authority.accepted.values.contains_key("input.mouse.speed"));
        assert!(
            !authority
                .accepted
                .values
                .contains_key("input.mouse.acceleration")
        );
        drop(authority);
        let (store, accepted) = Store::open(dir.path(), &binding).unwrap();
        let mut authority = Authority::new(store, accepted).unwrap();
        let mut request = request(binding);
        request
            .changes
            .insert("input.mouse.acceleration".into(), json!(false));
        request
            .changes
            .insert("input.mouse.natural_scroll".into(), json!(true));
        let answer = authority.import_with_groups(request, TEST_GROUPS).unwrap();
        assert_eq!(
            answer["marker"]["kept"],
            json!([
                "input.mouse.acceleration",
                "input.mouse.speed",
                "window.gaps"
            ])
        );
        assert_eq!(
            answer["marker"]["refused"]["input.mouse.natural_scroll"]["code"],
            "ambiguous_requires_opt_in"
        );
        assert!(answer["marker"]["refused"]["input.mouse.natural_scroll"]["hint"].is_string());
        assert_eq!(authority.accepted.values["window.gaps"], json!(12));
    }

    #[test]
    fn a_skip_is_durable_and_bindings_have_independent_markers() {
        let one = tempfile::tempdir().unwrap();
        let two = tempfile::tempdir().unwrap();
        let mut first = create(one.path(), binding("default"));
        let mut second = create(two.path(), binding("other"));
        let mut skip = request(binding("default"));
        skip.changes.clear();
        let skipped = first.import_with_groups(skip, TEST_GROUPS).unwrap();
        assert_eq!(skipped["marker"]["skipped"], true);
        assert_eq!(
            skipped,
            first
                .import_with_groups(request(binding("default")), TEST_GROUPS)
                .unwrap()
        );
        assert_eq!(
            second
                .import_with_groups(request(binding("default")), TEST_GROUPS)
                .unwrap_err()["status"],
            "wrong_target"
        );
        assert!(
            second
                .import_with_groups(request(binding("other")), TEST_GROUPS)
                .is_err()
        );
        let mut request = request(binding("other"));
        request.copy_to_profile = true;
        request
            .changes
            .insert("input.mouse.natural_scroll".into(), json!(true));
        request
            .seed_ambiguous
            .insert("input.mouse.natural_scroll".into());
        let imported = second.import_with_groups(request, TEST_GROUPS).unwrap();
        assert_eq!(imported["marker"]["skipped"], false);
        assert_eq!(second.accepted.values["input.mouse.natural_scroll"], true);
        assert_eq!(first.accepted.values[KEY], skipped["marker"]);
        drop(first);
        let (_, accepted) = Store::open(one.path(), &binding("default")).unwrap();
        assert_eq!(accepted.values[KEY], skipped["marker"]);
    }

    #[test]
    fn apply_and_import_stay_strict_on_unknown_and_invalid_tunes() {
        const TUNE_GROUPS: &[Group] = &[Group {
            name: "tunes",
            source: "tunes-v1",
            paths: &["tune.style.<token>", "tune.chrome.<role>"],
            ambiguous: &[],
        }];
        let dir = tempfile::tempdir().unwrap();
        let mut authority = create(dir.path(), binding("default"));
        let before = authority.accepted.revision;

        for (op, path, value, code) in [
            (
                "unknown-style",
                "tune.style.no_such_size",
                json!(32),
                "unknown_tunable",
            ),
            (
                "unknown-chrome",
                "tune.chrome.no_such_role",
                json!("#112233"),
                "unknown_tunable",
            ),
            (
                "out-of-range",
                "tune.style.radius",
                json!(9999),
                "out_of_range",
            ),
        ] {
            let err = authority
                .apply(ApplyRequest {
                    binding: authority.accepted.binding.clone(),
                    expected_incarnation: authority.accepted.incarnation.clone(),
                    expected_revision: authority.accepted.revision,
                    operation_id: op.into(),
                    changes: [
                        ("tune.style.space_md".into(), json!(12)),
                        (path.into(), value),
                    ]
                    .into_iter()
                    .collect(),
                    reset: Vec::new(),
                    request_digest: None,
                })
                .unwrap_err();
            assert_eq!(err["status"], "validation_failed", "{op}: {err}");
            assert_eq!(err["diagnostics"][0]["code"], code, "{op}: {err}");
            assert_eq!(err["diagnostics"][0]["path"], path, "{op}: {err}");
            assert_eq!(authority.accepted.revision, before);
        }

        let import = ImportRequest {
            binding: binding("default"),
            group: "tunes".into(),
            source: "tunes-v1".into(),
            changes: [
                ("tune.style.space_md".into(), json!(12)),
                ("tune.style.no_such_size".into(), json!(32)),
                ("tune.chrome.no_such_role".into(), json!("#112233")),
                ("tune.style.radius".into(), json!(9999)),
            ]
            .into_iter()
            .collect(),
            seed_ambiguous: BTreeSet::new(),
            copy_to_profile: false,
        };
        let result = authority.import_with_groups(import, TUNE_GROUPS).unwrap();
        let refused = &result["marker"]["refused"];
        assert_eq!(refused["tune.style.no_such_size"]["code"], "outside_group");
        assert_eq!(refused["tune.chrome.no_such_role"]["code"], "outside_group");
        assert_eq!(refused["tune.style.radius"]["code"], "out_of_range");
        assert_eq!(
            authority.accepted.values["tune.style.space_md"],
            json!(12.0)
        );
        assert!(
            !authority
                .accepted
                .values
                .contains_key("tune.style.no_such_size")
        );
        assert!(
            !authority
                .accepted
                .values
                .contains_key("tune.chrome.no_such_role")
        );
        assert!(!authority.accepted.values.contains_key("tune.style.radius"));
    }
}
