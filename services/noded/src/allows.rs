// SPDX-License-Identifier: MIT OR Apache-2.0
//! Broker-owned allows. The delivery fence serialises changes with enqueue.

use bus::native_session::{AgentMarker, INVALID_ACCOUNT, MeshTransport, valid_account_name};
use datetime::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::ffi::OsStr;
use std::fs::File;
use std::io::{ErrorKind, Read};
use std::os::unix::fs::MetadataExt;
use std::path::Path;
use std::sync::RwLock;

const FILE_NAME: &str = "remote-allows.json";
const MAX_BYTES: usize = 16 * 1024 * 1024;
const MAX_GRANTS: usize = 256;
const MAX_COMMANDS: usize = 32;
const MAX_IDS: usize = 64;
const MAX_INDEX_KEYS: usize = 32_768;
pub(super) const MAX_ID_BYTES: usize = 128;
const MAX_SECONDS: u64 = 30 * 24 * 60 * 60;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub(super) enum AgentScope {
    #[default]
    Deny,
    Allow,
    Require,
}

impl AgentScope {
    pub fn markers(self) -> &'static [bool] {
        match self {
            Self::Deny => &[false],
            Self::Allow => &[false, true],
            Self::Require => &[true],
        }
    }
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Grant {
    pub node: String,
    pub account: String,
    #[serde(default)]
    agent: AgentScope,
    pub service: String,
    pub commands: Vec<String>,
    pub ids: Option<Vec<String>>,
    pub transport: Option<MeshTransport>,
    #[serde(default = "default_lifetime")]
    pub seconds: u64,
    #[serde(default)]
    note: String,
}

fn default_lifetime() -> u64 {
    8 * 60 * 60
}

impl Grant {
    pub fn validate_named_account(&self) -> Result<(), &'static str> {
        if self.account != INVALID_ACCOUNT && valid_account_name(&self.account) {
            Ok(())
        } else {
            Err("standing allow requires one named account")
        }
    }

    fn index_keys(&self) -> usize {
        self.commands.len()
            * self.ids.as_ref().map_or(1, Vec::len)
            * if self.agent == AgentScope::Allow {
                2
            } else {
                1
            }
    }

    pub fn valid(&self) -> bool {
        bus::wire::is_valid_label(&self.node)
            && (self.account == "*" || valid_account_name(&self.account))
            && (self.service == "noded"
                || (super::valid_service_name(&self.service)
                    && !super::is_reserved_service_name(&self.service)))
            && (1..=MAX_COMMANDS).contains(&self.commands.len())
            && self.commands.iter().enumerate().all(|(i, name)| {
                bus::validate_manifest_name(name, i).is_ok()
                    && !super::remote_gate::never_grant(name)
            })
            && (1..=MAX_SECONDS).contains(&self.seconds)
            && self.note.len() <= 512
            && self.ids.as_ref().is_none_or(|ids| {
                self.commands
                    .iter()
                    .all(|name| super::commands::execute(name))
                    && (1..=MAX_IDS).contains(&ids.len())
                    && ids.iter().all(|id| (1..=MAX_ID_BYTES).contains(&id.len()))
            })
    }
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Entry {
    pub id: String,
    pub grant: Grant,
    pub expires_utc: Option<DateTime<Utc>>,
    granted_at: DateTime<Utc>,
    granted_by: String,
}

impl Entry {
    fn expiry(&self) -> DateTime<Utc> {
        self.expires_utc.unwrap_or(DateTime::<Utc>::MAX_UTC)
    }

