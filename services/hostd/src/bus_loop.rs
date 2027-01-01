// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright 2026 Mark Constable <mc@mixviu.ai>
//! hostd on the Bus: typed commands, and `host.info` as a retained topic.
//! The broker is optional. hostd keeps serving its local socket while noded
//! is down, and joins whenever it appears.
use crate::{
    caller::Origin,
    info,
    service::{self, Host},
};
use bus::BoundedDeliveryEvent;
use bus::native_client::{ConnState, SupervisedClient};
use serde_json::{Value, json};
use std::{collections::BTreeMap, sync::Arc, time::Duration};
use tokio::sync::Semaphore;

pub const INFO_TOPIC: &str = "hostd.info";
/// Bus requests served at once; more are refused `busy`, not queued.
const WORKERS: usize = 8;
/// A reply the broker doesn't take within this is dropped.
const REPLY: Duration = Duration::from_secs(3);

pub async fn serve(host: Host, noded_url: String) -> anyhow::Result<()> {
    let build = buildinfo::build_info!();
    let provenance = bus::RegisterProvenance::from_parts(
        build.pkg,
        build.version,
        build.git_sha,
        build.git_dirty,
        build.build_time,
        buildinfo::now_rfc3339(),
    );
    let mut options =
        bus::client_helpers::unix_connect_options(bus::client_helpers::resolve_broker_account()?)?;
    options.allow_unverified_tcp_fallback = false;
    let client = Arc::new(
        SupervisedClient::connect_options("hostd", &noded_url)
            .verified_unix(options)
            .bounded_incoming_rpc(32)
            .fatal_on_registration_rejection(true)
            .with_commands(service::manifest())
            .with_provenance(provenance)
            .start(),
    );
    serve_client(host, client).await
}

async fn serve_client(host: Host, client: Arc<SupervisedClient>) -> anyhow::Result<()> {
    let workers = Arc::new(Semaphore::new(WORKERS));
    let mut incoming = client
        .deliveries_bounded()
        .ok_or_else(|| anyhow::anyhow!("native incoming already taken"))?;
    let mut state = client.subscribe_state();
    loop {
        tokio::select! {
            changed = state.changed() => {
                if changed.is_err() { break; }
                let now = *state.borrow_and_update();
                tracing::info!(?now, "hostd Bus connection state");
                if now == ConnState::Fatal {
                    if let Some(rejection) = client.registration_rejection() {
                        anyhow::bail!("Bus registration rejected: {rejection}");
                    }
                    anyhow::bail!("Bus supervisor entered Fatal without a registration diagnostic");
                }
                if now == ConnState::Connected {
                    let root = host.root.clone();
                    let snapshot = tokio::task::spawn_blocking(move || info::collect(&root)).await?;
                    if let Err(error) = publish_retained(&client, INFO_TOPIC, &snapshot).await {
                        tracing::warn!(%error, "host.info publication failed");
                    }
                }
            }
            event = incoming.recv() => match event {
                None => break,
                Some(BoundedDeliveryEvent::Overflow { dropped }) => {
                    tracing::warn!(dropped, "Bus request input overflow");
                }
                Some(BoundedDeliveryEvent::Command(delivery)) => {
                    let command = delivery.command();
                    if command.is_topic_delivery() { continue; }
                    if let Some((rc, body)) = bus::discovery_reply(&command.command, service::manifest) {
                        let _ = tokio::time::timeout(REPLY, client.respond(command, rc, &body)).await;
                        continue;
                    }
                    // One task per request, at most WORKERS at once, so a slow
                    // source never holds up the requests behind it.
                    let Ok(permit) = workers.clone().try_acquire_owned() else {
                        let busy = json!({"status":"busy","command":command.command});
                        let _ = tokio::time::timeout(REPLY, client.respond(command, 10, &busy.to_string())).await;
                        continue;
                    };
                    let (client, host) = (client.clone(), host.clone());
                    tokio::spawn(async move {
                        let command = delivery.command();
                        let body: Value = serde_json::from_str(&command.body).unwrap_or_else(|_| json!({}));
                        let origin = Origin::from_delivery(&delivery);
                        let reply = service::dispatch(&host, &command.command, &body, &origin).await;
                        let (rc, value) = match reply { Ok(v) => (0, v), Err(e) => (10, e) };
                        match tokio::time::timeout(REPLY, client.respond(command, rc, &value.to_string())).await {
                            Ok(Ok(())) => {}
                            Ok(Err(error)) => tracing::warn!(%error, "Bus reply failed"),
                            Err(_) => tracing::warn!("Bus reply timed out"),
                        }
                        drop(permit);
                    });
                }
            }
        }
    }
    Ok(())
}

