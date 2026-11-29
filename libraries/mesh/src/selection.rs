// SPDX-License-Identifier: MIT OR Apache-2.0
//! Transport policy, independent of admission and frame policy.
use config::node::LegacyTransport;
use mesh_trust::routing::{Endpoint, EndpointTransport};
use std::net::{IpAddr, SocketAddr};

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
    let tls: Vec<_> = listed
        .iter()
        .filter(|e| e.transport == EndpointTransport::Tls)
        .cloned()
        .collect();
    if local_tls_capable && !tls.is_empty() {
        if !has_bus_tls_key {
            return Err("missing-bus-tls-key");
        }
        return Ok(Selection {
            candidates: tls,
            reason: "signed-tls".into(),
        });
    }
    let candidates = match endpoints {
        None => vec![Endpoint {
            addr: SocketAddr::new(mesh_ip, noded_port),
            transport: EndpointTransport::WsWg,
        }],
        Some(list) => list
            .iter()
            .filter(|e| e.transport == EndpointTransport::WsWg)
            .cloned()
            .collect(),
    };
    if candidates.is_empty() {
        return Err("no-usable-endpoint");
    }
    if legacy == LegacyTransport::Refuse {
        return Err("legacy-refused");
    }
    let mut reason = if roster_fallback {
        "etc-roster-fallback"
    } else if endpoints.is_none() {
        "implicit-no-endpoints"
    } else {
        "signed-ws-wg"
    }
    .to_string();
    if !tls.is_empty() {
        reason.push_str(";local-not-tls-capable");
    }
    Ok(Selection { candidates, reason })
}

/// DNS supplies locations only. Inventory remains the endpoint authority.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DnsCandidate {
    /// Stable identity of the instance SRV, shared by all its addresses.
    pub srv: String,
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
    let mut seen = std::collections::HashSet::new();
    let mut matched_srvs = std::collections::HashSet::new();
    for candidate in candidates {
        seen.insert(&candidate.srv);
        let found = members.iter().find_map(|(name, endpoints, keys)| {
            endpoints
                .iter()
                .find(|e| e.transport == EndpointTransport::Tls && e.addr == candidate.address)
                .map(|e| (name, e, keys))
        });
        if let Some((name, endpoint, keys)) = found {
            matched_srvs.insert(&candidate.srv);
            if candidate
                .key
                .as_ref()
                .is_some_and(|key| !keys.contains(key))
            {
                result.key_mismatches += 1;
            }
            let matched = (name.clone(), endpoint.clone());
            if !result.matches.contains(&matched) {
                result.matches.push(matched);
            }
        }
    }
    result.dropped = seen.difference(&matched_srvs).count();
    // DNS answer order is untrusted. Preserve the signed endpoint preference.
    result.matches.sort_by_key(|(name, endpoint)| {
        members
            .iter()
            .enumerate()
            .find_map(|(member_index, (member, endpoints, _))| {
                (member == name)
                    .then(|| {
                        endpoints
                            .iter()
                            .position(|e| e == endpoint)
                            .map(|index| (member_index, index))
                    })
                    .flatten()
            })
    });
    result
}

