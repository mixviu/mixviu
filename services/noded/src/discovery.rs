// SPDX-License-Identifier: MIT OR Apache-2.0
//! DNS-SD is untrusted location evidence, never membership or key authority.
use hickory_resolver::proto::rr::{RData, RecordType};
use mesh::selection::DnsCandidate;
use std::net::{IpAddr, SocketAddr};
use std::time::Duration;

trait Lookup {
    async fn records(&self, name: &str, kind: RecordType) -> anyhow::Result<Vec<RData>>;
}

impl Lookup for hickory_resolver::TokioResolver {
    async fn records(&self, name: &str, kind: RecordType) -> anyhow::Result<Vec<RData>> {
        use hickory_resolver::net::{DnsError, NetError, NoRecords};
        use hickory_resolver::proto::op::ResponseCode;
        match self.lookup(name, kind).await {
            Ok(lookup) => Ok(lookup.answers().iter().map(|r| r.data.clone()).collect()),
            // An IPv4-only signed location need not publish AAAA (or vice versa).
            Err(NetError::Dns(DnsError::NoRecordsFound(NoRecords {
                response_code: ResponseCode::NoError | ResponseCode::NXDomain,
                ..
            }))) => Ok(Vec::new()),
            Err(error) => Err(error.into()),
        }
    }
}

async fn bounded(
    resolver: &impl Lookup,
    name: &str,
    kind: RecordType,
) -> anyhow::Result<Vec<RData>> {
    tokio::time::timeout(Duration::from_secs(2), resolver.records(name, kind)).await?
}

async fn resolve(
    resolver: &impl Lookup,
    domain: Option<&str>,
) -> anyhow::Result<Vec<DnsCandidate>> {
    let Some(domain) = domain else {
        return Ok(Vec::new());
    };
    let ptr = bounded(
        resolver,
        &format!("_mixbus._tcp.{domain}."),
        RecordType::PTR,
    )
    .await?;
    let mut candidates = Vec::new();
    for record in ptr.into_iter().take(64) {
        let RData::PTR(instance) = record else {
            continue;
        };
        let instance = instance.0.to_utf8();
        let srv = bounded(resolver, &instance, RecordType::SRV).await?;
        let txt = bounded(resolver, &instance, RecordType::TXT).await?;
        let mut fields = std::collections::HashMap::new();
        for record in txt {
            if let RData::TXT(txt) = record {
                for part in txt.txt_data.iter() {
                    if let Ok(part) = std::str::from_utf8(part)
                        && let Some((key, value)) = part.split_once('=')
                    {
                        fields.insert(key.to_owned(), value.to_owned());
                    }
                }
            }
        }
        if fields.get("proto").map(String::as_str) != Some("wss")
            || fields.get("path").map(String::as_str) != Some("/ws")
        {
            tracing::warn!(event = "discovery.dropped", instance, proto = ?fields.get("proto"), path = ?fields.get("path"), "DNS-SD location has unsupported protocol or path");
            continue;
        }
        for record in srv.into_iter().take(16) {
            let RData::SRV(srv) = record else {
                continue;
            };
            let host = srv.target.to_utf8();
            for kind in [RecordType::A, RecordType::AAAA] {
                for record in bounded(resolver, &host, kind).await? {
                    let ip = match record {
                        RData::A(a) => IpAddr::V4(a.0),
                        RData::AAAA(a) => IpAddr::V6(a.0),
                        _ => continue,
                    };
                    candidates.push(DnsCandidate {
                        address: SocketAddr::new(ip, srv.port),
                        key: fields.get("key").cloned(),
                    });
                }
            }
        }
    }
    Ok(candidates)
}

