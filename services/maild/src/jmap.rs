// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright 2026 Mark Constable <mc@mixviu.ai>

//! JMAP server (RFC 8620 + 8621).

mod account_settings;
mod alarm;
pub(crate) mod invitation;
mod item;
#[cfg(all(test, not(debug_assertions)))]
pub(crate) use item::benchmark::page_plan as item_query_page_plan;
pub mod calendar;
pub(crate) mod chat;
pub mod contact;
pub mod contact_card;
pub mod email;
pub mod mailbox;
mod mutation;
pub mod references;
#[cfg(test)]
mod state_write;
pub mod submission;
pub mod thread;
pub mod types;
pub mod vacation;

use std::collections::HashMap;
use std::sync::Arc;

use anyhow::Result;
use axum::extract::{Json, Path, Query, State};
use axum::http::{HeaderMap, HeaderValue, StatusCode};
use axum::response::IntoResponse;
use axum::response::sse::{Event, Sse};

use mds::Mds;

use crate::auth;
use crate::db::{self, Db};
use crate::mailstore::{MailStore, SqliteMailStore};
use types::*;

const PUSH_CHANNEL_CAPACITY: usize = 256;
const MAX_OBJECTS_PER_CALL: usize = 500;

/// Push is advisory: poisoned locks must never fail an already committed write.
pub(crate) fn recover_push_lock<T>(name: &'static str, error: std::sync::PoisonError<T>) -> T {
    static WARNED: std::sync::Mutex<Vec<&'static str>> = std::sync::Mutex::new(Vec::new());
    let first = {
        let mut warned = WARNED.lock().unwrap_or_else(|error| error.into_inner());
        if warned.contains(&name) {
            false
        } else {
            warned.push(name);
            true
        }
    };
    if first {
        tracing::warn!(lock = name, "push lock poisoned; recovering guard");
    }
    error.into_inner()
}

/// State change notification sent via broadcast channel.
#[derive(Clone, Debug)]
pub struct StateChange {
    pub account_id: i32,
    pub changed: HashMap<String, String>,
    pub(crate) chat: Vec<crate::mailstore::chat::ChatEvent>,
    pub(crate) only_chat: bool,
}

impl StateChange {
    pub fn single(account_id: i32, object_type: String, new_state: String) -> Self {
        Self {
            account_id,
            changed: HashMap::from([(object_type, new_state)]),
            chat: Vec::new(),
            only_chat: false,
        }
    }
}

/// Account-local push fanout. Unobserved writes never allocate a channel.
/// Subscribing prunes entries whose last receiver has gone away.
#[derive(Clone)]
pub struct StateChannels {
    senders: Arc<std::sync::Mutex<HashMap<i32, AccountStreams>>>,
    capacity: usize,
}

type PushSender = tokio::sync::broadcast::Sender<StateChange>;

#[derive(Default)]
struct AccountStreams {
    legacy: Option<PushSender>,
    chat: Option<PushSender>,
}

impl AccountStreams {
    fn receiver_count(&self) -> usize {
        self.legacy.as_ref().map_or(0, PushSender::receiver_count)
            + self.chat.as_ref().map_or(0, PushSender::receiver_count)
    }
}

impl Default for StateChannels {
    fn default() -> Self {
        Self::with_capacity(PUSH_CHANNEL_CAPACITY)
    }
}

impl StateChannels {
    fn with_capacity(capacity: usize) -> Self {
        Self {
            senders: Arc::default(),
            capacity,
        }
    }

    pub fn subscribe(&self, account: i32) -> Option<tokio::sync::broadcast::Receiver<StateChange>> {
        self.subscribe_types(account, false)
    }

    fn subscribe_types(
        &self,
        account: i32,
        chat: bool,
    ) -> Option<tokio::sync::broadcast::Receiver<StateChange>> {
        let mut senders = self.senders.lock().unwrap_or_else(|error| {
            self.senders.clear_poison();
            recover_push_lock("StateChannels::senders", error)
        });
        senders.retain(|_, sender| sender.receiver_count() != 0);
        let streams = senders.entry(account).or_default();
        if streams.receiver_count() >= 8 {
            return None;
        }
        let sender = if chat {
            &mut streams.chat
        } else {
            &mut streams.legacy
        };
        Some(
            sender
                .get_or_insert_with(|| tokio::sync::broadcast::channel(self.capacity).0)
                .subscribe(),
        )
    }

    pub fn send(
        &self,
        change: StateChange,
    ) -> Result<usize, tokio::sync::broadcast::error::SendError<StateChange>> {
        let (legacy, chat) = {
            let mut senders = self.senders.lock().unwrap_or_else(|error| {
                self.senders.clear_poison();
                recover_push_lock("StateChannels::senders", error)
            });
            let account = change.account_id;
            let Some(streams) = senders.get(&account) else {
                return Ok(0);
            };
            if streams.receiver_count() == 0 {
                senders.remove(&account);
                return Ok(0);
            }
            (streams.legacy.clone(), streams.chat.clone())
        };
        let mut delivered = 0;
        if change.changed.keys().any(|kind| kind != "Chat")
            && let Some(legacy) = legacy
        {
            let state = StateChange {
                account_id: change.account_id,
                changed: change
                    .changed
                    .iter()
                    .filter(|(kind, _)| *kind != "Chat")
                    .map(|(kind, state)| (kind.clone(), state.clone()))
                    .collect(),
                chat: Vec::new(),
                only_chat: false,
            };
            delivered += legacy.send(state).unwrap_or(0);
        }
        if let Some(chat) = chat {
            delivered += chat.send(change).unwrap_or(0);
        }
        Ok(delivered)
    }
}

/// Shared application state.
#[derive(Clone)]
pub struct AppState {
    pub db: Db,
    pub base_url: String,
    pub jmap_origins: Vec<String>,
    pub classifier: Arc<maild_bayesian::DefaultClassifier>,
    pub state_tx: StateChannels,
    /// MailStore adapter over `mds`. Wired in Phase A
    /// ( of the JMAP→MDS migration plan); `Mailbox/get`
    /// is the first JMAP reader to consume it. Subsequent
    /// Phase 2 / 3 / 4 tasks migrate the remaining mail-domain
    /// methods (`Mailbox/changes`, `Mailbox/set`, `Email/*`,
    /// `Thread/*`) onto the same adapter.
    pub mailstore: Arc<SqliteMailStore>,
    /// Property-substrate runtime for `maild.domains`. Plumbed in
    /// Phase 3 commit 1 ahead of the `Identity/get` consumer that
    /// lands in commit 3. Commit 1 only stores the field; today's
    /// `Identity/get` continues to ignore it.
    pub domains_runtime: Arc<::props::Runtime>,
    /// Property-substrate runtime for `maild.aliases`. Used by
    /// `EmailSubmission/set` to resolve a local alias recipient before
    /// the local-vs-remote classification, so a JMAP client sending to
    /// an alias delivers locally instead of being queued outbound.
    pub aliases_runtime: Arc<::props::Runtime>,
    /// Per-account JMAP last-seen tracker for `maild.stats.online`.
    /// `touch`ed on every successful JMAP authentication so the stats
    /// surface can report "active on webmail in the last N min" — JMAP
    /// is stateless so there is no live connection to count. Shares one
    /// `Arc` with the Bus `StatsState`.
    pub jmap_activity: Arc<crate::bus::stats::JmapActivity>,
}

/// GET /.well-known/jmap — Session resource.
pub async fn session(State(state): State<Arc<AppState>>, headers: HeaderMap) -> impl IntoResponse {
    let Some(account_id) = auth::authenticate(&state.db, &headers).await else {
        return (
            StatusCode::UNAUTHORIZED,
            Json(serde_json::json!({"error": "unauthorized"})),
        )
            .into_response();
    };
    state.jmap_activity.touch(account_id);

    let account = match db::account::get_by_id(&state.db.conn, account_id).await {
        Ok(Some(account)) => account,
        _ => return (StatusCode::INTERNAL_SERVER_ERROR, "account lookup failed").into_response(),
    };
    let may_send_chat = session_chat_permission(&state, &account).await;
    let base_url = session_base_url(&state, &headers);
    let people = session_people(&state, account_id).await;
    let mut session = session_document(account_id, account.email, base_url, may_send_chat, people);
    // Live advice like the sending policy, so not in the state token either.
    if let Some(files) = state.mailstore.files()
        && files.offered().await
        && let Some(own) = session.accounts.get_mut(&account_id.to_string())
    {
        let files = crate::files::http::capability(base_url);
        own.account_capabilities
            .insert(crate::files::http::CAPABILITY.into(), files);
    }
    Json(session).into_response()
}

/// Whether `Chat/people` answers for this account: not until its old mail is indexed.
async fn session_people(state: &AppState, account_id: i32) -> bool {
    let store = state.mailstore.clone();
    tokio::task::spawn_blocking(move || store.people_ready(account_id))
        .await
        .unwrap_or(false)
}

async fn session_chat_permission(state: &AppState, account: &db::account::Account) -> Option<bool> {
    match chat::ChatAccess::for_mailbox(account.password.starts_with('!'), account.chat) {
        chat::ChatAccess::Off => return None,
        chat::ChatAccess::Locked => return Some(false),
        chat::ChatAccess::Open => {}
    }
    Some(
        chat::may_send(&state.domains_runtime, &account.email)
            .await
            .unwrap_or_else(|error| {
                tracing::warn!(account = account.id, %error, "chat session permission unavailable");
                false
            }),
    )
}

fn session_document(
    account_id: i32,
    username: String,
    base_url: &str,
    may_send_chat: Option<bool>,
    people: bool,
) -> Session {
    session_document_at(
        account_id,
        username,
        base_url,
        may_send_chat,
        people,
        datetime::Utc::now().timestamp(),
    )
}

fn session_document_at(
    account_id: i32,
    username: String,
    base_url: &str,
    may_send_chat: Option<bool>,
    people: bool,
    now: i64,
) -> Session {
    let acct = account_id.to_string();
    let mut capabilities = HashMap::new();
    capabilities.insert(
        CAPABILITY_CORE.into(),
        serde_json::json!({
            "maxSizeUpload": 50_000_000,
            "maxConcurrentUpload": 4,
            "maxSizeRequest": 10_000_000,
            "maxConcurrentRequests": 4,
            "maxCallsInRequest": 16,
            "maxObjectsInGet": MAX_OBJECTS_PER_CALL,
            "maxObjectsInSet": MAX_OBJECTS_PER_CALL,
            "collationAlgorithms": [],
        }),
    );
    capabilities.insert(CAPABILITY_MAIL.into(), serde_json::json!({}));
    capabilities.insert(CAPABILITY_SUBMISSION.into(), serde_json::json!({}));
    capabilities.insert(CAPABILITY_CONTACTS.into(), serde_json::json!({}));
    capabilities.insert(CAPABILITY_PIM.into(), serde_json::json!({}));
    capabilities.insert(CAPABILITY_MIME_LIMITS.into(), serde_json::json!({}));
    if may_send_chat.is_some() {
        capabilities.insert(chat::PROPERTY.into(), serde_json::json!({"version":1}));
    }

    let mut account_caps = HashMap::new();
    account_caps.insert(
        CAPABILITY_MAIL.into(),
        serde_json::json!({
            "maxMailboxesPerEmail": null,
            "maxMailboxDepth": null,
            "maxSizeMailboxName": mailbox::MAX_MAILBOX_NAME_BYTES,
            "maxSizeAttachmentsPerEmail": crate::attachments::MAX_MESSAGE,
            "emailQuerySortOptions": ["receivedAt", "subject", "from"],
            "mayCreateTopLevelMailbox": true,
        }),
    );
    account_caps.insert(
        CAPABILITY_SUBMISSION.into(),
        serde_json::json!({
            "maxDelayedSend": submission::scheduled::MAX_DELAY,
            "submissionExtensions": {"FUTURERELEASE": [
                submission::scheduled::MAX_DELAY.to_string(),
                submission::scheduled::utc_date(
                    (now + submission::scheduled::MAX_DELAY).div_euclid(86_400) * 86_400_000
                ),
            ]},
        }),
    );
    account_caps.insert(
        CAPABILITY_PIM.into(),
        serde_json::json!({
            "maxSizeContactCard": db::contact::MAX_CARD_BYTES,
            "maxSizeContactMedia": contact_card::MAX_MEDIA_BYTES,
            "maxSizeCalendarItem": davproto::ical::MAX_ITEM_BYTES,
            "maxCalendarComponents": davproto::ical::MAX_COMPONENTS,
            "maxCalendarGuests": davproto::ical::MAX_GUESTS,
            "maxCalendarAlarms": davproto::ical::MAX_ALARMS,
            "maxCalendarRecurrenceDates": davproto::ical::MAX_RECURRENCE_DATES,
            "maxCalendarOccurrences": crate::calendar_occurrence::MAX_OCCURRENCES,
            "itemQuery": true,
            "mailInvitation": {"property": invitation::PROPERTY, "can": ["yes","maybe","no","add","resend"]},
            "maxItemQueryLimit": item::MAX_ROWS,
            "maxItemQueryPeople": item::MAX_PEOPLE,
        }),
    );
    account_caps.insert(
        CAPABILITY_CONTACTS.into(),
        serde_json::json!({
            "maxAddressBooksPerCard": 1,
            "mayCreateAddressBook": true,
        }),
    );
    account_caps.insert(CAPABILITY_MIME_LIMITS.into(), serde_json::json!({}));
    // `maySend` is always false here, as the state below must not depend on it.
    // `people` is in the state: a client learns from it that the index of old mail is done.
    let chat_caps = |may_send: bool| {
        let mut caps = serde_json::json!({"maySend":may_send,"groupMembers":chat::GROUP_MEMBERS});
        if people {
            caps["people"] = serde_json::json!(true);
        }
        caps
    };
    if may_send_chat.is_some() {
        account_caps.insert(chat::PROPERTY.into(), chat_caps(false));
    }

    let mut accounts = HashMap::new();
    accounts.insert(
        acct.clone(),
        AccountInfo {
            name: username.clone(),
            is_personal: true,
            is_read_only: false,
            account_capabilities: account_caps,
        },
    );

    let mut primary = HashMap::new();
    primary.insert(CAPABILITY_MAIL.into(), acct.clone());
    primary.insert(CAPABILITY_SUBMISSION.into(), acct.clone());
    primary.insert(CAPABILITY_CONTACTS.into(), acct.clone());
    primary.insert(CAPABILITY_PIM.into(), acct.clone());

    // Sending policy is live advice on the session resource. API replies
    // use the same state token without consulting domain settings.
    let state_val = session_state(&username, &accounts, &capabilities);
    if let Some(may_send_chat) = may_send_chat {
        accounts
            .get_mut(&acct)
            .expect("the session account was inserted above")
            .account_capabilities
            .insert(chat::PROPERTY.into(), chat_caps(may_send_chat));
    }

    Session {
        capabilities,
        accounts,
        primary_accounts: primary,
        username,
        api_url: format!("{base_url}/jmap"),
        download_url: format!(
            "{base_url}/jmap/download/{{accountId}}/{{blobId}}?name={{name}}&accept={{type}}"
        ),
        upload_url: format!("{base_url}/jmap/upload/{{accountId}}"),
        event_source_url: format!(
            "{base_url}/jmap/eventsource?types={{types}}&closeafter={{closeafter}}&ping={{ping}}"
        ),
        state: state_val,
    }
}

