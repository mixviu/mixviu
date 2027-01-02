// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright 2026 Mark Constable <mc@mixviu.ai>

//! One clock and a keyset cursor for the two sides of the combined list.

use anyhow::{Context, Result};
use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::db::{Db, calendar, changelog, item as store};
use crate::mailstore::{
    SqliteMailStore,
    chat::{PastFilter, PastItems},
};

mod page;
mod pim;
use page::{Row, page, past_rows};

pub(super) const MAX_ROWS: usize = 200;
pub(super) const MAX_PEOPLE: usize = 50;
// Allow JSON escaping for all 50 addresses and the 1024-byte text, then base64.
const MAX_CURSOR: usize = 65_536;

#[derive(Clone, Copy, Deserialize, Serialize)]
#[serde(rename_all = "lowercase")]
enum Side {
    Ahead,
    Past,
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, Ord, PartialEq, PartialOrd, Serialize)]
#[serde(rename_all = "lowercase")]
enum Kind {
    Chat,
    Event,
    Mail,
    Note,
    Todo,
}

impl Kind {
    fn name(self) -> &'static str {
        match self {
            Self::Chat => "chat",
            Self::Event => "event",
            Self::Mail => "mail",
            Self::Note => "note",
            Self::Todo => "todo",
        }
    }
}

#[derive(Clone, Debug, Deserialize, Eq, Ord, PartialEq, PartialOrd, Serialize)]
struct SortKey {
    at: i64,
    kind: Kind,
    id: String,
}

impl SortKey {
    fn parts(&self) -> (i64, &str, &str) {
        (self.at, self.kind.name(), &self.id)
    }
}

#[derive(Clone, Default, Deserialize, PartialEq, Eq, Serialize)]
struct Filter {
    #[serde(default)]
    person: Vec<String>,
    show: Option<Vec<Kind>>,
    text: Option<String>,
}

impl Filter {
    fn shows(&self, kind: Kind) -> bool {
        self.show.as_ref().is_none_or(|show| show.contains(&kind))
    }

    fn names(&self, kind: Kind) -> bool {
        self.show.as_ref().is_some_and(|show| show.contains(&kind))
    }

    fn past_events(&self) -> bool {
        self.text.is_none()
            && self.shows(Kind::Event)
            && (!self.person.is_empty()
                || self.show.as_ref().is_some_and(|show| {
                    show.contains(&Kind::Event)
                        && !show
                            .iter()
                            .any(|kind| matches!(kind, Kind::Mail | Kind::Chat))
                }))
    }

    fn checked(mut self) -> Result<Self> {
        if self.person.len() > MAX_PEOPLE || self.person.iter().any(|p| p.len() > 320) {
            return Err(invalid(
                "Too many or oversized addresses",
                "Use up to 50 email addresses",
            ));
        }
        for p in &mut self.person {
            let lower = p.to_lowercase();
            *p = lower.trim_start_matches("mailto:").into();
            if p.is_empty()
                || p.len() > 320
                || p.chars().any(|c| c.is_control() || c.is_whitespace())
            {
                return Err(invalid("Invalid address", "Use email addresses in person"));
            }
        }
        self.person.sort_unstable();
        self.person.dedup();
        if let Some(show) = &mut self.show {
            show.sort_unstable();
            show.dedup();
        }
        if self
            .text
            .as_ref()
            .is_some_and(|t| t.len() > 1024 || t.contains('\0'))
        {
            return Err(invalid(
                "Invalid text",
                "Use up to 1024 bytes of search text",
            ));
        }
        self.text = self
            .text
            .take()
            .map(|t| t.trim().to_string())
            .filter(|t| !t.is_empty());
        Ok(self)
    }
}

#[derive(Deserialize, Serialize)]
struct Cursor {
    account: i32,
    side: Side,
    now: i64,
    filter: Filter,
    last: SortKey,
}

#[derive(Default, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Input {
    account_id: Option<String>,
    sides: Option<Vec<Side>>,
    limit: Option<usize>,
    cursor: Option<String>,
    #[serde(default)]
    person: Vec<String>,
    show: Option<Vec<Kind>>,
    text: Option<String>,
}

#[derive(Debug)]
pub(super) struct InvalidQuery {
    description: &'static str,
    hint: &'static str,
}

impl InvalidQuery {
    pub(super) fn json(&self) -> Value {
        json!({"type":"invalidArguments","description":self.description,"hint":self.hint})
    }
}

impl std::fmt::Display for InvalidQuery {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.description)
    }
}

impl std::error::Error for InvalidQuery {}

fn invalid(description: &'static str, hint: &'static str) -> anyhow::Error {
    InvalidQuery { description, hint }.into()
}

struct Query {
    account: i32,
    now: i64,
    filter: Filter,
    ahead: bool,
    past: bool,
    limit: usize,
    last: Option<SortKey>,
}

