// SPDX-License-Identifier: MIT OR Apache-2.0
//! Broker-held manifests. Validation never retains a partially accepted set.
use bus::native_session::RemoteKind;
use serde::Deserialize;
use serde::de::{DeserializeSeed, SeqAccess, Visitor};
use std::collections::{HashMap, HashSet, VecDeque};
use tokio::time::{Duration, Instant};

pub(super) const SET_LIMIT: usize = 64;
pub(super) const SET_WINDOW: Duration = bus::MANIFEST_SET_WINDOW;

/// One bucket per broker-generated connection ID, never a service name.
#[derive(Default)]
pub(super) struct Budgets(HashMap<String, VecDeque<Instant>>);

impl Budgets {
    pub fn admit(&mut self, channel: &str) -> bool {
        let now = Instant::now();
        let times = self.0.entry(channel.to_owned()).or_default();
        while times
            .front()
            .is_some_and(|t| now.duration_since(*t) >= SET_WINDOW)
        {
            times.pop_front();
        }
        if times.len() >= SET_LIMIT {
            return false;
        }
        times.push_back(now);
        true
    }

    #[cfg(test)]
    pub fn bucket_count(&self) -> usize {
        self.0.len()
    }

    #[cfg(test)]
    pub fn attempts(&self) -> usize {
        self.0.values().map(VecDeque::len).sum()
    }
}

/// Covers normal teardown, early returns and task cancellation without retaining
/// a sender or scanning other connections' buckets. Deregister does not drop it.
pub(super) struct ConnectionBudget {
    pub budgets: std::sync::Arc<std::sync::Mutex<Budgets>>,
    pub channel: String,
}

impl Drop for ConnectionBudget {
    fn drop(&mut self) {
        self.budgets
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .0
            .remove(&self.channel);
    }
}

// Allow an escaped name and the descriptor fields for each entry.
pub(super) const MAX_BODY_BYTES: usize =
    bus::MAX_MANIFEST_NAMES * (bus::MAX_MANIFEST_NAME_BYTES * 6 + 64) + 1;

#[derive(Clone, Copy, Debug, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub(super) enum Selector {
    Id,
}

#[derive(Clone, Copy, Debug, Deserialize, PartialEq, Eq)]
pub(super) struct Permission {
    pub kind: RemoteKind,
    pub selector: Option<Selector>,
}

#[derive(Debug, Deserialize, PartialEq, Eq)]
#[serde(untagged)]
pub(super) enum ManifestEntry {
    Name(String),
    Descriptor(Descriptor),
}

#[derive(Debug, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub(super) struct Descriptor {
    name: String,
    kind: RemoteKind,
    selector: Option<Selector>,
}

impl ManifestEntry {
    fn name(&self) -> &str {
        match self {
            Self::Name(name) => name,
            Self::Descriptor(descriptor) => &descriptor.name,
        }
    }
}

pub(super) fn decode(body: &str) -> Result<Vec<ManifestEntry>, &'static str> {
    if body.len() > MAX_BODY_BYTES {
        return Err("21");
    }
    #[derive(Clone, Copy)]
    enum DecodeError {
        Malformed,
        Count,
    }
    let failure = std::cell::Cell::new(DecodeError::Malformed);
    struct Names<'a>(&'a std::cell::Cell<DecodeError>);
    impl<'de> Visitor<'de> for Names<'_> {
        type Value = Vec<ManifestEntry>;
        fn expecting(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
            f.write_str("command manifest array")
        }
        fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<Self::Value, A::Error> {
            let mut names = Vec::new();
            while names.len() < bus::MAX_MANIFEST_NAMES {
                match seq.next_element::<ManifestEntry>()? {
                    Some(name) => names.push(name),
                    None => return Ok(names),
                }
            }
            let _ = seq.next_element_seed(Overflow(self.0))?;
            Ok(names)
        }
    }
    struct Overflow<'a>(&'a std::cell::Cell<DecodeError>);
    impl<'de> DeserializeSeed<'de> for Overflow<'_> {
        type Value = ();
        fn deserialize<D: serde::Deserializer<'de>>(self, _d: D) -> Result<(), D::Error> {
            self.0.set(DecodeError::Count);
            Err(serde::de::Error::custom("manifest count limit"))
        }
    }
    let mut deserializer = serde_json::Deserializer::from_str(body);
    let names =
        serde::Deserializer::deserialize_seq(&mut deserializer, Names(&failure)).map_err(|_| {
            match failure.get() {
                DecodeError::Count => "21",
                DecodeError::Malformed => "20",
            }
        })?;
    deserializer.end().map_err(|_| "20")?;
    Ok(names)
}

