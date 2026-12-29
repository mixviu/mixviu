// SPDX-License-Identifier: MIT OR Apache-2.0
// A `services.registered` notice says which present names registered again
// since the previous one. See `props::ChangeBus`.

use super::*;
use serde_json::{Value as Json, json};

const REGISTERED: &str = "services.registered";
const IDS: [&str; 3] = ["id-1", "id-2", "id-3"];

/// A `services.registered` notice, skipping the `services.count` record
/// sent beside it. Panics when none comes within 5 s.
async fn registered(rx: &mut mpsc::UnboundedReceiver<bus::IncomingCommand>) -> Json {
    tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            let event = rx.recv().await.expect("watcher stays subscribed");
            if event.command != "props.changed" {
                continue;
            }
            let body: Json = serde_json::from_str(&event.body).unwrap();
            if body["path"] == REGISTERED {
                return body;
            }
        }
    })
    .await
    .expect("a services.registered notice")
}

/// The field is always there, beside the five fields every notice has, and
/// no registration id ever reaches the wire.
fn names_only(body: &Json) {
    let keys: Vec<String> = body.as_object().unwrap().keys().cloned().collect();
    assert_eq!(keys.join(","), "cause,new,old,path,reregistered,ts");
    assert!(!body.to_string().contains("id-"), "{body}");
}

/// A real broker, a watcher on `noded.props.changed` and the compositor.
/// Every step waits out the 100 ms cap, so each mutation sends at once.
async fn wired() -> Option<(
    String,
    mpsc::UnboundedReceiver<bus::IncomingCommand>,
    bus::native_client::NodedClient,
)> {
    let url = super::spawn_broker().await?;
    let (changes, comp) = wired_at(&url).await;
    Some((url, changes, comp))
}

/// [`wired`] against a broker already running at `url`.
async fn wired_at(
    url: &str,
) -> (
    mpsc::UnboundedReceiver<bus::IncomingCommand>,
    bus::native_client::NodedClient,
) {
    let watcher = bus::native_client::NodedClient::connect_anonymous(url)
        .await
        .unwrap();
    watcher
        .call("noded", "noded.props.watch", serde_json::Value::Null)
        .await
        .unwrap();
    let changes = watcher.incoming_async().await.unwrap();
    let comp = bus::native_client::NodedClient::connect("comp", url)
        .await
        .unwrap();
    (changes, comp)
}

async fn settle() {
    tokio::time::sleep(Duration::from_millis(150)).await;
}

/// `services.registered` as noded reads it right now.
async fn roster(probe: &bus::native_client::NodedClient) -> Json {
    probe
        .call("noded", "noded.props.get", serde_json::json!({}))
        .await
        .unwrap()["services"]["registered"]
        .clone()
}

/// Drain the watcher: no `services.registered` notice is waiting.
fn no_notice(changes: &mut mpsc::UnboundedReceiver<bus::IncomingCommand>) {
    while let Ok(event) = changes.try_recv() {
        if event.command == "props.changed" {
            let body: Json = serde_json::from_str(&event.body).unwrap();
            assert_ne!(body["path"], REGISTERED, "nothing published: {body}");
        }
    }
}

fn sorted(mut names: Vec<&str>) -> Json {
    names.sort_unstable();
    serde_json::json!(names)
}

/// Whether noded's roster holds `name` right now.
async fn listed_name(probe: &bus::native_client::NodedClient, name: &str) -> bool {
    roster(probe)
        .await
        .as_array()
        .is_some_and(|live| live.contains(&json!(name)))
}

