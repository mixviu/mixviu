// SPDX-License-Identifier: MIT OR Apache-2.0
//! Infrastructure commands are independent of client-published manifests.

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum Surface {
    Protocol,
    Broker,
    Log,
    // Peer handshake frames emitted by noded, not requests it serves.
    Outbound,
}

#[derive(serde::Serialize)]
pub(crate) struct Verb {
    #[serde(skip)]
    pub surface: Surface,
    pub name: &'static str,
    pub args: &'static [&'static str],
    pub description: &'static str,
    pub read_only: bool,
}

// Keep the compact name slice for the history and mesh hot paths.
macro_rules! verbs {
    ($($surface:ident, $name:literal, $args:expr, $read:literal, $description:literal;)*) => {
        pub(crate) const BROKER_CONTROL_VERBS: &[&str] = &[$($name),*];
        pub(crate) const VERBS: &[Verb] = &[$(Verb {
            surface: Surface::$surface,
            name: $name,
            args: &$args,
            description: $description,
            read_only: $read,
        }),*];
    };
}

verbs! {
    Protocol, "HELP", [], true, "List the commands this service answers.";
    Protocol, "app.describe", [], true, "Describe this service's commands and arguments.";

    Broker, "noded.identity.challenge", ["mesh_fqdn", "verifying_broker_node", "inventory_epoch", "session_id", "server_nonce"], false,
        "Answer a mesh peer's identity challenge before registration.";
    Outbound, "noded.identity.response", ["claimed_source_node", "signed_epoch", "signature", "client_ephemeral", "channel_binding_hash"], false,
        "Return the broker's signed identity proof to the peer.";
    Outbound, "noded.admit.challenge", ["mesh_fqdn", "verifying_broker_node", "inventory_epoch", "session_id", "server_nonce", "delivery_identity"], false,
        "Ask a connecting mesh peer to prove its identity.";
    Broker, "noded.admit.response", ["claimed_source_node", "signed_epoch", "signature", "client_ephemeral", "channel_binding_hash", "delivery_identity"], false,
        "Check a peer's signed response and record the admission decision.";
    Broker, "noded.session.hello", [], true,
        "Read the broker epoch and connection ID on the local Unix socket.";
    Broker, "noded.session.allocate", ["public_key", "signature", "policy"], false,
        "Create and attach a terminal session on the local Unix socket.";
    Broker, "noded.session.grant.create", ["parent", "pane_id", "pane_generation", "public_key", "role", "capabilities"], false,
        "Create a grant for a terminal pane on the local Unix socket.";
    Broker, "noded.session.grant.fetch", ["public_key"], true,
        "Read the latest pane grant for a key on the local Unix socket.";
    Broker, "noded.session.challenge", ["purpose", "public_key", "record_id", "incarnation", "grant_id"], false,
        "Issue a session challenge for a key or record on the local Unix socket.";
    Broker, "noded.session.prove", ["challenge_id", "signature"], false,
        "Verify a challenge response and attach the session on the local Unix socket.";
    Broker, "noded.session.renew", ["target"], false,
        "Extend an attached session's lease on the local Unix socket.";
    Broker, "noded.session.revoke", ["target"], false,
        "Revoke a session and its children on the local Unix socket.";
    Broker, "noded.session.list", [], true,
        "List the caller's session records on the local Unix socket.";
    Broker, "noded.session.self", ["record_id"], true,
        "Read one of the caller's session records on the local Unix socket.";
    Broker, "noded.session.lease.check", ["target"], false,
        "Refresh a recipient's lease dependency on the local Unix socket.";

    Broker, "noded.register", ["binary", "version", "git_sha", "git_dirty", "build_time", "pid", "started_at", "meta"], false,
        "Register the service named by the from header with optional build details.";
    Broker, "noded.deregister", [], false,
        "Remove this connection's service registration.";
    Broker, "noded.commands.set", [], false,
        "Replace this registration's manifest with an array of command names or descriptors.";
    Broker, "noded.commands.owner", ["command"], true,
        "List services declaring this command on the local Unix socket only.";
    Broker, "noded.history.identities", [], true,
        "Let the operator resolve Bus history identities on the local Unix socket only.";
    Broker, "noded.actions", [], true,
        "List remote access actions for the operator on the local Unix socket only.";
    Broker, "noded.execute", ["id", "params"], false,
        "Run a remote access action for the operator on the local Unix socket only.";
    Broker, "noded.allow.grant", ["node", "account", "agent", "service", "commands", "ids", "transport", "seconds", "note"], false,
        "Let the operator grant remote access on the local Unix socket only.";
    Broker, "noded.allow.revoke", ["id"], false,
        "Let the operator revoke a remote allow on the local Unix socket only.";
    Broker, "noded.allow.list", [], true,
        "List remote allows for the operator on the local Unix socket only.";
    Broker, "noded.remote.status", [], true,
        "Show remote policy and delivery decisions to the operator on the local Unix socket only.";
    Broker, "noded.ping", [], true, "Report availability and supported protocol extensions.";
    Broker, "noded.list", [], true, "List registered services and their declared command counts.";
    Broker, "noded.info", [], true, "Read node identity, broker build details and live statistics.";
    Broker, "noded.peers", [], true, "List mesh peers and the source of the active routes.";
    Broker, "noded.inventory", [], true, "Read the signed mesh inventory or its verification failure.";
    Broker, "noded.observe.start", ["filter", "body", "capacity"], false,
        "Start a filtered stream of Bus observations for this local connection.";
    Broker, "noded.observe.stop", ["subscription_id"], false,
        "Stop an observation stream owned by this local connection.";
    Broker, "noded.tap", [], false, "Subscribe this local connection to copies of Bus traffic.";

    Broker, "topic.publish", ["name", "retain"], false,
        "Publish the enclosed Bus frame using the topic and retention headers.";
    Broker, "topic.subscribe", ["name"], false, "Subscribe to the topic named in the header.";
    Broker, "topic.unsubscribe", ["name"], false, "Unsubscribe from the topic named in the header.";
    Broker, "topic.subscriber_count", ["name"], true, "Count subscribers to the topic named in the header.";
    Broker, "topic.list", ["prefix"], true, "List visible topics matching the optional prefix header.";
    Broker, "topic.clear", ["name", "notify"], false, "Clear a retained topic using the name and notify headers.";
    Broker, "ui.subscribe", ["source", "action"], false, "Register a UI subscription without routing events yet.";
    Broker, "ui.unsubscribe", ["source", "action"], false, "Remove a UI subscription for a source and optional action.";
    Broker, "noded.props.subscribe_grant", ["topic", "target_peer", "namespace"], false,
        "Let a topic owner subscribe the peer named in the headers to one property namespace.";
    Broker, "noded.props.get", ["path"], true, "Read broker properties at an optional path.";
    Broker, "noded.props.list", [], true, "List broker property paths.";
    Broker, "noded.props.describe", ["path"], true, "Describe one broker property.";
    Broker, "noded.props.watch", [], false, "Subscribe to broker property changes.";
    Broker, "props.watch", [], false, "Subscribe to broker property changes.";
    Broker, "spec.get", ["chapter", "name"], true, "Read a specification by chapter or name.";
    Broker, "spec.v2.get", ["document", "legacy"], true, "Read a release document or a legacy chapter bundle.";

    Log, "log.props.get", ["path"], true, "Read logger properties at an optional path.";
    Log, "log.props.list", [], true, "List logger property paths.";
    Log, "log.props.describe", ["path"], true, "Describe one logger property.";
}

pub(crate) fn describe(surface: Surface) -> String {
    let rows: Vec<_> = VERBS
        .iter()
        .filter(|verb| verb.surface == Surface::Protocol || verb.surface == surface)
        .collect();
    serde_json::to_string(&rows).expect("static command descriptors")
}

pub(crate) fn unknown(service: &str, command: &str) -> String {
    // The caller chose this text. A name too long to be a command stays out.
    let message = if command.len() > bus::MAX_MANIFEST_NAME_BYTES {
        format!("Unknown {service} command")
    } else {
        format!("Unknown {service} command: '{command}'")
    };
    serde_json::json!({
        "error_code": "UNKNOWN_COMMAND",
        "message": message,
        "hint": "Send HELP to list available commands."
    })
    .to_string()
}