#[cfg(test)]
mod tests {
    use super::*;
    use EndpointTransport::{Tls, WsWg};
    use LegacyTransport::{Allow, Refuse};
    fn ep(port: u16, transport: EndpointTransport) -> Endpoint {
        Endpoint {
            addr: SocketAddr::new("192.0.2.2".parse().unwrap(), port),
            transport,
        }
    }
    fn choose(
        endpoints: Option<&[Endpoint]>,
        capable: bool,
        legacy: LegacyTransport,
        key: bool,
    ) -> Result<Selection, &'static str> {
        select_endpoint(
            endpoints,
            "192.0.2.2".parse().unwrap(),
            4300,
            capable,
            legacy,
            key,
            false,
        )
    }
    #[test]
    fn legacy_matrix_and_signed_order() {
        for capable in [false, true] {
            assert_eq!(
                choose(None, capable, Allow, false).unwrap().candidates,
                vec![ep(4300, WsWg)]
            );
            assert_eq!(choose(None, capable, Refuse, false), Err("legacy-refused"));
            assert_eq!(
                choose(Some(&[]), capable, Allow, false),
                Err("no-usable-endpoint")
            );
        }
        let both = [ep(4400, Tls), ep(4200, WsWg), ep(4500, Tls)];
        for legacy in [Allow, Refuse] {
            let selected = choose(Some(&both), true, legacy, true).unwrap();
            assert_eq!(selected.candidates, vec![ep(4400, Tls), ep(4500, Tls)]);
            assert_eq!(
                choose(Some(&both), true, legacy, false),
                Err("missing-bus-tls-key")
            );
        }
        let selected = choose(Some(&both), false, Allow, true).unwrap();
        assert_eq!(selected.candidates, vec![ep(4200, WsWg)]);
        assert_eq!(selected.reason, "signed-ws-wg;local-not-tls-capable");
        assert_eq!(
            choose(Some(&both), false, Refuse, true),
            Err("legacy-refused")
        );
        assert_eq!(
            choose(Some(&[ep(4400, Tls)]), false, Allow, true),
            Err("no-usable-endpoint")
        );
        let fallback = select_endpoint(
            None,
            "192.0.2.2".parse().unwrap(),
            4300,
            false,
            Allow,
            false,
            true,
        )
        .unwrap();
        assert_eq!(fallback.reason, "etc-roster-fallback");
        assert_eq!(fallback.candidates, vec![ep(4300, WsWg)]);
    }

    #[test]
    fn admission_and_frame_policy_are_independent() {
        for admission in ["off", "observe", "enforce"] {
            for frame in ["off", "observe", "enforce"] {
                let config: config::node::NodedConfig = serde_json::from_value(serde_json::json!({"admission": admission, "frame_policy": frame, "legacy_transport": "allow"})).unwrap();
                assert_eq!(
                    choose(None, false, config.legacy_transport.unwrap(), false)
                        .unwrap()
                        .candidates,
                    vec![ep(4300, WsWg)]
                );
            }
        }
    }

    #[test]
    fn dns_requires_exact_signed_tls_location_and_ignores_txt_key() {
        let members = vec![(
            "beta".into(),
            vec![ep(4400, Tls), ep(4200, WsWg)],
            vec!["signed-key".into()],
        )];
        let candidate = DnsCandidate {
            srv: "beta.example.org:4400".into(),
            address: ep(4400, Tls).addr,
            key: Some("signed-key".into()),
        };
        let valid = reconcile_discovery(std::slice::from_ref(&candidate), &members);
        let forged = reconcile_discovery(
            &[DnsCandidate {
                key: Some("forged".into()),
                ..candidate
            }],
            &members,
        );
        assert_eq!(valid.matches, forged.matches);
        assert_eq!(forged.key_mismatches, 1);
        let unknown = reconcile_discovery(
            &[
                DnsCandidate {
                    srv: ep(4999, Tls).addr.to_string(),
                    address: ep(4999, Tls).addr,
                    key: None,
                },
                DnsCandidate {
                    srv: ep(4999, Tls).addr.to_string(),
                    address: ep(4200, WsWg).addr,
                    key: None,
                },
            ],
            &members,
        );
        assert_eq!(
            unknown.dropped, 1,
            "one non-member SRV with two address candidates"
        );
        assert!(unknown.matches.is_empty());
        let members = vec![("beta".into(), vec![ep(4400, Tls), ep(4500, Tls)], vec![])];
        let reversed = [
            DnsCandidate {
                srv: "beta.example.org:4400".into(),
                address: ep(4500, Tls).addr,
                key: None,
            },
            DnsCandidate {
                srv: "beta.example.org:4400".into(),
                address: ep(4400, Tls).addr,
                key: None,
            },
        ];
        assert_eq!(
            reconcile_discovery(&reversed, &members).matches,
            vec![
                ("beta".into(), ep(4400, Tls)),
                ("beta".into(), ep(4500, Tls))
            ]
        );
    }
}
