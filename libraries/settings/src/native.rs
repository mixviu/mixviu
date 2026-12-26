// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright 2026 Mark Constable <mc@mixviu.ai>
//! Optional native executor over the host's EXISTING supervised connection.
//! It never connects, takes the incoming receiver, spawns a task or polls.
use crate::{
    consumer::{Consumer, LIFECYCLE_TOPIC, ScopedFollower, ScopedRead, ScopedWork, Work, WorkKind},
    *,
};
use Client as SupervisedClient;
use bus::native_client::IncomingCommand;
pub use bus::native_client::SupervisedClient as Client;
use std::time::Duration;

pub const BOOTSTRAP_BUDGET: Duration = Duration::from_secs(1);

/// Inspect the application refusal carried by the host's supervised Bus call.
/// Callers use this only for settings.apply, then request an authoritative read.
pub fn wrong_target_refusal(error: &bus::SupervisedError) -> bool {
    serde_json::from_str::<serde_json::Value>(&error.to_string())
        .ok()
        .is_some_and(|body| body["status"] == "wrong_target")
}
/// Owner stamp written by noded on reserved-publisher topics (services/noded
/// `BROKER_SERVICE_HEADER`). Read only from the verified broker frame.
const BROKER_SERVICE_HEADER: &str = "broker_service";

/// Sample a coherent lifecycle/generation pair on the UI loop. Holding the
/// watch read guard prevents a state transition between the two observations.
pub fn live_generation(client: &Client) -> Option<u64> {
    let lifecycle = client.subscribe_state();
    let state = lifecycle.borrow();
    (*state == bus::native_client::ConnState::Connected).then(|| client.connection_generation())
}

/// Execute the scoped work on the host's existing supervised connection.
/// The work owns the request so the host can feed the follower deltas
/// while this future runs. Use the same deadline for subscribe and read.
pub async fn execute_scoped_until(
    client: &Client,
    work: &ScopedWork,
    deadline: tokio::time::Instant,
) -> Result<Option<ScopedRead>, Diagnostic> {
    let fault = |message: String| Diagnostic::new("scoped_settings_io", "settingsd", message);
    let live = || live_generation(client) == Some(work.generation);
    if !live() {
        return Err(fault("Settings work belongs to another connection".into()));
    }
    let result = tokio::time::timeout_at(deadline, async {
        match work.kind() {
            WorkKind::Subscribe => {
                client
                    .subscribe_topic(LIFECYCLE_TOPIC)
                    .await
                    .map_err(|error| fault(error.to_string()))?;
                client
                    .subscribe_topic(&work.delta_topic())
                    .await
                    .map_err(|error| fault(error.to_string()))?;
                Ok(None)
            }
            WorkKind::Read => {
                let body = serde_json::to_value(work.request())
                    .map_err(|error| fault(error.to_string()))?;
                match client
                    .call_typed("settingsd", "settings.get", body)
                    .await
                    .map_err(|error| fault(error.to_string()))?
                {
                    bus::PortReply::Ok { value, .. } => serde_json::from_value(value)
                        .map(Some)
                        .map_err(|error| fault(error.to_string())),
                    bus::PortReply::AppError { message, .. } => Err(fault(message)),
                }
            }
        }
    })
    .await
    .map_err(|_| fault("Settings work exceeded its deadline".into()))?;
    if !live() {
        return Err(fault("Connection changed during settings work".into()));
    }
    result
}

impl ScopedFollower {
    /// Feed broker lifecycle deliveries as well as scoped deltas.
    pub fn native_registration(&mut self, command: &IncomingCommand) -> Option<ScopedWork> {
        if command.topic() != Some(LIFECYCLE_TOPIC)
            || command.header(BROKER_SERVICE_HEADER) != Some("noded")
            || command.header("broker_origin") != Some("local")
        {
            return None;
        }
        // A gap may hide a registration, whatever its body holds.
        if command.header(GAP_HEADER) == Some("true") {
            return self.registered(command.generation);
        }
        let body: serde_json::Value = serde_json::from_str(&command.body).ok()?;
        let includes_settingsd = |field: &str| {
            body[field]
                .as_array()
                .is_some_and(|names| names.iter().any(|name| name == "settingsd"))
        };
        if body["path"] == "services.registered"
            && includes_settingsd("new")
            && !includes_settingsd("old")
        {
            return self.registered(command.generation);
        }
        None
    }