impl Query {
    fn parse(account: i32, args: Value, now: i64) -> Result<Self> {
        let explicit_filter = ["person", "show", "text"].map(|key| args.get(key).is_some());
        let input: Input = serde_json::from_value(args).map_err(|_| {
            invalid(
                "Invalid query arguments",
                "Check sides, person, show, text, limit and cursor",
            )
        })?;
        if input.account_id.is_some_and(|id| id != account.to_string()) {
            return Err(invalid(
                "Account unavailable",
                "Use the accountId from your signed-in session",
            ));
        }
        let limit = input.limit.unwrap_or(50);
        if limit > MAX_ROWS {
            return Err(invalid("Limit out of range", "Use a limit of 200 or less"));
        }
        let filter = Filter {
            person: input.person,
            show: input.show,
            text: input.text,
        }
        .checked()?;
        if let Some(token) = input.cursor {
            let bad_cursor = || invalid("Invalid item cursor", "Start again without a cursor");
            if token.len() > MAX_CURSOR || input.sides.is_some() {
                return Err(bad_cursor());
            }
            let bytes = URL_SAFE_NO_PAD.decode(token).map_err(|_| bad_cursor())?;
            let cursor: Cursor = serde_json::from_slice(&bytes).map_err(|_| bad_cursor())?;
            if cursor.account != account
                || cursor.last.id.len() > 256
                || explicit_filter[0] && filter.person != cursor.filter.person
                || explicit_filter[1] && filter.show != cursor.filter.show
                || explicit_filter[2] && filter.text != cursor.filter.text
            {
                return Err(bad_cursor());
            }
            return Ok(Self {
                account,
                now: cursor.now,
                filter: cursor.filter.checked()?,
                ahead: matches!(cursor.side, Side::Ahead),
                past: matches!(cursor.side, Side::Past),
                limit,
                last: Some(cursor.last),
            });
        }
        let sides = input.sides.unwrap_or_else(|| vec![Side::Ahead, Side::Past]);
        if sides.is_empty() || sides.len() > 2 {
            return Err(invalid("Invalid sides", "Choose ahead, past, or both"));
        }
        Ok(Self {
            account,
            now,
            filter,
            ahead: sides.iter().any(|side| matches!(side, Side::Ahead)),
            past: sides.iter().any(|side| matches!(side, Side::Past)),
            limit,
            last: None,
        })
    }
}

struct AccountPage {
    window: calendar::EventWindow,
    ahead: Option<calendar::EventPage>,
    past: Option<calendar::EventPage>,
    pim_ahead: calendar::PimPage,
    pim_past: calendar::PimPage,
    held: Vec<store::HeldRow>,
    held_total: Option<i64>,
    calendars_state: String,
    events_state: String,
    submissions_state: String,
    past_chats: super::chat::item::ChatScope,
    held_ids: String,
}

fn chat_scope(conn: &rusqlite::Connection, query: &Query) -> Result<super::chat::item::ChatScope> {
    super::chat::item::scope(
        conn,
        query.account,
        &query.filter.person,
        query.filter.text.as_deref(),
        query.past && query.filter.shows(Kind::Chat),
    )
}

fn read_accounts(conn: &rusqlite::Connection, query: &Query) -> Result<AccountPage> {
    let account = query.account;
    let person = serde_json::to_string(&query.filter.person)?;
    let filter = &query.filter;
    let calendar_data = filter.text.is_none();
    let ahead_events = query.ahead && calendar_data && filter.shows(Kind::Event);
    let past_events = query.past && filter.past_events();
    let ahead_todos = query.ahead && calendar_data && filter.shows(Kind::Todo);
    let past_kind = |kind| {
        calendar_data
            && query.past
            && filter.shows(kind)
            && (!filter.person.is_empty() || filter.names(kind))
    };
    let window = calendar::event_window(
        conn,
        account,
        &person,
        ahead_events
            || past_events
            || ahead_todos
            || past_kind(Kind::Todo)
            || past_kind(Kind::Note),
    )?;
    let cursor = query.last.as_ref().map(SortKey::parts);
    let take = query.limit + 1;
    let (held, held_total) = if query.ahead && query.filter.shows(Kind::Mail) {
        let search = query.filter.text.as_deref().map(str::to_lowercase);
        store::held_page(conn, account, &person, search.as_deref(), cursor, take)?
    } else {
        (Vec::new(), None)
    };
    let events = |enabled: bool, ahead| -> Result<_> {
        enabled
            .then(|| {
                calendar::event_page(
                    conn,
                    account,
                    &window,
                    &person,
                    query.now,
                    ahead,
                    (cursor, take),
                )
            })
            .transpose()
    };
    let ahead = events(ahead_events, true)?;
    let past = events(past_events, false)?;
    let calendar_items = |ahead: bool, todos, notes| {
        calendar::pim_page(
            conn,
            account,
            &window,
            calendar::PimScope {
                people: &person,
                ahead,
                todos,
                notes,
                undated: filter.names(Kind::Todo),
                cursor,
                take,
            },
        )
    };
    let pim_ahead = calendar_items(true, ahead_todos, false)?;
    let pim_past = calendar_items(false, past_kind(Kind::Todo), past_kind(Kind::Note))?;
    let past_chats = chat_scope(conn, query)?;
    let held_ids = if query.past && query.filter.shows(Kind::Mail) {
        store::held_ids(conn, account)?
    } else {
        "[]".into()
    };
    Ok(AccountPage {
        window,
        ahead,
        past,
        pim_ahead,
        pim_past,
        held,
        held_total,
        past_chats,
        held_ids,
        calendars_state: changelog::current_state_conn(conn, account, "Calendar")?,
        events_state: changelog::current_state_conn(conn, account, "CalendarEvent")?,
        submissions_state: changelog::current_state_conn(conn, account, "EmailSubmission")?,
    })
}