#[cfg(test)]
#[test]
fn future_release_session_state_is_stable_within_utc_day() {
    let now = 1_800_000_001;
    let first = session_document_at(
        1,
        "alice@example.com".into(),
        "https://example.com",
        Some(false),
        false,
        now,
    );
    let second = session_document_at(
        1,
        "alice@example.com".into(),
        "https://example.com",
        Some(false),
        false,
        now + 1,
    );
    assert_eq!(first.state, second.state);
    let caps = &first.accounts["1"].account_capabilities[CAPABILITY_SUBMISSION];
    let advertised = caps["submissionExtensions"]["FUTURERELEASE"][1]
        .as_str()
        .unwrap();
    let limit = datetime::DateTime::parse_from_rfc3339(advertised)
        .unwrap()
        .timestamp();
    assert_eq!(limit % 86_400, 0);
    let actual = now + submission::scheduled::MAX_DELAY;
    assert!(limit <= actual && actual - limit < 86_400);
}

fn session_state(
    username: &str,
    accounts: &HashMap<String, AccountInfo>,
    capabilities: &HashMap<String, serde_json::Value>,
) -> String {
    let mut visible = serde_json::json!([username, accounts, capabilities]);
    visible.sort_all_objects();
    blake3::hash(visible.to_string().as_bytes())
        .to_hex()
        .to_string()
}

fn session_base_url<'a>(state: &'a AppState, headers: &HeaderMap) -> &'a str {
    if state.jmap_origins.is_empty() {
        return &state.base_url;
    }
    if let Some(host) = headers.get("x-forwarded-host") {
        let origin = host
            .to_str()
            .ok()
            .and_then(|host| ::config::node::jmap_origin(&format!("https://{host}")));
        if let Some(allowed) = origin
            .as_ref()
            .and_then(|origin| state.jmap_origins.iter().find(|allowed| *allowed == origin))
        {
            return allowed;
        }
        tracing::debug!(?host, "ignoring unapproved JMAP forwarded origin");
    }
    &state.base_url
}

/// POST /jmap — JMAP request endpoint.
pub async fn api(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Json(request): Json<JmapRequest>,
) -> impl IntoResponse {
    let Some(account_id) = auth::authenticate(&state.db, &headers).await else {
        return (
            StatusCode::UNAUTHORIZED,
            Json(serde_json::json!({"error": "unauthorized"})),
        )
            .into_response();
    };
    state.jmap_activity.touch(account_id);

    let account = match db::account::get_by_id(&state.db.conn, account_id).await {
        Ok(Some(account)) => account,
        _ => return (StatusCode::INTERNAL_SERVER_ERROR, "account lookup failed").into_response(),
    };
    let people = session_people(&state, account_id).await;
    let session_state = session_document(
        account_id,
        account.email,
        &state.base_url,
        account.chat.then_some(false),
        people,
    )
    .state;

    let mut responses = Vec::new();
    let report_mime_limits = request
        .using
        .iter()
        .any(|cap| cap == CAPABILITY_MIME_LIMITS);
    let using_chat = request.using.iter().any(|cap| cap == chat::PROPERTY);
    let return_created_ids = request.created_ids.is_some();
    let mut created_ids = request.created_ids.clone().unwrap_or_default();

    for MethodCall(method, args, call_id) in &request.method_calls {
        // RFC 8620 §3.7: resolve `#`-prefixed ResultReferences against the
        // results produced earlier in this request, before the handler runs.
        let mut resolved_args = args.clone();
        if let Err(ref_err) = references::resolve_result_references(&mut resolved_args, &responses)
        {
            responses.push(MethodResponse(
                "error".into(),
                serde_json::to_value(JmapError {
                    error_type: ref_err.error_type,
                    description: ref_err.description,
                })
                .unwrap(),
                call_id.clone(),
            ));
            continue;
        }

        let calendar_before = if method == "CalendarEvent/set"
            && resolved_args["create"]
                .as_object()
                .is_some_and(|create| create.values().any(|item| item["calendarId"].is_null()))
        {
            db::changelog::current_state(&state.db.conn, account_id, "Calendar")
                .await
                .ok()
        } else {
            None
        };
        let result = match chat_capability(method, &resolved_args, account.chat, using_chat) {
            Ok(()) => {
                mutation::call(&state, account_id, method, resolved_args, &mut created_ids).await
            }
            Err(err) => Err(err.into()),
        };

        match result {
            Ok((mut value, extra)) => {
                if method == "Email/get"
                    && !report_mime_limits
                    && let Some(response) = value.as_object_mut()
                {
                    response.remove(email::MIME_LIMITS_MEMBER);
                }
                if let Some(created) = value.get("created").and_then(serde_json::Value::as_object) {
                    for (creation_id, object) in created {
                        if let Some(id) = object.get("id").and_then(serde_json::Value::as_str) {
                            created_ids.insert(creation_id.clone(), id.to_owned());
                        }
                    }
                }
                // Mail mutations are announced by the committed store transaction.
                // PIM/submission types still use their legacy changelog.
                if (method.ends_with("/set")
                    || method.ends_with("/import")
                    || method == "ContactCard/copy")
                    && !matches!(
                        method.split('/').next(),
                        Some("Email" | "Mailbox" | "Chat" | "Account" | "Alarm")
                    )
                {
                    let object_type = match method.split('/').next().unwrap_or("") {
                        "Contact" => "ContactCard",
                        kind => kind,
                    };
                    if let Ok(new_state) =
                        db::changelog::current_state(&state.db.conn, account_id, object_type).await
                    {
                        let mut change =
                            StateChange::single(account_id, object_type.into(), new_state);
                        if let Some(before) = calendar_before
                            && let Ok(after) =
                                db::changelog::current_state(&state.db.conn, account_id, "Calendar")
                                    .await
                            && before != after
                        {
                            change.changed.insert("Calendar".into(), after);
                        }
                        let _ = state.state_tx.send(change);
                    }
                    if method == "AddressBook/set"
                        && let Ok(new_state) =
                            db::changelog::current_state(&state.db.conn, account_id, "ContactCard")
                                .await
                    {
                        let _ = state.state_tx.send(StateChange::single(
                            account_id,
                            "ContactCard".into(),
                            new_state,
                        ));
                    }
                }
                responses.push(MethodResponse(method.clone(), value, call_id.clone()));
                if let Some((method, value)) = extra {
                    responses.push(MethodResponse(method, value, call_id.clone()));
                }
            }
            Err(e) => {
                if let Some(error) = e.downcast_ref::<item::InvalidQuery>() {
                    responses.push(MethodResponse(
                        "error".into(),
                        error.json(),
                        call_id.clone(),
                    ));
                    continue;
                }
                // RFC 8620 §3.6.1: method-level errors emit
                // `["error", err, callId]` — the method name in the
                // triple is the literal `"error"`, NOT the requesting
                // method, otherwise clients route the error payload
                // into the method's success-type decoder.
                //
                // Handlers can opt into typed JMAP errors (e.g.
                // `cannotCalculateChanges`, `invalidArguments`) by
                // returning `Err(JmapMethodError {... }.into())`;
                // the downcast below preserves their `error_type`
                // verbatim. Anything else falls through to the
                // catch-all `serverFail`.
                let err = if let Some(method_err) = e.downcast_ref::<JmapMethodError>() {
                    JmapError {
                        error_type: method_err.error_type.clone(),
                        description: method_err.description.clone(),
                    }
                } else {
                    JmapError {
                        error_type: "serverFail".into(),
                        description: Some(e.to_string()),
                    }
                };
                responses.push(MethodResponse(
                    "error".into(),
                    serde_json::to_value(err).unwrap(),
                    call_id.clone(),
                ));
            }
        }
    }

    let resp = JmapResponse {
        method_responses: responses,
        session_state,
        created_ids: return_created_ids.then_some(created_ids),
    };

    Json(resp).into_response()
}

fn chat_capability(
    method: &str,
    args: &serde_json::Value,
    enabled: bool,
    requested: bool,
) -> Result<(), JmapMethodError> {
    if enabled && requested {
        return Ok(());
    }
    if method.starts_with("Chat/") {
        return Err(JmapMethodError {
            error_type: "unknownMethod".into(),
            description: None,
        });
    }
    let argument = args.get(chat::PROPERTY).is_some()
        || (method == "Email/set"
            && args["create"].as_object().is_some_and(|entries| {
                entries
                    .values()
                    .any(|entry| entry.get(chat::PROPERTY).is_some())
            }));
    if argument && matches!(method, "Email/query" | "Mailbox/get" | "Email/set") {
        return Err(JmapMethodError {
            error_type: "invalidArguments".into(),
            description: Some(
                if enabled {
                    "Include the chat capability in using."
                } else {
                    "Chat is turned off for this mailbox."
                }
                .into(),
            ),
        });
    }
    Ok(())
}

