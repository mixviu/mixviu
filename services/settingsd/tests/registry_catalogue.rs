// SPDX-License-Identifier: MIT OR Apache-2.0
use serde_json::{Value, json};
use settings::Binding;
use settingsd::{authority::Authority, service::dispatch, store::Store};

#[test]
fn registry_digest_follows_catalogue_content_across_reopens() {
    let root = tempfile::tempdir().unwrap();
    let binding = Binding {
        instance: "fixture".into(),
        profile: "default".into(),
    };
    let status_request = json!({"binding": binding}).to_string();
    let (store, accepted) =
        Store::create(root.path(), binding.clone(), Default::default()).unwrap();
    let mut authority = Authority::new(store, accepted).unwrap();

    let full = dispatch(&mut authority, "settings.describe", "{}").unwrap();
    let mut catalogue = settings::registry::describe(None);
    let digest = settings::digest(&catalogue).unwrap();
    assert_eq!(full["registry_digest"], digest);
    catalogue["keys"][0]["since"] = "changed".into();
    assert_ne!(
        full["registry_digest"],
        settings::digest(&catalogue).unwrap()
    );
    assert_eq!(
        dispatch(&mut authority, "settings.status", &status_request).unwrap()["registry_digest"],
        digest
    );

    drop(authority);
    let (store, accepted) = Store::open(root.path(), &binding).unwrap();
    let mut reopened = Authority::new(store, accepted).unwrap();
    assert_eq!(
        dispatch(&mut reopened, "settings.status", &status_request).unwrap()["registry_digest"],
        digest
    );
    let mirror = dispatch(&mut reopened, "settings.describe", r#"{"prefix":"mirror"}"#).unwrap();
    assert_eq!(mirror["registry_digest"], digest);
    assert!(mirror.get("mirror").is_some());
    assert!(mirror.get("keys").is_none());
}

#[test]
fn prefix_describe_keeps_the_digest_and_filters_keys() {
    let root = tempfile::tempdir().unwrap();
    let binding = Binding {
        instance: "fixture".into(),
        profile: "default".into(),
    };
    let (store, accepted) = Store::create(root.path(), binding, Default::default()).unwrap();
    let mut authority = Authority::new(store, accepted).unwrap();
    let full = dispatch(&mut authority, "settings.describe", "{}").unwrap();
    let scoped = dispatch(
        &mut authority,
        "settings.describe",
        r#"{"prefix":"terminal"}"#,
    )
    .unwrap();
    let expected: Vec<&Value> = full["keys"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|entry| entry["path"].as_str().unwrap().starts_with("terminal."))
        .collect();
    assert!(!expected.is_empty());
    assert_eq!(scoped["keys"], json!(expected));
    assert!(scoped["registry_digest"].is_string());
    assert_eq!(scoped["registry_digest"], full["registry_digest"]);
}
