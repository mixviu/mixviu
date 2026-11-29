// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright 2026 Mark Constable <mc@mixos.dev>

//! Runtime routing authority derived from the verified signed inventory.
//!
//! The posture and its route table are one immutable snapshot so admission,
//! route classification, `noded.inventory`, and `noded.peers` cannot observe
//! different epochs. An Unverified boot retains the derived `/etc` roster as a
//! compatibility fallback; once Verified, the reload don't-downgrade rule in
//! `noded` keeps the last signed table in force.

use std::collections::{BTreeMap, HashMap};
use std::net::IpAddr;
#[cfg(test)]
use std::net::SocketAddr;

use anyhow::Result;
use mesh::PeerConfig;

use crate::authority::{Posture, RoutingMember};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum RouteSource {
    SignedInventory,
    EtcRosterFallback,
}

impl RouteSource {
    pub(crate) fn label(self) -> &'static str {
        match self {
            Self::SignedInventory => "signed-inventory",
            Self::EtcRosterFallback => "etc-roster-fallback",
        }
    }
}

/// One resolved remote transport target. It owns a `PeerConfig` so the mesh
/// library's `SocketAddr`-based IPv6-safe URL construction remains the single
/// endpoint renderer.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct RouteTarget {
    peer: PeerConfig,
    selection: Option<mesh::selection::Selection>,
    dns: bool,
}

impl RouteTarget {
    fn signed(name: &str, mesh_ip: IpAddr, noded_port: u16) -> Self {
        Self {
            selection: None,
            dns: false,
            peer: PeerConfig {
                transport: None,
                name: name.to_string(),
                mesh_ip,
                noded_port,
            },
        }
    }

    fn fallback(peer: &PeerConfig) -> Self {
        Self {
            peer: peer.clone(),
            selection: None,
            dns: false,
        }
    }

    pub(crate) fn name(&self) -> &str {
        &self.peer.name
    }

    pub(crate) fn endpoint_info(&self) -> serde_json::Value {
        let peer = self.clone().into_peer();
        serde_json::json!({ "address": peer.noded_addr(), "transport": peer.transport.unwrap_or(mesh_trust::routing::EndpointTransport::WsWg), "source": if self.dns { "dns" } else { "inventory" } })
    }

    pub(crate) fn dial_candidates(&self) -> Vec<mesh_trust::routing::Endpoint> {
        self.selection
            .as_ref()
            .map(|s| s.candidates.clone())
            .unwrap_or_else(|| {
                vec![mesh_trust::routing::Endpoint {
                    addr: self.peer.noded_addr(),
                    transport: self
                        .peer
                        .transport
                        .unwrap_or(mesh_trust::routing::EndpointTransport::WsWg),
                }]
            })
    }

    pub(crate) fn mesh_ip(&self) -> IpAddr {
        self.peer.mesh_ip
    }

    pub(crate) fn noded_port(&self) -> u16 {
        self.peer.noded_port
    }