/// Dispatch a JMAP method call.
#[allow(clippy::too_many_arguments)]
async fn dispatch(
    db: &Db,
    mailstore: &Arc<SqliteMailStore>,
    domains_runtime: &Arc<::props::Runtime>,
    aliases_runtime: &Arc<::props::Runtime>,
    account_id: i32,
    method: &str,
    args: serde_json::Value,
    classifier: &Arc<maild_bayesian::DefaultClassifier>,
) -> Result<serde_json::Value> {
    match method {
        "Core/echo" => Ok(args),
        "Account/get" | "Account/set" => account_settings::call(db, account_id, method, args).await,
        "Item/query" => item::query(db, mailstore, account_id, args).await,

        "Chat/people" => chat::people(db, mailstore, aliases_runtime, account_id, args).await,
        method if method.starts_with("Chat/") => {
            chat::call(db, mailstore, domains_runtime, account_id, method, args).await
        }
        "Mailbox/get" => mailbox::get(db, mailstore, account_id, args).await,
        "Mailbox/query" => mailbox::query(db, mailstore, account_id, args).await,
        "Mailbox/set" => mailbox::set(db, mailstore, account_id, args).await,
        "Mailbox/changes" => mailbox::changes(db, mailstore, account_id, args).await,

        "Email/get" => email::get(db, mailstore, account_id, args).await,
        "Email/query" => email::query(db, mailstore, account_id, args).await,
        "Email/queryChanges" => email::query_changes(db, mailstore, account_id, args).await,
        "Email/set" => {
            email::set(db, mailstore, domains_runtime, account_id, args, classifier).await
        }
        "Email/changes" => email::changes(mailstore, account_id, args).await,
        "Email/import" => email::import(db, mailstore, account_id, args).await,

        "Thread/get" => thread::get(db, mailstore, account_id, args).await,
        "Thread/changes" => thread::changes(db, account_id, args).await,

        "EmailSubmission/get" => submission::get(db, account_id, args).await,
        "EmailSubmission/query" => submission::scheduled::query(db, account_id, args).await,
        "EmailSubmission/changes" => submission::changes(db, account_id, args).await,

        "Identity/get" => {
            submission::identity_get(
                db,
                domains_runtime.clone(),
                aliases_runtime,
                account_id,
                args,
            )
            .await
        }
        "EmailSubmission/set" => {
            submission::set(db, mailstore, aliases_runtime, account_id, args).await
        }

        "Calendar/get" => calendar::get(db, account_id, args).await,
        "Calendar/query" => calendar::query(db, account_id, args).await,
        "Calendar/set" => calendar::set(db, account_id, args).await,
        "Calendar/changes" => calendar::changes(db, account_id, args).await,

        "Alarm/get" => alarm::get(db, account_id, args).await,
        "Alarm/set" => alarm::set(db, account_id, args).await,
        "CalendarEvent/get" => calendar::event_get(db, account_id, args).await,
        "CalendarEvent/query" => calendar::event_query(db, account_id, args).await,
        "CalendarEvent/set" => {
            calendar::event_set_with_mail(db, mailstore, aliases_runtime, account_id, args).await
        }
        "CalendarEvent/changes" => calendar::event_changes(db, account_id, args).await,

        "AddressBook/get"
        | "ContactCard/get"
        | "ContactCard/query"
        | "ContactCard/queryChanges"
        | "ContactCard/set"
        | "ContactCard/copy" => {
            contact_card::call(db, mailstore, account_id, method, args, None).await
        }
        "AddressBook/query" => contact::query(db, account_id, args).await,
        "AddressBook/changes" => contact_card::changes(db, account_id, "AddressBook", args).await,
        "ContactCard/changes" => contact_card::changes(db, account_id, "ContactCard", args).await,

        "Contact/get" => contact::contact_get(db, account_id, args).await,
        "Contact/query" => contact::contact_query(db, account_id, args).await,
        "Contact/set" => contact::contact_set(db, account_id, args).await,
        "Contact/changes" => contact::contact_changes(db, account_id, args).await,

        "VacationResponse/get" => vacation::get(db, account_id, args).await,
        "VacationResponse/set" => vacation::set(db, account_id, args).await,

        // RFC 8620 §3.6.1: an unknown method MUST be reported via the
        // `["error", {type:"unknownMethod"}, callId]` triple — emitting
        // `Ok(JmapError-shaped JSON)` (the previous implementation)
        // routes the payload into the `MethodResponse(method,...)`
        // success-triple position, which clients decode as the
        // method's success type. The `Err(JmapMethodError)` path
        // routes through the `Err` arm in `api()` (see `mod.rs:163+`)
        // which produces the correct `["error",...]` triple via
        // downcast. Do not regress this when adding new typed errors.
        _ => Err(JmapMethodError {
            error_type: "unknownMethod".into(),
            description: Some(format!("Unknown method: {method}")),
        }
        .into()),
    }
}

/// GET /jmap/blob/{blob_id} — Download a blob.
///
/// `blob_id` can be:
///   - an `mp1_` part identifier bound to an account-owned item and message hash,
///   - a legacy per-account UUID (issued by `db::blob::store` when
///     pre-migration uploads / inbound delivery created the row), or
///   - a 64-character lowercase-hex CAS `BlobHash` (the post-
///     migration form returned by `Email/get` — see
///     `jmap/email.rs:record_to_jmap`).
///
/// Part IDs are resolved before UUIDs and raw hashes. Legacy aliases remain
/// account-scoped during migration; global CAS existence never authorises a read.
#[derive(serde::Deserialize)]
pub struct DownloadParams {
    name: Option<String>,
    accept: Option<String>,
}

pub async fn download(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Path((account, blob)): Path<(String, String)>,
    Query(params): Query<DownloadParams>,
) -> axum::response::Response {
    let Some(account_id) = auth::authenticate(&state.db, &headers).await else {
        return (StatusCode::UNAUTHORIZED, "unauthorized").into_response();
    };
    if account != account_id.to_string() {
        return (StatusCode::NOT_FOUND, "blob not found").into_response();
    }
    let response = blob_download(State(state), headers, Path(blob))
        .await
        .into_response();
    download_headers(response, params)
}

fn download_headers(
    mut response: axum::response::Response,
    params: DownloadParams,
) -> axum::response::Response {
    if response.status() != StatusCode::OK {
        return response;
    }
    attachment_headers(
        response.headers_mut(),
        params.name.as_deref().unwrap_or("download"),
        params.accept.as_deref(),
    );
    response
}

/// Nothing that people sent each other may open as a page of this server.
pub(crate) fn attachment_headers(headers: &mut HeaderMap, name: &str, mime: Option<&str>) {
    let mut disposition = String::from("attachment; filename*=UTF-8''");
    for byte in name.bytes() {
        if byte.is_ascii_alphanumeric() || b"-._~".contains(&byte) {
            disposition.push(char::from(byte));
        } else {
            disposition.push_str(&format!("%{byte:02X}"));
        }
    }
    let mime = mime
        .and_then(parse_media_type)
        .unwrap_or_else(|| HeaderValue::from_static("application/octet-stream"));
    headers.insert("content-type", mime);
    headers.insert(
        "content-disposition",
        disposition.parse().expect("ASCII RFC 5987 value"),
    );
    headers.insert(
        "x-content-type-options",
        axum::http::HeaderValue::from_static("nosniff"),
    );
    headers.insert(
        "content-security-policy",
        axum::http::HeaderValue::from_static("sandbox"),
    );
}

pub(crate) fn parse_media_type(value: &str) -> Option<HeaderValue> {
    fn token(b: u8) -> bool {
        b.is_ascii_alphanumeric() || b"!#$%&'*+-.^_`|~".contains(&b)
    }
    fn take_token(bytes: &mut &[u8]) -> bool {
        let n = bytes.iter().take_while(|b| token(**b)).count();
        *bytes = &bytes[n..];
        n != 0
    }
    let value = value.trim_end_matches([' ', '\t']);
    let mut bytes = value.as_bytes();
    if !take_token(&mut bytes) || !bytes.starts_with(b"/") {
        return None;
    }
    bytes = &bytes[1..];
    if !take_token(&mut bytes) {
        return None;
    }
    while !bytes.is_empty() {
        while bytes.starts_with(b" ") || bytes.starts_with(b"\t") {
            bytes = &bytes[1..];
        }
        if !bytes.starts_with(b";") {
            return None;
        }
        bytes = &bytes[1..];
        while bytes.starts_with(b" ") || bytes.starts_with(b"\t") {
            bytes = &bytes[1..];
        }
        if !take_token(&mut bytes) || !bytes.starts_with(b"=") {
            return None;
        }
        bytes = &bytes[1..];
        if bytes.starts_with(b"\"") {
            bytes = &bytes[1..];
            loop {
                let (&b, rest) = bytes.split_first()?;
                bytes = rest;
                if b == b'"' {
                    break;
                }
                if b == b'\\' {
                    let (&escaped, rest) = bytes.split_first()?;
                    if !(escaped == b'\t' || (32..=126).contains(&escaped)) {
                        return None;
                    }
                    bytes = rest;
                } else if !(b == b'\t' || (32..=126).contains(&b)) {
                    return None;
                }
            }
        } else if !take_token(&mut bytes) {
            return None;
        }
    }
    HeaderValue::from_str(value).ok()
}

pub async fn blob_download(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Path(blob_id): Path<String>,
) -> impl IntoResponse {
    let Some(account_id) = auth::authenticate(&state.db, &headers).await else {
        return (StatusCode::UNAUTHORIZED, "unauthorized").into_response();
    };

    if blob_id.starts_with("mp1_") {
        let Some(id) = crate::attachments::PartBlobId::parse(&blob_id) else {
            return (StatusCode::BAD_REQUEST, "invalid blob id").into_response();
        };
        let ms = state.mailstore.clone();
        return match tokio::task::spawn_blocking(move || {
            crate::attachments::download(&ms, account_id, &id)
        })
        .await
        {
            Ok(Ok((part, bytes))) => {
                let mut disposition = String::from("attachment; filename*=UTF-8''");
                for byte in part.name.as_deref().unwrap_or("part").bytes() {
                    if byte.is_ascii_alphanumeric() || b"-._~".contains(&byte) {
                        disposition.push(char::from(byte));
                    } else {
                        disposition.push_str(&format!("%{byte:02X}"));
                    }
                }
                let content_type =
                    axum::http::HeaderValue::from_str(&part.mime).unwrap_or_else(|_| {
                        axum::http::HeaderValue::from_static("application/octet-stream")
                    });
                (
                    StatusCode::OK,
                    [
                        (axum::http::header::CONTENT_TYPE, content_type),
                        (
                            axum::http::header::CONTENT_DISPOSITION,
                            axum::http::HeaderValue::from_str(&disposition)
                                .expect("ASCII RFC 5987 value"),
                        ),
                        (
                            axum::http::header::X_CONTENT_TYPE_OPTIONS,
                            axum::http::HeaderValue::from_static("nosniff"),
                        ),
                        (
                            axum::http::header::CONTENT_SECURITY_POLICY,
                            axum::http::HeaderValue::from_static("sandbox"),
                        ),
                    ],
                    bytes,
                )
                    .into_response()
            }
            Ok(Err(crate::attachments::Error::NotFound)) => {
                (StatusCode::NOT_FOUND, "blob not found").into_response()
            }
            Ok(Err(e @ crate::attachments::Error::TooLarge(_))) => {
                (StatusCode::PAYLOAD_TOO_LARGE, e.to_string()).into_response()
            }
            Ok(Err(e @ crate::attachments::Error::Unreadable(_))) => {
                tracing::warn!(error = %e, "part download failed");
                (StatusCode::INTERNAL_SERVER_ERROR, "unreadable: message").into_response()
            }
            Err(e) => {
                tracing::error!(error = %e, "part download worker failed");
                (StatusCode::INTERNAL_SERVER_ERROR, "internal error").into_response()
            }
        };
    }

    if let Ok(id) = blob_id.parse::<uuid::Uuid>() {
        // UUID can be either a post-Task-3.3a JMAP `BlobId` alias
        // (resolves through MailStore via `blob_refs`) or a legacy
        // `db::blob` UUID (pre-migration uploads / SMTP inbound that
        // still write the legacy row). Try the MailStore path first;
        // fall through to the legacy lookup only on "not found" so a
        // legitimate alias-existence row never leaks into the legacy
        // fallback. Both lookups are account-scoped, so foreign ids
        // surface as 404 from whichever branch ends up resolving.
        let ms = state.mailstore.clone();
        let alias_id = crate::mailstore::BlobId(id);
        let alias =
            tokio::task::spawn_blocking(move || ms.resolve_blob_ref(account_id, alias_id)).await;
        match alias {
            Ok(Ok(crate::mailstore::BlobRefLookup::Found(hash))) => {
                let mds = state.mailstore.mds().clone();
                let blob = tokio::task::spawn_blocking(move || mds.get_blob(&hash)).await;
                return match blob {
                    Ok(Ok(data)) => (
                        StatusCode::OK,
                        [("content-type", "application/octet-stream")],
                        data,
                    )
                        .into_response(),
                    Ok(Err(e)) => {
                        // CAS read failed even though the alias and
                        // CAS-existence check passed inside the same
                        // transaction. Treat as a transient read
                        // error rather than 404: the alias was
                        // legitimately minted, so a 500 is the right
                        // signal for ops to investigate.
                        tracing::error!(blob_id = %blob_id, error = %e, "alias-resolved CAS fetch failed");
                        (StatusCode::INTERNAL_SERVER_ERROR, "internal error").into_response()
                    }
                    Err(join_err) => {
                        tracing::error!(error = %join_err, "blob fetch task panicked");
                        (StatusCode::INTERNAL_SERVER_ERROR, "internal error").into_response()
                    }
                };
            }
            Ok(Ok(crate::mailstore::BlobRefLookup::NotFound)) => {
                // Alias row absent — fall through to the legacy
                // db::blob lookup. This is the only case where
                // legacy-fallback is correct.
            }
            Ok(Ok(crate::mailstore::BlobRefLookup::Dangling)) => {
                // Alias row exists but the underlying CAS bytes are
                // gone (staging GC, core MDS GC, or operator
                // surgery). The client got this BlobId from us, so
                // legacy fallback would be incorrect — surface as
                // a real 404.
                tracing::warn!(blob_id = %blob_id, "alias resolved but CAS blob is dangling");
                return (StatusCode::NOT_FOUND, "blob not found").into_response();
            }
            Ok(Err(e)) => {
                // Internal error (SQLite, malformed hex). Do NOT
                // fall through to legacy — a 500 is the right
                // signal for ops to investigate.
                tracing::error!(blob_id = %blob_id, error = %e, "alias resolve internal error");
                return (StatusCode::INTERNAL_SERVER_ERROR, "internal error").into_response();
            }
            Err(join_err) => {
                tracing::error!(error = %join_err, "alias resolve task panicked");
                return (StatusCode::INTERNAL_SERVER_ERROR, "internal error").into_response();
            }
        }

        // Legacy fallback: pre-migration `db::blob` UUID lookup.
        // Account-scoped: a row mismatch on `(id, account_id)` is
        // treated identically to "no such id" — both surface as 404
        // to avoid revealing whether someone else's blob exists.
        return match db::blob::load_for_account(&state.db.conn, &state.db.blob_dir, account_id, id)
            .await
        {
            Ok(Some(data)) => (
                StatusCode::OK,
                [("content-type", "application/octet-stream")],
                data,
            )
                .into_response(),
            Ok(None) => (StatusCode::NOT_FOUND, "blob not found").into_response(),
            Err(e) => {
                tracing::error!(error = %e, "legacy blob load failed");
                (StatusCode::INTERNAL_SERVER_ERROR, "internal error").into_response()
            }
        };
    }

    let Some(hash) = crate::mailstore::parse_hash(&blob_id) else {
        return (StatusCode::BAD_REQUEST, "invalid blob id").into_response();
    };

    // Prefer live mail / upload ownership in MDS. Old uploads retain an
    // account-scoped legacy fallback until the legacy store is retired.
    match hash_owned_by_account(&state.db, &state.mailstore, account_id, hash).await {
        Ok(true) => {}
        Ok(false) => return (StatusCode::NOT_FOUND, "blob not found").into_response(),
        Err(e) => {
            tracing::error!(error = %e, "CAS ownership lookup failed");
            return (StatusCode::INTERNAL_SERVER_ERROR, "internal error").into_response();
        }
    }

    let mds = state.mailstore.mds().clone();
    let blob = tokio::task::spawn_blocking(move || mds.get_blob(&hash)).await;
    match blob {
        Ok(Ok(data)) => (
            StatusCode::OK,
            [("content-type", "application/octet-stream")],
            data,
        )
            .into_response(),
        Ok(Err(e)) => {
            // mds `get_blob` returns an error when the CAS file is
            // missing OR on IO error. The two cases are not
            // currently distinguished in the error type; logging
            // surfaces the underlying string for ops, while the
            // client sees a uniform 404 to avoid leaking storage
            // shape. Tighten to 500 vs 404 once the mds error type
            // splits the two.
            tracing::warn!(blob_id = %blob_id, error = %e, "CAS blob fetch failed");
            (StatusCode::NOT_FOUND, "blob not found").into_response()
        }
        Err(join_err) => {
            tracing::error!(error = %join_err, "blob fetch task panicked");
            (StatusCode::INTERNAL_SERVER_ERROR, "internal error").into_response()
        }
    }
}

