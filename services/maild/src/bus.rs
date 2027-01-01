// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright 2026 Mark Constable <mc@mixviu.ai>

//! Bus integration for maild.
//!
//! Phase 1: broker registration + dispatch skeleton.
//! Phase 2: `maild.rules.*` actions (reload, stats, explain) — see
//! `rules` submodule.
//! Phases 3+: `maild.bayesian.*` actions and the `maild.verdict` topic
//! per.
//!
//! Broker registration is non-blocking and retrying: if the broker is
//! unreachable at startup — or drops the connection mid-life — maild
//! keeps serving SMTP, IMAP, and JMAP while the Bus surface reconnects
//! with exponential backoff. The shape mirrors `webd::bus` and
//! `dnsd::bus` so initial connect races and later broker restarts
//! do not leave maild permanently invisible to Bus until process restart.

pub mod accounts;
pub mod attachments;
pub mod bayesian;
pub mod blobs;
pub mod diagnostics;
pub mod dkim;
pub mod props_publisher;
pub mod retention;
pub mod rules;
pub mod search;
pub mod sieve;
pub mod stats;
pub mod submission;
pub mod subscribe_granter;
pub mod tls;
pub mod verdict;
pub mod vtoken;

use std::sync::Arc;
use std::time::{Duration, Instant};

use ::bus::native_client::{
    IncomingCommand, NodedClient, UnixConnectOptions, UnixConnectOutcome, VerifiedCommand,
    VerifiedConnection,
};
use ::bus::native_session::{Caller, RemoteKind};
use ::props::bus::mutation::PropsRouter;
use ::props::namespace::PeerIdentity;
use ::props::runtime::Runtime;
use maild_bayesian::DefaultClassifier;
use maild_rules::DefaultRuleEngine;
use tokio::sync::broadcast;

use crate::bus::verdict::VerdictEvent;
use crate::db;
use crate::mailstore::SqliteMailStore;
use crate::rule_stats::RuleStats;

/// Resolve a JSON args value from an incoming Bus command in the spec
/// order: `args:` header first (the documented carrier for command
/// parameters), then a non-empty body parsed as JSON, then the
/// already-parsed `cmd.args` (body-derived convenience field on
/// `IncomingCommand`). Returns `Value::Null` if nothing usable is
/// present — callers that need a populated object will surface the
/// shape mismatch in their request deserialization. Shared by every
/// `maild.*` action module so the wire contract stays uniform.
pub(super) fn resolve_args(cmd: &IncomingCommand) -> serde_json::Value {
    if let Some(raw) = cmd.header("args")
        && let Ok(v) = serde_json::from_str::<serde_json::Value>(raw)
    {
        return v;
    }
    if !cmd.body.is_empty()
        && let Ok(v) = serde_json::from_str::<serde_json::Value>(&cmd.body)
    {
        return v;
    }
    cmd.args.clone()
}

/// Strict variant of [`resolve_args`] that surfaces parse errors
/// instead of silently dropping them. Returns the same resolved
/// value as `resolve_args` on success; returns `Err(reason)` when
/// either the `args:` header or a non-empty body is present but is
/// not valid JSON, so the command can reply `rc=10` instead of
/// running with the default request shape.
///
/// Resolution order is the same as `resolve_args`: `args:` header,
/// then body, then the body-derived `cmd.args` convenience field.
/// Only the first source actually present is consulted; if that
/// source fails to parse, the helper short-circuits with an error
/// — falling through to the next layer would let a malformed
/// header silently mask its own contents.
pub(super) fn try_resolve_args(cmd: &IncomingCommand) -> Result<serde_json::Value, String> {
    if let Some(raw) = cmd.header("args") {
        return serde_json::from_str::<serde_json::Value>(raw)
            .map_err(|e| format!("args header: {e}"));
    }
    if !cmd.body.is_empty() {
        return serde_json::from_str::<serde_json::Value>(&cmd.body)
            .map_err(|e| format!("body: {e}"));
    }
    Ok(cmd.args.clone())
}

/// rc=10 is the unknown-action / caller-error sentinel: `NodedClient::call`
/// only surfaces `rc >= 10` as an error, so a smaller rc would let typos
/// and failed action calls return as `Ok(...)` and mask the failure at
/// the caller. The `rules` submodule uses the same value for parse /
/// validation errors so the wire contract stays uniform.
const RC_UNKNOWN_ACTION: u8 = 10;

/// Registered Bus service name.
const BUS_SERVICE: &str = "maild";

const INITIAL_BACKOFF: Duration = Duration::from_secs(1);
const MAX_BACKOFF: Duration = Duration::from_secs(60);

/// A session is "healthy" once it has stayed up for this long. A
/// disconnect after a healthy session resets backoff to
/// [`INITIAL_BACKOFF`]; a disconnect before it does NOT reset — the
/// backoff continues growing from its prior value (capped at
/// [`MAX_BACKOFF`]) so a broker that accepts-then-drops can't drive
/// a tight reconnect/log loop.
const HEALTHY_SESSION_THRESHOLD: Duration = Duration::from_secs(30);