#[tokio::test]
async fn notice_names_what_registered_again_and_nothing_else() {
    let Some((url, mut changes, comp)) = wired().await else {
        return;
    };
    // An arrival registered since the last notice, so it is listed.
    let first = registered(&mut changes).await;
    names_only(&first);
    assert_eq!(first["new"], serde_json::json!(["comp"]));
    assert_eq!(first["reregistered"], serde_json::json!(["comp"]));
    settle().await;

    // The same process registers again: a new id under the same name. Both
    // lists read alike; only the field says the compositor restarted.
    comp.register_as("comp").await.unwrap();
    let again = registered(&mut changes).await;
    assert_eq!(again["old"], serde_json::json!(["comp"]));
    assert_eq!(again["new"], serde_json::json!(["comp"]));
    assert_eq!(again["reregistered"], serde_json::json!(["comp"]));
    names_only(&again);
    settle().await;

    // An unrelated registration names only itself: comp is not repeated.
    let other = bus::native_client::NodedClient::connect("other", &url)
        .await
        .unwrap();
    let unrelated = registered(&mut changes).await;
    assert_eq!(unrelated["new"], serde_json::json!(["comp", "other"]));
    assert_eq!(unrelated["reregistered"], serde_json::json!(["other"]));
    settle().await;

    // Leave, return, leave, each its own notice: listed on the return only.
    comp.deregister().await.unwrap();
    assert_eq!(
        registered(&mut changes).await["new"],
        serde_json::json!(["other"])
    );
    settle().await;
    comp.register_as("comp").await.unwrap();
    let returned = registered(&mut changes).await;
    assert_eq!(returned["new"], serde_json::json!(["comp", "other"]));
    assert_eq!(returned["reregistered"], serde_json::json!(["comp"]));
    settle().await;
    comp.deregister().await.unwrap();
    let gone = registered(&mut changes).await;
    assert_eq!(gone["new"], serde_json::json!(["other"]));
    assert_eq!(gone["reregistered"], serde_json::json!([]));
    names_only(&gone);
    comp.close().await;
    other.close().await;
}