async fn hash_owned_by_account(
    db: &Db,
    mailstore: &Arc<SqliteMailStore>,
    account: i32,
    hash: mds::BlobHash,
) -> Result<bool> {
    let ms = mailstore.clone();
    if tokio::task::spawn_blocking(move || ms.owns_blob_hash(account, &hash)).await?? {
        return Ok(true);
    }
    db::blob::hash_owned_by_account(&db.conn, account, &mds::blob::hex(&hash)).await
}

/// POST /jmap/upload/{account_id} — Upload a blob.
///
/// Migrated to MailStore CAS in :
///   1. `mds.put_blob(&body)` writes the bytes content-addressed,
///      returning a `BlobHash`. Idempotent on hash.
///   2. `mailstore.create_blob_ref` mints a JMAP `BlobId` alias
///      backed by a temp item in the per-account
///      `__upload_staging__` container with `expires_at = now + 1h`
///      (per `mailstore::expiry` v1.1 §1).
///
/// Uploads no longer write the legacy store. Downloads authorise hashes
/// through live account-owned MDS items or valid upload aliases.
pub async fn blob_upload(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Path(_acct_id): Path<String>,
    body: axum::body::Bytes,
) -> impl IntoResponse {
    let Some(account_id) = auth::authenticate(&state.db, &headers).await else {
        return (
            StatusCode::UNAUTHORIZED,
            Json(serde_json::json!({"error": "unauthorized"})),
        )
            .into_response();
    };

    let size = body.len();

    // Step 1: write to MDS CAS (idempotent on hash). Sync API; spawn_blocking.
    let mds = state.mailstore.mds().clone();
    let bytes_for_mds = body.to_vec();
    let blob_hash = match tokio::task::spawn_blocking(move || mds.put_blob(&bytes_for_mds)).await {
        Ok(Ok(h)) => h,
        Ok(Err(e)) => {
            tracing::error!(error = %e, "blob upload: put_blob failed");
            return (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(serde_json::json!({"error": "upload failed"})),
            )
                .into_response();
        }
        Err(join_err) => {
            tracing::error!(error = %join_err, "blob upload: put_blob task panicked");
            return (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(serde_json::json!({"error": "upload failed"})),
            )
                .into_response();
        }
    };

    // Step 2: mint the JMAP `BlobId` alias under the upload-staging
    // container with a 1-hour TTL (v1.1 §1). The expiry sweep will
    // reap the alias if the client never references it from
    // `Email/set { create }` / `Email/import`.
    let ms = state.mailstore.clone();
    let hash_for_ref = blob_hash;
    let blob_id = match tokio::task::spawn_blocking(move || {
        let expires_at = datetime::Utc::now().timestamp() + 3600;
        ms.create_blob_ref(account_id, hash_for_ref, size as u64, expires_at)
    })
    .await
    {
        Ok(Ok(id)) => id,
        Ok(Err(e)) => {
            tracing::error!(error = %e, "blob upload: create_blob_ref failed");
            return (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(serde_json::json!({"error": "upload failed"})),
            )
                .into_response();
        }
        Err(join_err) => {
            tracing::error!(error = %join_err, "blob upload: create_blob_ref task panicked");
            return (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(serde_json::json!({"error": "upload failed"})),
            )
                .into_response();
        }
    };

    let resp = serde_json::json!({
        "accountId": account_id.to_string(),
        "blobId": blob_id.to_string(),
        "type": "application/octet-stream",
        "size": size,
    });
    (StatusCode::CREATED, Json(resp)).into_response()
}

/// EventSource query parameters (RFC 8620 §7.3).
#[derive(Debug, serde::Deserialize)]
pub struct EventSourceParams {
    /// Comma-separated list of "TypeName" to listen for, or "*" for all.
    pub types: Option<String>,
    /// If true, close the connection after the next event.
    #[serde(rename = "closeafter")]
    pub close_after: Option<String>,
    /// Client-requested ping interval in seconds.
    #[serde(default, deserialize_with = "empty_ping_is_absent")]
    pub ping: Option<u64>,
}

fn empty_ping_is_absent<'de, D: serde::Deserializer<'de>>(
    deserializer: D,
) -> Result<Option<u64>, D::Error> {
    use serde::Deserialize;
    let value = Option::<String>::deserialize(deserializer)?;
    value
        .filter(|v| !v.is_empty())
        .map(|v| v.parse().map_err(serde::de::Error::custom))
        .transpose()
}

/// GET /jmap/eventsource — Server-Sent Events for state changes (RFC 8620 §7.3).
pub async fn eventsource(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Query(params): Query<EventSourceParams>,
) -> impl IntoResponse {
    let Some(account_id) = auth::authenticate(&state.db, &headers).await else {
        return (StatusCode::UNAUTHORIZED, "unauthorized").into_response();
    };
    let close_after_state = params.close_after.as_deref() == Some("state");
    let ping_secs = ping_interval(params.ping);
    let type_filter = push_filter(params.types.as_deref());
    let wants_chat = wants_chat(type_filter.as_deref());
    let credential = if wants_chat {
        let credential =
            StreamCredential::new(auth::tokens::bearer(&headers).map(auth::tokens::hash_token));
        if !credential.valid(&state.db, account_id).await {
            return (StatusCode::UNAUTHORIZED, "unauthorized").into_response();
        }
        Some(credential)
    } else {
        None
    };
    state.jmap_activity.touch(account_id);
    let Some(rx) = state.state_tx.subscribe_types(account_id, wants_chat) else {
        return (
            StatusCode::TOO_MANY_REQUESTS,
            [(axum::http::header::CONTENT_TYPE, "application/problem+json")],
            Json(serde_json::json!({"type":"urn:ietf:params:jmap:error:limit", "status":429, "limit":"streams"})),
        ).into_response();
    };
    Sse::new(authenticated_state_stream(
        state,
        account_id,
        rx,
        type_filter,
        ping_secs,
        close_after_state,
        credential,
    ))
    .into_response()
}

struct StreamCredential {
    token: Option<String>,
}

#[cfg(test)]
thread_local! {
    static STREAM_AUTH_CHECKS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

impl StreamCredential {
    fn new(token: Option<String>) -> Self {
        Self { token }
    }

    async fn valid(&self, db: &Db, account: i32) -> bool {
        #[cfg(test)]
        STREAM_AUTH_CHECKS.with(|checks| checks.set(checks.get() + 1));
        let conn = db.conn.clone();
        let token = self.token.clone();
        tokio::task::spawn_blocking(move || {
            let Ok(db) = conn.lock() else { return false };
            db.query_row(
                "SELECT EXISTS(SELECT 1 FROM accounts a WHERE a.id=?1 AND substr(a.password,1,1)<>'!'
                   AND (?2 IS NULL OR EXISTS(
                     SELECT 1 FROM account_tokens t WHERE t.token_hash=?2 AND t.account_id=a.id
                       AND t.revoked_at IS NULL AND t.expires_at>datetime('now')
                   )))",
                rusqlite::params![account,token], |row| row.get::<_,bool>(0),
            ).unwrap_or(false)
        }).await.unwrap_or(false)
    }
}

const STREAM_AUTH_INTERVAL: std::time::Duration = std::time::Duration::from_secs(1);

async fn refresh_stream_credential(
    credential: Option<&StreamCredential>,
    db: &Db,
    account: i32,
    next_check: &mut tokio::time::Instant,
) -> bool {
    if let Some(credential) = credential {
        if tokio::time::Instant::now() >= *next_check {
            let valid = credential.valid(db, account).await;
            // Counted from the answer, or slow checks would leave no time to
            // deliver anything between them.
            *next_check = tokio::time::Instant::now() + STREAM_AUTH_INTERVAL;
            return valid;
        }
    }
    true
}

/// Drop logging covers normal EOF, a disconnected client and an unpolled body.
struct StreamHistory {
    account: i32,
    types: Option<Vec<String>>,
    ping: u64,
    opened: std::time::Instant,
    events: u64,
    pings: u64,
    reason: &'static str,
}

fn ping_interval(requested: Option<u64>) -> u64 {
    match requested {
        None | Some(0) => 0,
        Some(n) => n.clamp(30, 300),
    }
}

const PUSH_TYPES: &[&str] = &[
    "Email",
    "Mailbox",
    "EmailDelivery",
    "Calendar",
    "CalendarEvent",
    "Alarm",
    "AddressBook",
    "ContactCard",
    "Contact",
    "Identity",
    "EmailSubmission",
    "VacationResponse",
];

fn push_type(kind: &str) -> bool {
    PUSH_TYPES.contains(&kind)
}

fn wants_chat(types: Option<&[String]>) -> bool {
    types.is_some_and(|types| types.iter().any(|kind| kind == "Chat"))
}

fn push_filter(requested: Option<&str>) -> Option<Vec<String>> {
    requested.filter(|types| *types != "*").map(|types| {
        let mut known = Vec::new();
        for kind in types.split(',').map(str::trim) {
            if (push_type(kind) || kind == "Chat") && !known.iter().any(|s| s == kind) {
                known.push(kind.to_owned());
                if known.len() == PUSH_TYPES.len() + 1 {
                    break;
                }
            }
        }
        known
    })
}
impl Drop for StreamHistory {
    fn drop(&mut self) {
        tracing::debug!(account_id = self.account, types = ?self.types, ping = self.ping,
            duration_ms = self.opened.elapsed().as_millis() as u64, events_sent = self.events,
            pings_sent = self.pings, reason = self.reason,
            "JMAP EventSource closed");
    }
}

#[cfg(test)]
fn state_stream(
    state: Arc<AppState>,
    account_id: i32,
    rx: tokio::sync::broadcast::Receiver<StateChange>,
    type_filter: Option<Vec<String>>,
    ping_secs: u64,
    close_after_state: bool,
) -> impl tokio_stream::Stream<Item = Result<Event, std::convert::Infallible>> {
    authenticated_state_stream(
        state,
        account_id,
        rx,
        type_filter,
        ping_secs,
        close_after_state,
        None,
    )
}