    /// The host keeps its incoming receiver and multiplexes deliveries with
    /// scoped work. Filter the broker's owner stamp before decoding.
    pub fn native_delta(&mut self, command: &IncomingCommand) -> Option<ScopedWork> {
        let profile = command
            .topic()
            .and_then(|topic| topic.strip_prefix(topics::DELTA_TOPIC_PREFIX))?;
        if profile != self.binding().profile
            || command.header(BROKER_SERVICE_HEADER) != Some("settingsd")
        {
            return None;
        }
        if command.header(GAP_HEADER) == Some("true") {
            return self.lost(command.generation);
        }
        match serde_json::from_str(&command.body) {
            Ok(delta) => self.delta(command.generation, delta),
            Err(_) => self.lost(command.generation),
        }
    }
}

/// Execute one fenced RECOVERY action, bounded to one second. Hosts multiplex
/// this future with incoming events and existing work. Initial bootstrap must
/// use execute_until with the SAME deadline for both subscribe and read.
pub async fn execute(
    client: &SupervisedClient,
    work: &Work,
) -> Result<Option<Snapshot>, Diagnostic> {
    execute_until(client, work, tokio::time::Instant::now() + BOOTSTRAP_BUDGET).await
}

/// Pass the same initial deadline for subscribe AND read, so their combined
/// bootstrap cannot spend a second budget. Recovery uses execute() instead.
pub async fn execute_until(
    client: &SupervisedClient,
    work: &Work,
    deadline: tokio::time::Instant,
) -> Result<Option<Snapshot>, Diagnostic> {
    fn fault(code: &str, message: impl Into<String>) -> Diagnostic {
        Diagnostic::new(code, "native", message)
    }
    if !client.is_connected() || client.connection_generation() != work.generation() {
        return Err(fault(
            "stale_connection",
            "Work belongs to another connection",
        ));
    }
    let deadline = deadline.min(tokio::time::Instant::now() + BOOTSTRAP_BUDGET);
    if deadline <= tokio::time::Instant::now() {
        return Err(fault(
            "read_timeout",
            "Native work deadline already elapsed",
        ));
    }
    let result = tokio::time::timeout_at(deadline, async {
        match work.kind() {
            WorkKind::Subscribe => {
                client
                    .subscribe_topic(&topics::snapshot_topic(&work.binding().profile))
                    .await
                    .map_err(|e| fault("subscribe_failed", e.to_string()))?;
                Ok(None)
            }
            WorkKind::Read => {
                let body = serde_json::to_value(ReadRequest {
                    binding: work.binding().clone(),
                    view: View::Snapshot,
                    prefix: None,
                    prefixes: None,
                    keys: None,
                })
                .map_err(|e| fault("invalid_request", e.to_string()))?;
                let value = match client
                    .call_typed("settingsd", "settings.get", body)
                    .await
                    .map_err(|e| fault("read_failed", e.to_string()))?
                {
                    bus::PortReply::Ok { value, .. } => value,
                    bus::PortReply::AppError { message, .. } => {
                        let structured = serde_json::from_str::<serde_json::Value>(&message).ok();
                        let status = structured
                            .as_ref()
                            .and_then(|v| v.get("status"))
                            .and_then(|s| s.as_str());
                        let unknown = structured
                            .as_ref()
                            .and_then(|v| v.get("error_code"))
                            .and_then(|s| s.as_str())
                            == Some("UNKNOWN_COMMAND");
                        let code = if status == Some("wrong_target") {
                            // Keep the structured body in the diagnostic so a
                            // consumer can validate the advertised binding.
                            "wrong_target"
                        } else if unknown
                            || matches!(
                                status,
                                Some(
                                    "validation_failed"
                                        | "unsupported_schema"
                                        | "snapshot_too_large"
                                )
                            )
                        {
                            "authority_refused"
                        } else {
                            "read_failed"
                        };
                        return Err(fault(code, message));
                    }
                };
                let encoded =
                    serde_json::to_vec(&value).map_err(|e| fault("invalid_read", e.to_string()))?;
                if encoded.len() > MAX_SNAPSHOT_BYTES + 64 * 1024 {
                    return Err(fault(
                        "snapshot_too_large",
                        "Read response exceeds envelope budget",
                    ));
                }
                if value.get("status").and_then(|s| s.as_str()) != Some("current") {
                    return Err(fault(
                        "invalid_read",
                        "Authority did not return current state",
                    ));
                }
                compact::decode(
                    value
                        .get("snapshot")
                        .cloned()
                        .ok_or_else(|| fault("invalid_read", "Missing snapshot"))?,
                )
                .map(Some)
                .map_err(|e| fault("invalid_snapshot", e))
            }
        }
    })
    .await
    .map_err(|_| {
        fault(
            "read_timeout",
            "Native work exceeded its bootstrap/recovery deadline",
        )
    })?;
    if !client.is_connected() || client.connection_generation() != work.generation() {
        return Err(fault(
            "stale_connection",
            "Connection changed during native work",
        ));
    }
    result
}