    pub(crate) fn into_peer(mut self) -> PeerConfig {
        if let Some(selection) = &self.selection {
            let endpoint = &selection.candidates[0];
            self.peer.mesh_ip = endpoint.addr.ip();
            self.peer.noded_port = endpoint.addr.port();
            self.peer.transport = Some(endpoint.transport);
        }
        self.peer
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct RouterTable {
    source: RouteSource,
    peers: BTreeMap<String, RouteTarget>,
}

impl RouterTable {
    fn signed(view: &[RoutingMember], canonical_node: &str) -> Self {
        // `strict_routing_view` rejects duplicates; collect would otherwise be last-entry-wins while fallback is first-entry-wins.
        let peers = view
            .iter()
            .filter_map(|member| match member {
                RoutingMember::ActiveBus {
                    name,
                    mesh_ip,
                    noded_port,
                    ..
                } if name != canonical_node => Some((
                    name.clone(),
                    RouteTarget::signed(name, *mesh_ip, *noded_port),
                )),
                _ => None,
            })
            .collect();
        Self {
            source: RouteSource::SignedInventory,
            peers,
        }
    }

    fn empty_signed() -> Self {
        Self {
            source: RouteSource::SignedInventory,
            peers: BTreeMap::new(),
        }
    }

    fn fallback(etc_roster: &[PeerConfig]) -> Self {
        let mut peers = BTreeMap::new();
        for peer in etc_roster {
            // Match the old `MeshConfig::find_peer` first-entry-wins behaviour
            // if a malformed fallback roster repeats a name.
            peers
                .entry(peer.name.clone())
                .or_insert_with(|| RouteTarget::fallback(peer));
        }
        Self {
            source: RouteSource::EtcRosterFallback,
            peers,
        }
    }

    pub(crate) fn source_label(&self) -> &'static str {
        self.source.label()
    }

    pub(crate) fn resolve(&self, node_name: &str) -> Option<RouteTarget> {
        self.peers.get(node_name).cloned()
    }

    pub(crate) fn peers(&self) -> impl Iterator<Item = &RouteTarget> {
        self.peers.values()
    }

    #[cfg(test)]
    pub(crate) fn desired_endpoints(&self) -> HashMap<String, SocketAddr> {
        self.peers
            .values()
            .map(|target| {
                (
                    target.name().to_string(),
                    target.clone().into_peer().noded_addr(),
                )
            })
            .collect()
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum LocalEligibility {
    ActiveBus { mesh_ip: IpAddr, noded_port: u16 },
    Missing,
    TransportOnly,
    Tombstoned,
}

impl LocalEligibility {
    pub(crate) fn label(self) -> &'static str {
        match self {
            Self::ActiveBus { .. } => "active-bus",
            Self::Missing => "missing",
            Self::TransportOnly => "transport-only",
            Self::Tombstoned => "tombstoned",
        }
    }
}

/// Signed routing is enabled only when the canonical local name is itself an
/// active Bus member. The local configured WG address is deliberately not an
/// eligibility input: bind identity belongs to the §9a `wg_bound` check.
pub(crate) fn local_eligibility(view: &[RoutingMember], canonical_node: &str) -> LocalEligibility {
    view.iter()
        .find_map(|member| match member {
            RoutingMember::ActiveBus {
                name,
                mesh_ip,
                noded_port,
                ..
            } if name == canonical_node => Some(LocalEligibility::ActiveBus {
                mesh_ip: *mesh_ip,
                noded_port: *noded_port,
            }),
            RoutingMember::TransportOnly { name, .. } if name == canonical_node => {
                Some(LocalEligibility::TransportOnly)
            }
            RoutingMember::Tombstoned { name } if name == canonical_node => {
                Some(LocalEligibility::Tombstoned)
            }
            _ => None,
        })
        .unwrap_or(LocalEligibility::Missing)
}

/// The one atomically-published authority snapshot used by admission, route
/// classification, and both inventory-reporting commands.
#[derive(Debug, Clone)]
pub(crate) struct RoutingAuthority {
    pub(crate) discovery_domain: Option<String>,
    pub(crate) keys: mesh_trust::identity::KeyAuthority,
    pub(crate) tls_keys: std::sync::Arc<mesh_trust::identity::TlsAuthority>,
    pub(crate) posture: Posture,
    pub(crate) routes: RouterTable,
    self_eligibility: Option<LocalEligibility>,
}

impl RoutingAuthority {
    pub(crate) async fn discover(&mut self) {
        let candidates = crate::discovery::candidates(self.discovery_domain.as_deref()).await;
        self.reconcile_discovery(&candidates);
    }

    pub(crate) fn reconcile_discovery(&mut self, candidates: &[mesh::selection::DnsCandidate]) {
        let members = self
            .routes
            .peers
            .iter()
            .filter_map(|(name, target)| {
                let selection = target.selection.as_ref()?;
                let keys = match &self.posture {
                    Posture::Verified(a) => a
                        .members_full
                        .get(name)
                        .map(|m| {
                            mesh_trust::admission::select_bus_tls_pubkeys(m, a.epoch)
                                .iter()
                                .map(|k| {
                                    use base64::Engine as _;
                                    base64::engine::general_purpose::STANDARD.encode(k)
                                })
                                .collect()
                        })
                        .unwrap_or_default(),
                    _ => Vec::new(),
                };
                Some((name.clone(), selection.candidates.clone(), keys))
            })
            .collect::<Vec<_>>();
        let reconciled = mesh::selection::reconcile_discovery(candidates, &members);
        tracing::info!(
            dropped = reconciled.dropped,
            key_mismatches = reconciled.key_mismatches,
            "DNS-SD reconciliation"
        );
        for (name, endpoint) in reconciled.matches {
            if let Some(target) = self.routes.peers.get_mut(&name) {
                if target.dns {
                    continue;
                }
                let selection = target.selection.as_mut().expect("selected member");
                selection.candidates.retain(|e| e != &endpoint);
                selection.candidates.insert(0, endpoint);
                target.dns = true;
            }
        }
        static SELECTIONS: std::sync::LazyLock<
            std::sync::Mutex<HashMap<String, serde_json::Value>>,
        > = std::sync::LazyLock::new(Default::default);
        let mut logged = SELECTIONS.lock().expect("selection diagnostics poisoned");
        logged.retain(|name, _| self.routes.peers.contains_key(name));
        for (name, target) in &self.routes.peers {
            let Some(selection) = &target.selection else {
                continue;
            };
            let mut info = target.endpoint_info();
            info["reason"] = serde_json::json!(selection.reason);
            if logged.get(name) != Some(&info) {
                let endpoint = &selection.candidates[0];
                tracing::info!(peer = name, address = %endpoint.addr, transport = ?endpoint.transport, reason = selection.reason, source = if target.dns { "dns" } else { "inventory" }, "selected routed address");
                logged.insert(name.clone(), info);
            }
        }
    }

    pub(crate) fn select(&mut self, tls_capable: bool, legacy: config::node::LegacyTransport) {
        static REFUSALS: std::sync::LazyLock<
            std::sync::Mutex<HashMap<String, mesh::DiagnosticLog>>,
        > = std::sync::LazyLock::new(Default::default);
        let verified = match &self.posture {
            Posture::Verified(a) => Some(a),
            _ => None,
        };
        self.routes.peers.retain(|name, target| {
            let endpoints = verified
                .and_then(|a| {
                    a.routing_view.iter().find_map(|m| match m {
                        RoutingMember::ActiveBus {
                            name: n, endpoints, ..
                        } if n == name => Some(endpoints.as_deref()),
                        _ => None,
                    })
                })
                .flatten();
            let has_key = verified
                .and_then(|a| {
                    a.members_full.get(name).map(|m| {
                        !mesh_trust::admission::select_bus_tls_pubkeys(m, a.epoch).is_empty()
                    })
                })
                .unwrap_or(false);
            match mesh::selection::select_endpoint(
                endpoints,
                target.mesh_ip(),
                target.noded_port(),
                tls_capable,
                legacy,
                has_key,
                verified.is_none(),
            ) {
                Ok(selection) => {
                    target.selection = Some(selection);
                    true
                }
                Err(class) => {
                    mesh::tls::DIAL_REFUSALS.record_policy(class);
                    let mut logs = REFUSALS.lock().expect("selection diagnostics poisoned");
                    if let Some((count, total)) = logs
                        .entry(name.clone())
                        .or_default()
                        .record(std::time::Instant::now())
                    {
                        tracing::warn!(
                            peer = name,
                            class,
                            count,
                            total,
                            "routed address refused (coalesced)"
                        );
                    }
                    false
                }
            }
        });
    }

    pub(crate) fn new(
        posture: Posture,
        canonical_node: &str,
        configured_mesh_addr: &str,
        _listener_port: u16,
        etc_roster: &[PeerConfig],
    ) -> Self {
        let (routes, self_eligibility) = match &posture {
            Posture::Verified(accepted) => {
                warn_port_divergence(&accepted.routing_view, etc_roster);
                let eligibility = local_eligibility(&accepted.routing_view, canonical_node);
                let routes = match eligibility {
                    LocalEligibility::ActiveBus { mesh_ip, .. } => {
                        match configured_mesh_addr.parse::<IpAddr>() {
                            Ok(configured) if configured != mesh_ip => tracing::warn!(
                                node = canonical_node,
                                signed_mesh_ip = %mesh_ip,
                                configured_mesh_addr = %configured,
                                "signed self routed address differs from local mesh configuration; routing remains enabled by name"
                            ),
                            Err(error) => tracing::warn!(
                                node = canonical_node,
                                configured_mesh_addr,
                                error = %error,
                                "local mesh address is not an IP address; signed routing remains enabled by name"
                            ),
                            _ => {}
                        }
                        RouterTable::signed(&accepted.routing_view, canonical_node)
                    }
                    eligibility => {
                        tracing::warn!(
                            node = canonical_node,
                            ?eligibility,
                            "canonical node is not an active Bus member; signed remote routing disabled"
                        );
                        RouterTable::empty_signed()
                    }
                };
                (routes, Some(eligibility))
            }
            Posture::Unverified { .. } => (RouterTable::fallback(etc_roster), None),
        };
        let keys = match &posture {
            Posture::Verified(a) => mesh_trust::identity::KeyAuthority::new(
                &a.members_full,
                a.epoch,
                a.recovery_generation,
            ),
            Posture::Unverified { .. } => Default::default(),
        };
        let tls_keys = std::sync::Arc::new(match &posture {
            Posture::Verified(a) => mesh_trust::identity::TlsAuthority::new(
                &a.members_full,
                a.epoch,
                a.recovery_generation,
            ),
            Posture::Unverified { .. } => Default::default(),
        });
        Self {
            discovery_domain: None,
            keys,
            tls_keys,
            posture,
            routes,
            self_eligibility,
        }
    }

    pub(crate) fn self_eligibility_label(&self) -> Option<&'static str> {
        self.self_eligibility.map(LocalEligibility::label)
    }

    pub(crate) fn signed_self_noded_port(&self) -> Option<u16> {
        match self.self_eligibility {
            Some(LocalEligibility::ActiveBus { noded_port, .. }) => Some(noded_port),
            _ => None,
        }
    }

    pub(crate) fn revision(&self) -> mesh::AuthorityRevision {
        match &self.posture {
            Posture::Verified(accepted) => mesh::AuthorityRevision {
                epoch: accepted.epoch,
                recovery_generation: accepted.recovery_generation,
            },
            Posture::Unverified { .. } => mesh::AuthorityRevision::default(),
        }
    }
}

fn warn_port_divergence(view: &[RoutingMember], etc_roster: &[PeerConfig]) {
    for member in view {
        let RoutingMember::ActiveBus {
            name, noded_port, ..
        } = member
        else {
            continue;
        };
        // First-entry-wins by name, matching `RouterTable::fallback` — a later
        // duplicate roster entry's port is never effective, so never warn on it.
        let Some(peer) = etc_roster.iter().find(|peer| peer.name == *name) else {
            continue;
        };
        if peer.noded_port == *noded_port {
            continue;
        }
        tracing::warn!(
            member = name,
            etc_noded_port = peer.noded_port,
            signed_noded_port = noded_port,
            "ignoring divergent /etc broker port; signed inventory endpoint is authoritative"
        );
    }
}

pub(crate) fn validate_node_name(mesh_node_name: &str, canonical_node: &str) -> Result<()> {
    anyhow::ensure!(
        mesh_node_name == canonical_node,
        "mesh config node_name {mesh_node_name:?} does not match canonical node {canonical_node:?}"
    );
    Ok(())
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicU64, Ordering};