fn authenticated_state_stream(
    state: Arc<AppState>,
    account_id: i32,
    mut rx: tokio::sync::broadcast::Receiver<StateChange>,
    type_filter: Option<Vec<String>>,
    ping_secs: u64,
    close_after_state: bool,
    credential: Option<StreamCredential>,
) -> impl tokio_stream::Stream<Item = Result<Event, std::convert::Infallible>> {
    tracing::debug!(account_id, types = ?type_filter, ping = ping_secs, "JMAP EventSource opened");
    let mut history = StreamHistory {
        account: account_id,
        types: type_filter,
        ping: ping_secs,
        opened: std::time::Instant::now(),
        events: 0,
        pings: 0,
        reason: "closed",
    };
    let mut auth_at = tokio::time::Instant::now() + STREAM_AUTH_INTERVAL;
    async_stream::stream! {
        let wants_chat = wants_chat(history.types.as_deref());
        let mut pending = HashMap::<String, String>::new();
        let mut delivery_refresh_requested = false;
        let mut deadline = None;
        let mut sequence = 0u64;
        let mut delivery_high_water = 0u64;
        let mut ping_at = tokio::time::Instant::now() + std::time::Duration::from_secs(ping_secs);
        'stream: loop {
            let far = tokio::time::Instant::now() + std::time::Duration::from_secs(86400);
            tokio::select! {
                // Flush cannot be starved by a busy producer.
                biased;
                _ = tokio::time::sleep_until(auth_at), if credential.is_some() => {
                    if !refresh_stream_credential(credential.as_ref(),&state.db,account_id,&mut auth_at).await {
                        history.reason = "auth_ended";
                        break;
                    }
                }
                _ = tokio::time::sleep_until(deadline.unwrap_or(far)), if deadline.is_some() => {
                    deadline = None;
                    let refresh_delivery = std::mem::take(&mut delivery_refresh_requested);
                    pending.retain(|kind, _| history.types.as_ref().is_none_or(|types| types.contains(kind)));
                    if pending.is_empty() { continue; }
                    let refresh_delivery = refresh_delivery || pending.get("EmailDelivery").is_some_and(String::is_empty);
                    if pending.contains_key("Email") || pending.contains_key("Mailbox") || refresh_delivery {
                        // Same state sources as /get and /changes; refresh after
                        // coalescing so out-of-order post-commit senders cannot regress.
                        let ms = state.mailstore.clone();
                        let read_email = pending.contains_key("Email") || refresh_delivery;
                        let read_mailbox = pending.contains_key("Mailbox");
                        match tokio::task::spawn_blocking(move || {
                            Ok::<_, anyhow::Error>((
                                if read_email { Some(ms.email_state(account_id)?) } else { None },
                                if read_mailbox { Some(ms.mailbox_state(account_id)?) } else { None },
                            ))
                        }).await {
                            Ok(Ok((email, mailbox))) => {
                                if let Some(email) = email {
                                    if pending.contains_key("Email") { pending.insert("Email".into(), email.to_string()); }
                                    if refresh_delivery { pending.insert("EmailDelivery".into(), email.to_string()); }
                                }
                                if let Some(mailbox) = mailbox { pending.insert("Mailbox".into(), mailbox); }
                            }
                            error => {
                                history.reason = "state_read";
                                tracing::warn!(account_id, reason = "state_read", ?error, "EventSource mail state read failed");
                                break 'stream;
                            }
                        }
                    }
                    for &kind in PUSH_TYPES {
                        if matches!(kind, "Email" | "Mailbox" | "EmailDelivery") || !pending.contains_key(kind) { continue; }
                        match db::changelog::current_state(&state.db.conn, account_id, kind).await {
                            Ok(current) => { pending.insert(kind.into(), current); }
                            Err(error) => {
                                history.reason = "state_read";
                                tracing::warn!(account_id, reason = "state_read", object_type = kind, %error, "EventSource legacy state read failed");
                                break 'stream;
                            }
                        }
                    }
                    if pending.contains_key("Chat") {
                        let ms = state.mailstore.clone();
                        match tokio::task::spawn_blocking(move || ms.item_chat_state(account_id)).await {
                            Ok(Ok(current)) => { pending.insert("Chat".into(), current.to_string()); }
                            error => {
                                history.reason = "state_read";
                                tracing::warn!(account_id, ?error, "EventSource chat state read failed");
                                break 'stream;
                            }
                        }
                    }
                    if let Some(delivery) = pending.get("EmailDelivery") {
                        let value = delivery.parse::<u64>().unwrap_or(0);
                        if value <= delivery_high_water { pending.remove("EmailDelivery"); }
                        else { delivery_high_water = value; }
                    }
                    if pending.is_empty() { continue; }
                    if !refresh_stream_credential(credential.as_ref(),&state.db,account_id,&mut auth_at).await {
                        history.reason = "auth_ended";
                        break;
                    }
                    sequence += 1;
                    let data = serde_json::json!({
                        "@type": "StateChange", "changed": {account_id.to_string(): pending}
                    });
                    pending.clear();
                    history.events += 1;
                    ping_at = tokio::time::Instant::now() + std::time::Duration::from_secs(ping_secs);
                    yield Ok(Event::default().event("state")
                        .id(format!("{account_id}-{sequence}")).data(data.to_string()));
                    if close_after_state { break; }
                }
                _ = tokio::time::sleep_until(ping_at), if ping_secs != 0 => {
                    if !refresh_stream_credential(credential.as_ref(),&state.db,account_id,&mut auth_at).await {
                        history.reason = "auth_ended";
                        break;
                    }
                    history.pings += 1;
                    ping_at = tokio::time::Instant::now() + std::time::Duration::from_secs(ping_secs);
                    yield Ok(Event::default().event("ping").data(serde_json::json!({"interval": ping_secs}).to_string()));
                }
                result = rx.recv() => {
                    match result {
                        Ok(change) if change.account_id == account_id => {
                            if wants_chat {
                                for chat in change.chat {
                                    if !refresh_stream_credential(credential.as_ref(),&state.db,account_id,&mut auth_at).await {
                                        history.reason = "auth_ended";
                                        break 'stream;
                                    }
                                    history.events += 1;
                                    ping_at = tokio::time::Instant::now() + std::time::Duration::from_secs(ping_secs);
                                    yield Ok(Event::default().event("chat").data(serde_json::to_string(&chat).expect("serializable chat event")));
                                }
                            }
                            for (kind, new_state) in change.changed {
                            if kind == "Chat" {
                                if !wants_chat { continue; }
                            } else if !push_type(&kind) || wants_chat && change.only_chat { continue; }
                            if history.types.as_ref().is_some_and(|types| !types.contains(&kind)) { continue; }
                            // EmailDelivery is a monotonic email-state token from
                            // new-item commits only; moves/flags never add it.
                            let entry = pending.entry(kind.clone()).or_default();
                            if kind == "EmailDelivery" && new_state.is_empty() {
                                delivery_refresh_requested = true;
                            }
                            if kind != "EmailDelivery"
                                || (!new_state.is_empty() && new_state.parse::<u64>().unwrap_or(0) > entry.parse::<u64>().unwrap_or(0))
                            { *entry = new_state; }
                            deadline.get_or_insert_with(|| tokio::time::Instant::now() + std::time::Duration::from_millis(250));
                            }
                        }
                        Ok(_) => {}
                        Err(tokio::sync::broadcast::error::RecvError::Lagged(n)) => {
                            tracing::warn!(account_id, skipped = n, "EventSource client lagged");
                            // Lost delivery notifications cannot be reconstructed
                            // from Email state. Reconnecting lets the client resync.
                            pending.clear();
                            let _ = std::mem::take(&mut delivery_refresh_requested);
                            history.reason = "lagged";
                            break;
                        }
                        Err(_) => break,
                    }
                }
            }
        }
        drop(history);
    }
}

#[cfg(test)]
mod push_tests {
    use super::*;
    use tokio_stream::StreamExt;

    pub(in crate::jmap) fn stream_account(state: &AppState, email: &str) -> i32 {
        state
            .db
            .conn
            .lock()
            .unwrap()
            .query_row(
                "INSERT INTO accounts(email,password) VALUES(?1,?2) RETURNING id",
                rusqlite::params![email, bcrypt::hash("stream-test", 4).unwrap()],
                |r| r.get(0),
            )
            .unwrap()
    }

    async fn wire_event(event: Event) -> String {
        let one = tokio_stream::once(Ok::<_, std::convert::Infallible>(event));
        let bytes = axum::body::to_bytes(Sse::new(one).into_response().into_body(), 8192)
            .await
            .unwrap();
        String::from_utf8(bytes.to_vec()).unwrap()
    }

    async fn next_wire<S>(stream: &mut std::pin::Pin<&mut S>) -> String
    where
        S: tokio_stream::Stream<Item = Result<Event, std::convert::Infallible>>,
    {
        wire_event(
            tokio::time::timeout(std::time::Duration::from_secs(3), stream.next())
                .await
                .unwrap()
                .unwrap()
                .unwrap(),
        )
        .await
    }

    fn event_json(wire: &str) -> serde_json::Value {
        serde_json::from_str(
            wire.lines()
                .find_map(|line| line.strip_prefix("data: "))
                .unwrap(),
        )
        .unwrap()
    }

    #[tokio::test]
    async fn chat_review_session_keeps_read_access_without_api_group_reads() {
        use ::props::{
            record::{Actor, RecordKey, Version},
            runtime::SetOpts,
            store::{MergeMode, StoreError},
            value::PropValue,
        };
        use serde_json::json;

        let (_dir, built) = push_test_runtime().await;
        let state = built.app_state;
        let account = stream_account(&state, "sender@example.com");
        stream_account(&state, "recipient@example.com");
        let token = "test-session-token";
        db::token::insert(
            &state.db.conn,
            account,
            &auth::tokens::hash_token(token),
            None,
            120,
        )
        .await
        .unwrap();
        let mut headers = HeaderMap::new();
        headers.insert("authorization", format!("Bearer {token}").parse().unwrap());
        async fn body(response: axum::response::Response) -> serde_json::Value {
            assert_eq!(response.status(), StatusCode::OK);
            let bytes = axum::body::to_bytes(response.into_body(), 16_384)
                .await
                .unwrap();
            serde_json::from_slice(&bytes).unwrap()
        }
        let document = body(
            session(State(state.clone()), headers.clone())
                .await
                .into_response(),
        )
        .await;
        assert_eq!(
            document["capabilities"][chat::PROPERTY],
            json!({"version":1})
        );
        assert_eq!(
            document["accounts"][account.to_string()]["accountCapabilities"][chat::PROPERTY],
            json!({"maySend":true,"groupMembers":6,"people":true})
        );

        chat::create(
            &state.db,
            &state.mailstore,
            &state.domains_runtime,
            account,
            &json!({(chat::PROPERTY):{
                "to":"recipient@example.com","lineId":uuid::Uuid::new_v4(),"text":"old line"
            }}),
        )
        .await
        .unwrap();
        let domains = &state.domains_runtime;
        let mut config = crate::props::domains::defaults_value("example.com");
        if let PropValue::Object(values) = &mut config {
            values.insert("chat_group".into(), PropValue::String(String::new()));
        }
        let key = RecordKey::collection(crate::props::domains::namespace_name(), "example.com");
        let version = match domains.store().get(&key).await {
            Ok(snapshot) => snapshot.value.version,
            Err(StoreError::NotFound) => Version::zero(),
            Err(error) => panic!("read test domain: {error}"),
        };
        domains
            .set(
                key,
                config,
                SetOpts {
                    expected_version: Some(version),
                    merge: MergeMode::Replace,
                    actor: Actor::service("chat-tests").unwrap(),
                    cause: None,
                    ts_ms: 0,
                },
            )
            .await
            .unwrap();
        let disabled = body(
            session(State(state.clone()), headers.clone())
                .await
                .into_response(),
        )
        .await;
        assert_eq!(
            disabled["capabilities"][chat::PROPERTY],
            json!({"version":1})
        );
        assert_eq!(
            disabled["accounts"][account.to_string()]["accountCapabilities"][chat::PROPERTY],
            json!({"maySend":false,"groupMembers":6,"people":true})
        );
        // The state covers the group size, so a client sees an upgrade, but not `maySend`.
        assert_eq!(disabled["state"], document["state"]);
        let mut visible = json!([
            disabled["username"],
            disabled["accounts"],
            disabled["capabilities"]
        ]);
        visible.sort_all_objects();
        let hash = blake3::hash(visible.to_string().as_bytes()).to_hex();
        assert_eq!(disabled["state"], hash.as_str());
        for using_chat in [false, true] {
            let using = if using_chat {
                vec![CAPABILITY_CORE.into(), chat::PROPERTY.into()]
            } else {
                vec![CAPABILITY_CORE.into()]
            };
            chat::GROUP_READS.with(|reads| reads.set(0));
            let response = body(
                api(
                    State(state.clone()),
                    headers.clone(),
                    Json(JmapRequest {
                        using,
                        method_calls: vec![
                            MethodCall("Chat/get".into(), json!({"ids":null}), "chat".into()),
                            MethodCall(
                                "Email/query".into(),
                                json!({(chat::PROPERTY):{"show":"chats"}}),
                                "mixed".into(),
                            ),
                            MethodCall("Email/query".into(), json!({}), "plain".into()),
                        ],
                        created_ids: None,
                    }),
                )
                .await
                .into_response(),
            )
            .await;
            let calls = &response["methodResponses"];
            assert_eq!(response["sessionState"], disabled["state"]);
            if using_chat {
                assert_eq!(calls[0][0], "Chat/get");
                assert_eq!(calls[0][1]["list"].as_array().unwrap().len(), 1);
                assert_eq!(calls[1][1]["total"], 1);
            } else {
                assert_eq!(calls[0][1]["type"], "unknownMethod");
                assert_eq!(calls[1][1]["type"], "invalidArguments");
                chat::GROUP_READS.with(|reads| assert_eq!(reads.get(), 0));
            }
            assert!(calls[2][1].get(chat::PROPERTY).is_none());
        }
        assert_eq!(disabled["state"], document["state"]);

        // While old mail is being indexed `people` is not offered. The state says so, in the
        // session and in every answer, so a client reads the session again when it is done.
        state
            .mailstore
            .mds()
            .with_set_tx(&crate::mailstore::account_id_to_setid(account), |tx| {
                tx.tx()
                    .execute(
                        "DELETE FROM schema_meta WHERE key='mail_addresses_ready'",
                        [],
                    )
                    .unwrap();
                Ok(())
            })
            .unwrap();
        let indexing = body(
            session(State(state.clone()), headers.clone())
                .await
                .into_response(),
        )
        .await;
        assert_eq!(
            indexing["accounts"][account.to_string()]["accountCapabilities"][chat::PROPERTY],
            json!({"maySend":false,"groupMembers":6})
        );
        assert_ne!(indexing["state"], disabled["state"]);
        let response = body(
            api(
                State(state.clone()),
                headers.clone(),
                Json(JmapRequest {
                    using: vec![CAPABILITY_CORE.into()],
                    method_calls: vec![],
                    created_ids: None,
                }),
            )
            .await
            .into_response(),
        )
        .await;
        assert_eq!(response["sessionState"], indexing["state"]);
    }