impl Consumer {
    /// Feed a multiplexed native command without taking over the app's receiver.
    /// Unrelated commands are ignored. The broker-authenticated authority stamp,
    /// exact topic and connection generation are checked before decoding.
    ///
    /// A drop marker from the broker is a lost delivery, not a malformed one:
    /// it leads to one read, with no fault and no back-off.
    pub fn native_delivery(&mut self, command: &IncomingCommand) -> Option<Work> {
        match Decoded::admit(self.binding(), command) {
            Admission::Admitted(delivery) => self.decoded_delivery(*delivery),
            Admission::Gap if self.generation() == Some(command.generation) => self.lost(),
            Admission::Gap => {
                self.drop_delivery();
                None
            }
            Admission::Other | Admission::Refused(_) => None,
        }
    }

    /// Complete decoding on the host's worker, then feed it on the UI loop.
    /// A queued delivery still checks the current binding and connection here.
    pub fn decoded_delivery(&mut self, delivery: Decoded) -> Option<Work> {
        if delivery.binding != *self.binding() || self.generation() != Some(delivery.generation) {
            self.drop_delivery();
            return None;
        }
        match delivery.result {
            Ok(snapshot) => self.observe(delivery.generation, snapshot),
            Err(error) => self.rejected_delivery(error),
        }
    }
}

/// Broker-owner/topic admission and bounded decoding happen off the UI loop.
/// This is a host-local value, never deserialisable caller evidence. The host
/// must pass a command from its existing verified broker receiver.
#[derive(Debug)]
pub struct Decoded {
    binding: Binding,
    generation: u64,
    result: Result<Snapshot, Diagnostic>,
    fingerprint: Option<[u8; 32]>,
}
impl Decoded {
    /// Exact same bounded broker payload on the same captured binding/socket.
    /// Revision equality alone cannot discard a contradiction or new authority.
    pub fn same_message(&self, other: &Self) -> bool {
        self.binding == other.binding
            && self.generation == other.generation
            && self.fingerprint.is_some()
            && self.fingerprint == other.fingerprint
    }
    /// Admit one broker delivery. Only a frame on OUR topic is judged: any
    /// other frame is [`Admission::Other`]. A frame on our topic without the
    /// broker's `settingsd` owner stamp is [`Admission::Refused`] with a stable
    /// reason code, never silently dropped. The stamp is only written by a
    /// noded that knows the settings topic is reserved to settingsd; an older
    /// noded delivers the same topic unstamped.
    pub fn admit(binding: &Binding, command: &IncomingCommand) -> Admission {
        // Compared without building the topic string: a refused frame is the hot
        // path under a peer's flood, and it must not allocate.
        let on_our_topic = command
            .topic()
            .and_then(|topic| topic.strip_prefix(topics::SNAPSHOT_TOPIC_PREFIX))
            == Some(binding.profile.as_str());
        if !on_our_topic {
            return Admission::Other;
        }
        match command.header(BROKER_SERVICE_HEADER) {
            Some("settingsd") => {}
            Some(_) => return Admission::Refused(REFUSED_WRONG_OWNER),
            None => return Admission::Refused(REFUSED_MISSING_OWNER),
        }
        if command.header(GAP_HEADER) == Some("true") {
            return Admission::Gap;
        }
        Admission::Admitted(Box::new(Self::decode(binding, command)))
    }