/// Static infrastructure verbs, independent of service manifests. PR A consumes this table.
pub(super) const BROKER_CONTROL_VERBS: &[&str] = &[
    "noded.identity.challenge",
    "noded.identity.response",
    "noded.admit.challenge",
    "noded.admit.response",
    "noded.session.hello",
    "noded.session.allocate",
    "noded.session.grant.create",
    "noded.session.grant.fetch",
    "noded.session.challenge",
    "noded.session.prove",
    "noded.session.renew",
    "noded.session.revoke",
    "noded.session.list",
    "noded.session.self",
    "noded.session.lease.check",
    "noded.register",
    "noded.deregister",
    "noded.commands.set",
    "noded.commands.owner",
    "noded.history.identities",
    "noded.actions",
    "noded.execute",
    "noded.remote.status",
    "noded.ping",
    "noded.list",
    "noded.info",
    "noded.peers",
    "noded.inventory",
    "noded.observe.start",
    "noded.observe.stop",
    "noded.tap",
    "topic.publish",
    "topic.subscribe",
    "topic.unsubscribe",
    "topic.subscriber_count",
    "topic.list",
    "topic.clear",
    "ui.subscribe",
    "ui.unsubscribe",
    "noded.props.subscribe_grant",
    "noded.props.get",
    "noded.props.list",
    "noded.props.describe",
    "noded.props.watch",
    "props.watch",
    "spec.get",
    "spec.v2.get",
    "log.props.get",
    "log.props.list",
    "log.props.describe",
];

pub(super) const DEFAULT_ALLOWLIST: &[&str] = &[
    "maild",
    "webd",
    "dnsd",
    "blobd",
    "toolsd",
    "filesd",
    "provisiond",
    "sshm",
    // Monitor origin preserves the identity, but this exact entry also honours
    // its manifest commands. Removing it would change history behaviour.
    "mon",
];

#[derive(Clone, Default)]
pub(super) struct Manifest {
    pub names: HashSet<String>,
    pub permissions: HashMap<String, Permission>,
    pub principal_versions: super::delivery_identity::PrincipalVersions,
}

impl Manifest {
    #[cfg(test)]
    pub fn replace(&mut self, body: &str) -> &'static str {
        self.replace_decoded(decode(body))
    }
    pub fn replace_decoded(
        &mut self,
        decoded: Result<Vec<ManifestEntry>, &'static str>,
    ) -> &'static str {
        self.names.clear();
        self.permissions.clear();
        let names = match decoded {
            Ok(names) => names,
            Err(rc) => return rc,
        };
        if let Some(error) = names
            .iter()
            .enumerate()
            .filter_map(|(index, entry)| bus::validate_manifest_name(entry.name(), index).err())
            .min()
        {
            return error.rc();
        }
        for entry in names {
            match entry {
                ManifestEntry::Name(name) => {
                    self.permissions.remove(&name);
                    self.names.insert(name);
                }
                ManifestEntry::Descriptor(Descriptor {
                    name,
                    kind,
                    selector,
                }) => {
                    let permission = Permission { kind, selector };
                    if self.names.insert(name.clone()) {
                        self.permissions.insert(name, permission);
                    } else if self.permissions.get(&name) != Some(&permission) {
                        // Ambiguous declarations remain the default intent.
                        self.permissions.remove(&name);
                    }
                }
            }
        }
        "0"
    }
}

pub(super) fn execute(command: &str) -> bool {
    command.rsplit('.').next() == Some("execute")
}

