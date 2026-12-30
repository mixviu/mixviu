// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright 2026 Mark Constable <mc@mixviu.ai>

//! One clock and a keyset cursor for the two sides of the combined list.

use anyhow::{Context, Result};
use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::db::{Db, calendar, changelog, item as store};
use crate::mailstore::{
    MailStore, SqliteMailStore,
    chat::{PastFilter, PastItems},
};

pub(super) const MAX_ROWS: usize = 200;
pub(super) const MAX_PEOPLE: usize = 50;
const MAX_CURSOR: usize = 32_768;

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
}

impl Kind {
    fn name(self) -> &'static str {
        match self {
            Self::Chat => "chat",
            Self::Event => "event",
            Self::Mail => "mail",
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

    fn past_events(&self) -> bool {
        self.text.is_none() && self.shows(Kind::Event)
            && (!self.person.is_empty() || self.show.as_deref() == Some(&[Kind::Event]))
    }

    fn checked(mut self) -> Result<Self> {
        if self.person.len() > MAX_PEOPLE || self.person.iter().any(|p| p.len() > 320) {
            return Err(invalid(
                "Too many or oversized addresses",
                "Use up to 50 email addresses",
            ));
        }
        for p in &mut self.person {
            let lower = p.trim().to_lowercase();
            *p = lower.strip_prefix("mailto:").unwrap_or(&lower).into();
            if p.is_empty() || p.len() > 320 || p.chars().any(char::is_control) {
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
#[serde(rename_all = "camelCase")]
struct Input {
    account_id: Option<String>,
    sides: Option<Vec<Side>>,
    limit: Option<usize>,
    cursor: Option<String>,
    #[serde(flatten)]
    filter: Filter,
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
        let filter = input.filter.checked()?;
        if let Some(token) = input.cursor {
            let bad_cursor = || invalid("Invalid item cursor", "Start again without a cursor");
            if token.len() > MAX_CURSOR || input.sides.is_some() {
                return Err(bad_cursor());
            }
            let bytes = URL_SAFE_NO_PAD.decode(token).map_err(|_| bad_cursor())?;
            let cursor: Cursor = serde_json::from_slice(&bytes).map_err(|_| bad_cursor())?;
            if cursor.account != account
                || cursor.now < 0
                || cursor.now > now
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

struct Row {
    key: SortKey,
    value: Value,
}

impl Row {
    fn new(kind: Kind, id: String, at: i64, mut value: Value) -> Self {
        value["kind"] = json!(kind);
        value["id"] = json!(id);
        value["at"] = json!(at);
        Self {
            key: SortKey { at, kind, id },
            value,
        }
    }
}

struct AccountPage {
    window: calendar::EventWindow,
    ahead: Option<calendar::EventPage>,
    past: Option<calendar::EventPage>,
    held: Vec<store::HeldRow>,
    held_total: Option<i64>,
    calendars_state: String,
    events_state: String,
    submissions_state: String,
    past_chats: super::chat::item::ChatScope,
    held_ids: String,
}

fn read_accounts(conn: &rusqlite::Connection, query: &Query) -> Result<AccountPage> {
    let account = query.account;
    let person = serde_json::to_string(&query.filter.person)?;
    let ahead_events = query.ahead && query.filter.text.is_none() && query.filter.shows(Kind::Event);
    let past_events = query.past && query.filter.past_events();
    let window = calendar::event_window(conn, account, &person, ahead_events || past_events)?;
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
    let past_chats = super::chat::item::scope(
        conn,
        account,
        &query.filter.person,
        query.filter.text.as_deref(),
        query.past && query.filter.shows(Kind::Chat),
    )?;
    let held_ids = if query.past && query.filter.shows(Kind::Mail) {
        store::held_ids(conn, account)?
    } else {
        "[]".into()
    };
    Ok(AccountPage {
        window,
        ahead,
        past,
        held,
        held_total,
        past_chats,
        held_ids,
        calendars_state: changelog::current_state_conn(conn, account, "Calendar")?,
        events_state: changelog::current_state_conn(conn, account, "CalendarEvent")?,
        submissions_state: changelog::current_state_conn(conn, account, "EmailSubmission")?,
    })
}

fn event_value(row: calendar::EventRow) -> Result<Row> {
    let data = serde_json::from_str(&row.data)?;
    let raw = davproto::ical::raw_ical(&data)?.context("indexed event has no document")?;
    let item = davproto::ical::item_model_in(raw, row.zone.as_deref())?;
    let patch = &item["changes"][&row.original]["patch"];
    let field = |name: &str| patch.get(name).unwrap_or(&item[name]);
    let repeats = !item["rule"].is_null()
        || item["added"].as_array().is_some_and(|a| !a.is_empty())
        || item["changes"].as_object().is_some_and(|a| !a.is_empty());
    let mut start: Value = serde_json::from_str(&row.start)?;
    if start.get("zone").is_none()
        && let Some(zone) = row
            .zone
            .as_deref()
            .or_else(|| davproto::ical::system_zone_name())
    {
        start["zone"] = json!(zone);
    }
    let who: Vec<_> = std::iter::once(field("organiser"))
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
    let mut value = json!({
        "title": field("title").as_str().unwrap_or_default(), "who": who, "unread": false,
        "start": start, "duration": row.duration, "repeats": repeats,
        "place": field("place"), "calendarId": row.calendar
    });
    if repeats {
        value["occurrence"] = json!(row.original);
    }
    Ok(Row::new(Kind::Event, row.id, row.at, value))
}

fn held_value(row: store::HeldRow) -> Row {
    let who: Vec<_> = row
        .recipients
        .into_iter()
        .map(|email| json!({"email":email}))
        .collect();
    Row::new(
        Kind::Mail,
        row.id,
        row.at,
        json!({
            "title": row.summary.title, "who": who, "unread": false,
            "preview": row.summary.preview, "attachments": row.summary.attachments,
            "held": {"sendAt": row.send_at, "reason": row.reason}
        }),
    )
}

fn event_rows(page: Option<calendar::EventPage>, limited: &mut bool) -> (Vec<Row>, i64) {
    let Some(page) = page else {
        return (Vec::new(), 0);
    };
    let rows = page
        .rows
        .into_iter()
        .filter_map(|row| match event_value(row) {
            Ok(row) => Some(row),
            Err(error) => {
                tracing::warn!(%error, "unreadable indexed calendar item");
                *limited = true;
                None
            }
        })
        .collect();
    (rows, page.total.unwrap_or_default())
}

fn page(query: &Query, side: Side, mut rows: Vec<Row>, total: i64) -> Result<Value> {
    rows.sort_unstable_by(|a, b| match side {
        Side::Ahead => a.key.cmp(&b.key),
        Side::Past => b.key.cmp(&a.key),
    });
    let cursor = if query.limit == 0 {
        rows.clear();
        None
    } else if rows.len() > query.limit {
        rows.truncate(query.limit);
        let last = rows.last().context("item page is empty")?.key.clone();
        Some(URL_SAFE_NO_PAD.encode(serde_json::to_vec(&Cursor {
            account: query.account,
            now: query.now,
            side,
            filter: query.filter.clone(),
            last,
        })?))
    } else {
        None
    };
    let mut page =
        json!({"rows":rows.into_iter().map(|row| row.value).collect::<Vec<_>>(),"cursor":cursor});
    if query.last.is_none() {
        page["total"] = json!(if query.filter.text.is_some() {
            total.min(200)
        } else {
            total
        });
    }
    Ok(page)
}

fn past_rows(
    conn: &std::sync::Mutex<rusqlite::Connection>,
    account: i32,
    store: &SqliteMailStore,
    items: PastItems,
) -> Result<Vec<Row>> {
    let mut rows = Vec::with_capacity(items.mails.len() + items.chats.len());
    for mail in items.mails {
        let summary = store
            .read_blob(mail.blob)
            .ok()
            .and_then(|data| {
                mail_parser::MessageParser::default()
                    .parse(&data)
                    .map(|message| store::MailSummary::from_message(&message))
            })
            .unwrap_or_default();
        rows.push(Row::new(
            Kind::Mail,
            mail.id,
            mail.at,
            json!({
                "title": mail.title,"who":[{"email":mail.from}],"unread":mail.unread,
                "preview":summary.preview,"attachments":summary.attachments,
            }),
        ));
    }
    if !items.chats.is_empty() {
        let conn = conn.lock().map_err(|e| anyhow::anyhow!("{e}"))?;
        for (at, mut chat) in items.chats {
            let id = chat.row["id"]
                .as_str()
                .context("chat row has no ID")?
                .to_owned();
            let who = super::chat::item::decorate(
                &conn,
                account,
                &id,
                &chat.peer_key,
                chat.addresses.theirs.as_deref(),
                chat.previous_address.as_deref(),
                &mut chat.row,
            )?;
            chat.row["title"] = if chat.row["topic"].as_str() == Some("") {
                who[0]["name"]
                    .as_str()
                    .or(who[0]["email"].as_str())
                    .unwrap_or_default()
                    .into()
            } else {
                chat.row["topic"].clone()
            };
            chat.row["who"] = who;
            chat.row["chatKind"] = chat.row["kind"].clone();
            rows.push(Row::new(Kind::Chat, id, at, chat.row));
        }
    }
    Ok(rows)
}

pub(super) async fn query(
    db: &Db,
    mailstore: &std::sync::Arc<SqliteMailStore>,
    account: i32,
    args: Value,
) -> Result<Value> {
    let query = Query::parse(account, args, datetime::Utc::now().timestamp_millis())?;
    let conn = db.conn.clone();
    let mailstore = mailstore.clone();
    let (reply, pending) = tokio::task::spawn_blocking(move || {
        let accounts = {
            let conn = conn.lock().map_err(|e| anyhow::anyhow!("{e}"))?;
            read_accounts(&conn, &query)?
        };
        let next_change = accounts.ahead.as_ref().and_then(|page| page.next_end);
        let mut limited = accounts.window.limited;
        let (mut ahead, ahead_total) = event_rows(accounts.ahead, &mut limited);
        ahead.extend(accounts.held.into_iter().map(held_value));
        let (mut past, past_total) = event_rows(accounts.past, &mut limited);
        let include_mail = query.past && query.filter.shows(Kind::Mail);
        let include_chat = query.past && query.filter.shows(Kind::Chat);
        let mail = if include_mail || include_chat {
            mailstore.item_past(
                account,
                &PastFilter {
                    mail: include_mail,
                    chat: include_chat,
                    people: &accounts.past_chats.addresses,
                    peer_keys: &accounts.past_chats.peers,
                    groups: &accounts.past_chats.groups,
                    group_text_hits: &accounts.past_chats.group_text_hits,
                    held: &accounts.held_ids,
                    text: query.filter.text.as_deref(),
                    cursor: query.last.as_ref().map(SortKey::parts),
                    take: query.limit + 1,
                },
            )?
        } else {
            mailstore.item_push_states(account)
        };
        let (email_state, chat_state, mail_total) = (mail.email_state, mail.chat_state, mail.total);
        past.extend(past_rows(&conn, account, &mailstore, mail)?);
        let mut reply = json!({
            "accountId":account.to_string(), "now":query.now, "nextChange":next_change,
            "searched":["mail","chat"],"states":{
                "Email":email_state.to_string(), "Chat":chat_state.to_string(),
                "Calendar":accounts.calendars_state,
                "CalendarEvent":accounts.events_state, "EmailSubmission":accounts.submissions_state
            },
            "eventsFrom":accounts.window.from,"eventsTo":accounts.window.to,
            "indexPending":accounts.window.pending, "recurrenceLimited":limited
        });
        if query.ahead {
            reply["ahead"] = page(
                &query,
                Side::Ahead,
                ahead,
                ahead_total + accounts.held_total.unwrap_or_default(),
            )?;
        }
        if query.past {
            reply["past"] = page(&query, Side::Past, past, past_total + mail_total)?;
        }
        Ok::<_, anyhow::Error>((reply, accounts.window.pending))
    })
    .await??;
    if pending {
        calendar::refresh(db.conn.clone(), account);
    }
    Ok(reply)
}

#[cfg(all(test, not(debug_assertions)))]
pub(crate) mod benchmark;
#[cfg(test)]
mod tests;