/// Connect to the broker and run the dispatch loop. Spawn this once at
/// startup with `tokio::spawn(bus::run(...))`. The handler holds shared
/// references to the rule engine, stats counters, classifier, hostname
/// (for the explain action's synthesized auth header), props router,
/// subscribe granter, verdict broadcast, sqlite-backed `db::Db` +
/// `SqliteMailStore`, and the substrate `Runtime` over the
/// `maild.account_overrides` namespace (the explain handler reads this
/// to resolve per-account overrides; see [`rules::dispatch`]).
///
/// **Retry-with-backoff governs both initial connect and mid-life
/// disconnect**. On the verified stream's end we log and fall back
/// into the connect loop rather than exiting `run`; the daemon never
/// gives up re-registering as long as `bus::run` is alive. Mail serving
/// runs in sibling tasks and is unaffected by broker availability.
///
/// Backoff state is preserved across reconnects. It is only reset to
/// [`INITIAL_BACKOFF`] after a session lasted at least
/// [`HEALTHY_SESSION_THRESHOLD`] — a broker that accepts registration
/// and immediately drops us therefore keeps growing the delay rather
/// than driving a tight reconnect/log loop.
#[allow(clippy::too_many_arguments)]
pub async fn run(
    rule_engine: Arc<DefaultRuleEngine>,
    rule_stats: Arc<RuleStats>,
    classifier: Arc<DefaultClassifier>,
    verdict_tx: broadcast::Sender<VerdictEvent>,
    hostname: String,
    props_router: Arc<PropsRouter>,
    subscribe_granter: Arc<subscribe_granter::NodedSubscribeGranter>,
    db: db::Db,
    mailstore: Arc<SqliteMailStore>,
    overrides_runtime: Arc<Runtime>,
    accounts_runtime: Arc<Runtime>,
    aliases_runtime: Arc<Runtime>,
    dkim_state: dkim::DkimState,
    tls_state: tls::TlsReloadState,
    stats_state: stats::StatsState,
    retention_state: retention::RetentionBusState,
    vtoken_state: vtoken::VtokenBusState,
    bayesian_state: bayesian::BayesianBusState,
    max_message_size: usize,
) {
    let bi = buildinfo::build_info!();
    let prov = ::bus::RegisterProvenance::from_parts(
        bi.pkg,
        bi.version,
        bi.git_sha,
        bi.git_dirty,
        bi.build_time,
        buildinfo::now_rfc3339(),
    );
    let mut delay = INITIAL_BACKOFF;
    let mut dispatchers_spawned = false;
    let broker_handle = subscribe_granter.broker_handle();

    loop {
        let client = connect_with_backoff(&mut delay, &prov).await;
        let client = Arc::new(client);
        // Install the broker handle into the `NodedSubscribeGranter`
        // that PropsRouter already holds. BEFORE this call, watch commands
        // that require live delivery return `rc=10 grant_failed`; AFTER
        // it they reach noded's `noded.props.subscribe_grant`. Install
        // BEFORE `dispatch_loop` accepts traffic so the first inbound
        // `maild.props.watch` already finds the client wired.
        subscribe_granter.install_client(client.clone());

        if !dispatchers_spawned {
            // Verdict publisher is daemon-lifetime and reads the shared
            // broker handle per publish, so it automatically follows
            // reconnects and only needs to be spawned once.
            verdict::spawn_publisher_task(broker_handle.clone(), verdict_tx.subscribe());

            // the props contract — publisher half of the live fan-out.
            // One dispatcher per registered property runtime; the
            // publisher is shared via `Arc` and reads the broker
            // handle on every publish. Spawning happens BEFORE the
            // dispatch_loop accepts requests so the first commit on the
            // very first poll already has a live tail. The substrate's
            // per-runtime `events_signal`
            // (`tokio::sync::Notify`) closes the drain-then-park race;
            // commits that fire while the dispatcher is mid-publish
            // store a permit and wake it the next iteration.
            //
            // End-to-end "join live" is reachable through the watch
            // commands: `<svc>.props.watch` / `.audit.watch`
            // authorize the broker subscription first via the
            // `SubscribeGranter` bound to the
            // `NodedSubscribeGranter` wired in `run` above,
            // then snapshot the post-grant cursor and return the
            // bounded replay tail. The grant-then-observed order is
            // load-bearing: any event with `nseq > observed` is on
            // the live side of the replay/live split — eligible for
            // best-effort live delivery by this dispatcher; any event
            // with `nseq ≤ observed` is in the watch reply's replay.
            // The dispatcher's records.changed / audit projections and
            // the watch replay projections share the same byte shape
            // (the `project_records_changed` / `project_audit_row`
            // helpers in `::props::bus::mutation`), so a
            // client resuming from a stale `since_nseq` cannot
            // distinguish events delivered live from events delivered
            // via replay.
            //
            // Handles are intentionally not held — dispatchers are
            // daemon-lifetime tasks, and the `bus::run` future is
            // itself daemon-lifetime, so process exit reclaims them;
            // explicit shutdown is reserved for tests where the
            // runtime/store outlive the dispatcher.
            let publisher: Arc<dyn ::props::DispatchPublisher> = Arc::new(
                props_publisher::NodedPropsPublisher::new(broker_handle.clone()),
            );
            for runtime in props_router.iter_runtimes() {
                // Dropping the returned handle detaches the task —
                // tokio keeps it running, and no caller-side cleanup
                // hook is needed because process exit reaps it.
                //
                // Initial cursor capture goes through `store().list(...)`,
                // which can fail (sqlite locked, IO error). On failure
                // we log and skip *this* namespace; sibling namespaces
                // still register dispatchers and the SMTP/JMAP paths
                // continue unaffected. Subscribers can still recover
                // via the replay commands on the affected namespace, so
                // this matches the "Bus surface degraded, not down"
                // posture used elsewhere in this module.
                match ::props::spawn_dispatcher(runtime.clone(), Arc::clone(&publisher)).await {
                    Ok(_detached) => {
                        tracing::info!(
                            namespace = %runtime.spec().name.as_str(),
                            "spawned props fan-out dispatcher",
                        );
                    }
                    Err(e) => {
                        tracing::error!(
                            namespace = %runtime.spec().name.as_str(),
                            error = %e,
                            "props fan-out dispatcher startup failed; \
                             live records.changed/audit topics will not \
                             fire for this namespace — subscribers must \
                             use the replay commands",
                        );
                    }
                }
            }
            dispatchers_spawned = true;
        }

        let session_started = Instant::now();
        dispatch_loop(
            client.clone(),
            rule_engine.clone(),
            rule_stats.clone(),
            classifier.clone(),
            hostname.clone(),
            props_router.clone(),
            db.clone(),
            mailstore.clone(),
            overrides_runtime.clone(),
            accounts_runtime.clone(),
            aliases_runtime.clone(),
            dkim_state.clone(),
            tls_state.clone(),
            stats_state.clone(),
            retention_state.clone(),
            vtoken_state.clone(),
            bayesian_state.clone(),
            max_message_size,
        )
        .await;

        let session_lifetime = session_started.elapsed();
        if session_lifetime >= HEALTHY_SESSION_THRESHOLD {
            delay = INITIAL_BACKOFF;
        } else {
            delay = (delay * 2).min(MAX_BACKOFF);
        }
        tracing::warn!(
            service = BUS_SERVICE,
            session_lifetime_seconds = session_lifetime.as_secs(),
            next_retry_in_seconds = delay.as_secs(),
            "Bus incoming stream ended; reconnecting with backoff \
             (mail serving continues)"
        );
        subscribe_granter.clear_client();
        client.client().close().await;
        tokio::time::sleep(delay).await;
    }
}