    use tracing_subscriber::Layer;
    use tracing_subscriber::layer::{Context, SubscriberExt};

    use mesh::DEFAULT_NODED_PORT;

    use super::*;
    use crate::authority::Accepted;

    fn accepted(routing_view: Vec<RoutingMember>) -> Posture {
        Posture::Verified(Accepted {
            epoch: 7,
            recovery_generation: 0,
            via_recovery: false,
            mesh: "mesh.example".into(),
            hash: "authority-hash".into(),
            verified_by: vec![],
            verify_keys: vec![],
            members: vec![],
            routing_view,
            members_full: BTreeMap::new(),
        })
    }

    fn active_at(name: &str, ip: &str, noded_port: u16) -> RoutingMember {
        RoutingMember::ActiveBus {
            name: name.into(),
            mesh_ip: ip.parse().unwrap(),
            noded_port,
            endpoints: None,
        }
    }

    fn active(name: &str, ip: &str) -> RoutingMember {
        active_at(name, ip, DEFAULT_NODED_PORT)
    }

    #[test]
    fn epoch_27_shape_preserves_all_five_legacy_peers_and_custom_ports() {
        for port in [DEFAULT_NODED_PORT, 4321] {
            let view = (1..=6)
                .map(|i| active_at(&format!("node{i}"), &format!("192.0.2.{i}"), port))
                .collect();
            let mut posture = accepted(view);
            if let Posture::Verified(a) = &mut posture {
                a.epoch = 27;
            }
            let mut authority =
                RoutingAuthority::new(posture.clone(), "node1", "192.0.2.1", port, &[]);
            let before = authority.routes.desired_endpoints();
            authority.select(false, config::node::LegacyTransport::Allow);
            assert_eq!(authority.routes.desired_endpoints(), before);
            assert_eq!(before.len(), 5);
            for target in authority.routes.peers() {
                let peer = target.clone().into_peer();
                assert_eq!(
                    peer.noded_url(),
                    format!("ws://{}:{port}/ws", target.mesh_ip())
                );
                assert_eq!(
                    target.selection.as_ref().unwrap().reason,
                    "implicit-no-endpoints"
                );
            }
            let mut refused = RoutingAuthority::new(posture, "node1", "192.0.2.1", port, &[]);
            refused.select(false, config::node::LegacyTransport::Refuse);
            assert!(refused.routes.desired_endpoints().is_empty());
        }
    }