    #[tokio::test]
    async fn chat_review_stream_checks_once_per_second_even_during_a_burst() {
        let (_dir, built) = push_test_runtime().await;
        let state = built.app_state;
        let account = stream_account(&state, "burst@example.com");
        let hash = auth::tokens::hash_token("test-burst-token");
        db::token::insert(&state.db.conn, account, &hash, None, 120)
            .await
            .unwrap();
        STREAM_AUTH_CHECKS.with(|checks| checks.set(0));
        let credential = StreamCredential::new(Some(hash.clone()));
        assert!(credential.valid(&state.db, account).await);
        tokio::time::pause();
        let feed = authenticated_state_stream(
            state.clone(),
            account,
            state.state_tx.subscribe_types(account, true).unwrap(),
            push_filter(Some("Chat")),
            0,
            false,
            Some(credential),
        );
        tokio::pin!(feed);
        let send = |seq| {
            state
                .state_tx
                .send(StateChange {
                    account_id: account,
                    changed: HashMap::new(),
                    only_chat: true,
                    chat: vec![crate::mailstore::chat::ChatEvent {
                        account_id: account.to_string(),
                        chat_id: "test".into(),
                        seq,
                        what: "line",
                        notify: false,
                    }],
                })
                .unwrap();
        };
        for seq in 1..=20 {
            send(seq);
            assert_eq!(event_json(&next_wire(&mut feed).await)["seq"], seq);
        }
        STREAM_AUTH_CHECKS.with(|checks| assert_eq!(checks.get(), 1));
        assert!(db::token::revoke(&state.db.conn, &hash).await.unwrap());
        send(21);
        send(22);
        assert_eq!(event_json(&next_wire(&mut feed).await)["seq"], 21);
        tokio::time::advance(std::time::Duration::from_secs(1)).await;
        assert!(feed.next().await.is_none());
        STREAM_AUTH_CHECKS.with(|checks| assert_eq!(checks.get(), 2));
    }

    #[tokio::test]
    async fn chat_review_a_slow_check_keeps_a_valid_stream() {
        let (_dir, built) = push_test_runtime().await;
        let state = built.app_state;
        let account = stream_account(&state, "slow@example.com");
        let hash = auth::tokens::hash_token("test-slow-token");
        db::token::insert(&state.db.conn, account, &hash, None, 120)
            .await
            .unwrap();
        let credential = StreamCredential::new(Some(hash));
        let (held, is_held) = std::sync::mpsc::channel();
        let (free, freed) = std::sync::mpsc::channel::<()>();
        let conn = state.db.conn.clone();
        let busy = std::thread::spawn(move || {
            let _conn = conn.lock().unwrap();
            held.send(()).unwrap();
            freed.recv().unwrap();
        });
        is_held.recv().unwrap();

        tokio::time::pause();
        let mut due = tokio::time::Instant::now();
        {
            let check = refresh_stream_credential(Some(&credential), &state.db, account, &mut due);
            tokio::pin!(check);
            tokio::select! {
                biased;
                _ = &mut check => panic!("the accounts database was held"),
                _ = std::future::ready(()) => {}
            }
            tokio::time::advance(STREAM_AUTH_INTERVAL * 2).await;
            free.send(()).unwrap();
            assert!(check.await);
        }
        busy.join().unwrap();
        assert!(due >= tokio::time::Instant::now() + STREAM_AUTH_INTERVAL);
    }

    #[tokio::test]
    async fn chat_stream_fans_out_and_keeps_legacy_state_for_mixed_commits() {
        use crate::mailstore::{EmailImport, ListOpts, MailboxRole};
        use mds::{ContainerAttrs, Flags, ItemId, Tags};
        use serde_json::json;
        use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
        let (_dir, built) = push_test_runtime().await;
        let state = built.app_state.clone();
        let sender = stream_account(&state, "sender@example.com");
        let receiver = stream_account(&state, "receiver@example.com");
        let open = |account, types| {
            let types = push_filter(Some(types));
            let rx = state
                .state_tx
                .subscribe_types(account, wants_chat(types.as_deref()))
                .unwrap();
            state_stream(state.clone(), account, rx, types, 0, false)
        };
        let own = open(sender, "Chat,Email,Mailbox,EmailDelivery");
        let own_other = open(sender, "Chat");
        let peer = open(receiver, "Chat,Email,Mailbox,EmailDelivery");
        let peer_other = open(receiver, "Chat");
        let legacy = open(receiver, "*");
        tokio::pin!(own, own_other, peer, peer_other, legacy);

        let line = chat::create(&state.db,&state.mailstore,&state.domains_runtime,sender,
            &json!({(chat::PROPERTY):{"to":"receiver@example.com","lineId":uuid::Uuid::new_v4(),"text":"live"}}),
        ).await.unwrap();
        for (mut stream, account, notify) in [
            (own.as_mut(), sender, false),
            (own_other.as_mut(), sender, false),
            (peer.as_mut(), receiver, true),
            (peer_other.as_mut(), receiver, true),
        ] {
            let wire = next_wire(&mut stream).await;
            assert!(wire.starts_with("event: chat\n"));
            assert_eq!(
                event_json(&wire),
                json!({"accountId":account.to_string(),"chatId":line["chatId"],"seq":1,"what":"line","notify":notify})
            );
        }
        assert_eq!(event_json(&next_wire(&mut own).await)["what"], "state");
        assert_eq!(
            event_json(&next_wire(&mut own_other).await)["what"],
            "state"
        );
        let wire = next_wire(&mut legacy).await;
        assert!(wire.starts_with("event: state\n"));
        let changed = &event_json(&wire)["changed"][receiver.to_string()];
        assert_eq!(changed.as_object().unwrap().len(), 3);
        for kind in ["Email", "Mailbox", "EmailDelivery"] {
            assert!(changed[kind].is_string());
        }
        let wire = next_wire(&mut peer).await;
        assert!(wire.starts_with("event: state\n"));
        let frame = event_json(&wire);
        let changed = frame["changed"][receiver.to_string()].as_object().unwrap();
        assert_eq!(changed.len(), 1);
        assert_eq!(
            changed["Chat"],
            state
                .mailstore
                .item_chat_state(receiver)
                .unwrap()
                .to_string()
        );

        let store = &state.mailstore;
        let chat_box = store
            .list_mailboxes(receiver)
            .unwrap()
            .into_iter()
            .find(|b| b.name == "Chat")
            .unwrap()
            .id;
        let trash = store
            .create_mailbox(
                receiver,
                "Trash",
                None,
                ContainerAttrs {
                    special_use: Some(MailboxRole::Trash.as_special_use().into()),
                    subscribed: false,
                    extra: json!({}),
                },
            )
            .unwrap();
        let (client, server) = tokio::io::duplex(16 * 1024);
        let db = state.db.clone();
        let imap_store: Arc<dyn MailStore> = store.clone();
        let server = tokio::spawn(crate::imap::session::handle_connection(
            server,
            "127.0.0.1:0".parse().unwrap(),
            None,
            Arc::new(crate::imap::ImapConfig::default()),
            db,
            imap_store,
            crate::imap::session::AccountSlots::new(),
            "example.com".into(),
        ));
        let (read, mut write) = tokio::io::split(client);
        let mut read = BufReader::new(read).lines();
        assert!(read.next_line().await.unwrap().is_some());
        for (tag, command) in [
            ("a", "LOGIN receiver@example.com stream-test"),
            ("b", "SELECT Chat"),
            ("c", "MOVE 1 Trash"),
        ] {
            write
                .write_all(format!("{tag} {command}\r\n").as_bytes())
                .await
                .unwrap();
            loop {
                let response = read.next_line().await.unwrap().unwrap();
                if response.starts_with(&format!("{tag} ")) {
                    assert!(response.starts_with(&format!("{tag} OK")), "{response}");
                    break;
                }
            }
        }
        drop(write);
        drop(read);
        server.await.unwrap().unwrap();
        let moved = event_json(&next_wire(&mut peer_other).await);
        assert_eq!(moved["what"], "line");
        assert_eq!(moved["notify"], false);
        let marked = store
            .list_emails_in_mailbox(receiver, trash, ListOpts::default())
            .unwrap()[0]
            .id;
        assert_eq!(event_json(&next_wire(&mut peer).await)["what"], "line");

        let raw = b"From: sender@example.com\r\nTo: receiver@example.com\r\nSubject: ordinary\r\n\r\nmail";
        let message = mail_parser::MessageParser::default().parse(raw).unwrap();
        let blob = store.put_blob(raw).unwrap();
        let ordinary = store
            .append_emails(
                receiver,
                trash,
                vec![EmailImport {
                    blob,
                    envelope: email::build_envelope(&message),
                    in_reply_to: Vec::new(),
                    flags: Flags(0),
                    tags: Tags::new(),
                    received_at: 0,
                }],
            )
            .unwrap()[0]
            .0;
        let mixed = open(receiver, "Chat,Email,Mailbox,EmailDelivery");
        tokio::pin!(mixed);
        assert_eq!(
            store
                .expunge_memberships(receiver, trash, &[marked, ordinary])
                .unwrap(),
            2
        );
        assert_eq!(event_json(&next_wire(&mut mixed).await)["what"], "line");
        let state_only = next_wire(&mut mixed).await;
        assert!(state_only.starts_with("event: state\n"));
        let state_only = event_json(&state_only);
        assert!(state_only["changed"][receiver.to_string()]["Email"].is_string());
        assert!(state_only["changed"][receiver.to_string()]["Mailbox"].is_string());
        assert!(!store.is_chat_item(receiver, ItemId(marked.0)).unwrap());
        assert!(
            store
                .list_emails_in_mailbox(receiver, chat_box, ListOpts::default())
                .unwrap()
                .is_empty()
        );
    }

    #[tokio::test]
    async fn chat_stream_closes_when_reader_falls_behind() {
        let (_dir, built) = push_test_runtime().await;
        let state = built.app_state;
        let account = stream_account(&state, "slow@example.com");
        let channels = StateChannels::with_capacity(2);
        let rx = channels.subscribe_types(account, true).unwrap();
        let reader = state_stream(state, account, rx, push_filter(Some("Chat")), 0, false);
        tokio::pin!(reader);
        for seq in 1..=4 {
            channels
                .send(StateChange {
                    account_id: account,
                    changed: HashMap::new(),
                    only_chat: true,
                    chat: vec![crate::mailstore::chat::ChatEvent {
                        account_id: account.to_string(),
                        chat_id: "test".into(),
                        seq,
                        what: "line",
                        notify: true,
                    }],
                })
                .unwrap();
        }
        assert!(reader.next().await.is_none());
    }