fn event_value(row: &calendar::EventRow) -> Result<Row> {
    let data = serde_json::from_str(&row.data)?;
    let raw = davproto::ical::raw_ical(&data)?.context("indexed event has no document")?;
    let (item, detached) = super::calendar::stored_event_item(raw, row.zone.as_deref())?;
    let patch = &item["changes"][&row.original]["patch"];
    let field = |name: &str| {
        if detached {
            &patch[name]
        } else {
            patch.get(name).unwrap_or(&item[name])
        }
    };
    let repeats = detached
        || !item["rule"].is_null()
        || item["added"].as_array().is_some_and(|a| !a.is_empty())
        || item["changes"].as_object().is_some_and(|a| !a.is_empty());
    let mut start: Value = serde_json::from_str(&row.start)?;
    use_calendar_zone(&mut start, row.zone.as_deref());
    let who = people(field);
    let mut value = json!({
        "title": field("title").as_str().unwrap_or_default(), "who": who, "unread": row.unread,
        "start": start, "duration": row.duration, "repeats": repeats,
        "place": field("place"), "calendarId": row.calendar, "answer": row.answer
    });
    if repeats {
        value["occurrence"] = json!(row.original);
    }
    pim::links(&mut value, field);
    Ok(Row::new(Kind::Event, row.id.clone(), row.at, value))
}

pub(super) fn use_calendar_zone(time: &mut Value, zone: Option<&str>) {
    if time.get("local").is_some()
        && time.get("zone").is_none()
        && let Some(zone) = zone.or_else(|| davproto::ical::system_zone_name())
    {
        time["zone"] = json!(zone);
    }
}

fn people<'a>(field: impl Fn(&str) -> &'a Value) -> Vec<Value> {
    let mut who: Vec<_> = std::iter::once(field("organiser"))
        .filter(|p| !p.is_null())
        .chain(field("guests").as_array().into_iter().flatten())
        .filter_map(|p| {
            let address = p["address"].as_str()?;
            let email = if address
                .get(..7)
                .is_some_and(|s| s.eq_ignore_ascii_case("mailto:"))
            {
                &address[7..]
            } else {
                address
            };
            Some(json!({"email":email,"name":p["name"]}))
        })
        .collect();
    who.extend(
        field("contacts")
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(Value::as_str)
            .map(|text| match davproto::ical::contact_address(text) {
                Some(address) => json!({"email": address}),
                None => json!({"email":null,"name":text}),
            }),
    );
    who
}

fn held_value(row: store::HeldRow) -> Row {
    let who: Vec<_> = row
        .recipients
        .into_iter()
        .map(|email| json!({"email":email}))
        .collect();
    let partial = row.summary.attachments_partial();
    let mut row = Row::new(
        Kind::Mail,
        row.id,
        row.at,
        json!({
            "title": row.summary.title, "who": who, "unread": false,
            "preview": row.summary.preview, "attachments": row.summary.attachments,
            "held": {"id": row.submission_id, "sendAt": row.send_at, "reason": row.reason}
        }),
    );
    if partial {
        row.value["attachmentsPartial"] = json!(true);
    }
    row
}

fn event_rows(page: Option<calendar::EventPage>, limited: &mut bool) -> (Vec<Row>, i64) {
    let Some(page) = page else {
        return (Vec::new(), 0);
    };
    let rows = page
        .rows
        .into_iter()
        .map(|row| match event_value(&row) {
            Ok(row) => row,
            Err(error) => {
                tracing::warn!(%error, "unreadable indexed calendar item");
                *limited = true;
                Row::unreadable_event(row.id, row.at)
            }
        })
        .collect();
    (rows, page.total.unwrap_or_default())
}