pub(super) fn kind(
    command: &str,
    permission: Option<Permission>,
    never_free: &HashSet<String>,
) -> RemoteKind {
    if execute(command)
        || command.starts_with("noded.")
        || command.ends_with(".history")
        || command.starts_with("topic.")
    {
        return RemoteKind::Intent;
    }
    match permission.map(|permission| permission.kind) {
        Some(RemoteKind::Query) if never_free.contains(command) => RemoteKind::Intent,
        Some(kind) => kind,
        None => RemoteKind::Intent,
    }
}

pub(super) fn allowlist(
    config: Option<&config::node::NodedConfig>,
) -> anyhow::Result<HashSet<String>> {
    let names: HashSet<String> = match config.and_then(|c| c.extra.get("history_allowlist")) {
        Some(value) => serde_json::from_value::<Vec<String>>(value.clone())?
            .into_iter()
            .collect(),
        None => DEFAULT_ALLOWLIST.iter().map(|s| (*s).to_owned()).collect(),
    };
    anyhow::ensure!(
        names
            .iter()
            .all(|name| name == "mon" || !super::is_reserved_service_name(name)),
        "history_allowlist contains reserved identity"
    );
    Ok(names)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn manifests_match_main_for_accepted_name_arrays() {
        let legacy_limit = bus::MAX_MANIFEST_NAMES * (bus::MAX_MANIFEST_NAME_BYTES * 6 + 3) + 1;
        let escaped = format!(
            "[{}]",
            vec![format!("\"{}\"", "\\u0061".repeat(64)); 512].join(",")
        );
        assert_eq!(escaped.len(), legacy_limit);
        for body in [
            "[]".to_owned(),
            r#" [ "example", "some-hyphen.props.get", "a.b.c.d.e.f", "example" ] "#.to_owned(),
            escaped,
        ] {
            // Main accepts JSON string arrays, validates each name and
            // replaces the retained set with the deduplicated names.
            let names: Vec<String> = serde_json::from_str(&body).unwrap();
            assert!(body.len() <= legacy_limit && names.len() <= bus::MAX_MANIFEST_NAMES);
            for (index, name) in names.iter().enumerate() {
                assert!(bus::validate_manifest_name(name, index).is_ok());
            }
            let mut manifest = Manifest::default();
            assert_eq!(manifest.replace(r#"["previous.name"]"#), "0");
            assert_eq!(manifest.replace(&body), "0");
            assert_eq!(manifest.names, names.into_iter().collect());
            assert!(manifest.permissions.is_empty());
        }
    }

    #[tokio::test(start_paused = true)]
    async fn sliding_window_expires_attempts_individually() {
        let mut budgets = Budgets::default();
        assert!(budgets.admit("channel-one"));
        tokio::time::advance(Duration::from_secs(1)).await;
        for _ in 1..SET_LIMIT {
            assert!(budgets.admit("channel-one"));
        }
        assert!(!budgets.admit("channel-one"));
        tokio::time::advance(SET_WINDOW - Duration::from_secs(1)).await;
        assert!(budgets.admit("channel-one"));
        assert!(!budgets.admit("channel-one"));
        tokio::time::advance(Duration::from_secs(1)).await;
        assert!(budgets.admit("channel-one"));
        assert!(budgets.admit("channel-two"));
    }

    #[test]
    fn control_verbs_cover_declared_noded_manifest_and_dispatch() {
        let manifest: serde_json::Value = config::from_conf_mix_str(include_str!(
            "../../../docs/docs/spec/bus/commands.conf.mix"
        ))
        .unwrap();
        let mut declared = 0;
        for descriptor in manifest["commands"].as_array().unwrap() {
            if descriptor["owner"] == "noded" {
                let name = descriptor["name"].as_str().unwrap();
                assert!(
                    BROKER_CONTROL_VERBS.contains(&name),
                    "missing declared verb {name}"
                );
                declared += 1;
            }
        }
        assert!(declared > 0);
        // Pin literal control dispatch as well as the public descriptors.
        // The broker does not register itself as a client manifest publisher.
        let source = include_str!("noded.rs");
        let handler = source
            .split_once("async fn handle_noded_command(")
            .unwrap()
            .1
            .split_once("\nfn ")
            .unwrap()
            .0;
        let mut dispatched = 0;
        for line in handler
            .lines()
            .filter(|line| line.starts_with("        \""))
        {
            if let Some(pattern) = line.trim().strip_suffix(" => {") {
                for name in pattern
                    .split(" | ")
                    .filter_map(|s| s.strip_prefix('"').and_then(|s| s.strip_suffix('"')))
                {
                    assert!(
                        BROKER_CONTROL_VERBS.contains(&name)
                            || matches!(
                                name,
                                "noded.allow.grant" | "noded.allow.revoke" | "noded.allow.list"
                            ),
                        "missing dispatch verb {name}"
                    );
                    dispatched += 1;
                }
            }
        }
        assert!(dispatched >= 20);
        assert!(
            BROKER_CONTROL_VERBS
                .iter()
                .all(|name| name.len() <= bus::MAX_MANIFEST_NAME_BYTES)
        );
    }

    #[test]
    fn positive_boundaries_and_allowlist_types() {
        assert_eq!(decode(&" ".repeat(MAX_BODY_BYTES + 1)), Err("21"));
        // The 513th item is never decoded, even when it is invalid JSON.
        let prefix = format!("[{}", "\"a\",".repeat(512));
        assert_eq!(decode(&(prefix + "{invalid")), Err("21"));
        for names in [
            vec!["example.read".to_owned(); 512],
            vec!["x".repeat(64)],
            vec!["a.b.c.d.e.f".to_owned()],
        ] {
            assert_eq!(
                Manifest::default().replace(&serde_json::to_string(&names).unwrap()),
                "0"
            );
        }
        for value in [
            serde_json::json!("maild"),
            serde_json::json!(42),
            serde_json::json!(["maild", 42]),
        ] {
            let mut config = config::node::NodedConfig::default();
            config.extra.insert("history_allowlist".into(), value);
            assert!(allowlist(Some(&config)).is_err());
        }
        assert!(!allowlist(None).unwrap().contains("log"));
        for verb in ["log.props.get", "log.props.list", "log.props.describe"] {
            assert!(BROKER_CONTROL_VERBS.contains(&verb));
        }
    }

    #[test]
    fn hyphenated_service_props_manifest_is_retained() {
        let names = [
            "scene-chat.props.get",
            "scene-chat.props.list",
            "scene-chat.props.describe",
            "example-rpc",
        ];
        let mut manifest = Manifest::default();
        assert_eq!(
            manifest.replace(&serde_json::to_string(&names).unwrap()),
            "0"
        );
        assert_eq!(manifest.names.len(), names.len());
        for name in names {
            assert!(manifest.names.contains(name));
        }
    }

    #[test]
    fn limits_refuse_whole_set_with_distinct_rc() {
        for (names, rc) in [
            (serde_json::json!(vec!["example.read"; 513]), "21"),
            (serde_json::json!(["x".repeat(65)]), "22"),
            (serde_json::json!(["a.b.c.d.e.f.g"]), "23"),
            (serde_json::json!(["example@invalid"]), "24"),
            (serde_json::json!(["example..read"]), "24"),
            (serde_json::json!([""]), "24"),
            (serde_json::json!(["é"]), "24"),
            (serde_json::json!({}), "20"),
        ] {
            let mut manifest = Manifest::default();
            assert_eq!(manifest.replace(r#"["example.read"]"#), "0");
            assert_eq!(manifest.replace(&names.to_string()), rc);
            assert!(manifest.names.is_empty());
        }
    }

    #[test]
    fn mixed_manifest_sets_kinds_and_fails_closed_on_duplicates_and_invalid_updates() {
        let mut manifest = Manifest::default();
        assert_eq!(
            manifest.replace(
                r#"[
          "example.old", {"name":"example.peek","kind":"query"},
          {"name":"example.ambiguous","kind":"query"}, "example.ambiguous"
        ]"#
            ),
            "0"
        );
        assert_eq!(
            manifest.permissions.get("example.peek").unwrap().kind,
            RemoteKind::Query
        );
        assert!(!manifest.permissions.contains_key("example.old"));
        assert!(!manifest.permissions.contains_key("example.ambiguous"));
        assert_eq!(
            manifest.replace(r#"[{"name":"example.peek","kind":"unknown"}]"#),
            "20"
        );
        assert!(manifest.names.is_empty());
        assert!(manifest.permissions.is_empty());
    }
}
