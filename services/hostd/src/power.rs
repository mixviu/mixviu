// SPDX-License-Identifier: MIT OR Apache-2.0
//! Desk power policy, durable audit and PVE transport. Never retry a POST.
use crate::{
    caller::Origin,
    desk, freeze,
    receipt::{self, Outcome, Receipt},
    service::Host,
};
use serde_json::{Value, json};
use std::{
    io::Read,
    os::unix::fs::{MetadataExt, OpenOptionsExt},
    path::Path,
    time::Duration,
};

fn refusal(status: &str) -> Value {
    json!({"status":status})
}
fn internal(_: impl std::fmt::Display) -> Value {
    refusal("power_state_unavailable")
}

struct Config {
    desk: String,
    backend: String,
    vmid: u64,
}
impl Config {
    fn read(root: &Path) -> Self {
        let text = std::fs::read_to_string(root.join("opt/mix/etc/desk.env")).unwrap_or_default();
        let field = |key: &str| {
            text.lines()
                .find_map(|l| l.strip_prefix(key))
                .unwrap_or("")
                .to_owned()
        };
        Self {
            desk: field("DESK="),
            backend: field("BACKEND="),
            vmid: field("VMID=").parse().unwrap_or(0),
        }
    }
    fn check(&self, root: &Path) -> Result<(), Value> {
        if !desk::valid_name(&self.desk) {
            return Err(refusal("identity_unavailable"));
        }
        match self.backend.as_str() {
            "pve" if self.vmid > 0 => Ok(()),
            "spawnd" | "" if !desk::in_container(root) => Ok(()),
            "" => Err(refusal("in_container")),
            _ => Err(refusal("backend_unavailable")),
        }
    }
}

// Open without following a symlink; validate the descriptor before reading.
fn private(root: &Path, name: &str) -> Result<String, Value> {
    let mut file = std::fs::OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW)
        .open(root.join("opt/mix/etc/hostd").join(name))
        .map_err(|_| refusal("credentials_unavailable"))?;
    let meta = file.metadata().map_err(internal)?;
    if !meta.is_file() || meta.uid() != 0 || meta.mode() & 0o777 != 0o600 {
        return Err(refusal("credentials_unavailable"));
    }
    let mut text = String::new();
    file.read_to_string(&mut text)
        .map_err(|_| refusal("credentials_unavailable"))?;
    Ok(text.trim().to_owned())
}

fn credentials(root: &Path) -> Result<(String, Vec<String>), Value> {
    let token = private(root, "pve-token")?;
    if !token.contains('!') || !token.contains('=') || token.contains(['\r', '\n']) {
        return Err(refusal("credentials_unavailable"));
    }
    let endpoints = private(root, "pve-api")?
        .lines()
        .map(str::to_owned)
        .collect::<Vec<_>>();
    if endpoints.is_empty()
        || endpoints.iter().any(|s| {
            reqwest::Url::parse(s).map_or(true, |u| {
                u.scheme() != "https"
                    || u.host_str().is_none()
                    || !u.username().is_empty()
                    || u.password().is_some()
                    || u.path() != "/"
                    || u.query().is_some()
                    || u.fragment().is_some()
            })
        })
    {
        return Err(refusal("backend_unavailable"));
    }
    Ok((format!("PVEAPIToken={token}"), endpoints))
}

fn client() -> Result<reqwest::Client, Value> {
    let mut roots = rustls::RootCertStore::empty();
    for cert in rustls_native_certs::load_native_certs().certs {
        roots.add(cert).map_err(internal)?;
    }
    let tls = rustls::ClientConfig::builder_with_provider(std::sync::Arc::new(
        rustls::crypto::ring::default_provider(),
    ))
    .with_safe_default_protocol_versions()
    .map_err(internal)?
    .with_root_certificates(roots)
    .with_no_client_auth();
    reqwest::Client::builder()
        .use_preconfigured_tls(tls)
        .https_only(true)
        .no_proxy()
        .redirect(reqwest::redirect::Policy::none())
        .timeout(Duration::from_secs(5))
        .build()
        .map_err(internal)
}

pub fn available(root: &Path) -> Value {
    let cfg = Config::read(root);
    let result = cfg.check(root).and_then(|()| {
        if cfg.backend == "pve" {
            credentials(root).map(|_| ())
        } else {
            Ok(())
        }
    });
    json!({"backend":cfg.backend,"available":result.is_ok(),"reason":result.err().map(|e| e["status"].clone())})
}