    /// Admitted deliveries only; see [`Self::admit`] for the refusal reasons.
    pub fn from_command(binding: &Binding, command: &IncomingCommand) -> Option<Self> {
        match Self::admit(binding, command) {
            Admission::Admitted(decoded) => Some(*decoded),
            Admission::Other | Admission::Refused(_) | Admission::Gap => None,
        }
    }

    fn decode(binding: &Binding, command: &IncomingCommand) -> Self {
        // A schema 3 body may run a little over the inline budget when no
        // design is shared; the expanded snapshot is held to the budget by
        // the consumer's validation.
        let limit = MAX_SNAPSHOT_BYTES + compact::MAX_OVERHEAD_BYTES;
        let result = if command.body.len() > limit {
            Err(Diagnostic::new(
                "invalid_delivery",
                "snapshot",
                "Canonical delivery exceeds inline budget",
            ))
        } else {
            serde_json::from_str::<serde_json::Value>(&command.body)
                .map_err(|error| error.to_string())
                .and_then(compact::decode)
                .map_err(|error| Diagnostic::new("invalid_delivery", "snapshot", error))
        };
        Self {
            binding: binding.clone(),
            generation: command.generation,
            result,
            fingerprint: (command.body.len() <= limit)
                .then(|| *blake3::hash(command.body.as_bytes()).as_bytes()),
        }
    }
}

/// Set to `true` by the broker on the record that stands for deliveries it had
/// to drop. Its body is not a snapshot.
const GAP_HEADER: &str = "gap";

/// Stable reason codes for a refused delivery on our topic. They are logged and
/// reported by hosts, so they never embed the peer-supplied header value.
pub const REFUSED_MISSING_OWNER: &str = "missing_broker_service";
pub const REFUSED_WRONG_OWNER: &str = "wrong_broker_service";

