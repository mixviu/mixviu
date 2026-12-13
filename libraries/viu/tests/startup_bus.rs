// SPDX-License-Identifier: MIT OR Apache-2.0
//! Initial subscriptions on the real native app host, without a display.
#![cfg(feature = "test-support")]
use serde_json::json;
use std::{
    collections::BTreeMap,
    time::{Duration, Instant},
};
use viu::{app_host::test_support::Harness, bundle::Bundle};

fn fixture(url: &str, hold: bool) -> (tempfile::TempDir, Harness) {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join("scene.mix"), "---\nscene: 1\nname: startup\ncitizen: startup\n---\n```mix\n{root:{widget:\"text\",text:\"Ready\"}}\n```\n").unwrap();
    let path = |name| serde_json::to_string(&dir.path().join(name)).unwrap();
    let source = format!(
        r#"-- host: viu
$s={{first:0,second:0}}
write_file({entered},"yes")
subscribe("startup.first")
write_file({subscribed},"yes")
if {hold} then
  while not exists({release})
    sleep(0.001)
  end
end
write_file({second},"yes")
subscribe("startup.second")
fn display()
  send "viu-local" "scenes.model" body={{generation:viu_context().generation,value:$s}}
end
on startup.first $s.first=$s.first+1;display() end
on startup.second $s.second=$s.second+1;display() end
on startup.state reply($s) end
display()
"#,
        entered = path("entered"),
        subscribed = path("subscribed"),
        release = path("release"),
        second = path("second")
    );
    std::fs::write(dir.path().join("app.mix"), source).unwrap();
    let mut bundle = Bundle::load(dir.path(), &[]).unwrap();
    bundle.manifest.service = "startup".into();
    bundle.manifest.commands = vec!["startup.state".into()];
    bundle.manifest.bus_url = Some(url.into());
    bundle.manifest.follow_settings = false;
    bundle.manifest.saved_version = None;
    (dir, Harness::new(bundle))
}

fn until(host: &mut Harness, condition: impl Fn(&Harness) -> bool) {
    let deadline = Instant::now() + Duration::from_secs(5);
    while !condition(host) {
        host.pump();
        assert!(host.error().is_empty(), "{}", host.error());
        if host.ready() {
            host.draw();
        }
        assert!(
            Instant::now() < deadline,
            "native app did not converge: {:?}",
            host.state()
        );
        std::thread::sleep(Duration::from_millis(1));
    }
}

fn stays_loading(host: &mut Harness) {
    let end = Instant::now() + Duration::from_millis(80);
    while Instant::now() < end {
        host.pump();
        assert!(host.error().is_empty(), "{}", host.error());
        std::thread::sleep(Duration::from_millis(1));
    }
    assert!(!host.ready());
}

fn verify_topics_and_registration(host: &mut Harness, broker: &test_broker::Broker) {
    until(host, |h| h.ready());
    let rt = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(1)
        .enable_all()
        .build()
        .unwrap();
    let caller = rt
        .block_on(bus::SupervisedClient::connect(
            "startup-caller",
            &broker.url,
        ))
        .unwrap();
    for topic in ["startup.first", "startup.second"] {
        let mut frame = bus::BusMessage::new();
        frame.set("command", topic);
        frame.body = "{}".into();
        rt.block_on(caller.call_with_headers(
            "noded",
            "topic.publish",
            &BTreeMap::from([
                ("name".into(), topic.into()),
                ("retain".into(), "false".into()),
            ]),
            &frame.to_wire(),
        ))
        .unwrap();
    }
    until(host, |h| {
        h.state()["model"]["first"] == 1 && h.state()["model"]["second"] == 1
    });
    let call = rt.spawn(async move {
        let value = caller
            .call("startup", "startup.state", json!({}))
            .await
            .unwrap();
        caller.close().await;
        value
    });
    until(host, |_| call.is_finished());
    assert_eq!(rt.block_on(call).unwrap(), json!({"first":1,"second":1}));
}

#[test]
fn load_waits_for_initial_bus_registration() {
    let broker = test_broker::Broker::start();
    let paused = broker.pause();
    let (dir, mut host) = fixture(&broker.url, false);
    until(&mut host, |_| dir.path().join("entered").exists());
    stays_loading(&mut host);
    drop(paused);
    verify_topics_and_registration(&mut host, &broker);
}

#[test]
fn load_subscriptions_and_handlers_survive_forced_reconnect() {
    let mut broker = test_broker::Broker::bounce_stable();
    let (dir, mut host) = fixture(&broker.url, true);
    until(&mut host, |_| dir.path().join("subscribed").exists());
    broker.stop();
    std::fs::write(dir.path().join("release"), "yes").unwrap();
    until(&mut host, |_| dir.path().join("second").exists());
    stays_loading(&mut host);
    broker.bounce();
    verify_topics_and_registration(&mut host, &broker);
}