pub(super) async fn query(
    db: &Db,
    mailstore: &std::sync::Arc<SqliteMailStore>,
    account: i32,
    args: Value,
) -> Result<Value> {
    query_with_past_reader(db, mailstore, account, args, SqliteMailStore::item_past).await
}

async fn query_with_past_reader(
    db: &Db,
    mailstore: &std::sync::Arc<SqliteMailStore>,
    account: i32,
    args: Value,
    read_past_items: impl Fn(&SqliteMailStore, i32, &PastFilter<'_>) -> Result<PastItems>
    + Send
    + 'static,
) -> Result<Value> {
    let query = Query::parse(account, args, datetime::Utc::now().timestamp_millis())?;
    let conn = db.conn.clone();
    let reader = mailstore.clone();
    let mailstore = mailstore.clone();
    let (mut reply, pending) = tokio::task::spawn_blocking(move || {
        let include_mail = query.past && query.filter.shows(Kind::Mail);
        let include_chat = query.past && query.filter.shows(Kind::Chat);
        let chat_state_before_scope = (include_chat && !query.filter.person.is_empty())
            .then(|| mailstore.item_chat_state(account))
            .transpose()?;
        let accounts = {
            let conn = conn.lock().map_err(|e| anyhow::anyhow!("{e}"))?;
            read_accounts(&conn, &query)?
        };
        // Open to-dos change sides on a document edit, never as their due time passes.
        let next_change = accounts.ahead.as_ref().and_then(|page| page.next_end);
        let mut limited = accounts.window.limited;
        let (mut ahead, ahead_total) = event_rows(accounts.ahead, &mut limited);
        ahead.extend(accounts.held.into_iter().map(held_value));
        let (mut past, past_total) = event_rows(accounts.past, &mut limited);
        let ahead_total = ahead_total + accounts.pim_ahead.total;
        let past_total = past_total + accounts.pim_past.total;
        ahead.extend(pim::rows(accounts.pim_ahead, &mut limited));
        past.extend(pim::rows(accounts.pim_past, &mut limited));
        let read_past = |scope: &super::chat::item::ChatScope| {
            read_past_items(
                &mailstore,
                account,
                &PastFilter {
                    mail: include_mail,
                    chat: include_chat,
                    people: &scope.addresses,
                    peer_keys: &scope.peers,
                    groups: &scope.groups,
                    group_text_hits: &scope.group_text_hits,
                    held: &accounts.held_ids,
                    text: query.filter.text.as_deref(),
                    cursor: query.last.as_ref().map(SortKey::parts),
                    take: query.limit + 1,
                },
            )
        };
        let mail = if include_mail || include_chat {
            let page = read_past(&accounts.past_chats)?;
            if chat_state_before_scope.is_some_and(|state| page.chat_state != state) {
                let scope = {
                    let conn = conn.lock().map_err(|e| anyhow::anyhow!("{e}"))?;
                    chat_scope(&conn, &query)?
                };
                read_past(&scope)?
            } else {
                page
            }
        } else {
            mailstore.item_push_states(account)
        };
        let (email_state, chat_state, mail_total) = (mail.email_state, mail.chat_state, mail.total);
        past.extend(past_rows(&conn, account, mail)?);
        let mut reply = json!({
            "accountId":account.to_string(), "now":query.now,
            "searched":["mail","chat"],"states":{
                "Email":email_state.to_string(), "Chat":chat_state.to_string(),
                "Calendar":accounts.calendars_state,
                "CalendarEvent":accounts.events_state, "EmailSubmission":accounts.submissions_state
            },
            "eventsFrom":accounts.window.from,"eventsTo":accounts.window.to,
            "indexPending":accounts.window.pending, "recurrenceLimited":limited
        });
        if query.ahead {
            if query.last.is_none() {
                reply["nextChange"] = json!(next_change);
            }
            reply["ahead"] = page(
                &query,
                Side::Ahead,
                ahead,
                ahead_total + accounts.held_total.unwrap_or_default(),
                |row| row.value,
            )?;
        }
        if query.past {
            reply["past"] = page(&query, Side::Past, past, past_total + mail_total, |row| {
                row.with_preview(&mailstore)
            })?;
        }
        pim::resolve(&mailstore, account, &mut reply)?;
        Ok::<_, anyhow::Error>((reply, accounts.window.pending || accounts.window.retry_due))
    })
    .await??;
    if pending {
        calendar::refresh(db.conn.clone(), account);
    }
    super::invitation::decorate(db, &reader, account, &mut reply).await?;
    Ok(reply)
}

#[cfg(all(test, not(debug_assertions)))]
pub(crate) mod benchmark;
#[cfg(test)]
mod tests;
