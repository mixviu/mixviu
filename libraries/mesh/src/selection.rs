// SPDX-License-Identifier: MIT OR Apache-2.0
//! Transport policy, independent of admission and frame policy.
use std::net::{IpAddr, SocketAddr};
use config::node::LegacyTransport;
use mesh_trust::routing::{Endpoint, EndpointTransport};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Selection {
    /// All retries stay in this signed order and this transport.
    pub candidates: Vec<Endpoint>,
    pub reason: String,
}

pub fn select_endpoint(
    endpoints: Option<&[Endpoint]>,
    mesh_ip: IpAddr,
    noded_port: u16,
    local_tls_capable: bool,
    legacy: LegacyTransport,
    has_bus_tls_key: bool,
    roster_fallback: bool,
) -> Result<Selection, &'static str> {
    let listed = endpoints.unwrap_or(&[]);
    let tls: Vec<_> = listed.iter().filter(|e| e.transport == EndpointTransport::Tls).cloned().collect();
    if local_tls_capable && !tls.is_empty() {
        if !has_bus_tls_key { return Err("missing-bus-tls-key"); }
        return Ok(Selection { candidates: tls, reason: "signed-tls".into() });
    }
    let candidates = match endpoints {
        None => vec![Endpoint { addr: SocketAddr::new(mesh_ip, noded_port), transport: EndpointTransport::WsWg }],
        Some(list) => list.iter().filter(|e| e.transport == EndpointTransport::WsWg).cloned().collect(),
    };
    if candidates.is_empty() { return Err("no-usable-endpoint"); }
    if legacy == LegacyTransport::Refuse { return Err("legacy-refused"); }
    let mut reason = if roster_fallback { "etc-roster-fallback" } else if endpoints.is_none() { "implicit-no-endpoints" } else { "signed-ws-wg" }.to_string();
    if !tls.is_empty() { reason.push_str(";local-not-tls-capable"); }
    Ok(Selection { candidates, reason })
}

/// DNS supplies locations only. Inventory remains the endpoint authority.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DnsCandidate {
    pub address: SocketAddr,
    pub key: Option<String>,
}

#[derive(Debug, Default, PartialEq, Eq)]
pub struct DiscoveryReconciliation {
    pub matches: Vec<(String, Endpoint)>,
    pub dropped: usize,
    pub key_mismatches: usize,
}

pub fn reconcile_discovery(
    candidates: &[DnsCandidate],
    members: &[(String, Vec<Endpoint>, Vec<String>)],
) -> DiscoveryReconciliation {
    let mut result = DiscoveryReconciliation::default();
    for candidate in candidates {
        let found = members.iter().find_map(|(name, endpoints, keys)| endpoints.iter()
            .find(|e| e.transport == EndpointTransport::Tls && e.addr == candidate.address)
            .map(|e| (name, e, keys)));
        if let Some((name, endpoint, keys)) = found {
            if candidate.key.as_ref().is_some_and(|key| !keys.contains(key)) { result.key_mismatches += 1; }
            let matched = (name.clone(), endpoint.clone());
            if !result.matches.contains(&matched) { result.matches.push(matched); }
        } else { result.dropped += 1; }
    }
    result
}