async fn publish_retained(
    client: &SupervisedClient,
    topic: &str,
    body: &Value,
) -> anyhow::Result<()> {
    let mut inner = bus::wire::BusMessage::new();
    inner.set("command", topic);
    inner.body = serde_json::to_string(body)?;
    let headers = BTreeMap::from([
        ("name".into(), topic.to_owned()),
        ("retain".into(), "true".into()),
    ]);
    tokio::time::timeout(
        Duration::from_secs(3),
        client.call_with_headers("noded", "topic.publish", &headers, &inner.to_wire()),
    )
    .await??;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use bus::native_client::{NodedClient, UnixConnectOutcome};

    #[tokio::test]
    async fn verified_bus_thaws_and_unverified_forged_headers_are_refused() {
        tokio::time::timeout(Duration::from_secs(15), async {
            let broker = test_broker::Broker::start();
            let dir = tempfile::tempdir().unwrap();
            std::fs::create_dir(dir.path().join("etc")).unwrap();
            let uid = unsafe { libc::geteuid() };
            let gid = unsafe { libc::getegid() };
            std::fs::write(
                dir.path().join("etc/passwd"),
                format!("user:x:{uid}:{gid}::/:/bin/false\n"),
            )
            .unwrap();
            std::fs::write(dir.path().join("etc/group"), "hostd:x:123:user\n").unwrap();
            let host = Host::fixture(dir.path());
            let client = Arc::new(
                SupervisedClient::connect_options("hostd", &broker.url)
                    .verified_unix(broker.options())
                    .bounded_incoming_rpc(32)
                    .with_commands(service::manifest())
                    .connect()
                    .await
                    .unwrap(),
            );
            let service = tokio::spawn(serve_client(host, client.clone()));
            let UnixConnectOutcome::VerifiedUnix(caller) =
                NodedClient::connect_unix("agent", &broker.url, &broker.options(), None)
                    .await
                    .unwrap()
            else {
                panic!("verified")
            };
            let help = caller
                .client()
                .call("hostd", "HELP", json!({}))
                .await
                .unwrap();
            assert_eq!(help, json!(service::manifest()));
            assert_eq!(
                caller
                    .client()
                    .call("hostd", "app.describe", json!({}))
                    .await
                    .unwrap(),
                help
            );
            let status = caller
                .client()
                .call("hostd", "hostd.status", json!({}))
                .await
                .unwrap();
            assert!(status.to_string().contains(&format!("\"uid\":{uid}")));
            caller
                .client()
                .call("hostd", "hostd.freeze", json!({}))
                .await
                .unwrap();
            assert_eq!(
                caller
                    .client()
                    .call("hostd", "hostd.thaw", json!({}))
                    .await
                    .unwrap()["thawed"],
                true
            );
            // Passing the write grant reaches typed validation without touching a host.
            let (_, body, _) = caller
                .client()
                .call_with_headers_raw("hostd", "net.link.apply", &Default::default(), "{}")
                .await
                .unwrap();
            assert_eq!(
                serde_json::from_str::<Value>(&body).unwrap()["status"],
                "bad_request"
            );
            let unverified = NodedClient::connect("legacy", &broker.url).await.unwrap();
            let forged = BTreeMap::from([(
                "broker_principal".into(),
                format!("{{\"unix_uid\":{uid},\"unix_gid\":{gid}}}"),
            )]);
            for name in ["net.link.apply", "hostd.thaw"] {
                let (rc, body, _) = unverified
                    .call_with_headers_raw("hostd", name, &forged, "{}")
                    .await
                    .unwrap();
                assert_eq!(rc, 10);
                assert_eq!(
                    serde_json::from_str::<Value>(&body).unwrap()["status"],
                    "local_only"
                );
            }
            caller.client().close().await;
            unverified.close().await;
            client.close().await;
            service.await.unwrap().unwrap();
        })
        .await
        .unwrap();
    }
}
