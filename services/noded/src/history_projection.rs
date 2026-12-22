// SPDX-License-Identifier: MIT OR Apache-2.0
//! History-only names. No routing decision consumes this projection.
use super::*;
use std::ops::{Deref, DerefMut};

pub(crate) const NAME_LEN_CAP: usize = 256;
const HANDLE_CAP: usize = 65_536;
pub(crate) const REASONS: &[&str] = &[
    "unknown-verb",
    "no-manifest",
    "unlisted-service",
    "remote-unvouched",
    "malformed-target",
    "refused-cross-mesh",
    "no-such-service",
    "no-such-node",
    "oversize-name",
    "unregistered-source",
    "unverified-peer",
];

/// Shared history policy for warnings and snapshot handle allocation.
pub(super) fn unlisted_identity(
    name: &str,
    origin: Origin,
    allowlist: &std::collections::HashSet<String>,
) -> bool {
    origin == Origin::Client && !allowlist.contains(name)
}

struct KnownService {
    handle: Option<String>,
    tx: mpsc::Sender<String>,
    has_manifest: bool,
    origin: Origin,
}

#[derive(Default)]
pub(super) struct Names {
    services: HashMap<String, KnownService>,
    commands: HashMap<String, Vec<(String, mpsc::Sender<String>)>>,
}

impl Names {
    pub fn vouched_command(&self, name: &str) -> bool {
        self.commands
            .get(name)
            .is_some_and(|owners| owners.iter().any(|(_, tx)| !tx.is_closed()))
    }
    pub(super) fn registered(&self, name: &str) -> bool {
        self.services
            .get(name)
            .is_some_and(|entry| !entry.tx.is_closed())
    }
}

/// All registry mutation paths (including session expiry) publish on guard
/// drop, before unlocking. A closed channel stops vouching without a sweep.
pub(crate) struct HistoryRegistry {
    // Append-only up to handle_cap. The size supplies the next serial for
    // both services and callers, even after a service unregisters.
    handles: std::sync::Mutex<HashMap<String, String>>,
    handle_cap: usize,
    registry: RwLock<HashMap<String, ServiceEntry>>,
    pub(super) names: ArcSwap<Names>,
    // The single startup-only allowlist, shared through Registry's Arc.
    pub(super) allowlist: std::collections::HashSet<String>,
}
impl HistoryRegistry {
    pub fn new(
        registry: HashMap<String, ServiceEntry>,
        allowlist: std::collections::HashSet<String>,
    ) -> Self {
        Self::with_handle_cap(registry, allowlist, HANDLE_CAP)
    }
    pub(super) fn with_handle_cap(
        registry: HashMap<String, ServiceEntry>,
        allowlist: std::collections::HashSet<String>,
        handle_cap: usize,
    ) -> Self {
        let mut handles = HashMap::new();
        let names = Self::snapshot(&registry, &allowlist, &mut handles, handle_cap);
        Self {
            handles: std::sync::Mutex::new(handles),
            handle_cap,
            registry: RwLock::new(registry),
            names: ArcSwap::from_pointee(names),
            allowlist,
        }
    }
    fn snapshot(
        registry: &HashMap<String, ServiceEntry>,
        allowlist: &std::collections::HashSet<String>,
        handles: &mut HashMap<String, String>,
        handle_cap: usize,
    ) -> Names {
        let mut names = Names::default();
        for (service, entry) in registry {
            if entry.tx.is_closed() {
                continue;
            }
            names.services.insert(
                service.clone(),
                KnownService {
                    handle: if unlisted_identity(service, entry.origin, allowlist) {
                        Some(if let Some(handle) = handles.get(service) {
                            handle.clone()
                        } else if handles.len() < handle_cap {
                            let handle = format!("svc-{}", handles.len() + 1);
                            handles.insert(service.clone(), handle.clone());
                            handle
                        } else {
                            "svc-overflow".into()
                        })
                    } else {
                        None
                    },
                    tx: entry.tx.clone(),
                    has_manifest: !entry.commands.names.is_empty(),
                    origin: entry.origin,
                },
            );
            if !allowlist.contains(service) {
                continue;
            }
            for name in &entry.commands.names {
                names
                    .commands
                    .entry(name.clone())
                    .or_default()
                    .push((service.clone(), entry.tx.clone()));
            }
        }
        names
    }
    /// Only the operator command consumes this in-memory reverse map.
    pub fn identity_map(&self) -> HashMap<String, String> {
        self.handles
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .iter()
            .filter(|(name, _)| !name.contains('/'))
            .map(|(name, handle)| (handle.clone(), name.clone()))
            .collect()
    }
    pub(super) fn caller_handle(&self, kind: &str, node: &str, identity: &str) -> String {
        // Registered service names cannot contain '/', so these keys share
        // the existing ceiling without colliding with service identities.
        let key = format!("{kind}/{node}/{identity}");
        let mut handles = self.handles.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(handle) = handles.get(&key) {
            return handle.clone();
        }
        if handles.len() >= self.handle_cap {
            return format!("{kind}-overflow");
        }
        let handle = format!("{kind}-{}", handles.len() + 1);
        handles.insert(key, handle.clone());
        handle
    }
    pub async fn read(&self) -> tokio::sync::RwLockReadGuard<'_, HashMap<String, ServiceEntry>> {
        self.registry.read().await
    }
    pub fn try_read(
        &self,
    ) -> Result<
        tokio::sync::RwLockReadGuard<'_, HashMap<String, ServiceEntry>>,
        tokio::sync::TryLockError,
    > {
        self.registry.try_read()
    }
    pub async fn write(&self) -> Write<'_> {
        Write {
            guard: self.registry.write().await,
            owner: self,
            changed: true,
            touched: false,
        }
    }
    #[cfg(test)]
    pub fn try_write(&self) -> Result<Write<'_>, tokio::sync::TryLockError> {
        Ok(Write {
            guard: self.registry.try_write()?,
            owner: self,
            changed: true,
            touched: false,
        })
    }
}
pub(crate) struct Write<'a> {
    guard: tokio::sync::RwLockWriteGuard<'a, HashMap<String, ServiceEntry>>,
    owner: &'a HistoryRegistry,
    changed: bool,
    touched: bool,
}
impl Write<'_> {
    /// Opt out only at a proven no-op site. Any later mutable access restores
    /// the fail-safe default, including future unannotated mutation paths.
    /// Snapshot inputs must not be interior-mutable outside Write. Call this
    /// only before any mutable access or maintenance on this guard.
    pub fn unchanged(mut self) -> Self {
        debug_assert!(!self.touched);
        self.changed = self.touched;
        self
    }

    pub fn maintain_now(
        &mut self,
        sessions: &mut session::Sessions,
    ) -> Result<u64, bus::native_session::SessionError> {
        let before = self.guard.len();
        let was_changed = self.changed;
        self.changed = true;
        self.touched = true;
        let result = sessions.maintain_now(&mut self.guard);
        // Maintenance only removes registry entries (suspend/revoke, including
        // descendants and clock failure); it never inserts or edits survivors.
        self.changed = was_changed || self.guard.len() != before;
        result
    }
}
impl Deref for Write<'_> {
    type Target = HashMap<String, ServiceEntry>;
    fn deref(&self) -> &Self::Target {
        &self.guard
    }
}
impl DerefMut for Write<'_> {
    fn deref_mut(&mut self) -> &mut Self::Target {
        self.touched = true;
        self.changed = true;
        &mut self.guard
    }
}
impl Drop for Write<'_> {
    fn drop(&mut self) {
        if !self.changed {
            return;
        }
        self.owner.names.store(Arc::new(HistoryRegistry::snapshot(
            &self.guard,
            &self.owner.allowlist,
            &mut self.owner.handles.lock().unwrap_or_else(|e| e.into_inner()),
            self.owner.handle_cap,
        )));
    }
}