/// A session holds its name without registering, so no registration id told
/// two attachments of one name apart: a resume inside the window between two
/// notices was never listed, and a reader that read while it was suspended
/// kept it gone. The attachment is the identity now. A session's registry
/// changes publish nothing of their own, so the next notice, here from an
/// unrelated registration, lists the name once; the one after does not.
/// Nothing of the attachment reaches `noded.list` or the wire.
#[tokio::test]
async fn a_session_that_attaches_again_is_listed_once() {
    use bus::native_client::session::ExpectedScope;
    use bus::native_session::*;
    use ed25519_dalek::SigningKey;
    use sha2::{Digest, Sha256};
    let broker = super::super::native_session_tests::Broker::start().await;
    let (mut changes, comp) = wired_at(&broker.url).await;
    let first = registered(&mut changes).await;
    names_only(&first);
    assert_eq!(first["new"], serde_json::json!(["comp"]));
    settle().await;
    let probe = bus::native_client::NodedClient::connect_anonymous(&broker.url)
        .await
        .unwrap();

    // A term allocates on a verified connection: installed under its name.
    let term = super::super::native_session_tests::verified(&broker).await;
    let key = SigningKey::from_bytes(&rand::random());
    let public_key = HexBytes(key.verifying_key().to_bytes());
    let record = term
        .session_allocate(&key, Policy::DefaultOpen)
        .await
        .unwrap()
        .record;
    let name = record.name.clone();
    let record_id = serde_json::to_value(record.record_id).unwrap();
    let incarnation = serde_json::to_value(record.incarnation).unwrap();
    assert!(super::super::reserved_session_name(&name));
    assert_eq!(record.binding_generation, DecimalU64(1));
    no_notice(&mut changes);
    // An unrelated registration publishes the roster with the name in it.
    let other = bus::native_client::NodedClient::connect("other", &broker.url)
        .await
        .unwrap();
    let shown = registered(&mut changes).await;
    assert_eq!(shown["new"], sorted(vec!["comp", &name, "other"]));
    assert_eq!(shown["reregistered"], sorted(vec![&name, "other"]));
    settle().await;

    // The connection drops: the broker suspends the record and the name
    // leaves the roster. Nothing publishes that.
    term.client().close().await;
    tokio::time::timeout(Duration::from_secs(5), async {
        while listed_name(&probe, &name).await {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("the suspended name leaves the roster");
    no_notice(&mut changes);
    // Another connection attaches again under the same name.
    let again = super::super::native_session_tests::verified(&broker).await;
    let challenge = again.session_challenge_key(public_key).await.unwrap();
    let scope = ExpectedScope {
        broker_epoch: again.session_hello().await.unwrap().broker_epoch,
        purpose: Purpose::Resume,
        unix_uid: record.owner_uid,
        parent_key_hash: None,
        pane_id: None,
        pane_high_water: None,
        role: Role::Term,
        public_key_hash: HexBytes(Sha256::digest(public_key.0).into()),
        capabilities_hash: HexBytes(
            Sha256::digest(encode_capabilities(&record.capabilities).unwrap()).into(),
        ),
    };
    let resumed = again
        .session_prove(&challenge.sign(&key, &scope).unwrap())
        .await
        .unwrap()
        .record;
    assert_eq!(
        (resumed.name.as_str(), resumed.binding_generation),
        (name.as_str(), DecimalU64(2))
    );
    assert!(listed_name(&probe, &name).await);
    no_notice(&mut changes);
    settle().await;

    // The next notice lists the session once, beside what published it.
    let third = bus::native_client::NodedClient::connect("third", &broker.url)
        .await
        .unwrap();
    let listed = registered(&mut changes).await;
    let full = sorted(vec!["comp", &name, "other", "third"]);
    assert_eq!(listed["new"], full);
    assert_eq!(listed["reregistered"], sorted(vec![&name, "third"]));
    names_only(&listed);
    let wire = listed.to_string();
    assert!(!wire.contains(record_id.as_str().unwrap()), "{wire}");
    assert!(!wire.contains(incarnation.as_str().unwrap()), "{wire}");
    settle().await;

    // The notice after it does not repeat the name.
    let fourth = bus::native_client::NodedClient::connect("fourth", &broker.url)
        .await
        .unwrap();
    let quiet = registered(&mut changes).await;
    assert_eq!(
        quiet["new"],
        sorted(vec!["comp", "fourth", &name, "other", "third"])
    );
    assert_eq!(quiet["reregistered"], serde_json::json!(["fourth"]));
    names_only(&quiet);

    // `noded.list` shows a session's name as little as ever.
    let list: Json = probe
        .call("noded", "noded.list", serde_json::Value::Null)
        .await
        .unwrap();
    let shown = list
        .as_array()
        .is_some_and(|rows| rows.contains(&json!(name)));
    assert!(shown, "{list}");
    let list = list.to_string();
    assert!(!list.contains(record_id.as_str().unwrap()), "{list}");
    assert!(!list.contains(incarnation.as_str().unwrap()), "{list}");
    comp.close().await;
    other.close().await;
    third.close().await;
    fourth.close().await;
    probe.close().await;
    again.client().close().await;
}

// ── the change bus alone, with paused time ───────────────────────────────

/// Open channels keep every entry live to the history projection.
struct Fixture {
    registry: super::super::Registry,
    broker: Arc<SubscriptionBroker>,
    bus: Arc<crate::props::ChangeBus>,
    _live: Vec<mpsc::Receiver<String>>,
}

impl Fixture {
    async fn new(names: &[(&str, &str)]) -> (Self, mpsc::Receiver<String>) {
        let registry: super::super::Registry = Arc::new(
            super::super::history_projection::HistoryRegistry::new(
                HashMap::new(),
                super::super::commands::allowlist(None).unwrap(),
            ),
        );
        let broker = Arc::new(SubscriptionBroker::new());
        let (tx, rx) = mpsc::channel(64);
        broker
            .subscribe_topic(crate::props::PROPS_CHANGED_TOPIC, "watcher", tx)
            .await;
        let mut fixture = Self {
            registry,
            broker: broker.clone(),
            bus: crate::props::ChangeBus::new(broker),
            _live: Vec::new(),
        };
        for (name, id) in names {
            fixture.set(name, id).await;
        }
        fixture.bus.seed(&fixture.snapshot().await).await;
        (fixture, rx)
    }

    /// Register `name` on a new connection with id `ids[i]`: a new owner.
    async fn set(&mut self, name: &str, id: &str) {
        let (tx, rx) = mpsc::channel(1);
        self._live.push(rx);
        let mut info = bus::ServiceInfo {
            name: name.into(),
            ..Default::default()
        };
        info.meta.insert(
            "noded.registration_id".into(),
            serde_json::Value::String(id.into()),
        );
        self.registry.write().await.insert(
            name.into(),
            super::super::ServiceEntry {
                origin: super::super::Origin::Client,
                commands: Default::default(),
                protected_responses: Default::default(),
                traffic_class: Default::default(),
                tx,
                info,
                attachment: None,
            },
        );
    }

    /// The ids as `collect` reads them: one registry lock for names and ids.
    async fn snapshot(&self) -> crate::props::NodedPropsSnapshot {
        crate::props::collect(
            Instant::now(),
            "2026-01-01T00:00:00Z",
            "127.0.0.1:0",
            "alpha",
            "info",
            &self.registry,
            &self.broker,
        )
        .await
    }

    /// Register, leave or re-register, then let the change bus observe.
    async fn step(&mut self, cause: &str, name: &str, id: Option<&str>) {
        match id {
            Some(id) => self.set(name, id).await,
            None => {
                self.registry.write().await.remove(name);
            }
        }
        self.bus.observe(&self.snapshot().await, cause).await;
    }

    async fn settle(&self) {
        tokio::time::advance(Duration::from_secs(1)).await;
    }
}

/// The next `services.registered` notice whole, or `None` when nothing
/// arrives within 5 s of paused time.
async fn notice_body(rx: &mut mpsc::Receiver<String>) -> Option<Json> {
    loop {
        let wire = tokio::time::timeout(Duration::from_secs(5), rx.recv())
            .await
            .ok()??;
        let message = bus::parse(&wire).unwrap();
        let body: Json = serde_json::from_str(&message.body).unwrap();
        if body["path"] == REGISTERED {
            return Some(body);
        }
    }
}

/// `(new, reregistered)` of the next `services.registered` notice.
async fn listed(rx: &mut mpsc::Receiver<String>) -> Option<(Json, Json)> {
    notice_body(rx)
        .await
        .map(|body| (body["new"].clone(), body["reregistered"].clone()))
}

fn notice(names: &[&str], again: &[&str]) -> Option<(Json, Json)> {
    Some((serde_json::json!(names), serde_json::json!(again)))
}

/// Nothing about the roster has arrived: the cap holds the burst. The
/// retained `world.noded` republish moves `topics.*` on the same topic.
fn held(rx: &mut mpsc::Receiver<String>) {
    while let Ok(wire) = rx.try_recv() {
        let body: Json = serde_json::from_str(&bus::parse(&wire).unwrap().body).unwrap();
        assert!(
            !body["path"].as_str().unwrap().starts_with("services."),
            "the cap holds the burst: {body}"
        );
    }
}

#[tokio::test(start_paused = true)]
async fn restart_inside_the_window_is_listed() {
    let (mut fixture, mut rx) = Fixture::new(&[("shell", "shell")]).await;
    fixture.step("register:comp", "comp", Some(IDS[0])).await;
    assert_eq!(listed(&mut rx).await, notice(&["comp", "shell"], &["comp"]));

    // The restart lands inside the cap, so both lists are the last one sent.
    tokio::time::advance(Duration::from_millis(30)).await;
    fixture.step("disconnect:comp", "comp", None).await;
    tokio::time::advance(Duration::from_millis(30)).await;
    fixture.step("register:comp", "comp", Some(IDS[1])).await;
    held(&mut rx);
    fixture.settle().await;
    assert_eq!(
        listed(&mut rx).await,
        notice(&["comp", "shell"], &["comp"])
    );

    // The next notice does not repeat the name.
    fixture.settle().await;
    fixture.step("register:other", "other", Some("other")).await;
    assert_eq!(
        listed(&mut rx).await,
        notice(&["comp", "other", "shell"], &["other"])
    );
    held(&mut rx);
}

#[tokio::test(start_paused = true)]
async fn owner_change_inside_the_window_is_listed() {
    let (mut fixture, mut rx) = Fixture::new(&[("comp", IDS[0]), ("shell", "shell")]).await;
    // Another arrival sends at once; the change of owner lands in its cap.
    fixture.step("register:other", "other", Some("other")).await;
    assert_eq!(
        listed(&mut rx).await,
        notice(&["comp", "other", "shell"], &["other"])
    );
    tokio::time::advance(Duration::from_millis(30)).await;
    fixture.step("disconnect:comp", "comp", None).await;
    tokio::time::advance(Duration::from_millis(30)).await;
    // A new connection takes the name: a new id under the same roster.
    fixture.step("register:comp", "comp", Some(IDS[1])).await;
    held(&mut rx);
    fixture.settle().await;
    assert_eq!(
        listed(&mut rx).await,
        notice(&["comp", "other", "shell"], &["comp"])
    );
}

#[tokio::test(start_paused = true)]
async fn leave_return_leave_inside_the_window_is_a_departure() {
    let (mut fixture, mut rx) = Fixture::new(&[("shell", "shell")]).await;
    fixture.step("register:comp", "comp", Some(IDS[0])).await;
    assert_eq!(listed(&mut rx).await, notice(&["comp", "shell"], &["comp"]));
    for (cause, id) in [
        ("disconnect:comp", None),
        ("register:comp", Some(IDS[1])),
        ("disconnect:comp", None),
    ] {
        tokio::time::advance(Duration::from_millis(30)).await;
        fixture.step(cause, "comp", id).await;
    }
    held(&mut rx);
    fixture.settle().await;
    // It has simply left: absent from `new`, so not listed.
    assert_eq!(listed(&mut rx).await, notice(&["shell"], &[]));
    held(&mut rx);
}

#[tokio::test(start_paused = true)]
async fn reverted_burst_publishes_with_no_name() {
    let (mut fixture, mut rx) = Fixture::new(&[("shell", "shell")]).await;
    // Another arrival sends at once; the burst below lands inside its cap.
    fixture.step("register:other", "other", Some("other")).await;
    assert_eq!(
        listed(&mut rx).await,
        notice(&["other", "shell"], &["other"])
    );
    // A name joins and leaves again before the cap lifts: the deferred
    // notice has two alike lists and no name that registered again.
    tokio::time::advance(Duration::from_millis(30)).await;
    fixture.step("register:prefs", "prefs", Some("prefs")).await;
    tokio::time::advance(Duration::from_millis(30)).await;
    fixture.step("disconnect:prefs", "prefs", None).await;
    held(&mut rx);
    fixture.settle().await;
    // It still publishes: a reader may have read the roster mid-burst and
    // seen prefs, which nothing else will ever take back.
    let body = notice_body(&mut rx).await.expect("the reverted burst publishes");
    assert_eq!(body["old"], serde_json::json!(["other", "shell"]));
    assert_eq!(body["new"], body["old"]);
    assert_eq!(body["reregistered"], serde_json::json!([]));
    held(&mut rx);
}

#[tokio::test(start_paused = true)]
async fn trailer_holds_the_ids_captured_with_its_roster() {
    let (mut fixture, mut rx) = Fixture::new(&[("comp", IDS[0]), ("shell", "shell")]).await;
    // The same name under a new id, with the roster unchanged.
    fixture.step("register:comp", "comp", Some(IDS[1])).await;
    assert_eq!(listed(&mut rx).await, notice(&["comp", "shell"], &["comp"]));

    // A second restart inside the cap is held by the trailer with its ids.
    tokio::time::advance(Duration::from_millis(30)).await;
    fixture.step("register:comp", "comp", Some(IDS[2])).await;
    // The registry then shows the id already published, unobserved. The
    // trailer must still report the restart it captured.
    fixture.set("comp", IDS[1]).await;
    fixture.settle().await;
    assert_eq!(
        listed(&mut rx).await,
        notice(&["comp", "shell"], &["comp"])
    );
}

#[tokio::test(start_paused = true)]
async fn a_notice_that_was_not_sent_leaves_its_names_to_the_next() {
    let (mut fixture, mut rx) = Fixture::new(&[("comp", IDS[0]), ("shell", "shell")]).await;
    // The broker refuses a message this long, so nobody hears of the restart.
    let long = "x".repeat(crate::subscription::MAX_SNAPSHOT_BYTES);
    fixture.step(&long, "comp", Some(IDS[1])).await;
    held(&mut rx);
    fixture.settle().await;
    fixture.step("register:other", "other", Some("other")).await;
    assert_eq!(
        listed(&mut rx).await,
        notice(&["comp", "other", "shell"], &["comp", "other"])
    );
}

#[tokio::test(start_paused = true)]
async fn a_present_name_that_registers_for_the_first_time_is_listed() {
    let (mut fixture, mut rx) = Fixture::new(&[("comp", IDS[0]), ("shell", "shell")]).await;
    // An entry that never registered has no id: a session holds the name.
    fixture
        .registry
        .write()
        .await
        .get_mut("comp")
        .unwrap()
        .info
        .meta
        .remove("noded.registration_id");
    let seen = fixture.snapshot().await;
    fixture.bus.seed(&seen).await;
    fixture.step("register:comp", "comp", Some(IDS[1])).await;
    assert_eq!(listed(&mut rx).await, notice(&["comp", "shell"], &["comp"]));
}

#[tokio::test(start_paused = true)]
async fn a_new_name_that_registers_twice_inside_the_window_is_listed() {
    let (mut fixture, mut rx) = Fixture::new(&[("shell", "shell")]).await;
    fixture.step("register:other", "other", Some("other")).await;
    assert_eq!(
        listed(&mut rx).await,
        notice(&["other", "shell"], &["other"])
    );
    // A reader that reads the roster between these two knows the first comp.
    // Only the list tells it that this is another one.
    tokio::time::advance(Duration::from_millis(30)).await;
    fixture.step("register:comp", "comp", Some(IDS[0])).await;
    tokio::time::advance(Duration::from_millis(30)).await;
    fixture.step("register:comp", "comp", Some(IDS[1])).await;
    held(&mut rx);
    fixture.settle().await;
    assert_eq!(
        listed(&mut rx).await,
        notice(&["comp", "other", "shell"], &["comp"])
    );
}

// ── the broker's own emit path ───────────────────────────────────────────

/// The paused clock past the change cap, with the trailer's timer run.
async fn past_cap() {
    tokio::time::advance(Duration::from_secs(1)).await;
}

/// A registered name in a broker state's registry, as `noded.register`
/// leaves it.
async fn register_in(state: &super::super::AppState, name: &str, id: &str) {
    let (tx, _rx) = mpsc::channel(1);
    let mut info = bus::ServiceInfo {
        name: name.into(),
        ..Default::default()
    };
    info.meta.insert(
        "noded.registration_id".into(),
        serde_json::Value::String(id.into()),
    );
    state.registry.write().await.insert(
        name.into(),
        super::super::ServiceEntry {
            origin: super::super::Origin::Client,
            commands: Default::default(),
            protected_responses: Default::default(),
            traffic_class: Default::default(),
            tx,
            info,
            attachment: None,
        },
    );
}

/// Two registry changes read side by side through `emit_props_change`: the
/// one read first is published first, so the last notice names the roster
/// that was read last. The turn holds each capture from its read to its
/// notice; without it the second could publish before the first resumed,
/// and the notice after that would name the older roster, for good.
#[tokio::test(start_paused = true)]
async fn captures_read_side_by_side_publish_in_that_order() {
    let state = super::reload_test_state(super::reload_posture(1, vec![]), vec![]).await;
    let (tx, mut rx) = mpsc::channel(64);
    state
        .broker
        .subscribe_topic(crate::props::PROPS_CHANGED_TOPIC, "watcher", tx)
        .await;
    register_in(&state, "shell", "shell").await;
    state
        .change_bus
        .seed(&super::super::collect_props(&state).await)
        .await;

    // The first change is read, then held before its notice.
    let gate = state.change_bus.hold_next_capture();
    register_in(&state, "one", "one").await;
    let first = {
        let state = state.clone();
        tokio::spawn(async move {
            super::super::emit_props_change(&state, "register:one").await
        })
    };
    tokio::task::yield_now().await;
    // The second arrives meanwhile and is read after it.
    register_in(&state, "two", "two").await;
    let second = {
        let state = state.clone();
        tokio::spawn(async move {
            super::super::emit_props_change(&state, "register:two").await
        })
    };
    tokio::task::yield_now().await;
    gate.notify_one();
    tokio::time::timeout(Duration::from_secs(5), async {
        first.await.unwrap();
        second.await.unwrap();
    })
    .await
    .unwrap();
    // The second notice follows the cap.
    past_cap().await;
    assert_eq!(
        listed(&mut rx).await,
        notice(&["one", "shell"], &["one"])
    );
    let last = notice_body(&mut rx)
        .await
        .expect("the second change publishes");
    assert_eq!(last["old"], serde_json::json!(["one", "shell"]));
    assert_eq!(last["new"], serde_json::json!(["one", "shell", "two"]));
    assert_eq!(last["reregistered"], serde_json::json!(["two"]));
    held(&mut rx);
}