    #[test]
    fn empty_endpoints_do_not_inherit_legacy_and_roster_obeys_legacy() {
        let mut empty = active("beta", "192.0.2.2");
        if let RoutingMember::ActiveBus { endpoints, .. } = &mut empty {
            *endpoints = Some(vec![]);
        }
        let mut authority = RoutingAuthority::new(
            accepted(vec![
                active("alpha", "192.0.2.1"),
                empty,
                active("gamma", "192.0.2.3"),
            ]),
            "alpha",
            "192.0.2.1",
            4200,
            &[],
        );
        authority.select(false, config::node::LegacyTransport::Allow);
        assert!(authority.routes.resolve("beta").is_none());
        assert!(authority.routes.resolve("gamma").is_some());
        for legacy in [
            config::node::LegacyTransport::Allow,
            config::node::LegacyTransport::Refuse,
        ] {
            let mut authority = RoutingAuthority::new(
                Posture::Unverified {
                    reason: "test".into(),
                },
                "alpha",
                "192.0.2.1",
                4200,
                &[etc_peer("beta", "192.0.2.2", 4300)],
            );
            authority.select(false, legacy);
            assert_eq!(
                authority.routes.resolve("beta").is_some(),
                legacy == config::node::LegacyTransport::Allow
            );
        }
    }