pub(crate) async fn candidates(domain: Option<&str>) -> Vec<DnsCandidate> {
    if domain.is_none() {
        return Vec::new();
    }
    let result: anyhow::Result<Vec<DnsCandidate>> = async {
        let resolver = hickory_resolver::Resolver::builder_tokio()?.build()?;
        tokio::time::timeout(Duration::from_secs(10), resolve(&resolver, domain)).await?
    }
    .await;
    match result {
        Ok(candidates) => candidates,
        Err(error) => {
            tracing::warn!(%error, "DNS-SD unavailable; using inventory endpoints");
            Vec::new()
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use hickory_resolver::proto::rr::{
        Name,
        rdata::{A, PTR, SRV, TXT},
    };
    use std::sync::atomic::{AtomicUsize, Ordering};
    struct Fixture {
        calls: AtomicUsize,
        stall: bool,
        proto: &'static str,
    }
    impl Lookup for Fixture {
        async fn records(&self, name: &str, kind: RecordType) -> anyhow::Result<Vec<RData>> {
            self.calls.fetch_add(1, Ordering::Relaxed);
            if self.stall {
                std::future::pending::<()>().await;
            }
            let instance = "beta._mixbus._tcp.mesh.example.org.";
            Ok(match (name, kind) {
                ("_mixbus._tcp.mesh.example.org.", RecordType::PTR) => {
                    vec![RData::PTR(PTR(Name::from_ascii(instance)?))]
                }
                (n, RecordType::SRV) if n == instance => vec![RData::SRV(SRV::new(
                    0,
                    0,
                    4400,
                    Name::from_ascii("beta.mesh.example.org.")?,
                ))],
                (n, RecordType::TXT) if n == instance => vec![RData::TXT(TXT::new(vec![
                    "txtvers=1".into(),
                    format!("proto={}", self.proto),
                    "path=/ws".into(),
                    "epoch=27".into(),
                    "key=forged".into(),
                ]))],
                ("beta.mesh.example.org.", RecordType::A) => {
                    vec![RData::A(A("192.0.2.2".parse()?))]
                }
                _ => vec![],
            })
        }
    }

    #[tokio::test(start_paused = true)]
    async fn hermetic_dns_sd_and_timeout_and_absent_domain() {
        let fixture = Fixture {
            calls: AtomicUsize::new(0),
            stall: false,
            proto: "wss",
        };
        assert!(resolve(&fixture, None).await.unwrap().is_empty());
        assert_eq!(fixture.calls.load(Ordering::Relaxed), 0);
        let candidates = resolve(&fixture, Some("mesh.example.org")).await.unwrap();
        assert_eq!(
            candidates,
            vec![DnsCandidate {
                address: "192.0.2.2:4400".parse().unwrap(),
                key: Some("forged".into())
            }]
        );
        let fixture = Fixture {
            calls: AtomicUsize::new(0),
            stall: true,
            proto: "wss",
        };
        assert!(resolve(&fixture, Some("mesh.example.org")).await.is_err());
        assert_eq!(fixture.calls.load(Ordering::Relaxed), 1);
        for proto in ["tls", "ws", "", "https"] {
            let fixture = Fixture {
                calls: AtomicUsize::new(0),
                stall: false,
                proto,
            };
            assert!(
                resolve(&fixture, Some("mesh.example.org"))
                    .await
                    .unwrap()
                    .is_empty()
            );
            assert_eq!(
                fixture.calls.load(Ordering::Relaxed),
                3,
                "no address lookups for rejected proto"
            );
        }
    }

    #[tokio::test(start_paused = true)]
    async fn timeout_preserves_inventory_and_matching_dns_is_only_location_evidence() {
        use mesh_trust::routing::{Endpoint, EndpointTransport::Tls};
        let member = crate::authority::RoutingMember::ActiveBus {
            name: "beta".into(),
            mesh_ip: "192.0.2.2".parse().unwrap(),
            noded_port: 4200,
            endpoints: Some(vec![Endpoint {
                addr: "192.0.2.2:4400".parse().unwrap(),
                transport: Tls,
            }]),
        };
        // Construct the signed routing shape without requiring a real network.
        let mut self_member = member.clone();
        if let crate::authority::RoutingMember::ActiveBus { name, mesh_ip, .. } = &mut self_member {
            *name = "alpha".into();
            *mesh_ip = "192.0.2.1".parse().unwrap();
        }
        let posture = crate::authority::Posture::Verified(crate::authority::Accepted {
            epoch: 27,
            recovery_generation: 0,
            via_recovery: false,
            mesh: "mesh.example.org".into(),
            hash: "test".into(),
            verified_by: vec![],
            verify_keys: vec![],
            members: vec![],
            routing_view: vec![self_member, member],
            members_full: Default::default(),
        });
        let mut authority =
            crate::routing::RoutingAuthority::new(posture, "alpha", "192.0.2.1", 4200, &[]);
        // Give the selector an epoch-valid public key, never the TXT value.
        if let crate::authority::Posture::Verified(a) = &mut authority.posture {
            use base64::Engine as _;
            a.members_full.insert("beta".into(), serde_json::json!({"status":"active", "bus":true, "credentials":[{"kind":"bus-tls", "pubkey":base64::engine::general_purpose::STANDARD.encode([7;32]), "from_epoch":1}]}));
        }
        authority.select(true, config::node::LegacyTransport::Allow);
        let inventory = authority.routes.desired_endpoints();
        let stalled = Fixture {
            calls: AtomicUsize::new(0),
            stall: true,
            proto: "wss",
        };
        let failed = resolve(&stalled, Some("mesh.example.org"))
            .await
            .unwrap_or_default();
        authority.reconcile_discovery(&failed);
        assert_eq!(authority.routes.desired_endpoints(), inventory);
        let resolver = Fixture {
            calls: AtomicUsize::new(0),
            stall: false,
            proto: "wss",
        };
        let candidates = resolve(&resolver, Some("mesh.example.org")).await.unwrap();
        authority.reconcile_discovery(&candidates);
        assert_eq!(authority.routes.desired_endpoints(), inventory);
        assert_eq!(
            authority.routes.resolve("beta").unwrap().endpoint_info()["source"],
            "dns"
        );
    }
}