    #[tokio::test]
    async fn eventsource_closes_revoked_expired_locked_and_removed_sessions() {
        use std::time::Duration;
        let (_dir, built) = push_test_runtime().await;
        let state = built.app_state.clone();
        let mut streams = Vec::new();
        for name in ["revoked", "expired", "locked", "removed"] {
            let id = stream_account(&state, &format!("{name}@example.com"));
            let token = format!("test-token-{name}");
            let hash = auth::tokens::hash_token(&token);
            db::token::insert(&state.db.conn, id, &hash, None, 120)
                .await
                .unwrap();
            let mut headers = HeaderMap::new();
            headers.insert("authorization", format!("Bearer {token}").parse().unwrap());
            let response = eventsource(
                State(state.clone()),
                headers.clone(),
                Query(EventSourceParams {
                    types: Some("Chat".into()),
                    close_after: None,
                    ping: Some(30),
                }),
            )
            .await
            .into_response();
            assert_eq!(response.status(), StatusCode::OK);
            match name {
                "revoked" => {
                    assert_eq!(
                        auth::tokens::revoke(State(state.clone()), headers)
                            .await
                            .into_response()
                            .status(),
                        StatusCode::NO_CONTENT
                    );
                }
                "expired" => {
                    state.db.conn.lock().unwrap().execute(
                    "UPDATE account_tokens SET expires_at=datetime('now','-1 seconds') WHERE token_hash=?1",[hash]).unwrap();
                }
                "locked" => {
                    state
                        .db
                        .conn
                        .lock()
                        .unwrap()
                        .execute(
                            "UPDATE accounts SET password='!'||password WHERE id=?1",
                            [id],
                        )
                        .unwrap();
                }
                "removed" => {
                    state
                        .db
                        .conn
                        .lock()
                        .unwrap()
                        .execute("DELETE FROM accounts WHERE id=?1", [id])
                        .unwrap();
                }
                _ => unreachable!(),
            }
            streams.push((name, response.into_body().into_data_stream()));
        }
        let readers: Vec<_> = streams
            .into_iter()
            .map(|(name, mut stream)| {
                tokio::spawn(async move {
                    assert!(
                        tokio::time::timeout(Duration::from_secs(3), stream.next())
                            .await
                            .unwrap()
                            .is_none(),
                        "{name}"
                    );
                })
            })
            .collect();
        for reader in readers {
            reader.await.unwrap();
        }
    }