    #[test]
    fn legacy_refusals_warn_once_per_peer_across_recomputed_views() {
        let warns = Arc::new(AtomicU64::new(0));
        let subscriber = tracing_subscriber::registry().with(CountWarns(warns.clone()));
        tracing::subscriber::with_default(subscriber, || {
            tracing::callsite::rebuild_interest_cache();
            let view = std::iter::once(active("legacy-self", "192.0.2.1"))
                .chain(
                    (2..=6).map(|i| active(&format!("legacy-refuse-{i}"), &format!("192.0.2.{i}"))),
                )
                .collect::<Vec<_>>();
            for _ in 0..3 {
                let mut authority = RoutingAuthority::new(
                    accepted(view.clone()),
                    "legacy-self",
                    "192.0.2.1",
                    4200,
                    &[],
                );
                authority.select(false, config::node::LegacyTransport::Refuse);
                assert!(authority.routes.desired_endpoints().is_empty());
            }
        });
        assert_eq!(warns.load(Ordering::Relaxed), 5);
    }

    #[test]
    fn old_roster_tls_port_loads_but_cannot_choose_tls() {
        let roster: mesh::MeshConfig = config::from_conf_mix_str("node_name: 'alpha'\npeers: [{name: 'beta', mesh_ip: '192.0.2.2', noded_port: 4300, tls_port: 4400}]\n").unwrap();
        let peer = roster.peers[0].clone();
        assert_eq!(peer.noded_url(), "ws://192.0.2.2:4300/ws");
        let mut authority = RoutingAuthority::new(
            accepted(vec![
                active("alpha", "192.0.2.1"),
                active("beta", "192.0.2.2"),
            ]),
            "alpha",
            "192.0.2.1",
            4200,
            &[peer],
        );
        authority.select(false, config::node::LegacyTransport::Allow);
        assert_eq!(
            authority
                .routes
                .resolve("beta")
                .unwrap()
                .into_peer()
                .noded_url(),
            "ws://192.0.2.2:4200/ws"
        );
    }

