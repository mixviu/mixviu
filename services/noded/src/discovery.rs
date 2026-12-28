// SPDX-License-Identifier: MIT OR Apache-2.0
//! DNS-SD is bounded, untrusted location evidence, never routing authority.
use hickory_resolver::proto::rr::{Name, RData, RecordType};
use mesh::selection::DnsCandidate;
use std::collections::{BTreeMap, HashMap, HashSet};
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
            Err(NetError::Dns(DnsError::NoRecordsFound(NoRecords {
                response_code: ResponseCode::NoError | ResponseCode::NXDomain,
                ..
            }))) => Ok(Vec::new()),
            Err(error) => Err(error.into()),
        }
    }
}

pub(crate) fn validate_domain(domain: Option<String>) -> anyhow::Result<Option<String>> {
    domain
        .map(|domain| {
            let domain = domain.strip_suffix('.').unwrap_or(&domain);
            anyhow::ensure!(
                !domain.is_empty() && !domain.ends_with('.'),
                "noded.discovery_domain must be a nonempty DNS domain"
            );
            Name::from_utf8(format!("_mixbus._tcp.{domain}."))
                .map_err(|e| anyhow::anyhow!("noded.discovery_domain: {e}"))?;
            Ok(domain.to_owned())
        })
        .transpose()
}