    #[tokio::test]
    #[ignore = "optimised mixed-list and live delivery timing fixture"]
    async fn chat_list_lines_search_and_commit_event_timings() {
        use crate::mailstore::chat::{Chat, LAST_CHAT_COMMIT, create_schema};
        use crate::mailstore::{EmailImport, account_id_to_setid};
        use mds::{ContainerAttrs, Flags, Tags};
        use serde_json::json;
        use std::time::Instant;

        let (_dir, built) = push_test_runtime().await;
        let state = built.app_state;
        let store = &state.mailstore;
        let account = stream_account(&state, "reader@example.com");
        let empty = |special_use: Option<&str>| ContainerAttrs {
            special_use: special_use.map(str::to_owned),
            subscribed: false,
            extra: json!({}),
        };
        let inbox = store
            .create_mailbox(account, "Inbox", None, empty(Some("\\Inbox")))
            .unwrap();
        let box_id = store
            .create_mailbox(account, "Chat", None, empty(None))
            .unwrap();
        let raw = b"From: sender@example.com\r\nTo: reader@example.com\r\nSubject: fixture\r\n\r\ncommon word";
        let message = mail_parser::MessageParser::default().parse(raw).unwrap();
        let blob = store.put_blob(raw).unwrap();
        for start in (0..20_000).step_by(500) {
            let imports = (start..start + 500)
                .map(|at| EmailImport {
                    blob,
                    envelope: email::build_envelope(&message),
                    in_reply_to: Vec::new(),
                    flags: Flags(0),
                    tags: Tags::new(),
                    received_at: at,
                })
                .collect();
            store.append_emails(account, inbox, imports).unwrap();
        }
        let keys: Vec<_> = {
            let conn = state.db.conn.lock().unwrap();
            (1..=200)
                .map(|n| {
                    let key = uuid::Uuid::new_v4().to_string();
                    conn.execute(
                        "INSERT INTO accounts(email,password,chat_key) VALUES(?1,'unused',?2)",
                        rusqlite::params![format!("peer{n}@example.com"), key],
                    )
                    .unwrap();
                    key
                })
                .collect()
        };
        let set = account_id_to_setid(account);
        store.mds().with_set_tx(&set, |tx| {
            let db = tx.tx();
            create_schema(db)?;
            db.execute("INSERT INTO mail_chat_box VALUES (1,?1)",[box_id.0.to_string()]).unwrap();
            for (n,key) in keys.iter().enumerate() {
                db.execute("INSERT INTO mail_chats(chat_id,peer_key,last_seq,newest_seq,unread) VALUES(?1,?2,500,500,500)",
                    rusqlite::params![format!("20000000-0000-4000-8000-{n:012x}"),key]).unwrap();
            }
            db.execute_batch("
                CREATE TEMP TABLE chat_bench_line AS
                WITH RECURSIVE nums(n) AS (SELECT 0 UNION ALL SELECT n+1 FROM nums WHERE n<99999)
                SELECT n,printf('10000000-0000-4000-8000-%012x',n) item_id,
                         printf('20000000-0000-4000-8000-%012x',n/500) chat_id FROM nums;
            ").unwrap();
            db.execute(
                "INSERT INTO item(id,blob_hash,size_bytes,received_at)
                 SELECT item_id,?1,?2,n+20000 FROM chat_bench_line",
                rusqlite::params![mds::blob::hex(&blob),raw.len() as i64],
            ).unwrap();
            db.execute(
                "INSERT INTO membership(item_id,container_id,seq,change_seq,flags,added_at)
                 SELECT item_id,?1,n+1,n+1,0,n+20000 FROM chat_bench_line",
                [box_id.0.to_string()],
            ).unwrap();
            db.execute_batch("
                INSERT INTO mail_chat_lines(chat_id,seq,line_id,item_id,mine,state)
                SELECT chat_id,n%500+1,item_id,item_id,0,'delivered' FROM chat_bench_line;
                UPDATE container SET next_seq=100001,change_seq=100001,exists_count=100000,unread_count=100000
                  WHERE id=(SELECT container_id FROM mail_chat_box);
            ").unwrap();
            db.execute(
                "INSERT INTO mail_search(item_id,account_id,body_text)
                 SELECT item_id,?1,'common word' FROM chat_bench_line",
                [account],
            ).unwrap();
            db.execute_batch("DROP TABLE chat_bench_line").unwrap();
            Ok(())
        }).unwrap();

        fn sample(values: &mut Vec<f64>, started: Instant, n: usize) {
            if n >= 10 {
                values.push(started.elapsed().as_secs_f64() * 1000.0);
            }
        }
        fn report(kind: &str, mut values: Vec<f64>) {
            values.sort_by(f64::total_cmp);
            assert_eq!(values.len(), 200);
            println!(
                "{kind} n=200 median_ms={:.3} p95_ms={:.3}",
                (values[99] + values[100]) / 2.0,
                values[189]
            );
        }
        let mut mixed = Vec::new();
        let mut mail = Vec::new();
        let mut search = Vec::new();
        let mut lines = Vec::new();
        let mut get = Vec::new();
        let mut event = Vec::new();
        let args = json!({"filter":{"inMailbox":inbox.0.to_string()},"limit":100,"calculateTotal":true,(chat::PROPERTY):{"show":"all"}});
        let mut mail_args = args.clone();
        mail_args[chat::PROPERTY]["show"] = json!("mail");
        let mut search_args = args.clone();
        search_args["filter"]["text"] = json!("common");
        for n in 0..210 {
            let start = Instant::now();
            let value = email::query(&state.db, store, account, args.clone())
                .await
                .unwrap();
            sample(&mut mixed, start, n);
            assert_eq!(value["total"], 20_200);
            let start = Instant::now();
            let value = email::query(&state.db, store, account, mail_args.clone())
                .await
                .unwrap();
            sample(&mut mail, start, n);
            assert_eq!(value["total"], 20_000);
            let start = Instant::now();
            let value = email::query(&state.db, store, account, search_args.clone())
                .await
                .unwrap();
            sample(&mut search, start, n);
            assert_eq!(value["total"], 20_200);
            let chat_id = format!("20000000-0000-4000-8000-{:012x}", n % 200);
            let start = Instant::now();
            let value = chat::call(
                &state.db,
                store,
                &state.domains_runtime,
                account,
                "Chat/lines",
                json!({"chatId":chat_id,"after":499,"limit":1}),
            )
            .await
            .unwrap();
            sample(&mut lines, start, n);
            assert_eq!(value["lines"][0]["seq"], 500);
            let start = Instant::now();
            let value = chat::call(
                &state.db,
                store,
                &state.domains_runtime,
                account,
                "Chat/get",
                json!({"ids":null}),
            )
            .await
            .unwrap();
            sample(&mut get, start, n);
            assert_eq!(value["list"].as_array().unwrap().len(), 200);
        }
        let feed = authenticated_state_stream(
            state.clone(),
            account,
            state.state_tx.subscribe_types(account, true).unwrap(),
            push_filter(Some("Chat")),
            0,
            false,
            Some(StreamCredential::new(None)),
        );
        tokio::pin!(feed);
        for n in 0..210 {
            let chat = Chat {
                id: format!("20000000-0000-4000-8000-{:012x}", n % 200),
                peer_key: keys[n % 200].clone(),
                topic: String::new(),
                addresses: Default::default(),
            };
            store
                .file_chat_copy(
                    account,
                    0,
                    &chat,
                    &uuid::Uuid::new_v4().to_string(),
                    &EmailImport {
                        blob,
                        envelope: email::build_envelope(&message),
                        in_reply_to: Vec::new(),
                        flags: Flags(0),
                        tags: Tags::new(),
                        received_at: 130_000 + n as i64,
                    },
                    &[],
                    false,
                )
                .unwrap();
            let committed = LAST_CHAT_COMMIT.take().unwrap();
            let wire = next_wire(&mut feed).await;
            sample(&mut event, committed, n);
            assert_eq!(event_json(&wire)["chatId"], chat.id);
        }
        report("mixed Inbox", mixed);
        report("mail-only Inbox", mail);
        report("common-word search", search);
        report("Chat/lines single line", lines);
        report("Chat/get 200 chats", get);
        report("commit to chat SSE", event);
    }

    #[test]
    fn poisoned_channel_lock_still_subscribes_and_sends() {
        let channels = StateChannels::default();
        let mut rx = channels.subscribe(1).unwrap();
        let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            let _guard = channels.senders.lock().unwrap();
            panic!("force poison");
        }));
        let _other = channels.subscribe(1).unwrap();
        assert!(!channels.senders.is_poisoned());
        channels
            .send(StateChange::single(1, "Email".into(), "1".into()))
            .unwrap();
        assert_eq!(rx.try_recv().unwrap().changed["Email"], "1");
    }

    #[tokio::test]
    async fn failed_flush_state_read_closes_stream() {
        for kind in ["Email", "Mailbox", "Calendar"] {
            let (_dir, built) = push_test_runtime().await;
            let state = built.app_state.clone();
            // Break only the relevant reader's schema, keeping the channel live.
            if kind == "Calendar" {
                state
                    .db
                    .conn
                    .lock()
                    .unwrap()
                    .execute_batch("DROP TABLE changelog")
                    .unwrap();
            }
            let account = 1;
            if kind != "Calendar" {
                let set = state.mailstore.ensure_account_set(account).unwrap();
                state
                    .mailstore
                    .mds()
                    .with_set_tx(&set, |tx| {
                        tx.tx()
                            .execute_batch(
                                "ALTER TABLE container_change_set RENAME TO hidden_lifecycle",
                            )
                            .map_err(|e| mds::Error::Other(e.to_string()))
                    })
                    .unwrap();
            }
            let rx = state.state_tx.subscribe(account).unwrap();
            state
                .state_tx
                .send(StateChange::single(account, kind.into(), String::new()))
                .unwrap();
            let stream = state_stream(state, account, rx, None, 0, false);
            tokio::pin!(stream);
            assert!(
                tokio::time::timeout(std::time::Duration::from_secs(5), stream.next())
                    .await
                    .unwrap()
                    .is_none(),
                "{kind}"
            );
        }
    }

    #[tokio::test]
    async fn empty_delivery_marker_resolves_at_flush() {
        assert_delivery_refresh(&[""], false).await;
    }

    #[tokio::test]
    async fn delivery_token_then_refresh_marker_resolves_at_flush() {
        assert_delivery_refresh(&["5", ""], false).await;
    }

    #[tokio::test]
    async fn delivery_refresh_marker_then_token_resolves_at_flush() {
        assert_delivery_refresh(&["", "4"], false).await;
    }

    #[tokio::test]
    async fn delivery_token_then_refresh_marker_failed_read_closes_stream() {
        assert_delivery_refresh(&["5", ""], true).await;
    }

    #[tokio::test]
    async fn delivery_refresh_marker_then_token_failed_read_closes_stream() {
        assert_delivery_refresh(&["", "4"], true).await;
    }

    async fn assert_delivery_refresh(tokens: &[&str], fail_read: bool) {
        let (_dir, built) = push_test_runtime().await;
        let state = built.app_state.clone();
        let mailbox = state
            .mailstore
            .create_mailbox(
                1,
                "INBOX",
                None,
                mds::ContainerAttrs {
                    special_use: None,
                    subscribed: false,
                    extra: serde_json::Value::Null,
                },
            )
            .unwrap();
        let set = state.mailstore.ensure_account_set(1).unwrap();
        let mds = state.mailstore.mds();
        let hash = mds
            .put_blob(b"From: sender@example.org\r\n\r\nBody")
            .unwrap();
        mds.add_item(
            &set,
            &hash,
            &[mds::Membership {
                container: mailbox,
                flags: mds::Flags(0),
                added_at: 0,
            }],
        )
        .unwrap();
        let expected = state.mailstore.email_state(1).unwrap().to_string();
        assert_ne!(expected, "0");
        assert!(!tokens.contains(&expected.as_str()));
        if fail_read {
            mds.with_set_tx(&set, |tx| {
                tx.tx()
                    .execute_batch("ALTER TABLE container_change_set RENAME TO hidden_lifecycle")
                    .map_err(|e| mds::Error::Other(e.to_string()))
            })
            .unwrap();
        }
        let rx = state.state_tx.subscribe(1).unwrap();
        for token in tokens {
            state
                .state_tx
                .send(StateChange::single(
                    1,
                    "EmailDelivery".into(),
                    (*token).into(),
                ))
                .unwrap();
        }
        // Both changes are ready before polling, so they share one 250 ms window.
        // Keep the stream open on failure: only state_read may terminate it.
        let stream = state_stream(
            state,
            1,
            rx,
            Some(vec!["EmailDelivery".into()]),
            0,
            !fail_read,
        );
        let body = Sse::new(stream).into_response().into_body();
        let bytes = tokio::time::timeout(
            std::time::Duration::from_secs(5),
            axum::body::to_bytes(body, 4096),
        )
        .await
        .unwrap()
        .unwrap();
        let wire = std::str::from_utf8(&bytes).unwrap();
        if fail_read {
            assert!(
                wire.is_empty(),
                "failed state read must close without an event"
            );
            return;
        }
        assert_eq!(wire.matches("event: state").count(), 1);
        let data = wire.lines().find_map(|l| l.strip_prefix("data: ")).unwrap();
        let data: serde_json::Value = serde_json::from_str(data).unwrap();
        assert_eq!(data["changed"]["1"]["EmailDelivery"], expected);
    }

    #[test]
    fn stream_cap_releases_when_a_receiver_drops() {
        let channels = StateChannels::default();
        let mut receivers = Vec::new();
        for _ in 0..8 {
            receivers.push(channels.subscribe(1).unwrap());
        }
        assert!(channels.subscribe(1).is_none());
        assert!(channels.subscribe(2).is_some());
        receivers.pop();
        assert!(channels.subscribe(1).is_some());
    }

    #[tokio::test]
    async fn lag_discards_pending_delivery_and_closes_until_reconnect() {
        assert_lag_closes_and_reconnects(true).await;
    }

    async fn assert_lag_closes_and_reconnects(queue_pending: bool) {
        let (_dir, built) = push_test_runtime().await;
        let state = built.app_state.clone();
        tokio::time::pause();
        for filter in [None, Some(vec!["EmailDelivery".into()])] {
            let channels = StateChannels::with_capacity(2);
            let rx = channels.subscribe(1).unwrap();
            let mut stream = Box::pin(state_stream(
                state.clone(),
                1,
                rx,
                filter.clone(),
                30,
                false,
            ));
            if queue_pending {
                channels
                    .send(StateChange::single(1, "EmailDelivery".into(), "1".into()))
                    .unwrap();
                // Consume the delivery into pending without reaching its flush.
                assert!(
                    tokio::time::timeout(std::time::Duration::from_millis(10), stream.next())
                        .await
                        .is_err()
                );
            }
            for value in ["2", "3", "4", "5"] {
                channels
                    .send(StateChange::single(1, "EmailDelivery".into(), value.into()))
                    .unwrap();
            }
            // Overflow this account's own channel, including lost deliveries.
            let body = Sse::new(stream).into_response().into_body();
            let bytes = tokio::time::timeout(
                std::time::Duration::from_secs(1),
                axum::body::to_bytes(body, 8192),
            )
            .await
            .unwrap()
            .unwrap();
            assert!(
                bytes.is_empty(),
                "lag must close without a state event or ping"
            );

            // A fresh subscription has no lost notifications and works normally.
            let rx = channels.subscribe(1).unwrap();
            let stream = state_stream(state.clone(), 1, rx, filter.clone(), 0, true);
            channels
                .send(StateChange::single(1, "EmailDelivery".into(), "6".into()))
                .unwrap();
            let body = Sse::new(stream).into_response().into_body();
            let bytes = tokio::time::timeout(
                std::time::Duration::from_secs(1),
                axum::body::to_bytes(body, 8192),
            )
            .await
            .unwrap()
            .unwrap();
            let wire = std::str::from_utf8(&bytes).unwrap();
            assert_eq!(wire.matches("event: state").count(), 1);
            let data = wire
                .lines()
                .find_map(|line| line.strip_prefix("data: "))
                .unwrap();
            let value: serde_json::Value = serde_json::from_str(data).unwrap();
            assert_eq!(
                value["changed"]["1"],
                serde_json::json!({"EmailDelivery": "6"})
            );
        }
    }

    #[test]
    fn account_channels_are_lazy_and_prune_empty_entries() {
        let channels = StateChannels::default();
        channels
            .send(StateChange::single(2, "Email".into(), "1".into()))
            .unwrap();
        assert!(channels.senders.lock().unwrap().is_empty());
        let first = channels.subscribe(1).unwrap();
        let second = channels.subscribe(1).unwrap();
        drop(first);
        let other = channels.subscribe(2).unwrap();
        assert_eq!(channels.senders.lock().unwrap().len(), 2);
        drop(second);
        drop(other);
        let _third = channels.subscribe(3).unwrap();
        assert_eq!(channels.senders.lock().unwrap().len(), 1);
        assert_eq!(channels.capacity, 256);
    }

    #[test]
    fn push_types_are_known_unique_and_capped() {
        let input = format!("{},Unknown,Mailbox,Mailbox", "Email,".repeat(1000));
        assert_eq!(
            push_filter(Some(&input)),
            Some(vec!["Email".into(), "Mailbox".into()])
        );
        let all = push_filter(Some(&PUSH_TYPES.join(","))).unwrap();
        assert!(all.len() <= PUSH_TYPES.len());
        assert!(all.iter().all(|kind| push_type(kind)));
        assert_eq!(push_filter(Some("*")), None);
    }

    #[tokio::test]
    async fn foreign_burst_cannot_wake_lag_or_delay_account_ping() {
        let (_dir, built) = push_test_runtime().await;
        let state = built.app_state.clone();
        let mut a = state.state_tx.subscribe(1).unwrap();
        let mut b = state.state_tx.subscribe(2).unwrap();
        tokio::time::pause();
        for _ in 0..1000 {
            state
                .state_tx
                .send(StateChange::single(2, "Email".into(), "foreign".into()))
                .unwrap();
        }
        assert!(matches!(
            a.try_recv(),
            Err(tokio::sync::broadcast::error::TryRecvError::Empty)
        ));
        assert!(matches!(
            b.try_recv(),
            Err(tokio::sync::broadcast::error::TryRecvError::Lagged(_))
        ));
        let stream = state_stream(state, 1, a, None, 30, false);
        tokio::pin!(stream);
        let started = tokio::time::Instant::now();
        assert!(
            tokio::time::timeout(std::time::Duration::from_secs(29), stream.next())
                .await
                .is_err()
        );
        // B remains busy at A's ping deadline, without waking A's receiver.
        for _ in 0..1000 {
            built
                .app_state
                .state_tx
                .send(StateChange::single(2, "Email".into(), "foreign".into()))
                .unwrap();
        }
        let event = stream.next().await.unwrap().unwrap();
        // Tokio's timer wheel may round the deadline up by one millisecond.
        assert!(
            (std::time::Duration::from_secs(30)..=std::time::Duration::from_millis(30001))
                .contains(&started.elapsed())
        );
        let body = Sse::new(tokio_stream::once(Ok::<_, std::convert::Infallible>(event)))
            .into_response()
            .into_body();
        let bytes = axum::body::to_bytes(body, 1024).await.unwrap();
        assert_eq!(
            std::str::from_utf8(&bytes).unwrap(),
            "event: ping\ndata: {\"interval\":30}\n\n"
        );
    }

    #[tokio::test]
    async fn delivery_high_water_survives_flushes() {
        let (_dir, built) = push_test_runtime().await;
        let state = built.app_state.clone();
        let rx = state.state_tx.subscribe(1).unwrap();
        let stream = state_stream(
            state.clone(),
            1,
            rx,
            Some(vec!["EmailDelivery".into()]),
            0,
            false,
        );
        tokio::pin!(stream);
        for value in ["6", "5", "7"] {
            state
                .state_tx
                .send(StateChange::single(1, "EmailDelivery".into(), value.into()))
                .unwrap();
            if value == "5" {
                assert!(
                    tokio::time::timeout(std::time::Duration::from_millis(400), stream.next())
                        .await
                        .is_err()
                );
            } else {
                let event = tokio::time::timeout(std::time::Duration::from_secs(5), stream.next())
                    .await
                    .unwrap()
                    .unwrap()
                    .unwrap();
                let body = Sse::new(tokio_stream::once(Ok::<_, std::convert::Infallible>(event)))
                    .into_response()
                    .into_body();
                let bytes = axum::body::to_bytes(body, 4096).await.unwrap();
                let wire = std::str::from_utf8(&bytes).unwrap();
                let data = wire.lines().find_map(|l| l.strip_prefix("data: ")).unwrap();
                let data: serde_json::Value = serde_json::from_str(data).unwrap();
                assert_eq!(data["changed"]["1"]["EmailDelivery"], value);
            }
        }
    }

    pub(in crate::jmap) async fn push_test_runtime()
    -> (tempfile::TempDir, crate::runtime::BuiltMaild) {
        let dir = tempfile::tempdir().unwrap();
        let path = |s| dir.path().join(s).to_str().unwrap().to_owned();
        let built = crate::runtime::build_runtime(
            &crate::config::Config {
                database_path: path("db"),
                blob_dir: path("blobs"),
                mds_dir: path("mds"),
                spam_db_dir: Some(path("spam")),
                rule_stats_dir: Some(path("rules")),
                smtp_inbound: None,
                ..Default::default()
            },
            crate::runtime::RuntimeOpts {
                enable_bus: false,
                disable_outbound_delivery: true,
                ..Default::default()
            },
        )
        .await
        .unwrap();
        (dir, built)
    }

    #[tokio::test]
    async fn lag_with_only_skipped_deliveries_closes_until_reconnect() {
        assert_lag_closes_and_reconnects(false).await;
    }

    #[tokio::test]
    async fn named_ping_and_disabled_ping_with_paused_clock() {
        assert_eq!(ping_interval(Some(5)), 30);
        assert_eq!(ping_interval(Some(999)), 300);
        assert_eq!(ping_interval(Some(0)), 0);
        assert_eq!(ping_interval(None), 0);
        let (_dir, built) = push_test_runtime().await;
        tokio::time::pause();
        let state = built.app_state.clone();
        let stream = state_stream(
            state.clone(),
            1,
            state.state_tx.subscribe(1).unwrap(),
            None,
            ping_interval(Some(5)),
            false,
        );
        tokio::pin!(stream);
        assert!(
            tokio::time::timeout(std::time::Duration::from_secs(29), stream.next())
                .await
                .is_err()
        );
        tokio::time::advance(std::time::Duration::from_secs(1)).await;
        let event = stream.next().await.unwrap().unwrap();
        let one = tokio_stream::once(Ok::<_, std::convert::Infallible>(event));
        let body = Sse::new(one).into_response().into_body();
        let bytes = axum::body::to_bytes(body, 1024).await.unwrap();
        let wire = std::str::from_utf8(&bytes).unwrap();
        assert_eq!(wire, "event: ping\ndata: {\"interval\":30}\n\n");
        for ping in [Some(0), None] {
            let disabled = state_stream(
                state.clone(),
                1,
                state.state_tx.subscribe(1).unwrap(),
                None,
                ping_interval(ping),
                false,
            );
            tokio::pin!(disabled);
            assert!(
                tokio::time::timeout(std::time::Duration::from_secs(301), disabled.next())
                    .await
                    .is_err()
            );
        }
    }
}