pub(crate) struct Projector {
    pub registry: Registry,
    pub authority: Arc<ArcSwap<crate::routing::RoutingAuthority>>,
    pub node: String,
}

#[derive(Default)]
pub(crate) struct Projected {
    pub unlisted_identity: bool,
    pub from: Option<String>,
    pub to: Option<String>,
    pub command: Option<String>,
    pub reason: Option<&'static str>,
    pub name_len: Option<usize>,
    pub to_sub_len: Option<usize>,
}

impl Projector {
    /// The one local identity projection point, shared by sources and targets.
    fn local_identity(
        &self,
        name: &str,
        names: &Names,
        unlisted: &mut bool,
    ) -> Result<String, &'static str> {
        if name == "noded" {
            return Ok(name.to_owned());
        }
        let entry = names.services.get(name).ok_or("unregistered-source")?;
        if entry.tx.is_closed() {
            return Err("unregistered-source");
        }
        // Provenance comes from the creating broker path, never a prefix.
        match entry.origin {
            Origin::Logger | Origin::Monitor | Origin::Session => Ok(name.to_owned()),
            Origin::Bridge => {
                let peer = name.strip_prefix("bridge-").ok_or("unverified-peer")?;
                let authority = self.authority.load();
                match &authority.posture {
                    crate::authority::Posture::Verified(a) if a.members_full.contains_key(peer) => {
                        Ok(name.to_owned())
                    }
                    _ => Err("unverified-peer"),
                }
            }
            Origin::Client => {
                if let Some(handle) = &entry.handle {
                    *unlisted = true;
                    Ok(handle.clone())
                } else {
                    Ok(name.to_owned())
                }
            }
        }
    }
    /// Single component builder for destinations, replies and mesh sources.
    fn address(
        &self,
        raw: &str,
        peer: Option<&str>,
        names: &Names,
        unlisted: &mut bool,
    ) -> (String, Option<(&'static str, usize)>, Option<usize>) {
        let invalid = |reason| ("invalid-target".into(), Some((reason, raw.len())), None);
        if raw.len() > 253 {
            return invalid("oversize-name");
        }
        let parsed = BusTarget::parse(raw);
        if matches!(parsed, Some(BusTarget::CrossMesh { .. })) {
            return invalid("refused-cross-mesh");
        }
        let (service, node, sub) = match parsed.as_ref() {
            Some(BusTarget::Local(addr)) => (
                addr.service.as_deref().unwrap_or("noded"),
                peer.unwrap_or(&addr.node),
                addr.sub.as_ref().map(String::len),
            ),
            None if bus::wire::is_valid_label(raw) || reserved_session_name(raw) => {
                (raw, peer.unwrap_or(&self.node), None)
            }
            _ => return invalid("malformed-target"),
        };
        if node != self.node {
            let authority = self.authority.load();
            let known = match &authority.posture {
                crate::authority::Posture::Verified(a) => a.members_full.contains_key(node),
                _ => false,
            };
            if !known {
                return (
                    "unknown-target".into(),
                    Some(("no-such-node", node.len())),
                    sub,
                );
            }
            if service == "noded" {
                return (format!("{node}.bus"), None, sub);
            }
            if self.registry.allowlist.contains(service)
                || (peer.is_some() && reserved_session_name(service))
            {
                return (format!("{service}.{node}.bus"), None, sub);
            }
            return (
                format!("unknown-service.{node}.bus"),
                Some(("remote-unvouched", service.len())),
                sub,
            );
        }
        if service == "noded" {
            return (format!("{node}.bus"), None, sub);
        }
        let reason = match self.local_identity(service, names, unlisted) {
            Ok(identity) => return (identity, None, sub),
            Err("unverified-peer") => "unverified-peer",
            Err(_) => "no-such-service",
        };
        ("unknown-target".into(), Some((reason, service.len())), sub)
    }

    pub fn project(&self, observation: &Observation<'_>) -> Projected {
        let names = self.registry.names.load();
        let mut result = Projected::default();
        // Reject unregistered source text even on observations made before
        // routing has canonicalised a refused message.
        if observation.direction != ObserveDirection::MeshIn
            && observation.message.get("type") != Some("response")
            && let Some(raw) = observation.message.from_addr()
        {
            match self.local_identity(raw, &names, &mut result.unlisted_identity) {
                Ok(identity) => result.from = Some(identity),
                Err(reason) => {
                    result.from = Some("unknown-target".into());
                    result.reason = Some(reason);
                    result.name_len = Some(raw.len());
                }
            }
        }
        if observation.direction == ObserveDirection::MeshIn
            || observation.message.get("type") == Some("response")
        {
            result.from = observation.message.from_addr().map(|raw| {
                let peer = if observation.direction == ObserveDirection::MeshIn {
                    observation.peer
                } else {
                    None
                };
                let (value, issue, _) =
                    if observation.direction == ObserveDirection::MeshIn && peer.is_none() {
                        (
                            "unknown-target".into(),
                            Some(("remote-unvouched", raw.len())),
                            None,
                        )
                    } else {
                        self.address(raw, peer, &names, &mut result.unlisted_identity)
                    };
                if let Some((reason, len)) = issue {
                    result.reason = Some(reason);
                    result.name_len = Some(len);
                }
                value
            });
        }
        if let Some(raw) = observation.message.to_addr() {
            let peer = if observation.direction == ObserveDirection::MeshOut
                && observation.message.get("type") == Some("response")
            {
                observation.peer
            } else {
                None
            };
            let (value, issue, sub) =
                self.address(raw, peer, &names, &mut result.unlisted_identity);
            result.to = Some(value);
            result.to_sub_len = sub;
            if let Some((reason, len)) = issue {
                result.reason = Some(reason);
                result.name_len = Some(len);
            }
        }
        if let Some(command) = observation.message.command_name() {
            if command.len() <= bus::MAX_MANIFEST_NAME_BYTES
                && (commands::BROKER_CONTROL_VERBS.contains(&command)
                    || names.vouched_command(command))
            {
                result.command = Some(command.into());
            } else {
                result.command = Some("unknown".into());
                // Address diagnostics take precedence when both slots project.
                if result.reason.is_none() {
                    let service = if observation.message.get("type") == Some("response") {
                        observation.message.from_addr()
                    } else {
                        observation.message.to_addr()
                    };
                    let service = service.map(|s| {
                        BusTarget::parse(s)
                            .map(|a| a.local().service.clone().unwrap_or("noded".into()))
                            .unwrap_or_else(|| s.into())
                    });
                    let reason = if command.len() > bus::MAX_MANIFEST_NAME_BYTES {
                        "oversize-name"
                    } else if observation.direction != ObserveDirection::Local {
                        "remote-unvouched"
                    } else if service.as_deref() == Some("noded") {
                        "unknown-verb"
                    } else if let Some(service) = service.as_deref().filter(|s| names.registered(s))
                    {
                        if !self.registry.allowlist.contains(service) {
                            "unlisted-service"
                        } else if !names.services[service].has_manifest {
                            "no-manifest"
                        } else {
                            "unknown-verb"
                        }
                    } else {
                        "unknown-verb"
                    };
                    result.reason = Some(reason);
                    result.name_len = Some(command.len());
                }
            }
        }
        result.name_len = result.name_len.map(|len| len.min(NAME_LEN_CAP));
        result
    }
}