/// The commands advertised by maild, checked against the repository registry.
pub fn command_manifest() -> Vec<::bus::CommandDescriptor> {
    use ::bus::CommandDescriptor;
    let mut commands = Vec::from(CommandDescriptor::discovery());
    commands.extend([
        CommandDescriptor::new(
            "maild.nodes",
            &[],
            "Inspect neighbouring mail services",
            false,
        ),
        CommandDescriptor::new(
            "maild.history",
            &[],
            "Inspect chat peer failures and reachability changes",
            false,
        ),
        CommandDescriptor::new(
            "maild.peer.person",
            &["v", "kind", "address", "from"],
            "Resolve a chat partner",
            false,
        ),
        CommandDescriptor::new(
            "maild.peer.line",
            &["v", "kind", "chat", "line", "to"],
            "File a text line",
            false,
        ),
        CommandDescriptor::new(
            "maild.peer.hello",
            &["v", "kind"],
            "Check chat admission",
            false,
        ),
        CommandDescriptor::new(
            "maild.peer.change",
            &["v", "kind", "group"],
            "Group change",
            false,
        ),
        CommandDescriptor::new(
            "maild.peer.consent",
            &["v", "kind", "group"],
            "Group consent",
            false,
        ),
        CommandDescriptor::new(
            "maild.peer.list",
            &["v", "kind", "group"],
            "Group list",
            false,
        ),
        CommandDescriptor::new(
            "maild.peer.group",
            &["v", "kind", "group"],
            "Group group",
            false,
        ),
        CommandDescriptor::new(
            "maild.peer.withdraw",
            &["v", "kind", "chat", "line", "to"],
            "Reserved for withdrawal",
            false,
        ),
        CommandDescriptor::new(
            "maild.submit",
            &["operation_id", "account", "from", "to", "subject", "text"],
            "Submit typed plain-text mail once through the existing mail pipeline",
            false,
        ),
        CommandDescriptor::new(
            "maild.queue.cancel",
            &["id"],
            "Cancel a queued message with an audit row",
            false,
        ),
        CommandDescriptor::new(
            "maild.queue.scheduled",
            &["after", "limit"],
            "Read the scheduled mail count, next release and audit history",
            true,
        ),
        CommandDescriptor::new(
            "maild.sieve.list",
            &["account"],
            "List account Sieve scripts",
            true,
        ),
        CommandDescriptor::new(
            "maild.sieve.get",
            &["account", "name"],
            "Read an account Sieve script",
            true,
        ),
        CommandDescriptor::new(
            "maild.sieve.put",
            &["account", "name", "source", "expected_version"],
            "Compile and save a versioned Sieve script",
            false,
        ),
        CommandDescriptor::new(
            "maild.sieve.activate",
            &["account", "name"],
            "Activate or disable an account Sieve script",
            false,
        ),
        CommandDescriptor::new(
            "maild.submission.status",
            &["id"],
            "Read durable per-recipient submission delivery results",
            true,
        ),
        CommandDescriptor::new(
            "maild.props.get",
            &["namespace", "key"],
            "Read properties",
            true,
        ),
        CommandDescriptor::new("maild.props.list", &["namespace"], "List properties", true),
        CommandDescriptor::new(
            "maild.props.describe",
            &["namespace"],
            "Describe properties",
            true,
        ),
        CommandDescriptor::new(
            "maild.props.watch",
            &["namespace"],
            "Watch property changes",
            true,
        ),
        CommandDescriptor::new(
            "maild.props.audit.watch",
            &["namespace"],
            "Watch property audit events",
            true,
        ),
        CommandDescriptor::new(
            "maild.props.set",
            &["namespace", "key", "body", "merge", "if_version"],
            "Set a property record",
            false,
        ),
        CommandDescriptor::new(
            "maild.props.delete",
            &["namespace", "key", "if_version"],
            "Delete a property record",
            false,
        ),
        CommandDescriptor::new("maild.rules.reload", &[], "Reload mail rules", false),
        CommandDescriptor::new(
            "maild.attachment.list",
            &["account_id", "email_id"],
            "Inspect message MIME parts",
            true,
        ),
        CommandDescriptor::new(
            "maild.attachment.ref",
            &["account_id", "email_id", "part", "name"],
            "Export and pin a MIME part",
            false,
        ),
        CommandDescriptor::new(
            "maild.message.ref",
            &["account_id", "email_id"],
            "Export and pin a whole message",
            false,
        ),
        CommandDescriptor::new(
            "maild.blob.migrate",
            &["apply", "account_id", "cursor", "limit"],
            "Migrate a bounded page of legacy blobs (dry-run by default)",
            false,
        ),
        CommandDescriptor::new(
            "maild.rules.stats",
            &["top_n"],
            "Read mail rule statistics",
            true,
        ),
        CommandDescriptor::new(
            "maild.rules.explain",
            &[
                "account_id",
                "envelope_from",
                "envelope_to",
                "peer_ip",
                "message_b64",
                "blob",
                "sender_authenticated",
                "mail_auth",
            ],
            "Explain rule evaluation for a message",
            true,
        ),
        CommandDescriptor::new(
            "maild.bayesian.stats",
            &["account_id", "email", "account"],
            "Read Bayesian classifier statistics",
            true,
        ),
        CommandDescriptor::new(
            "maild.bayesian.classify",
            &["account_id", "message_b64", "blob"],
            "Classify a message without training",
            true,
        ),
        CommandDescriptor::new(
            "maild.bayesian.train",
            &[
                "account_id",
                "email",
                "account",
                "email_id",
                "message_id",
                "class",
            ],
            "Train one stored message as spam or ham",
            false,
        ),
        CommandDescriptor::new(
            "maild.bayesian.untrain",
            &["account_id", "email", "account", "email_id", "message_id"],
            "Remove one stored message's training label",
            false,
        ),
        CommandDescriptor::new(
            "maild.bayesian.rebuild",
            &["account_id", "snapshot", "wait", "allow_empty"],
            "Rebuild Bayesian training data",
            false,
        ),
        CommandDescriptor::new(
            "maild.bayesian.rebuild_status",
            &["account_id"],
            "Read Bayesian rebuild progress",
            true,
        ),
        CommandDescriptor::new(
            "maild.accounts.seed_mailboxes",
            &["email"],
            "Seed account mailboxes",
            false,
        ),
        CommandDescriptor::new(
            "maild.accounts.seed_content",
            &["email"],
            "Seed account content",
            false,
        ),
        CommandDescriptor::new(
            "maild.accounts.revoke_tokens",
            &["email"],
            "Revoke account tokens",
            false,
        ),
        CommandDescriptor::new(
            "maild.accounts.verify",
            &["email", "password"],
            "Verify account credentials",
            true,
        ),
        CommandDescriptor::new("maild.accounts.lock", &["email"], "Lock an account", false),
        CommandDescriptor::new(
            "maild.accounts.unlock",
            &["email"],
            "Unlock an account",
            false,
        ),
        CommandDescriptor::new(
            "maild.search.rebuild",
            &["email"],
            "Rebuild mail search indexes",
            false,
        ),
        CommandDescriptor::new(
            "maild.stats.mailboxes",
            &["email"],
            "Read mailbox statistics",
            true,
        ),
        CommandDescriptor::new(
            "maild.stats.account",
            &["email"],
            "Read account statistics",
            true,
        ),
        CommandDescriptor::new("maild.stats.online", &[], "List online mail sessions", true),
        CommandDescriptor::new(
            "maild.stats.server",
            &[],
            "Read mail server statistics",
            true,
        ),
        CommandDescriptor::new(
            "maild.stats.top",
            &["by", "limit"],
            "Rank accounts by mail usage",
            true,
        ),
        CommandDescriptor::new("maild.retention.status", &[], "Read retention status", true),
        CommandDescriptor::new(
            "maild.retention.run",
            &["email", "dry_run"],
            "Run a retention sweep",
            false,
        ),
        CommandDescriptor::new(
            "maild.vtoken.mint_opaque",
            &[
                "account",
                "real_email",
                "verification_strength",
                "service",
                "allowed_sender",
                "active",
            ],
            "Mint an opaque virtual address token",
            false,
        ),
        CommandDescriptor::new(
            "maild.vtoken.list_opaque",
            &[],
            "List opaque virtual address tokens",
            true,
        ),
        CommandDescriptor::new(
            "maild.vtoken.lookup_opaque",
            &["token_hmac"],
            "Look up an opaque virtual address token",
            true,
        ),
        CommandDescriptor::new(
            "maild.vtoken.disable_opaque",
            &["token_hmac"],
            "Disable an opaque virtual address token",
            false,
        ),
        CommandDescriptor::new(
            "maild.dkim.generate",
            &["domain", "selector", "algorithm"],
            "Generate a DKIM signing key",
            false,
        ),
        CommandDescriptor::new(
            "maild.dkim.rotate",
            &["domain", "selector", "algorithm"],
            "Rotate a DKIM signing key",
            false,
        ),
        CommandDescriptor::new(
            "maild.dkim.retire",
            &["domain", "selector"],
            "Retire a DKIM signing key",
            false,
        ),
        CommandDescriptor::new("maild.tls.reload", &[], "Reload mail TLS identities", false),
        CommandDescriptor::new(
            "maild.dkim.check",
            &["domain"],
            "Check published DKIM against the private key",
            true,
        ),
        CommandDescriptor::new(
            "maild.accounts.lookup",
            &["email"],
            "Look up a numeric account id without opening its mail store",
            true,
        ),
    ]);
    commands
}