    fn etc_peer(name: &str, ip: &str, port: u16) -> PeerConfig {
        PeerConfig {
            transport: None,
            name: name.into(),
            mesh_ip: ip.parse().unwrap(),
            noded_port: port,
        }
    }

    #[test]
    fn verified_routes_active_bus_members_minus_self_with_signed_port() {
        let posture = accepted(vec![
            active("alpha", "192.0.2.1"),
            active_at("beta", "192.0.2.2", 4300),
            RoutingMember::TransportOnly {
                name: "gamma".into(),
                mesh_ip: "192.0.2.3".parse().unwrap(),
            },
        ]);
        let authority = RoutingAuthority::new(
            posture,
            "alpha",
            "192.0.2.1",
            DEFAULT_NODED_PORT,
            &[etc_peer("beta", "192.0.2.99", 4300)],
        );

        assert_eq!(authority.routes.source_label(), "signed-inventory");
        assert!(authority.routes.resolve("alpha").is_none());
        assert!(authority.routes.resolve("gamma").is_none());
        let beta = authority.routes.resolve("beta").unwrap();
        assert_eq!(beta.mesh_ip(), "192.0.2.2".parse::<IpAddr>().unwrap());
        assert_eq!(beta.noded_port(), 4300);
    }

    #[test]
    fn verified_membership_replaces_etc_membership() {
        let authority = RoutingAuthority::new(
            accepted(vec![
                active("alpha", "192.0.2.1"),
                active("gamma", "192.0.2.3"),
            ]),
            "alpha",
            "192.0.2.1",
            DEFAULT_NODED_PORT,
            &[etc_peer("beta", "192.0.2.2", 4300)],
        );

        assert!(authority.routes.resolve("beta").is_none());
        assert_eq!(
            authority.routes.resolve("gamma").unwrap().mesh_ip(),
            "192.0.2.3".parse::<IpAddr>().unwrap()
        );
    }

    #[test]
    fn unverified_fallback_preserves_etc_addresses_and_custom_ports() {
        let authority = RoutingAuthority::new(
            Posture::Unverified {
                reason: "migration".into(),
            },
            "alpha",
            "192.0.2.1",
            DEFAULT_NODED_PORT,
            &[
                etc_peer("beta", "192.0.2.2", 4300),
                etc_peer("gamma", "192.0.2.3", 4400),
            ],
        );

        assert_eq!(authority.routes.source_label(), "etc-roster-fallback");
        assert_eq!(authority.routes.resolve("beta").unwrap().noded_port(), 4300);
        assert_eq!(
            authority.routes.resolve("gamma").unwrap().noded_port(),
            4400
        );
    }

    #[test]
    fn missing_transport_only_or_tombstoned_self_disables_signed_routes() {
        let cases = [
            (vec![active("beta", "192.0.2.2")], "missing"),
            (
                vec![
                    RoutingMember::TransportOnly {
                        name: "alpha".into(),
                        mesh_ip: "192.0.2.1".parse().unwrap(),
                    },
                    active("beta", "192.0.2.2"),
                ],
                "transport-only",
            ),
            (
                vec![
                    RoutingMember::Tombstoned {
                        name: "alpha".into(),
                    },
                    active("beta", "192.0.2.2"),
                ],
                "tombstoned",
            ),
        ];

        for (view, expected_eligibility) in cases {
            let authority = RoutingAuthority::new(
                accepted(view),
                "alpha",
                "192.0.2.1",
                DEFAULT_NODED_PORT,
                &[],
            );
            assert_eq!(authority.routes.source_label(), "signed-inventory");
            assert!(authority.routes.peers().next().is_none());
            assert_eq!(
                authority.self_eligibility_label(),
                Some(expected_eligibility)
            );
        }
    }