pub fn history(host: &Host, origin: &Origin) -> Result<Value, Value> {
    if !origin.is_local() {
        return Err(refusal("local_only"));
    }
    let rows = receipt::all(&host.state)
        .map_err(internal)?
        .into_iter()
        .filter(|r| r.summary.get("backend").is_some())
        .collect::<Vec<_>>();
    Ok(json!({"rows":rows}))
}

pub fn refused(
    host: &Host,
    command: &str,
    body: &Value,
    origin: &Origin,
    error: &Value,
) -> Result<(), Value> {
    let cfg = Config::read(&host.root);
    let mut r = Receipt::new(
        command,
        origin,
        json!({"desk":body.get("desk"),"backend":cfg.backend,"status":error["status"]}),
    );
    r.outcome = Outcome::Abandoned;
    r.reason = Some("refused".into());
    r.save(&host.state).map_err(internal)
}

// The caller holds the host-wide writer lock. Applied receipts survive restart.
// A pending receipt means a crash may have followed the POST: never replay it.
fn rate(host: &Host, desk: &str) -> Result<(), Value> {
    let now = datetime::Utc::now().timestamp();
    for r in receipt::all(&host.state).map_err(internal)? {
        if r.summary["desk"] == desk
            && r.summary["backend"].is_string()
            && (r.outcome == Outcome::Applied || r.summary["status"] == "pending")
        {
            let at = datetime::DateTime::parse_from_rfc3339(&r.at)
                .map_err(internal)?
                .timestamp();
            if now.saturating_sub(at) < 60 {
                return Err(refusal("rate_limited"));
            }
        }
    }
    Ok(())
}

pub async fn act(host: &Host, command: &str, desk: &str, origin: &Origin) -> Result<Value, Value> {
    execute(host, command, desk, origin, None).await
}

async fn execute(
    host: &Host,
    command: &str,
    desk: &str,
    origin: &Origin,
    http: Option<reqwest::Client>,
) -> Result<Value, Value> {
    let cfg = Config::read(&host.root);
    if !origin.is_local() {
        return Err(refusal("local_only"));
    }
    let action = match command {
        desk::RESTART => "reboot",
        desk::STOP => "shutdown",
        _ => return Err(refusal("bad_request")),
    };
    if desk != cfg.desk {
        return Err(refusal("not_this_desk"));
    }
    cfg.check(&host.root)?;
    rate(host, desk)?;
    if freeze::blocks_writes(&host.state) {
        return Err(refusal("frozen"));
    }
    let pve = if cfg.backend == "pve" {
        Some(credentials(&host.root)?)
    } else {
        None
    };
    let mut r = Receipt::new(
        command,
        origin,
        json!({"desk":desk,"backend":cfg.backend,"action":action,"status":"pending"}),
    );
    // Durable intent BEFORE the irreversible action; no secret or endpoint in it.
    r.outcome = Outcome::Abandoned;
    r.save(&host.state).map_err(internal)?;
    let result = if let Some((token, endpoints)) = pve {
        async {
            let http = match http {
                Some(c) => c,
                None => client()?,
            };
            let (endpoint, node) = resolve(&http, &token, &endpoints, cfg.vmid).await?;
            let url = format!(
                "{}/api2/json/nodes/{node}/lxc/{}/status/{action}",
                endpoint.trim_end_matches('/'),
                cfg.vmid
            );
            let data = request(http.post(url).header("Authorization", &token)).await?;
            let upid = data["data"]
                .as_str()
                .filter(|s| s.starts_with("UPID:"))
                .ok_or_else(|| refusal("pve_failed"))?;
            Ok(json!({"upid":upid}))
        }
        .await
    } else {
        desk::queue("systemctl", &host.root, command, desk)
            .await
            .map(|unit| json!({"unit":unit}))
    };
    match result {
        Ok(mut value) => {
            r.summary["status"] = json!("accepted");
            r.summary["task"] = value.clone();
            r.at = datetime::Utc::now().to_rfc3339();
            r.outcome = Outcome::Applied;
            r.save(&host.state).map_err(internal)?;
            value["receipt"] = json!(r.id);
            Ok(value)
        }
        Err(mut error) => {
            r.summary["status"] = error["status"].clone();
            r.reason = Some("refused".into());
            r.save(&host.state).map_err(internal)?;
            error["receipt"] = json!(r.id);
            Err(error)
        }
    }
}