fn command_kind(name: &str) -> RemoteKind {
    match name {
        // Under enforce, noded promotes maild.* queries to intents. Server
        // stats therefore need a remote allow just like private rule stats.
        "HELP" | "app.describe" | "maild.stats.server" => RemoteKind::Query,
        "maild.rules.stats" | "maild.queue.scheduled" => RemoteKind::Private,
        _ => RemoteKind::Intent,
    }
}

pub fn command_permissions() -> Vec<::bus::CommandManifestEntry> {
    command_manifest()
        .into_iter()
        .map(|command| ::bus::CommandManifestEntry::Kind {
            kind: command_kind(&command.name),
            name: command.name,
        })
        .collect()
}

async fn connect(
    url: &str,
    options: &UnixConnectOptions,
    prov: Option<::bus::RegisterProvenance>,
) -> anyhow::Result<VerifiedConnection> {
    let UnixConnectOutcome::VerifiedUnix(connection) =
        NodedClient::connect_unix(BUS_SERVICE, url, options, prov).await?
    else {
        anyhow::bail!("maild requires a verified Unix broker");
    };
    connection.client().set_commands(command_manifest());
    connection
        .client()
        .set_command_manifest(command_permissions());
    Ok(connection)
}

/// Loop until verified registration succeeds, advancing the
/// caller's `delay` (1s → 60s exponential, cap at 60s) on each
/// failure. The caller owns the backoff state so it can preserve it
/// across mid-life disconnects — see [`run`] for the session-lifetime
/// heuristic that decides when to reset.
async fn connect_with_backoff(
    delay: &mut Duration,
    prov: &::bus::RegisterProvenance,
) -> VerifiedConnection {
    use ::bus::client_helpers::{resolve_broker_account, resolve_noded_url, unix_connect_options};
    loop {
        let result = async {
            let mut options = unix_connect_options(resolve_broker_account()?)?;
            options.require_native_session = true;
            connect(&resolve_noded_url(), &options, Some(prov.clone())).await
        }
        .await;
        match result {
            Ok(c) => {
                tracing::info!(service = BUS_SERVICE, "registered as Bus service");
                return c;
            }
            Err(e) => {
                tracing::warn!(
                    error = %e,
                    retry_in_seconds = delay.as_secs(),
                    "broker not available; Bus surface offline until reconnect succeeds \
                     (mail serving continues)"
                );
                tokio::time::sleep(*delay).await;
                *delay = (*delay * 2).min(MAX_BACKOFF);
            }
        }
    }
}

fn admits(command: &IncomingCommand, caller: Caller<'_>) -> bool {
    command_kind(&command.command) == RemoteKind::Query
        || match caller {
            Caller::Local(_) => true,
            Caller::Remote(peer) => peer.account.name_resolved,
            Caller::Anonymous => false,
        }
}

fn remote_actor(peer: &::bus::native_session::DeliveryIdentity) -> String {
    format!("{}@{}", peer.account.name, peer.node)
}

fn submission_actor(cmd: &IncomingCommand, caller: Caller<'_>) -> Option<String> {
    match caller {
        Caller::Remote(peer) => Some(remote_actor(peer)),
        Caller::Local(_) if !cmd.from.is_empty() => Some(cmd.from.clone()),
        Caller::Local(_) => Some(
            cmd.header("broker_connection")
                .filter(|connection| !connection.is_empty())
                .map(|connection| format!("connection:{connection}"))
                .unwrap_or_else(|| "bus".into()),
        ),
        // Submit is an intent. Keep audit attribution fail-closed if admission changes.
        Caller::Anonymous => None,
    }
}

fn caller_required() -> (u8, String) {
    (
        10,
        serde_json::json!({
            "error": "caller identity required",
            "hint": "Use the local Unix Bus socket. For mesh calls, the destination node needs noded.remote_policy=enforce and an allow for this command."
        })
        .to_string(),
    )
}

async fn admit_for_dispatch<'a>(
    client: &NodedClient,
    delivery: &'a VerifiedCommand,
) -> Option<(&'a IncomingCommand, Caller<'a>)> {
    let cmd = delivery.command();
    if cmd.is_topic_delivery() {
        return None;
    }
    let caller = delivery.caller();
    if !admits(cmd, caller) {
        let (rc, body) = caller_required();
        crate::blob_lane::bounded_response(client.respond(cmd, rc, &body)).await;
        return None;
    }
    Some((cmd, caller))
}

