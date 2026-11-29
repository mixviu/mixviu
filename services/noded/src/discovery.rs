// SPDX-License-Identifier: MIT OR Apache-2.0
//! DNS-SD is untrusted location evidence, never membership or key authority.
use std::net::{IpAddr, SocketAddr};
use std::time::Duration;
use hickory_resolver::proto::rr::{RData, RecordType};
use mesh::selection::DnsCandidate;

trait Lookup {
    async fn records(&self, name: &str, kind: RecordType) -> anyhow::Result<Vec<RData>>;
}

impl Lookup for hickory_resolver::TokioResolver {
    async fn records(&self, name: &str, kind: RecordType) -> anyhow::Result<Vec<RData>> {
        Ok(self.lookup(name, kind).await?.iter().cloned().collect())
    }
}

async fn bounded(resolver: &impl Lookup, name: &str, kind: RecordType) -> anyhow::Result<Vec<RData>> {
    tokio::time::timeout(Duration::from_secs(2), resolver.records(name, kind)).await?
}

async fn resolve(resolver: &impl Lookup, domain: Option<&str>) -> anyhow::Result<Vec<DnsCandidate>> {
    let Some(domain) = domain else { return Ok(Vec::new()); };
    let ptr = bounded(resolver, &format!("_mixbus._tcp.{domain}."), RecordType::PTR).await?;
    let mut candidates = Vec::new();
    for record in ptr.into_iter().take(64) {
        let RData::PTR(instance) = record else { continue; };
        let instance = instance.0.to_utf8();
        let srv = bounded(resolver, &instance, RecordType::SRV).await?;
        let txt = bounded(resolver, &instance, RecordType::TXT).await?;
        let mut fields = std::collections::HashMap::new();
        for record in txt {
            if let RData::TXT(txt) = record {
                for part in txt.txt_data() {
                    if let Ok(part) = std::str::from_utf8(part)
                        && let Some((key, value)) = part.split_once('=') {
                        fields.insert(key.to_owned(), value.to_owned());
                    }
                }
            }
        }
        if fields.get("proto").map(String::as_str) != Some("tls") || fields.get("path").map(String::as_str) != Some("/ws") { continue; }
        for record in srv.into_iter().take(16) {
            let RData::SRV(srv) = record else { continue; };
            let host = srv.target().to_utf8();
            for kind in [RecordType::A, RecordType::AAAA] {
                for record in bounded(resolver, &host, kind).await? {
                    let ip = match record { RData::A(a) => IpAddr::V4(a.0), RData::AAAA(a) => IpAddr::V6(a.0), _ => continue };
                    candidates.push(DnsCandidate { address: SocketAddr::new(ip, srv.port()), key: fields.get("key").cloned() });
                }
            }
        }
    }
    Ok(candidates)
}

pub(crate) async fn candidates(domain: Option<&str>) -> Vec<DnsCandidate> {
    if domain.is_none() { return Vec::new(); }
    let result: anyhow::Result<Vec<DnsCandidate>> = async {
        let resolver = hickory_resolver::Resolver::builder_tokio()?.build()?;
        tokio::time::timeout(Duration::from_secs(10), resolve(&resolver, domain)).await?
    }.await;
    match result {
        Ok(candidates) => candidates,
        Err(error) => { tracing::warn!(%error, "DNS-SD unavailable; using inventory endpoints"); Vec::new() }
    }
}