async fn request(builder: reqwest::RequestBuilder) -> Result<Value, Value> {
    let mut response = builder
        .send()
        .await
        .map_err(|_| refusal("pve_unavailable"))?
        .error_for_status()
        .map_err(|_| refusal("pve_failed"))?;
    let mut bytes = Vec::new();
    while let Some(chunk) = response
        .chunk()
        .await
        .map_err(|_| refusal("pve_unavailable"))?
    {
        if bytes.len() + chunk.len() > 1_048_576 {
            return Err(refusal("pve_failed"));
        }
        bytes.extend_from_slice(&chunk);
    }
    serde_json::from_slice(&bytes).map_err(|_| refusal("pve_failed"))
}

async fn resolve(
    http: &reqwest::Client,
    token: &str,
    endpoints: &[String],
    vmid: u64,
) -> Result<(String, String), Value> {
    for endpoint in endpoints {
        let url = format!(
            "{}/api2/json/cluster/resources?type=vm",
            endpoint.trim_end_matches('/')
        );
        let Ok(data) = request(http.get(url).header("Authorization", token)).await else {
            continue;
        };
        let node = data["data"]
            .as_array()
            .and_then(|rows| {
                rows.iter()
                    .find(|r| r["vmid"] == vmid && r["type"] == "lxc")
            })
            .and_then(|r| r["node"].as_str())
            .filter(|s| desk::valid_name(s));
        return node
            .map(|n| (endpoint.clone(), n.to_owned()))
            .ok_or_else(|| refusal("desk_not_found"));
    }
    Err(refusal("pve_unavailable"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{
        os::unix::fs::PermissionsExt,
        sync::{Arc, Mutex},
    };
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    fn origin() -> Origin {
        Origin::LocalBus {
            from: "test-operator".into(),
        }
    }
    fn fixture(endpoint: &str) -> (tempfile::TempDir, Host) {
        let dir = tempfile::tempdir().unwrap();
        let host = Host::fixture(dir.path());
        let etc = dir.path().join("opt/mix/etc");
        std::fs::create_dir_all(etc.join("hostd")).unwrap();
        std::fs::write(
            etc.join("desk.env"),
            "DESK=desk-test\nBACKEND=pve\nVMID=101\n",
        )
        .unwrap();
        for (name, text) in [("pve-api", endpoint), ("pve-token", "test@pve!desk=secret")] {
            let path = etc.join("hostd").join(name);
            std::fs::write(&path, text).unwrap();
            std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600)).unwrap();
        }
        (dir, host)
    }

    async fn server(
        name: &str,
        trusted: bool,
    ) -> (
        String,
        reqwest::Client,
        Arc<Mutex<Vec<String>>>,
        tokio::task::JoinHandle<()>,
    ) {
        let cert = rcgen::generate_simple_self_signed(vec![name.into()]).unwrap();
        let key = rustls::pki_types::PrivatePkcs8KeyDer::from(cert.key_pair.serialize_der());
        let provider = Arc::new(rustls::crypto::ring::default_provider());
        let tls = rustls::ServerConfig::builder_with_provider(provider.clone())
            .with_safe_default_protocol_versions()
            .unwrap()
            .with_no_client_auth()
            .with_single_cert(vec![cert.cert.der().clone()], key.into())
            .unwrap();
        let mut roots = rustls::RootCertStore::empty();
        if trusted {
            roots.add(cert.cert.der().clone()).unwrap();
        }
        let tls_client = rustls::ClientConfig::builder_with_provider(provider)
            .with_safe_default_protocol_versions()
            .unwrap()
            .with_root_certificates(roots)
            .with_no_client_auth();
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let client = reqwest::Client::builder()
            .use_preconfigured_tls(tls_client)
            .no_proxy()
            .resolve("pve.example.test", addr)
            .timeout(Duration::from_secs(2))
            .build()
            .unwrap();
        let requests = Arc::new(Mutex::new(Vec::new()));
        let seen = requests.clone();
        let task = tokio::spawn(async move {
            let acceptor = tokio_rustls::TlsAcceptor::from(Arc::new(tls));
            loop {
                let (socket, _) = listener.accept().await.unwrap();
                let Ok(mut stream) = acceptor.accept(socket).await else {
                    continue;
                };
                let mut buf = Vec::new();
                loop {
                    let byte = stream.read_u8().await.unwrap();
                    buf.push(byte);
                    if buf.ends_with(b"\r\n\r\n") {
                        break;
                    }
                }
                let request = String::from_utf8(buf).unwrap();
                let line = request.lines().next().unwrap().to_owned();
                assert!(
                    request
                        .to_ascii_lowercase()
                        .contains("authorization: pveapitoken=test@pve!desk=secret")
                );
                seen.lock().unwrap().push(line.clone());
                let body = if line.starts_with("GET ") {
                    r#"{"data":[{"vmid":101,"type":"lxc","node":"migrated"}]}"#
                } else {
                    r#"{"data":"UPID:test:queued"}"#
                };
                stream.write_all(format!("HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",body.len()).as_bytes()).await.unwrap();
            }
        });
        (
            format!("https://pve.example.test:{}", addr.port()),
            client,
            requests,
            task,
        )
    }

    #[tokio::test]
    async fn actions_resolve_migrated_node_once_and_rate_survives_restart() {
        for (command, action) in [(desk::RESTART, "reboot"), (desk::STOP, "shutdown")] {
            let (endpoint, http, seen, task) = server("pve.example.test", true).await;
            let (dir, host) = fixture(&format!("https://unreachable.example.test:1\n{endpoint}"));
            // Refused requests cannot consume the accepted-action budget.
            let err = execute(&host, command, "other-desk", &origin(), Some(http.clone()))
                .await
                .unwrap_err();
            assert_eq!(err["status"], "not_this_desk");
            assert!(seen.lock().unwrap().is_empty());
            let out = execute(&host, command, "desk-test", &origin(), Some(http))
                .await
                .unwrap();
            assert_eq!(out["upid"], "UPID:test:queued");
            let requests = seen.lock().unwrap().clone();
            assert_eq!(
                requests,
                vec![
                    "GET /api2/json/cluster/resources?type=vm HTTP/1.1".to_owned(),
                    format!("POST /api2/json/nodes/migrated/lxc/101/status/{action} HTTP/1.1")
                ]
            );
            let restarted = Host::fixture(dir.path());
            assert_eq!(
                act(&restarted, command, "desk-test", &origin())
                    .await
                    .unwrap_err()["status"],
                "rate_limited"
            );
            let rows = history(&restarted, &origin()).unwrap();
            assert_eq!(rows["rows"][0]["origin"]["from"], "test-operator");
            task.abort();
        }
    }

    #[tokio::test]
    async fn refusals_are_audited_and_do_not_count() {
        let (_dir, host) = fixture("https://pve.example.test:1");
        for (who, status) in [
            (Origin::Mesh, "local_only"),
            (Origin::Unstamped, "unstamped"),
            (origin(), "not_this_desk"),
        ] {
            let err =
                crate::service::dispatch(&host, desk::RESTART, &json!({"desk":"other-desk"}), &who)
                    .await
                    .unwrap_err();
            assert_eq!(err["status"], status);
        }
        let rows = history(&host, &origin()).unwrap();
        assert_eq!(rows["rows"].as_array().unwrap().len(), 3);
        assert_eq!(rows["rows"][2]["origin"]["from"], "test-operator");
        assert!(rate(&host, "desk-test").is_ok());
        assert_eq!(
            execute(&host, "stop", "desk-test", &origin(), None)
                .await
                .unwrap_err()["status"],
            "bad_request"
        );
    }

    #[tokio::test]
    async fn credentials_and_tls_fail_before_any_http_request() {
        for (name, trusted) in [
            ("pve.example.test", false),
            ("wrong.example.test", true),
            ("pve.example.test", true),
        ] {
            let (endpoint, http, seen, task) = server(name, trusted).await;
            let (_dir, host) = fixture(&endpoint);
            if name == "pve.example.test" && trusted {
                let path = host.root.join("opt/mix/etc/hostd/pve-token");
                std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o000)).unwrap();
                assert_eq!(
                    execute(
                        &host,
                        desk::STOP,
                        "desk-test",
                        &origin(),
                        Some(http.clone())
                    )
                    .await
                    .unwrap_err()["status"],
                    "credentials_unavailable"
                );
                std::fs::remove_file(path).unwrap();
            }
            assert!(
                execute(&host, desk::STOP, "desk-test", &origin(), Some(http))
                    .await
                    .is_err()
            );
            assert!(seen.lock().unwrap().is_empty());
            task.abort();
        }
    }

    #[tokio::test]
    async fn missing_backend_in_container_is_typed() {
        let (_dir, host) = fixture("https://pve.example.test:1");
        std::fs::write(host.root.join("opt/mix/etc/desk.env"), "DESK=desk-test\n").unwrap();
        std::fs::create_dir_all(host.root.join("run/systemd")).unwrap();
        std::fs::write(host.root.join("run/systemd/container"), "lxc").unwrap();
        assert_eq!(
            act(&host, desk::STOP, "desk-test", &origin())
                .await
                .unwrap_err()["status"],
            "in_container"
        );
    }
}