#[allow(clippy::too_many_arguments)]
async fn dispatch_loop(
    connection: Arc<VerifiedConnection>,
    rule_engine: Arc<DefaultRuleEngine>,
    rule_stats: Arc<RuleStats>,
    classifier: Arc<DefaultClassifier>,
    hostname: String,
    props_router: Arc<PropsRouter>,
    db: db::Db,
    mailstore: Arc<SqliteMailStore>,
    overrides_runtime: Arc<Runtime>,
    accounts_runtime: Arc<Runtime>,
    aliases_runtime: Arc<Runtime>,
    dkim_state: dkim::DkimState,
    tls_state: tls::TlsReloadState,
    stats_state: stats::StatsState,
    retention_state: retention::RetentionBusState,
    vtoken_state: vtoken::VtokenBusState,
    bayesian_state: bayesian::BayesianBusState,
    max_message_size: usize,
) {
    let client = connection.client();
    let mut transfers = crate::blob_lane::Transfers::default();
    let mut maintenance = tokio::task::JoinSet::new();
    let domains = props_router
        .iter_runtimes()
        .find(|r| r.spec().name.as_str() == "domains")
        .unwrap();
    let peers = crate::jmap::chat::peer::Session::new(&db, &mailstore, domains, &connection);
    maintenance.spawn(peers.clone().watch());
    while let Some(delivery) = connection.recv_shared().await {
        if !client.is_connected() {
            break;
        }
        while let Some(result) = maintenance.try_join_next() {
            if let Err(e) = result {
                tracing::warn!(error = %e, "migration task failed");
            }
        }
        if (delivery.command().command.starts_with("maild.peer.")
            || matches!(
                delivery.command().command.as_str(),
                "maild.nodes" | "maild.history"
            ))
            && !delivery.command().is_topic_delivery()
        {
            let peers = peers.clone();
            maintenance.spawn(async move { peers.dispatch(delivery).await });
            continue;
        }
        let Some((cmd, caller)) = admit_for_dispatch(client, &delivery).await else {
            continue;
        };
        if cmd.command == "maild.blob.migrate" {
            let Ok(permit) = db.migration.clone().try_acquire_owned() else {
                let body =
                    serde_json::json!({"error": "busy: migration already running"}).to_string();
                crate::blob_lane::bounded_response(client.respond(cmd, 10, &body)).await;
                continue;
            };
            let permit = Arc::new(permit);
            let connection = connection.clone();
            let db = db.clone();
            let mailstore = mailstore.clone();
            maintenance.spawn(async move {
                let cmd = delivery.command();
                let (rc, body) = blobs::dispatch(cmd, &db, &mailstore, permit.clone()).await;
                crate::blob_lane::bounded_response(connection.client().respond(cmd, rc, &body))
                    .await;
                drop(permit);
            });
            continue;
        }
        if is_transfer(&cmd.command) || is_blob_diagnostic(cmd) {
            if transfers.is_full() {
                let body =
                    serde_json::json!({"error": "busy: maild blob transfer pool is full (8)"})
                        .to_string();
                crate::blob_lane::bounded_response(client.respond(cmd, 10, &body)).await;
                continue;
            }
            let connection = connection.clone();
            let db = db.clone();
            let mailstore = mailstore.clone();
            let rule_engine = rule_engine.clone();
            let rule_stats = rule_stats.clone();
            let classifier = classifier.clone();
            let hostname = hostname.clone();
            let overrides_runtime = overrides_runtime.clone();
            let bayesian_state = bayesian_state.clone();
            transfers
                .spawn(async move {
                    let cmd = delivery.command();
                    let client = connection.client();
                    let input = diagnostics::Input {
                        discovery: client,
                        max_message_size,
                    };
                    let (rc, body) = match cmd.command.as_str() {
                        "maild.rules.explain" => {
                            rules::dispatch(
                                "explain",
                                cmd,
                                &rule_engine,
                                &rule_stats,
                                &hostname,
                                &overrides_runtime,
                                &db,
                                &input,
                            )
                            .await
                        }
                        "maild.bayesian.classify" => {
                            bayesian::dispatch(
                                "classify",
                                cmd,
                                &classifier,
                                &db,
                                &mailstore,
                                &bayesian_state,
                                &input,
                            )
                            .await
                        }
                        _ => dispatch_attachment(cmd, &db, &mailstore, client).await,
                    };
                    crate::blob_lane::bounded_response(client.respond(cmd, rc, &body)).await;
                })
                .expect("slot checked without yielding or sharing the task set");
            continue;
        }
        let input = diagnostics::Input {
            discovery: client,
            max_message_size,
        };
        let (rc, body) = if let Some(reply) = ::bus::discovery_reply(&cmd.command, command_manifest)
        {
            reply
        } else if cmd.command.starts_with("maild.sieve.") {
            sieve::dispatch(cmd, &db).await
        } else if cmd.command == "maild.queue.cancel" {
            if let Some(actor) = submission_actor(cmd, caller) {
                cancel_queue(cmd, &actor, &db, &mailstore).await
            } else {
                caller_required()
            }
        } else if cmd.command == "maild.queue.scheduled" {
            if matches!(caller, Caller::Local(_)) {
                scheduled_queue(cmd, &db).await
            } else {
                caller_required()
            }
        } else if cmd.command == "maild.submit" {
            if let Some(actor) = submission_actor(cmd, caller) {
                submission::dispatch(
                    cmd,
                    &actor,
                    &db,
                    &mailstore,
                    &aliases_runtime,
                    max_message_size,
                )
                .await
            } else {
                caller_required()
            }
        } else if cmd.command == "maild.submission.status" {
            submission::status(cmd, &db).await
        } else if let Some(action) = cmd.command.strip_prefix("maild.rules.") {
            rules::dispatch(
                action,
                cmd,
                &rule_engine,
                &rule_stats,
                &hostname,
                &overrides_runtime,
                &db,
                &input,
            )
            .await
        } else if let Some(action) = cmd.command.strip_prefix("maild.bayesian.") {
            bayesian::dispatch(
                action,
                cmd,
                &classifier,
                &db,
                &mailstore,
                &bayesian_state,
                &input,
            )
            .await
        } else if let Some(action) = cmd.command.strip_prefix("maild.accounts.") {
            accounts::dispatch(action, cmd, &db, &mailstore, &accounts_runtime).await
        } else if let Some(action) = cmd.command.strip_prefix("maild.search.") {
            search::dispatch(action, cmd, &db, &mailstore).await
        } else if let Some(action) = cmd.command.strip_prefix("maild.stats.") {
            stats::dispatch(action, cmd, &db, &mailstore, &stats_state).await
        } else if let Some(action) = cmd.command.strip_prefix("maild.retention.") {
            retention::dispatch(action, cmd, &retention_state).await
        } else if let Some(action) = cmd.command.strip_prefix("maild.vtoken.") {
            vtoken::dispatch(action, cmd, &vtoken_state).await
        } else if let Some(action) = cmd.command.strip_prefix("maild.dkim.") {
            match caller {
                Caller::Remote(peer) => {
                    dkim::dispatch(action, cmd, &remote_actor(peer), &dkim_state).await
                }
                Caller::Local(_) => dkim::dispatch(action, cmd, &cmd.from, &dkim_state).await,
                // Keep DKIM commands private if admission changes.
                Caller::Anonymous => caller_required(),
            }
        } else if let Some(action) = cmd.command.strip_prefix("maild.tls.") {
            tls::dispatch(action, cmd, &tls_state).await
        } else if let Some(suffix) = cmd.command.strip_prefix("maild.props.") {
            dispatch_props(&props_router, suffix, cmd, caller).await
        } else {
            (RC_UNKNOWN_ACTION, unknown_action_body(&cmd.command))
        };
        if let Err(e) = client.respond(cmd, rc, &body).await {
            tracing::warn!(error = %e, command = %cmd.command, "Bus response send failed");
        }
    }
    transfers.shutdown().await;
    maintenance.shutdown().await;
}

