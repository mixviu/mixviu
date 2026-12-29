// SPDX-License-Identifier: MIT OR Apache-2.0

use super::*;

const BOB_ALIAS: &str = "hello@example.net";

async fn alias(f: &Fixture, address: &str, targets: &[&str], enabled: bool) {
    let runtime = Runtime::new(
        "maild",
        aliases::spec(Hooks::noop()),
        f.domains.store().clone(),
    );
    let key = RecordKey::collection(aliases::namespace_name(), address);
    let version = match runtime.store().get(&key).await {
        Ok(snapshot) => snapshot.value.version,
        Err(::props::store::StoreError::NotFound) => Version::zero(),
        Err(err) => panic!("{err}"),
    };
    let body = PropValue::Object(std::collections::BTreeMap::from([
        ("address".into(), PropValue::String(address.into())),
        ("target".into(), PropValue::String(targets[0].into())),
        (
            "targets".into(),
            PropValue::List(
                targets
                    .iter()
                    .map(|target| PropValue::String((*target).into()))
                    .collect(),
            ),
        ),
        ("enabled".into(), PropValue::Bool(enabled)),
    ]));
    runtime.set(key, body, opts(version)).await.unwrap();
}

#[tokio::test]
async fn chat_person_requires_a_single_enabled_exact_local_target() {
    let f = Fixture::new().await;
    alias(&f, BOB_ALIAS, &[BOB], true).await;
    alias(&f, "@example.net", &[BOB], true).await;
    alias(&f, "list@example.net", &[BOB, ALICE], true).await;
    alias(&f, "disabled@example.net", &[BOB], false).await;
    alias(&f, "gone@example.net", &["gone@example.com"], true).await;
    alias(&f, BOB, &[ALICE], true).await;
    for (asked, address) in [(BOB, BOB), ("HELLO@EXAMPLE.NET", BOB_ALIAS)] {
        let found = person(&f.db, &f.domains, asked).await.unwrap().unwrap();
        assert_eq!(found.address, address);
        assert_eq!(found.mailbox.account, f.bob);
    }
    for address in [
        "missing@example.net",
        "@example.net",
        "list@example.net",
        "disabled@example.net",
        "gone@example.net",
    ] {
        assert!(person(&f.db, &f.domains, address).await.unwrap().is_none());
    }
}