    pub fn wire(&self) -> serde_json::Value {
        let mut value = serde_json::to_value(&self.grant).expect("grant serialises");
        value["id"] = self.id.clone().into();
        value["expires_utc"] = serde_json::json!(self.expires_utc);
        value["granted_at"] = serde_json::json!(self.granted_at);
        value["granted_by"] = self.granted_by.clone().into();
        value
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
struct Scope {
    node: String,
    account: String,
    service: String,
    command: String,
    selector: Option<String>,
    tls: bool,
    agent: bool,
}

type Matches = BTreeSet<(DateTime<Utc>, String)>;

#[derive(Default)]
struct Index {
    entries: BTreeMap<String, Entry>,
    by_scope: HashMap<Scope, Matches>,
    removed_standing: BTreeSet<String>,
}

#[derive(Default, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Durable {
    entries: Vec<Entry>,
    removed_standing: BTreeSet<String>,
}

impl Index {
    fn rebuild(&mut self) {
        self.by_scope.clear();
        for entry in self.entries.values() {
            let grant = &entry.grant;
            for command in &grant.commands {
                let selectors = match &grant.ids {
                    Some(ids) => ids.iter().map(|id| Some(id.to_owned())).collect(),
                    None => vec![None],
                };
                for selector in selectors {
                    for &agent in grant.agent.markers() {
                        let scope = Scope {
                            node: grant.node.clone(),
                            account: grant.account.clone(),
                            service: grant.service.clone(),
                            command: command.clone(),
                            selector: selector.clone(),
                            tls: grant.transport == Some(MeshTransport::Tls),
                            agent,
                        };
                        self.by_scope
                            .entry(scope)
                            .or_default()
                            .insert((entry.expiry(), entry.id.clone()));
                    }
                }
            }
        }
    }
}

pub(super) struct Store {
    directory: File,
    index: RwLock<Index>,
    standing: BTreeMap<String, Entry>,
}

impl Store {
    pub fn open(
        path: &Path,
        standing: &[Grant],
        default_transport: impl Fn(&str) -> Option<MeshTransport>,
    ) -> anyhow::Result<Self> {
        let directory = config::atomic::create_directory(path)?;
        let metadata = directory.metadata()?;
        let uid = unsafe { libc::geteuid() };
        anyhow::ensure!(
            metadata.uid() == uid && metadata.mode() & 0o077 == 0,
            "remote allow state directory must be private and owned by the broker"
        );
        let name = OsStr::new(FILE_NAME);
        let mut entries = BTreeMap::new();
        let mut removed_standing = BTreeSet::new();
        let now = Utc::now();
        match config::atomic::open_nested(&directory, Path::new(name)) {
            Ok(file) => {
                let meta = file.metadata()?;
                anyhow::ensure!(
                    meta.uid() == uid && meta.mode() & 0o777 == 0o600,
                    "remote allow state must be mode 0600 and owned by the broker"
                );
                let mut bytes = Vec::new();
                file.take((MAX_BYTES + 1) as u64).read_to_end(&mut bytes)?;
                anyhow::ensure!(bytes.len() <= MAX_BYTES, "remote allow state exceeds limit");
                let saved: Durable = serde_json::from_slice(&bytes)?;
                anyhow::ensure!(
                    saved.entries.len() <= MAX_GRANTS && saved.removed_standing.len() <= MAX_GRANTS,
                    "too many durable allows"
                );
                for entry in saved.entries {
                    anyhow::ensure!(
                        entry.grant.valid()
                            && entry.grant.transport.is_some()
                            && valid_account_name(&entry.id)
                            && !entry.id.starts_with("standing-")
                            && entry.expires_utc.is_some()
                            && !entries.contains_key(&entry.id),
                        "invalid durable allow"
                    );
                    entries.insert(entry.id.clone(), entry);
                }
                removed_standing = saved.removed_standing;
            }
            Err(error) if error.kind() == ErrorKind::NotFound => {}
            Err(error) => return Err(error.into()),
        }
        anyhow::ensure!(
            entries.len() + standing.len() <= MAX_GRANTS,
            "too many allows"
        );
        let mut configured = BTreeMap::new();
        for grant in standing {
            let mut grant = grant.clone();
            grant.validate_named_account().map_err(anyhow::Error::msg)?;
            anyhow::ensure!(
                grant.valid()
                    && grant.agent == AgentScope::Deny
                    && grant.service != "noded"
                    && grant.ids.is_none()
                    && !grant.note.trim().is_empty()
                    && grant
                        .commands
                        .iter()
                        .all(|name| super::remote_gate::standing_command(&grant.service, name)),
                "invalid standing allow"
            );
            grant.transport = grant.transport.or_else(|| default_transport(&grant.node));
            anyhow::ensure!(
                grant.transport.is_some(),
                "standing allow needs a link transport"
            );
            let stable = blake3::hash(&serde_json::to_vec(&grant)?).to_hex();
            let id = format!("standing-{}", &stable[..32]);
            let entry = Entry {
                id: id.clone(),
                grant,
                expires_utc: None,
                granted_by: "config".into(),
                granted_at: now,
            };
            anyhow::ensure!(
                configured.insert(id.clone(), entry.clone()).is_none(),
                "duplicate standing allow"
            );
            if !removed_standing.contains(&id) {
                entries.insert(id, entry);
            }
        }
        anyhow::ensure!(
            configured
                .values()
                .chain(entries.values().filter(|entry| entry.expires_utc.is_some()))
                .map(|entry| entry.grant.index_keys())
                .sum::<usize>()
                <= MAX_INDEX_KEYS,
            "too many allow selectors"
        );
        let mut index = Index {
            entries,
            removed_standing,
            ..Index::default()
        };
        index.rebuild();
        let store = Self {
            directory,
            index: RwLock::new(index),
            standing: configured,
        };
        {
            let mut index = store.index.write().expect("allow index poisoned");
            let mut current = index.removed_standing.clone();
            current.retain(|id| store.standing.contains_key(id));
            if current != index.removed_standing {
                let entries = index.entries.clone();
                store.commit(&mut index, entries, current)?;
            }
        }
        Ok(store)
    }