fn is_transfer(command: &str) -> bool {
    matches!(
        command,
        "maild.attachment.list" | "maild.attachment.ref" | "maild.message.ref"
    )
}

fn is_blob_diagnostic(cmd: &IncomingCommand) -> bool {
    matches!(
        cmd.command.as_str(),
        "maild.rules.explain" | "maild.bayesian.classify"
    ) && try_resolve_args(cmd).is_ok_and(|args| args.get("blob").is_some())
}

async fn dispatch_attachment(
    cmd: &IncomingCommand,
    db: &db::Db,
    ms: &Arc<SqliteMailStore>,
    client: &NodedClient,
) -> (u8, String) {
    let args = match try_resolve_args(cmd) {
        Ok(args) => args,
        Err(e) => {
            return (
                10,
                serde_json::json!({"error": format!("invalid_arguments: {e}")}).to_string(),
            );
        }
    };
    let lane = match crate::blob_lane::Lane::new() {
        Ok(lane) => lane,
        Err(e) => return (10, serde_json::json!({"error": e}).to_string()),
    };
    attachments::dispatch(&cmd.command, args, db, ms, &lane, client).await
}

#[derive(serde::Deserialize)]
pub struct QueueCancelRequest {
    pub id: i64,
}

async fn scheduled_queue(cmd: &IncomingCommand, db: &crate::db::Db) -> (u8, String) {
    #[derive(Default, serde::Deserialize)]
    struct Request {
        after: Option<i64>,
        limit: Option<i64>,
    }
    let result = async {
        anyhow::ensure!(
            cmd.from.is_empty(),
            "Scheduled mail audit requires an operator session"
        );
        let args = try_resolve_args(cmd).map_err(anyhow::Error::msg)?;
        let request = if args.is_null() {
            Request::default()
        } else {
            serde_json::from_value(args)?
        };
        anyhow::ensure!(
            request.after.is_none_or(|seq| seq >= 0),
            "after must be non-negative"
        );
        crate::jmap::submission::scheduled::operator_status(
            db,
            request.after,
            request.limit.unwrap_or(50).clamp(1, 200),
        )
        .await
    }
    .await;
    match result {
        Ok(value) => (0, value.to_string()),
        Err(error) => (
            10,
            serde_json::json!({"error":error.to_string()}).to_string(),
        ),
    }
}

async fn cancel_queue(
    cmd: &IncomingCommand,
    actor: &str,
    db: &crate::db::Db,
    mailstore: &Arc<SqliteMailStore>,
) -> (u8, String) {
    let result = async {
        anyhow::ensure!(
            cmd.from.is_empty(),
            "registered service peers cannot cancel queued mail; run maild queue cancel ID on the mail node"
        );
        let args = try_resolve_args(cmd).map_err(anyhow::Error::msg)?;
        // The `id` header is the broker's request number, never the queue row.
        let request: QueueCancelRequest = serde_json::from_value(args)?;
        crate::smtp::queue::cancel(db, mailstore, request.id, actor).await
    }
    .await;
    match result {
        Ok(cancelled) => (0, serde_json::json!({"cancelled":cancelled}).to_string()),
        Err(error) => (
            10,
            serde_json::json!({"error":error.to_string()}).to_string(),
        ),
    }
}