#[derive(Debug, Default)]
pub(crate) struct DiscoveryPass {
    pub(crate) candidates: Vec<DnsCandidate>,
    drops: BTreeMap<&'static str, usize>,
}
impl DiscoveryPass {
    fn drop_reason(&mut self, reason: &'static str) {
        *self.drops.entry(reason).or_default() += 1;
    }
    pub(crate) fn diagnose(mut self, non_members: usize, key_mismatches: usize) {
        if non_members > 0 {
            self.drops.insert("non-member-srv", non_members);
        }
        if !self.drops.is_empty() {
            tracing::warn!(event = "discovery.dropped", reasons = ?self.drops,
                key_mismatches, "DNS-SD drop summary");
        } else if key_mismatches > 0 {
            tracing::info!(key_mismatches, "DNS-SD informational key mismatch");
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

async fn instance_candidates(
    resolver: &impl Lookup,
    instance: &str,
    pass: &mut DiscoveryPass,
) -> anyhow::Result<Vec<DnsCandidate>> {
    let srv = bounded(resolver, instance, RecordType::SRV).await?;
    let txt = bounded(resolver, instance, RecordType::TXT).await?;
    let mut fields = HashMap::new();
    let mut bytes = 0usize;
    'txt: for record in txt {
        if let RData::TXT(txt) = record {
            for part in txt.txt_data.iter() {
                bytes = bytes.saturating_add(part.len());
                if bytes > 1024 {
                    pass.drop_reason("txt-limit");
                    break 'txt;
                }
                if let Ok(part) = std::str::from_utf8(part)
                    && let Some((key, value)) = part.split_once('=')
                {
                    fields.insert(key.to_owned(), value.to_owned());
                }
            }
        }
    }
    for (key, value, reason) in [
        ("txtvers", "1", "txtvers"),
        ("proto", "wss", "proto"),
        ("path", "/ws", "path"),
    ] {
        if fields.get(key).map(String::as_str) != Some(value) {
            pass.drop_reason(reason);
            return Ok(Vec::new());
        }
    }
    if srv.len() > 16 {
        pass.drop_reason("srv-limit");
    }
    let mut candidates = Vec::new();
    let mut targets = HashSet::new();
    for record in srv.into_iter().take(16) {
        let RData::SRV(srv) = record else {
            continue;
        };
        let host = srv.target.to_utf8();
        if !targets.insert((host.clone(), srv.port)) {
            continue;
        }
        let srv_id = format!("{instance}|{host}:{}", srv.port);
        let mut addresses = 0;
        let mut excess = false;
        for kind in [RecordType::A, RecordType::AAAA] {
            for record in bounded(resolver, &host, kind).await? {
                let ip = match record {
                    RData::A(a) => IpAddr::V4(a.0),
                    RData::AAAA(a) => IpAddr::V6(a.0),
                    _ => continue,
                };
                if addresses == 16 {
                    excess = true;
                    break;
                }
                addresses += 1;
                candidates.push(DnsCandidate {
                    srv: srv_id.clone(),
                    address: SocketAddr::new(ip, srv.port),
                    key: fields.get("key").cloned(),
                });
            }
        }
        if excess {
            pass.drop_reason("address-limit");
        }
    }
    Ok(candidates)
}

async fn resolve(
    resolver: &impl Lookup,
    domain: &str,
    pass: &mut DiscoveryPass,
) -> anyhow::Result<()> {
    let ptr = bounded(
        resolver,
        &format!("_mixbus._tcp.{domain}."),
        RecordType::PTR,
    )
    .await?;
    if ptr.len() > 64 {
        pass.drop_reason("ptr-limit");
    }
    let mut seen = HashSet::new();
    for record in ptr.into_iter().take(64) {
        let RData::PTR(instance) = record else {
            continue;
        };
        let instance = instance.0.to_utf8();
        if !seen.insert(instance.clone()) {
            continue;
        }
        match instance_candidates(resolver, &instance, pass).await {
            Ok(candidates) => pass.candidates.extend(candidates),
            Err(_) => pass.drop_reason("instance-lookup"),
        }
    }
    Ok(())
}

async fn candidates_with<R: Lookup>(
    domain: Option<&str>,
    factory: impl FnOnce() -> anyhow::Result<R>,
) -> DiscoveryPass {
    let Some(domain) = domain else {
        return DiscoveryPass::default();
    };
    let mut failure = DiscoveryPass::default();
    let resolver = match factory() {
        Ok(resolver) => resolver,
        Err(_) => {
            failure.drop_reason("resolver-construction");
            return failure;
        }
    };
    match tokio::time::timeout(
        Duration::from_secs(10),
        resolve(&resolver, domain, &mut failure),
    )
    .await
    {
        Ok(Ok(())) => failure,
        Ok(Err(_)) => {
            failure.candidates.clear();
            failure.drop_reason("lookup-error");
            failure
        }
        Err(_) => {
            failure.candidates.clear();
            failure.drop_reason("aggregate-timeout");
            failure
        }
    }
}

pub(crate) async fn candidates(domain: Option<&str>) -> DiscoveryPass {
    candidates_with(domain, || {
        Ok(hickory_resolver::Resolver::builder_tokio()?.build()?)
    })
    .await
}

#[cfg(test)]
mod tests {
    use super::*;
    use hickory_resolver::proto::rr::rdata::{A, AAAA, PTR, SRV, TXT};
    use std::sync::{Arc, Mutex};
    const DOMAIN: &str = "mesh.example.org";
    const INSTANCE: &str = "beta._mixbus._tcp.mesh.example.org.";
    const HOST: &str = "beta.mesh.example.org.";
    #[derive(Clone, Default)]
    struct Fixture {
        records: HashMap<(String, RecordType), Vec<RData>>,
        calls: Arc<Mutex<Vec<(String, RecordType)>>>,
        delay: Duration,
        failures: HashSet<String>,
    }
    impl Fixture {
        fn normal() -> Self {
            let mut f = Self::default();
            f.records.insert(
                (format!("_mixbus._tcp.{DOMAIN}."), RecordType::PTR),
                vec![RData::PTR(PTR(Name::from_ascii(INSTANCE).unwrap()))],
            );
            f.records.insert(
                (INSTANCE.into(), RecordType::SRV),
                vec![RData::SRV(SRV::new(
                    0,
                    0,
                    4400,
                    Name::from_ascii(HOST).unwrap(),
                ))],
            );
            f.txt(vec![
                "txtvers=1".into(),
                "proto=wss".into(),
                "path=/ws".into(),
                "epoch=27".into(),
                "key=forged".into(),
            ]);
            f.records.insert(
                (HOST.into(), RecordType::A),
                vec![RData::A(A("192.0.2.2".parse().unwrap()))],
            );
            f
        }
        fn txt(&mut self, fields: Vec<String>) {
            let txt = TXT::try_new(fields.into_iter().map(String::into_bytes)).unwrap();
            let key = (INSTANCE.into(), RecordType::TXT);
            self.records.insert(key, vec![RData::TXT(txt)]);
        }
    }
    impl Lookup for Fixture {
        async fn records(&self, name: &str, kind: RecordType) -> anyhow::Result<Vec<RData>> {
            self.calls.lock().unwrap().push((name.into(), kind));
            tokio::time::sleep(self.delay).await;
            anyhow::ensure!(!self.failures.contains(name), "fixture lookup failure");
            Ok(self
                .records
                .get(&(name.into(), kind))
                .cloned()
                .unwrap_or_default())
        }
    }

    #[test]
    fn domains_are_validated_and_normalised() {
        assert_eq!(validate_domain(None).unwrap(), None);
        assert_eq!(
            validate_domain(Some(format!("{DOMAIN}.")))
                .unwrap()
                .as_deref(),
            Some(DOMAIN)
        );
        for bad in [
            "",
            ".",
            "bad..example.org",
            "white space.example.org",
            "https://mesh.example.org",
            "mesh.example.org..",
            &"x".repeat(64),
        ] {
            assert!(
                validate_domain(Some(bad.into()))
                    .unwrap_err()
                    .to_string()
                    .contains("noded.discovery_domain")
            );
        }
    }

    #[tokio::test(start_paused = true)]
    async fn hermetic_resolution_absence_failures_and_aggregate_cap() {
        let f = Fixture::normal();
        let pass = candidates_with(Some(DOMAIN), || Ok(f.clone())).await;
        assert_eq!(pass.candidates.len(), 1);
        assert_eq!(
            pass.candidates[0].address,
            "192.0.2.2:4400".parse().unwrap()
        );
        let empty =
            candidates_with::<Fixture>(None, || panic!("absent domain built resolver")).await;
        assert!(empty.candidates.is_empty());
        let failed =
            candidates_with::<Fixture>(Some(DOMAIN), || anyhow::bail!("construction")).await;
        assert_eq!(failed.drops["resolver-construction"], 1);
        let mut stalled = Fixture::normal();
        stalled.delay = Duration::from_secs(3);
        let start = tokio::time::Instant::now();
        assert!(
            candidates_with(Some(DOMAIN), || Ok(stalled))
                .await
                .candidates
                .is_empty()
        );
        assert_eq!(start.elapsed(), Duration::from_secs(2));
        let mut slow = Fixture::normal();
        slow.delay = Duration::from_millis(1900);
        slow.records
            .get_mut(&(format!("_mixbus._tcp.{DOMAIN}."), RecordType::PTR))
            .unwrap()
            .push(RData::PTR(PTR(Name::from_ascii(
                "gamma._mixbus._tcp.mesh.example.org.",
            )
            .unwrap())));
        let start = tokio::time::Instant::now();
        let pass = candidates_with(Some(DOMAIN), || Ok(slow)).await;
        assert!(pass.candidates.is_empty());
        assert_eq!(pass.drops["aggregate-timeout"], 1);
        assert_eq!(start.elapsed(), Duration::from_secs(10));
        let mut slow = Fixture::normal();
        slow.delay = Duration::from_millis(1900);
        slow.txt(vec![
            "txtvers=1".into(),
            "proto=ws".into(),
            "path=/ws".into(),
        ]);
        for name in ["gamma", "delta"] {
            slow.records
                .get_mut(&(format!("_mixbus._tcp.{DOMAIN}."), RecordType::PTR))
                .unwrap()
                .push(RData::PTR(PTR(Name::from_ascii(format!(
                    "{name}._mixbus._tcp.{DOMAIN}."
                ))
                .unwrap())));
        }
        let pass = candidates_with(Some(DOMAIN), || Ok(slow)).await;
        assert_eq!(
            pass.drops["proto"], 1,
            "timeout retains prior reason counts"
        );
        assert_eq!(pass.drops["aggregate-timeout"], 1);
    }

    #[tokio::test(start_paused = true)]
    async fn caps_and_txt_contract_and_instance_isolation() {
        let mut f = Fixture::normal();
        f.records.insert(
            (HOST.into(), RecordType::A),
            (1..=16)
                .map(|n| RData::A(A(format!("192.0.2.{n}").parse().unwrap())))
                .collect(),
        );
        f.records.insert(
            (HOST.into(), RecordType::AAAA),
            vec![RData::AAAA(AAAA("2001:db8::1".parse().unwrap()))],
        );
        // Exceed the aggregate limit with legal DNS character strings.
        let mut fields = vec!["txtvers=1".into(), "proto=wss".into(), "path=/ws".into()];
        fields.extend(vec!["x".repeat(255); 4]);
        f.txt(fields);
        let pass = candidates_with(Some(DOMAIN), || Ok(f)).await;
        assert_eq!(pass.candidates.len(), 16);
        assert_eq!(pass.drops["address-limit"], 1);
        assert_eq!(pass.drops["txt-limit"], 1);
        for (field, value, reason) in [
            ("txtvers", "2", "txtvers"),
            ("proto", "tls", "proto"),
            ("proto", "ws", "proto"),
            ("path", "/", "path"),
        ] {
            let mut f = Fixture::normal();
            f.txt(
                ["txtvers=1", "proto=wss", "path=/ws"]
                    .into_iter()
                    .map(|s| {
                        if s.starts_with(field) {
                            format!("{field}={value}")
                        } else {
                            s.into()
                        }
                    })
                    .collect(),
            );
            let pass = candidates_with(Some(DOMAIN), || Ok(f.clone())).await;
            assert!(pass.candidates.is_empty());
            assert_eq!(pass.drops[reason], 1);
            assert_eq!(f.calls.lock().unwrap().len(), 3);
        }
        let mut f = Fixture::normal();
        let broken = "broken._mixbus._tcp.mesh.example.org.";
        f.records
            .get_mut(&(format!("_mixbus._tcp.{DOMAIN}."), RecordType::PTR))
            .unwrap()
            .insert(0, RData::PTR(PTR(Name::from_ascii(broken).unwrap())));
        f.failures.insert(broken.into());
        let pass = candidates_with(Some(DOMAIN), || Ok(f)).await;
        assert_eq!(pass.candidates.len(), 1);
        assert_eq!(pass.drops["instance-lookup"], 1);
    }

    #[test]
    fn drops_emit_one_summary_with_all_reasons() {
        use std::sync::atomic::{AtomicUsize, Ordering};
        use tracing_subscriber::{Layer, layer::Context, prelude::*};
        struct Warns(Arc<AtomicUsize>);
        impl<S: tracing::Subscriber> Layer<S> for Warns {
            fn on_event(&self, event: &tracing::Event<'_>, _: Context<'_, S>) {
                if *event.metadata().level() == tracing::Level::WARN {
                    assert!(event.metadata().fields().field("reasons").is_some());
                    self.0.fetch_add(1, Ordering::Relaxed);
                }
            }
        }
        let count = Arc::new(AtomicUsize::new(0));
        let subscriber = tracing_subscriber::registry().with(Warns(count.clone()));
        tracing::subscriber::with_default(subscriber, || {
            tracing::callsite::rebuild_interest_cache();
            let pass = DiscoveryPass {
                candidates: vec![],
                drops: BTreeMap::from([("proto", 64), ("txt-limit", 3)]),
            };
            pass.diagnose(2, 1);
        });
        assert_eq!(count.load(Ordering::Relaxed), 1);
    }
}