    pub fn matching(
        &self,
        assertion: &bus::native_session::OriginAssertion,
        service: &str,
        command: &str,
        selector: Option<&str>,
        transport: MeshTransport,
    ) -> Option<String> {
        if !assertion.account.name_resolved {
            return None;
        }
        let index = self.index.read().unwrap_or_else(|error| error.into_inner());
        let now = Utc::now();
        for selector in selector.into_iter().map(Some).chain([None]) {
            let scope = Scope {
                node: assertion.origin_node.clone(),
                account: assertion.account.name.clone(),
                service: service.into(),
                command: command.into(),
                selector: selector.map(str::to_owned),
                tls: transport == MeshTransport::Tls,
                agent: assertion.agent == AgentMarker::Agent,
            };
            if let Some((expiry, id)) = index.by_scope.get(&scope).and_then(Matches::last)
                && *expiry > now
            {
                return Some(id.clone());
            }
        }
        None
    }

    pub fn list(&self) -> Vec<serde_json::Value> {
        let now = Utc::now();
        self.index
            .read()
            .unwrap_or_else(|error| error.into_inner())
            .entries
            .values()
            .filter(|entry| entry.expiry() > now)
            .map(Entry::wire)
            .collect()
    }

    fn commit(
        &self,
        index: &mut Index,
        entries: BTreeMap<String, Entry>,
        removed_standing: BTreeSet<String>,
    ) -> anyhow::Result<()> {
        let durable = Durable {
            entries: entries
                .values()
                .filter(|entry| entry.expires_utc.is_some())
                .cloned()
                .collect(),
            removed_standing,
        };
        let bytes = serde_json::to_vec(&durable)?;
        anyhow::ensure!(bytes.len() <= MAX_BYTES, "remote allow state exceeds limit");
        let mut next = Index {
            entries,
            removed_standing: durable.removed_standing,
            ..Index::default()
        };
        next.rebuild();
        let result = config::atomic::replace_in(&self.directory, OsStr::new(FILE_NAME), &bytes);
        if result.is_ok() || result.as_ref().is_err_and(|error| error.may_have_replaced) {
            *index = next;
        }
        Ok(result?)
    }