/// Bridge an [`IncomingCommand`] into the [`PropsRouter`]'s
/// [`BusMessage`] + [`PeerIdentity`] dispatch surface and project the
/// returned [`::props::bus::PropsResponse`] to the `(rc, body)`
/// tuple `NodedClient::respond` expects.
///
async fn dispatch_props(
    router: &PropsRouter,
    suffix: &str,
    cmd: &IncomingCommand,
    caller: Caller<'_>,
) -> (u8, String) {
    let mut msg = ::bus::bus::BusMessage::new();
    for (k, v) in &cmd.headers {
        msg.set(k, v);
    }
    msg.body = cmd.body.clone();
    if msg.get("namespace") == Some(crate::props::chat_neighbours::NAME)
        && !matches!(caller, Caller::Local(_))
    {
        return (10, r#"{"error":"localOnly"}"#.into());
    }
    let peer = match caller {
        Caller::Local(_) => PeerIdentity {
            service_name: (!cmd.from.is_empty()).then(|| cmd.from.clone()),
            ..Default::default()
        },
        // A remote service name cannot address a subscription on this broker.
        Caller::Remote(peer) => PeerIdentity {
            signed_ident: Some(remote_actor(peer)),
            ..Default::default()
        },
        // Property commands require a caller even if admission changes.
        Caller::Anonymous => return caller_required(),
    };
    let resp = router.dispatch(suffix, &msg, &peer).await;
    // PropsResponse.rc is the §9 numeric rc (0 / 10 / 20). NodedClient
    // expects u8; both 10 and 20 fit and surface as errors above the
    // rc>=10 threshold. Clamp the i32→u8 cast.
    let rc: u8 = u8::try_from(resp.rc.max(0)).unwrap_or(RC_UNKNOWN_ACTION);
    (rc, resp.body)
}

fn unknown_action_body(command: &str) -> String {
    serde_json::json!({ "error": format!("unknown action: {command}") }).to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn verified_registration_and_caller_admission() {
        use ::bus::native_client::BrokerAccount;
        use ::bus::native_session::INVALID_ACCOUNT;
        use ::bus::wire::BusMessage;
        use axum::extract::ws::{Message, WebSocketUpgrade};
        use serde_json::json;

        const CONNECTION_ID: &str = "01010101010101010101010101010101-2";
        let dir = tempfile::Builder::new()
            .prefix("maild-bus-")
            .tempdir_in("/tmp")
            .unwrap();
        let endpoint = dir.path().join("broker.sock");
        let listener = tokio::net::UnixListener::bind(&endpoint).unwrap();
        let app = axum::Router::new().route(
            "/ws",
            axum::routing::get(|ws: WebSocketUpgrade| async {
                ws.on_upgrade(|mut socket| async move {
                    for expected in ["noded.ping", "noded.register", "noded.commands.set"] {
                        let Message::Text(wire) = socket.recv().await.unwrap().unwrap() else {
                            panic!("expected a Bus frame");
                        };
                        let request = ::bus::parse(&wire).unwrap();
                        assert_eq!(request.command_name(), Some(expected));
                        let body = if expected == "noded.ping" {
                            json!({"extensions":{"native-session":"1","delivery-identity":2}})
                        } else if expected == "noded.register" {
                            assert_eq!(request.get("from"), Some(BUS_SERVICE));
                            assert_eq!(request.get("principal_versions"), Some("[1,2]"));
                            json!({"registered":BUS_SERVICE})
                        } else {
                            assert_eq!(request.get("from"), Some(BUS_SERVICE));
                            let entries: Vec<serde_json::Value> =
                                serde_json::from_str(&request.body).unwrap();
                            assert_eq!(entries.len(), command_manifest().len());
                            for (entry, command) in entries.iter().zip(command_manifest()) {
                                let kind = match command.name.as_str() {
                                    "HELP" | "app.describe" | "maild.stats.server" => "query",
                                    "maild.rules.stats" | "maild.queue.scheduled" => "private",
                                    _ => "intent",
                                };
                                assert_eq!(entry, &json!({"name":command.name, "kind":kind}));
                            }
                            json!({})
                        };
                        let response = BusMessage::new()
                            .with_header("type", "response")
                            .with_header("id", request.get("id").unwrap())
                            .with_header("rc", "0")
                            .with_body(&body.to_string());
                        socket
                            .send(Message::Text(response.to_wire().into()))
                            .await
                            .unwrap();
                    }
                    let request = BusMessage::new()
                        .with_header("type", "request")
                        .with_header("command", "maild.submit")
                        .with_header("from", "example-service")
                        .with_header("to", BUS_SERVICE);
                    let local = request.clone().with_header(
                        "broker_principal",
                        &json!({
                            "version":1, "assurance":"local-unix", "owner_node":"beta",
                            "unix_uid":1000, "unix_gid":1000, "peer_pid":123,
                            "broker_epoch":"01".repeat(16), "connection_id":"02".repeat(16),
                            "session":null,
                        })
                        .to_string(),
                    );
                    let mut remote_identity = json!({
                        "version":2, "assurance":"peer-admitted", "node":"alpha",
                        "link":{"transport":"ws-d2","epoch":1,"key_fp":"ab".repeat(32)},
                        "account":{"name":"operator","uid":1000,"name_resolved":true},
                        "service":"example-service", "session":null, "agent":"unclassified",
                        "kind":"intent", "allow":"example-allow",
                        "connection_id":"03".repeat(16), "broker_epoch":"01".repeat(16),
                    });
                    let mesh = request
                        .clone()
                        .with_header("broker_origin", "mesh")
                        .with_header("broker_peer", "alpha");
                    let resolved = mesh
                        .clone()
                        .with_header("broker_principal", &remote_identity.to_string());
                    remote_identity["account"] =
                        json!({"name":INVALID_ACCOUNT,"uid":1000,"name_resolved":false});
                    let unresolved =
                        mesh.with_header("broker_principal", &remote_identity.to_string());
                    let rules = request
                        .clone()
                        .with_header("command", "maild.rules.stats")
                        .with_header("id", "rules");
                    let server = request.clone().with_header("command", "maild.stats.server");
                    let mut unregistered = local
                        .clone()
                        .with_header("broker_connection", CONNECTION_ID);
                    unregistered.headers.remove("from");
                    for frame in [local, request, resolved, unresolved, rules] {
                        socket
                            .send(Message::Text(frame.to_wire().into()))
                            .await
                            .unwrap();
                    }
                    // Release the remaining requests only after checking the refusal.
                    let Message::Text(wire) = socket.recv().await.unwrap().unwrap() else {
                        panic!("expected a refusal");
                    };
                    let reply = ::bus::parse(&wire).unwrap();
                    assert_eq!(reply.message_type(), Some("response"));
                    assert_eq!(reply.get("id"), Some("rules"));
                    assert_eq!(reply.get("rc"), Some("10"));
                    let body: serde_json::Value = serde_json::from_str(&reply.body).unwrap();
                    assert_eq!(body["error"], "caller identity required");
                    let hint = body["hint"].as_str().unwrap();
                    assert!(hint.contains("local Unix Bus socket"));
                    assert!(hint.contains("remote_policy=enforce"));
                    assert!(hint.contains("allow"));
                    for frame in [server, unregistered] {
                        socket
                            .send(Message::Text(frame.to_wire().into()))
                            .await
                            .unwrap();
                    }
                })
            }),
        );
        let broker = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        let mut options = UnixConnectOptions::new(BrokerAccount {
            uid: unsafe { libc::geteuid() },
            gid: unsafe { libc::getegid() },
        });
        options.endpoint = Some(endpoint);
        options.require_native_session = true;

        tokio::time::timeout(Duration::from_secs(5), async {
            let connection = connect("ws://127.0.0.1:1/ws", &options, None)
                .await
                .unwrap();
            for (index, expected) in [true, false, true, false].into_iter().enumerate() {
                let delivery = connection.recv_shared().await.unwrap();
                let caller = delivery.caller();
                let admitted = admit_for_dispatch(connection.client(), &delivery).await;
                assert_eq!(admitted.is_some(), expected, "submit frame {index}");
                if index == 2 {
                    let Caller::Remote(peer) = caller else {
                        panic!("expected a remote caller");
                    };
                    assert_eq!(peer.node, "alpha");
                    assert_eq!(peer.account.name, "operator");
                    assert_eq!(remote_actor(peer), "operator@alpha");
                }
            }

            let rules = connection.recv_shared().await.unwrap();
            assert_eq!(rules.command().command, "maild.rules.stats");
            assert_eq!(rules.caller(), Caller::Anonymous);
            let admitted = admit_for_dispatch(connection.client(), &rules).await;
            assert!(admitted.is_none(), "anonymous rule stats must be refused");

            let server = connection.recv_shared().await.unwrap();
            assert_eq!(server.command().command, "maild.stats.server");
            assert_eq!(server.caller(), Caller::Anonymous);
            let admitted = admit_for_dispatch(connection.client(), &server).await;
            assert!(admitted.is_some());

            let submit = connection.recv_shared().await.unwrap();
            assert_eq!(submit.command().command, "maild.submit");
            assert!(submit.command().from.is_empty());
            assert!(matches!(submit.caller(), Caller::Local(_)));
            assert!(admits(submit.command(), submit.caller()));
            assert_eq!(
                submission_actor(submit.command(), submit.caller()),
                Some(format!("connection:{CONNECTION_ID}"))
            );

            connection.client().close().await;
        })
        .await
        .unwrap();
        broker.abort();
    }

    #[test]
    fn help_is_declared_as_a_query() {
        assert!(command_permissions().iter().any(|entry| matches!(
            entry,
            ::bus::CommandManifestEntry::Kind { name, kind: RemoteKind::Query } if name == "HELP"
        )));
    }

    #[tokio::test]
    async fn scheduled_queue_bus_read_is_bounded_and_local() -> anyhow::Result<()> {
        let tmp = tempfile::tempdir()?;
        let db = crate::db::Db::connect(":memory:", tmp.path().to_str().unwrap()).await?;
        db.migrate().await?;
        db.conn.lock().unwrap().execute_batch(
            "INSERT INTO scheduled_submission_history(id,action,at_ms,due_ms)
             VALUES ('first','held',0,1000),('second','stopped',1000,2000),('third','held',2000,3000)",
        )?;
        let mut cmd = IncomingCommand {
            generation: 0,
            command: "maild.queue.scheduled".into(),
            from: String::new(),
            id: None,
            args: serde_json::json!({"after":1,"limit":1}),
            body: String::new(),
            headers: Default::default(),
        };
        assert!(!admits(&cmd, Caller::Anonymous));
        let (rc, body) = scheduled_queue(&cmd, &db).await;
        assert_eq!(rc, 0, "{body}");
        let body: serde_json::Value = serde_json::from_str(&body)?;
        assert_eq!(body["held"], 0);
        assert_eq!(body["history"].as_array().unwrap().len(), 1);
        assert_eq!(body["history"][0]["id"], "second");
        cmd.args = serde_json::json!({"after":2,"limit":1});
        let (rc, body) = scheduled_queue(&cmd, &db).await;
        assert_eq!(rc, 0, "{body}");
        assert_eq!(
            serde_json::from_str::<serde_json::Value>(&body)?["history"][0]["id"],
            "third"
        );
        cmd.args = serde_json::json!({"limit":1});
        let (_, body) = scheduled_queue(&cmd, &db).await;
        assert_eq!(
            serde_json::from_str::<serde_json::Value>(&body)?["history"][0]["id"],
            "third"
        );
        cmd.args = serde_json::json!({"after":0,"limit":1});
        let (_, body) = scheduled_queue(&cmd, &db).await;
        assert_eq!(
            serde_json::from_str::<serde_json::Value>(&body)?["history"][0]["id"],
            "first"
        );
        cmd.from = "peer".into();
        assert_eq!(scheduled_queue(&cmd, &db).await.0, 10);
        Ok(())
    }

    #[tokio::test]
    async fn queue_cancel_uses_broker_actor_and_validates_id() -> anyhow::Result<()> {
        let tmp = tempfile::tempdir()?;
        let db = crate::db::Db::connect(
            tmp.path().join("mail.db").to_str().unwrap(),
            tmp.path().to_str().unwrap(),
        )
        .await?;
        db.migrate().await?;
        let mailstore = Arc::new(SqliteMailStore::new(
            Arc::new(mds::SqliteCasMds::open(tmp.path().join("mds"))?),
            "mail.example.org",
        ));
        let id = crate::smtp::queue::enqueue(
            &db,
            "sender@example.org",
            &["remote@example.net".into()],
            mds::BlobHash([1; 32]),
        )
        .await?;
        let mut cmd = IncomingCommand {
            generation: 0,
            command: "maild.queue.cancel".into(),
            from: "operator".into(),
            id: None,
            args: serde_json::json!({"id":id,"actor":"forged"}),
            body: String::new(),
            headers: Default::default(),
        };
        // The broker numbers every request it routes.
        cmd.headers.insert("id".into(), "noded-7".into());
        let caller = "connection:cli";
        assert!(!admits(&cmd, Caller::Anonymous));
        assert_eq!(
            cancel_queue(&cmd, caller, &db, &mailstore).await.0,
            10,
            "registered non-admin peer must not cancel"
        );
        cmd.from.clear();
        let args = std::mem::replace(&mut cmd.args, serde_json::json!({"id":"invalid"}));
        assert_eq!(cancel_queue(&cmd, caller, &db, &mailstore).await.0, 10);
        assert_eq!(crate::smtp::queue::pending(&db.conn, id).await?.len(), 1);
        cmd.args = args;
        assert_eq!(cancel_queue(&cmd, caller, &db, &mailstore).await.0, 0);
        let actor: String = db.conn.lock().unwrap().query_row(
            "SELECT actor FROM smtp_queue_audit WHERE queue_id=?1",
            [id],
            |r| r.get(0),
        )?;
        assert_eq!(actor, caller);
        Ok(())
    }

    #[test]
    fn attachment_manifest_and_transfer_admission_match_the_wire_contract() {
        let manifest = command_manifest();
        for (name, args, read_only) in [
            (
                "maild.attachment.list",
                vec!["account_id", "email_id"],
                true,
            ),
            (
                "maild.attachment.ref",
                vec!["account_id", "email_id", "part", "name"],
                false,
            ),
            ("maild.message.ref", vec!["account_id", "email_id"], false),
            (
                "maild.blob.migrate",
                vec!["apply", "account_id", "cursor", "limit"],
                false,
            ),
        ] {
            let command_name = manifest.iter().find(|v| v.name == name).unwrap();
            assert_eq!(command_name.args, args);
            assert_eq!(command_name.read_only, read_only);
        }
        assert!(is_transfer("maild.attachment.ref"));
        assert!(is_transfer("maild.message.ref"));
        assert!(!is_transfer("maild.rules.explain"));
        assert!(!is_transfer("maild.bayesian.classify"));
        for name in ["maild.rules.explain", "maild.bayesian.classify"] {
            let command_name = manifest.iter().find(|v| v.name == name).unwrap();
            assert!(command_name.args.iter().any(|a| a == "blob"));
            assert!(command_name.args.iter().any(|a| a == "message_b64"));
            assert!(command_name.read_only);
            let mut cmd = IncomingCommand {
                generation: 0,
                from: "test".into(),
                command: name.into(),
                id: None,
                args: serde_json::json!({"message_b64": ""}),
                body: String::new(),
                headers: Default::default(),
            };
            assert!(!is_blob_diagnostic(&cmd));
            cmd.headers.insert(
                "args".into(),
                serde_json::json!({"blob": "b3:test"}).to_string(),
            );
            assert!(is_blob_diagnostic(&cmd));
            cmd.headers.insert("args".into(), "invalid JSON".into());
            assert!(!is_blob_diagnostic(&cmd)); // strict dispatcher refuses it
        }
        assert!(is_transfer("maild.attachment.list"));
        assert!(!is_transfer("maild.blob.migrate"));
    }

    #[test]
    fn unknown_action_rc_is_in_error_range() {
        // NodedClient::call only surfaces rc >= 10 as an error. If the
        // unknown-action fallback ever drops below that threshold,
        // callers will silently see Ok({"error":...}) instead of an
        // error and typos in action names will go undetected. This test
        // exists precisely to fail if someone edits RC_UNKNOWN_ACTION
        // below the threshold; the constant assertion is intentional.
        #[allow(clippy::assertions_on_constants)]
        {
            assert!(
                RC_UNKNOWN_ACTION >= 10,
                "rc={RC_UNKNOWN_ACTION} would be treated as success by NodedClient::call"
            );
        }
    }

    #[test]
    fn unknown_action_body_is_valid_json_with_error_field() {
        let body = unknown_action_body("maild.bogus");
        let parsed: serde_json::Value = serde_json::from_str(&body).unwrap();
        assert_eq!(
            parsed.get("error").and_then(|v| v.as_str()),
            Some("unknown action: maild.bogus"),
        );
    }

    #[test]
    fn unknown_action_body_escapes_quotes_in_command_name() {
        // Defense in depth: a malformed command name with a quote
        // must not break the JSON shape (serde_json handles this,
        // but pin the behaviour against the format!-based version
        // we considered earlier).
        let body = unknown_action_body(r#"weird"name"#);
        let parsed: serde_json::Value = serde_json::from_str(&body).unwrap();
        assert!(parsed.get("error").is_some());
    }
}