/// Outcome of [`Decoded::admit`] for one broker frame.
#[derive(Debug)]
pub enum Admission {
    /// Not a delivery on this binding's settings topic.
    Other,
    /// On our topic but not owner-stamped by settingsd. Never decoded.
    Refused(&'static str),
    /// The broker dropped deliveries on our topic; read the current state.
    Gap,
    Admitted(Box<Decoded>),
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::BTreeMap;

    fn binding() -> Binding {
        Binding {
            instance: "host".into(),
            profile: "default".into(),
        }
    }

    /// A delivery as the native reader builds it: `topic` names the topic and
    /// `broker_service` is present only when the broker stamped the owner.
    fn delivery(headers: &[(&str, &str)]) -> IncomingCommand {
        IncomingCommand {
            generation: 1,
            from: "noded".into(),
            command: topics::snapshot_topic("default"),
            id: None,
            args: serde_json::Value::Null,
            body: "{}".into(),
            headers: headers
                .iter()
                .map(|(k, v)| ((*k).to_string(), (*v).to_string()))
                .collect::<BTreeMap<_, _>>(),
        }
    }

    #[test]
    fn an_unstamped_frame_on_our_topic_is_refused_with_a_reason() {
        // A noded older than the settings reservation delivers the topic
        // without broker_service. Admission must say so, not return None.
        let frame = delivery(&[("topic", &topics::snapshot_topic("default"))]);
        assert!(matches!(
            Decoded::admit(&binding(), &frame),
            Admission::Refused(REFUSED_MISSING_OWNER)
        ));
        assert!(Decoded::from_command(&binding(), &frame).is_none());
    }

    #[test]
    fn a_frame_stamped_by_another_owner_is_refused_with_a_reason() {
        let frame = delivery(&[
            ("topic", &topics::snapshot_topic("default")),
            ("broker_service", "operator"),
        ]);
        assert!(matches!(
            Decoded::admit(&binding(), &frame),
            Admission::Refused(REFUSED_WRONG_OWNER)
        ));
    }

    #[test]
    fn a_settingsd_stamped_frame_on_our_topic_is_admitted() {
        let frame = delivery(&[
            ("topic", &topics::snapshot_topic("default")),
            ("broker_service", "settingsd"),
        ]);
        assert!(matches!(
            Decoded::admit(&binding(), &frame),
            Admission::Admitted(_)
        ));
        assert!(Decoded::from_command(&binding(), &frame).is_some());
    }

    /// A lost lifecycle event may have been a registration, so it starts one
    /// scoped read, as in the Mix follower, even when its body is not JSON.
    #[test]
    fn a_lifecycle_gap_is_a_registration_whatever_its_body_holds() {
        for body in ["", "gap", "{}"] {
            let mut follower =
                ScopedFollower::new(binding(), vec!["window.gaps".into()]).unwrap();
            let subscribe = follower.connected(1).unwrap();
            let read = follower.subscribed(&subscribe, true).unwrap();
            assert!(follower.answered(&read, None).is_none());
            let mut frame = delivery(&[
                ("topic", LIFECYCLE_TOPIC),
                (BROKER_SERVICE_HEADER, "noded"),
                ("broker_origin", "local"),
            ]);
            frame.body = body.into();
            assert!(follower.native_registration(&frame).is_none(), "{body:?}");
            frame.headers.insert(GAP_HEADER.into(), "true".into());
            assert!(follower.native_registration(&frame).is_some(), "{body:?}");
        }
    }

    /// The owner stamp is judged first, so only a stamped frame can be a gap.
    #[test]
    fn a_drop_marker_is_a_gap_and_is_never_decoded() {
        let topic = topics::snapshot_topic("default");
        let mut frame = delivery(&[
            ("topic", &topic),
            ("broker_service", "settingsd"),
            ("gap", "true"),
        ]);
        frame.body = r#"{"gap":true,"lost_count":3}"#.into();
        assert!(matches!(Decoded::admit(&binding(), &frame), Admission::Gap));
        assert!(Decoded::from_command(&binding(), &frame).is_none());
        frame.headers.remove("broker_service");
        assert!(matches!(
            Decoded::admit(&binding(), &frame),
            Admission::Refused(REFUSED_MISSING_OWNER)
        ));
    }

    /// A schema 3 body over the inline budget but within its bounded
    /// overhead decodes, with its values and their format-4 projection; one
    /// past that is refused before parsing.
    #[test]
    fn a_schema_3_delivery_may_use_its_bounded_overhead() {
        let values = registry::Values::from([("window.gaps".into(), serde_json::json!(8))]);
        let snapshot = Snapshot {
            schema: SCHEMA,
            interpretation_revision: design::INTERPRETATION_REVISION,
            binding: binding(),
            incarnation: "inc".into(),
            revision: Revision(1),
            design_revision: Revision(1),
            source_digest: "d".into(),
            effective: crate::resolve::values::resolve(&values, EMBEDDED_DEFAULT_SOURCE).unwrap(),
            desktop: crate::migrate::reverse(&values).desktop,
            values: values.clone(),
        };
        let body =
            serde_json::to_string(&compact::encode_values(&snapshot, &values).unwrap()).unwrap();
        let padded = |len: usize| {
            let mut frame = delivery(&[
                ("topic", &topics::snapshot_topic("default")),
                ("broker_service", "settingsd"),
            ]);
            frame.body = format!("{body}{}", " ".repeat(len - body.len()));
            frame
        };
        let within = padded(MAX_SNAPSHOT_BYTES + 100);
        let decoded = Decoded::from_command(&binding(), &within).unwrap();
        assert_eq!(decoded.result.unwrap(), snapshot);
        let beyond = padded(MAX_SNAPSHOT_BYTES + compact::MAX_OVERHEAD_BYTES + 1);
        let decoded = Decoded::from_command(&binding(), &beyond).unwrap();
        assert_eq!(decoded.result.unwrap_err().code, "invalid_delivery");
    }

    #[test]
    fn other_topics_are_not_judged_and_stay_silent() {
        let frame = delivery(&[("topic", "settingsd.desktop.snapshot.other")]);
        assert!(matches!(
            Decoded::admit(&binding(), &frame),
            Admission::Other
        ));
        // The format-4 topics and the look topic are other consumers'.
        for other in [
            "settingsd.desktop.changed.default".to_owned(),
            "settingsd.desktop.compact.default".to_owned(),
            topics::look_topic("default"),
        ] {
            let frame = delivery(&[("topic", &other), ("broker_service", "settingsd")]);
            assert!(matches!(
                Decoded::admit(&binding(), &frame),
                Admission::Other
            ));
        }
    }
}