    pub fn grant(&self, grant: Grant, granted_by: String) -> anyhow::Result<Entry> {
        grant.validate_named_account().map_err(anyhow::Error::msg)?;
        let mut index = self
            .index
            .write()
            .unwrap_or_else(|error| error.into_inner());
        anyhow::ensure!(
            index.entries.len() + index.removed_standing.len() < MAX_GRANTS,
            "allow limit reached"
        );
        anyhow::ensure!(
            index
                .entries
                .values()
                .filter(|entry| entry.expires_utc.is_some())
                .chain(self.standing.values())
                .map(|entry| entry.grant.index_keys())
                .sum::<usize>()
                + grant.index_keys()
                <= MAX_INDEX_KEYS,
            "allow selector limit reached"
        );
        let now = Utc::now();
        let entry = Entry {
            id: format!("{:032x}", rand::random::<u128>()),
            expires_utc: Some(now + datetime::Duration::seconds(grant.seconds as i64)),
            grant,
            granted_at: now,
            granted_by,
        };
        let mut entries = index.entries.clone();
        entries.insert(entry.id.clone(), entry.clone());
        let removed_standing = index.removed_standing.clone();
        self.commit(&mut index, entries, removed_standing)?;
        Ok(entry)
    }

    pub fn remove(&self, predicate: impl Fn(&Entry) -> bool) -> anyhow::Result<Vec<Entry>> {
        let mut index = self
            .index
            .write()
            .unwrap_or_else(|error| error.into_inner());
        let removed: Vec<_> = index
            .entries
            .values()
            .filter(|entry| predicate(entry))
            .cloned()
            .collect();
        if !removed.is_empty() {
            let mut entries = index.entries.clone();
            let mut removed_standing = index.removed_standing.clone();
            for entry in &removed {
                entries.remove(&entry.id);
                if entry.expires_utc.is_none() {
                    removed_standing.insert(entry.id.clone());
                }
            }
            self.commit(&mut index, entries, removed_standing)?;
        }
        Ok(removed)
    }

    pub fn maintenance_due(
        &self,
        now: Option<DateTime<Utc>>,
        deleted: impl Fn(&str) -> Option<bool>,
    ) -> bool {
        let index = self.index.read().unwrap_or_else(|error| error.into_inner());
        index.entries.values().any(|entry| {
            deleted(&entry.grant.node) == Some(true) || now.is_some_and(|now| entry.expiry() <= now)
        }) || index
            .removed_standing
            .iter()
            .any(|id| deleted(&self.standing[id].grant.node) == Some(false))
    }