    struct CountWarns(Arc<AtomicU64>);

    impl<S: tracing::Subscriber> Layer<S> for CountWarns {
        fn on_event(&self, event: &tracing::Event<'_>, _: Context<'_, S>) {
            if *event.metadata().level() == tracing::Level::WARN {
                self.0.fetch_add(1, Ordering::Relaxed);
            }
        }
    }

    #[test]
    fn wrong_local_mesh_addr_warns_but_does_not_disable_name_eligible_routes() {
        let warns = Arc::new(AtomicU64::new(0));
        let subscriber = tracing_subscriber::registry().with(CountWarns(warns.clone()));
        let authority = tracing::subscriber::with_default(subscriber, || {
            tracing::callsite::rebuild_interest_cache();
            RoutingAuthority::new(
                accepted(vec![
                    active("alpha", "192.0.2.1"),
                    active("beta", "192.0.2.2"),
                ]),
                "alpha",
                "192.0.2.99",
                DEFAULT_NODED_PORT,
                &[],
            )
        });

        assert!(authority.routes.resolve("beta").is_some());
        assert_eq!(warns.load(Ordering::Relaxed), 1);
    }

    #[test]
    fn wrong_local_listener_port_is_exposed_without_disabling_routes() {
        let warns = Arc::new(AtomicU64::new(0));
        let subscriber = tracing_subscriber::registry().with(CountWarns(warns.clone()));
        let authority = tracing::subscriber::with_default(subscriber, || {
            tracing::callsite::rebuild_interest_cache();
            RoutingAuthority::new(
                accepted(vec![
                    active_at("alpha", "192.0.2.1", 4300),
                    active_at("beta", "192.0.2.2", 4400),
                ]),
                "alpha",
                "192.0.2.1",
                DEFAULT_NODED_PORT,
                &[],
            )
        });

        assert_eq!(authority.routes.resolve("beta").unwrap().noded_port(), 4400);
        assert_eq!(authority.signed_self_noded_port(), Some(4300));
        assert_eq!(warns.load(Ordering::Relaxed), 0);
    }

    #[test]
    fn signed_active_members_with_custom_etc_ports_warn_once_each() {
        let warns = Arc::new(AtomicU64::new(0));
        let subscriber = tracing_subscriber::registry().with(CountWarns(warns.clone()));
        let authority = tracing::subscriber::with_default(subscriber, || {
            tracing::callsite::rebuild_interest_cache();
            RoutingAuthority::new(
                accepted(vec![
                    active("alpha", "192.0.2.1"),
                    active("beta", "192.0.2.2"),
                    RoutingMember::TransportOnly {
                        name: "gamma".into(),
                        mesh_ip: "192.0.2.3".parse().unwrap(),
                    },
                ]),
                "alpha",
                "192.0.2.1",
                DEFAULT_NODED_PORT,
                &[
                    etc_peer("alpha", "192.0.2.1", 4300),
                    etc_peer("beta", "192.0.2.2", 4400),
                    etc_peer("gamma", "192.0.2.3", 4500),
                ],
            )
        });

        assert_eq!(warns.load(Ordering::Relaxed), 2);
        assert_eq!(
            authority.routes.resolve("beta").unwrap().noded_port(),
            DEFAULT_NODED_PORT
        );
    }

    #[test]
    fn duplicate_etc_name_warns_by_first_entry_only() {
        // /etc roster semantics are first-entry-wins (`RouterTable::fallback`),
        // so a later duplicate's divergent port must not produce a warning.
        let warns = Arc::new(AtomicU64::new(0));
        let subscriber = tracing_subscriber::registry().with(CountWarns(warns.clone()));
        tracing::subscriber::with_default(subscriber, || {
            tracing::callsite::rebuild_interest_cache();
            RoutingAuthority::new(
                accepted(vec![
                    active("alpha", "192.0.2.1"),
                    active("beta", "192.0.2.2"),
                ]),
                "alpha",
                "192.0.2.1",
                DEFAULT_NODED_PORT,
                &[
                    etc_peer("beta", "192.0.2.2", DEFAULT_NODED_PORT),
                    etc_peer("beta", "192.0.2.2", 4300),
                ],
            )
        });

        assert_eq!(warns.load(Ordering::Relaxed), 0);
    }