    pub fn maintain(
        &self,
        now: Option<DateTime<Utc>>,
        deleted: impl Fn(&str) -> Option<bool>,
    ) -> anyhow::Result<Vec<(&'static str, Entry)>> {
        let mut index = self
            .index
            .write()
            .unwrap_or_else(|error| error.into_inner());
        let mut entries = index.entries.clone();
        let mut tombstones = index.removed_standing.clone();
        let mut changes = Vec::new();
        entries.retain(|id, entry| {
            let operation = if deleted(&entry.grant.node) == Some(true) {
                if entry.expires_utc.is_none() {
                    tombstones.insert(id.clone());
                }
                "member_removed"
            } else if now.is_some_and(|now| entry.expiry() <= now) {
                "expired"
            } else {
                return true;
            };
            changes.push((operation, entry.clone()));
            false
        });
        let restored = index
            .removed_standing
            .iter()
            .filter(|&id| deleted(&self.standing[id].grant.node) == Some(false));
        for id in restored {
            tombstones.remove(id);
            let entry = &self.standing[id];
            entries.insert(id.clone(), entry.clone());
            changes.push(("restored", entry.clone()));
        }
        if !changes.is_empty() {
            self.commit(&mut index, entries, tombstones)?;
        }
        Ok(changes)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use bus::native_session::{AssertedAccount, HexBytes, OriginAssertion};
    use serde_json::json;

    struct TestDir(std::path::PathBuf);
    impl TestDir {
        fn new() -> Self {
            Self(std::env::temp_dir().join(format!("noded-allows-{:032x}", rand::random::<u128>())))
        }
    }
    impl Drop for TestDir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    fn grant() -> Grant {
        serde_json::from_value(json!({
            "node":"alpha","account":"alice","service":"probe","commands":["probe.poke"],"note":"example flow"
        })).unwrap()
    }

    #[test]
    fn grant_lists_and_store_have_fixed_bounds() {
        let mut grant = grant();
        grant.commands = vec!["probe.poke".into(); MAX_COMMANDS + 1];
        assert!(!grant.valid());
        grant.commands = vec!["probe.execute".into()];
        grant.ids = Some(vec!["example".into(); MAX_IDS]);
        assert!(grant.valid());
        grant.ids.as_mut().unwrap().push("overflow".into());
        assert!(!grant.valid());
        grant.ids = Some(vec!["x".repeat(MAX_ID_BYTES + 1)]);
        assert!(!grant.valid());
        grant.ids = None;
        grant.commands = vec!["probe.poke".into()];
        let directory = TestDir::new();
        let standing: Vec<_> = (0..MAX_GRANTS)
            .map(|index| {
                let mut entry = grant.clone();
                entry.note = format!("example flow {index}");
                entry
            })
            .collect();
        let default = |_: &str| Some(MeshTransport::WsD2);
        let store = Store::open(&directory.0, &standing, default).unwrap();
        assert_eq!(store.list().len(), MAX_GRANTS);
        assert!(store.grant(grant.clone(), "root".into()).is_err());
        assert!(Store::open(&directory.0, &vec![grant; MAX_GRANTS + 1], default).is_err());
    }

    #[test]
    fn standing_allows_for_maild_cover_only_calls_between_peers() {
        let open = |service: &str, commands: &[&str], change: serde_json::Value| {
            let mut value = json!({
                "node":"alpha","account":"maild","service":service,"commands":commands,"note":"chat"
            });
            for (key, field) in change.as_object().unwrap() {
                value[key] = field.clone();
            }
            let grant: Grant = serde_json::from_value(value).unwrap();
            let directory = TestDir::new();
            Store::open(&directory.0, &[grant], |_| Some(MeshTransport::WsD2))
        };
        let peer = [
            "maild.peer.change",
            "maild.peer.consent",
            "maild.peer.group",
            "maild.peer.hello",
            "maild.peer.line",
            "maild.peer.list",
            "maild.peer.person",
            "maild.peer.withdraw",
        ];
        assert_eq!(open("maild", &peer, json!({})).unwrap().list().len(), 1);
        for command in [
            "maild.submit",
            "maild.accounts.lookup",
            "maild.peer",
            "maild.peer.",
            "maild.peer.lines",
            "maild.peer.line.more",
            "maild.peer.group.more",
            "maild.peer.history",
        ] {
            assert!(open("maild", &[command], json!({})).is_err(), "{command}");
            assert!(
                open("maild", &["maild.peer.line", command], json!({})).is_err(),
                "{command} beside an allowed one"
            );
        }
        assert!(open("probe", &peer, json!({})).is_err());
        assert!(open("maild", &peer, json!({"account":"*"})).is_err());
        assert!(open("maild", &peer, json!({"agent":"allow"})).is_err());
        assert!(open("maild", &peer, json!({"note":""})).is_err());
    }

    #[test]
    fn standing_allow_takes_over_from_its_timed_twin() {
        let directory = TestDir::new();
        let mut twin = grant();
        twin.transport = Some(MeshTransport::WsD2);
        let caller = OriginAssertion {
            origin_node: "alpha".into(),
            broker_epoch: HexBytes([0; 16]),
            account: AssertedAccount {
                name: "alice".into(),
                uid: 1000,
                name_resolved: true,
            },
            session: None,
            agent: AgentMarker::Unclassified,
        };
        let id = |store: &Store| {
            store
                .matching(&caller, "probe", "probe.poke", None, MeshTransport::WsD2)
                .unwrap()
        };
        let store = Store::open(&directory.0, &[], |_| None).unwrap();
        let timed = store.grant(twin.clone(), "root".into()).unwrap();
        assert_eq!(id(&store), timed.id);
        drop(store);
        let store = Store::open(&directory.0, &[twin], |_| None).unwrap();
        assert_eq!(store.list().len(), 2);
        assert!(id(&store).starts_with("standing-"));
    }

    #[test]
    fn removed_member_standing_allow_does_not_return_after_restart() {
        let directory = TestDir::new();
        let standing = [grant()];
        let open = || Store::open(&directory.0, &standing, |_| Some(MeshTransport::WsD2)).unwrap();
        let store = open();
        assert_eq!(store.list().len(), 1);
        let removed = store.remove(|entry| entry.grant.node == "alpha").unwrap();
        assert_eq!(removed.len(), 1);
        drop(store);
        assert!(open().list().is_empty());
    }

    #[test]
    fn maintenance_panic_preserves_index_for_next_sweep() {
        let directory = TestDir::new();
        let store = Store::open(&directory.0, &[grant()], |_| Some(MeshTransport::WsD2)).unwrap();
        let failed = std::panic::catch_unwind(|| store.maintain(None, |_| panic!("fixture sweep")));
        assert!(failed.is_err());
        assert_eq!(store.list().len(), 1);
        assert!(store.maintenance_due(None, |_| Some(true)));
        let removed = store.maintain(None, |_| Some(true)).unwrap();
        assert_eq!(removed.len(), 1);
        assert!(store.list().is_empty());
        assert!(!store.maintenance_due(None, |_| Some(true)));
    }

    #[test]
    fn index_matches_node_account_transport_agent_command_and_id() {
        let directory = TestDir::new();
        let store = Store::open(&directory.0, &[], |_| None).unwrap();
        let mut grant = grant();
        grant.transport = Some(MeshTransport::Tls);
        grant.commands = vec!["probe.execute".into()];
        grant.ids = Some(vec!["read".into()]);
        let ordinary = store.grant(grant.clone(), "root".into()).unwrap();
        let find = |assertion: &OriginAssertion, command, id, transport| {
            store.matching(assertion, "probe", command, id, transport)
        };
        let mut assertion = OriginAssertion {
            origin_node: "alpha".into(),
            broker_epoch: HexBytes([1; 16]),
            account: AssertedAccount {
                name: "alice".into(),
                uid: 1234,
                name_resolved: true,
            },
            session: None,
            agent: AgentMarker::Unclassified,
        };
        assert_eq!(
            find(
                &assertion,
                "probe.execute",
                Some("read"),
                MeshTransport::Tls
            ),
            Some(ordinary.id)
        );
        assertion.account.name_resolved = false;
        assert_eq!(
            find(
                &assertion,
                "probe.execute",
                Some("read"),
                MeshTransport::Tls
            ),
            None
        );
        assertion.account.name_resolved = true;
        assert_eq!(
            find(
                &assertion,
                "probe.execute",
                Some("write"),
                MeshTransport::Tls
            ),
            None
        );
        assert_eq!(
            find(&assertion, "probe.poke", Some("read"), MeshTransport::Tls),
            None
        );
        assert_eq!(
            find(
                &assertion,
                "probe.execute",
                Some("read"),
                MeshTransport::WsD2
            ),
            None
        );
        assertion.agent = AgentMarker::Agent;
        assert_eq!(
            find(
                &assertion,
                "probe.execute",
                Some("read"),
                MeshTransport::Tls
            ),
            None
        );
        grant.agent = AgentScope::Require;
        let agent = store.grant(grant, "root".into()).unwrap();
        assert_eq!(
            find(
                &assertion,
                "probe.execute",
                Some("read"),
                MeshTransport::Tls
            ),
            Some(agent.id)
        );
        assertion.account.name = "bob".into();
        assert_eq!(
            find(
                &assertion,
                "probe.execute",
                Some("read"),
                MeshTransport::Tls
            ),
            None
        );
        assertion.account.name = "alice".into();
        assertion.origin_node = "beta".into();
        assert_eq!(
            find(
                &assertion,
                "probe.execute",
                Some("read"),
                MeshTransport::Tls
            ),
            None
        );
    }
}