    #[test]
    fn matching_non_default_etc_and_signed_ports_do_not_warn() {
        let warns = Arc::new(AtomicU64::new(0));
        let subscriber = tracing_subscriber::registry().with(CountWarns(warns.clone()));
        tracing::subscriber::with_default(subscriber, || {
            tracing::callsite::rebuild_interest_cache();
            RoutingAuthority::new(
                accepted(vec![
                    active("alpha", "192.0.2.1"),
                    active_at("beta", "192.0.2.2", 4300),
                ]),
                "alpha",
                "192.0.2.1",
                DEFAULT_NODED_PORT,
                &[etc_peer("beta", "192.0.2.2", 4300)],
            )
        });

        assert_eq!(warns.load(Ordering::Relaxed), 0);
    }

    #[test]
    fn port_only_epoch_change_preserves_the_owned_message_snapshot() {
        let old = RoutingAuthority::new(
            accepted(vec![
                active("alpha", "192.0.2.1"),
                active_at("beta", "192.0.2.2", DEFAULT_NODED_PORT),
            ]),
            "alpha",
            "192.0.2.1",
            DEFAULT_NODED_PORT,
            &[],
        );
        let captured = old.routes.resolve("beta").unwrap();
        let new = RoutingAuthority::new(
            accepted(vec![
                active("alpha", "192.0.2.1"),
                active_at("beta", "192.0.2.2", 4300),
            ]),
            "alpha",
            "192.0.2.1",
            DEFAULT_NODED_PORT,
            &[],
        );

        assert_eq!(captured.mesh_ip(), "192.0.2.2".parse::<IpAddr>().unwrap());
        assert_eq!(captured.noded_port(), DEFAULT_NODED_PORT);
        assert_eq!(new.routes.resolve("beta").unwrap().noded_port(), 4300);
    }

    #[test]
    fn one_arc_swap_publication_replaces_posture_and_routes_together() {
        let fallback = RoutingAuthority::new(
            Posture::Unverified {
                reason: "migration".into(),
            },
            "alpha",
            "192.0.2.1",
            DEFAULT_NODED_PORT,
            &[etc_peer("beta", "192.0.2.2", 4300)],
        );
        let cell = arc_swap::ArcSwap::from_pointee(fallback);
        let verified = RoutingAuthority::new(
            accepted(vec![
                active("alpha", "192.0.2.1"),
                active("gamma", "192.0.2.3"),
            ]),
            "alpha",
            "192.0.2.1",
            DEFAULT_NODED_PORT,
            &[],
        );
        cell.store(Arc::new(verified));

        let loaded = cell.load();
        assert!(matches!(
            &loaded.posture,
            Posture::Verified(accepted) if accepted.epoch == 7
        ));
        assert_eq!(loaded.routes.source_label(), "signed-inventory");
        assert!(loaded.routes.resolve("beta").is_none());
        assert!(loaded.routes.resolve("gamma").is_some());
    }

    #[test]
    fn removed_member_is_not_resolved_after_publication() {
        let old = RoutingAuthority::new(
            accepted(vec![
                active("alpha", "192.0.2.1"),
                active("beta", "192.0.2.2"),
            ]),
            "alpha",
            "192.0.2.1",
            DEFAULT_NODED_PORT,
            &[],
        );
        let already_classified = old.routes.resolve("beta").unwrap();
        let new = RoutingAuthority::new(
            accepted(vec![
                active("alpha", "192.0.2.1"),
                active("gamma", "192.0.2.3"),
            ]),
            "alpha",
            "192.0.2.1",
            DEFAULT_NODED_PORT,
            &[],
        );

        assert_eq!(already_classified.name(), "beta");
        assert!(new.routes.resolve("beta").is_none());
    }

    #[test]
    fn node_name_validation_rejects_split_local_identity() {
        assert!(validate_node_name("alpha", "alpha").is_ok());
        let error = validate_node_name("beta", "alpha").unwrap_err();
        assert!(error.to_string().contains("does not match canonical node"));
    }
}
