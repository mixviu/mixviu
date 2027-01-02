// SPDX-License-Identifier: MIT OR Apache-2.0

//! iTIP mail. Delivery owns the summary, calendars own the answer.

use std::borrow::Cow;
use std::collections::HashMap;
use std::sync::Arc;

use anyhow::Result;
use davproto::ical::{self, WrittenTime, invitation as itip};
use mail_parser::{Message, MessagePart, MimeHeaders, PartType};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::db::calendar::invitation::History;

pub(super) mod answer;

use crate::{calendar_occurrence, db::Db, mailstore::SqliteMailStore};

pub(super) const PROPERTY: &str = "https://mixviu.ai/jmap/mail:invitation";
const MAX_UID: usize = 255;
const MAX_TITLE: usize = 200;

#[derive(Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct Summary {
    method: String,
    uid: String,
    sequence: u32,
    stamp: Option<i64>,
    occurrence: Option<String>,
    organiser: Option<String>,
    sent_by: Option<String>,
    me: Option<String>,
    start: Option<Value>,
    title: Option<String>,
    // Private delivery facts. Keep the written zone for detached date matching.
    original: Option<Value>,
    end: Option<i64>,
    part: usize,
}

fn candidate(part: &MessagePart<'_>) -> bool {
    !matches!(part.body, PartType::Message(_))
        && (part.is_content_type("text", "calendar")
            || part.is_content_type("application", "ics")
            || part.attachment_name().is_some_and(|name| {
                name.rsplit_once('.')
                    .is_some_and(|(_, ext)| ext.eq_ignore_ascii_case("ics"))
            }))
}

fn decoded<'a>(part: &'a MessagePart<'_>) -> Option<Cow<'a, str>> {
    use mail_parser::decoders::charsets::map::charset_decoder;

    if part.is_encoding_problem || part.contents().len() > ical::MAX_ITEM_BYTES {
        return None;
    }
    let charset = part.content_type().and_then(|ct| ct.attribute("charset"));
    let decoder = match charset {
        None => None,
        Some(s) if s.eq_ignore_ascii_case("utf-8") || s.eq_ignore_ascii_case("utf8") => None,
        Some(s) => Some(charset_decoder(s.as_bytes())?),
    };
    // The parser has already applied the charset on text/* and the transfer
    // encoding on all parts, including application/ics and unnamed binaries.
    let text = match &part.body {
        PartType::Text(text) | PartType::Html(text) => Cow::Borrowed(text.as_ref()),
        PartType::Binary(bytes) | PartType::InlineBinary(bytes) => match decoder {
            Some(decode) => Cow::Owned(decode(bytes)),
            None => Cow::Borrowed(std::str::from_utf8(bytes).ok()?),
        },
        _ => return None,
    };
    (text.len() <= ical::MAX_ITEM_BYTES && !text.contains('\u{fffd}')).then_some(text)
}

fn last_end(raw: &str, zone: Option<&str>, end: itip::End) -> Option<i64> {
    use calendar_occurrence::{ExpansionStatus, MAX_OCCURRENCES, expand};

    match end {
        itip::End::At(at) => Some(at),
        itip::End::Unknown => None,
        itip::End::Repeats => {
            let schedule = ical::Schedule::read(raw, zone).ok()?;
            let now = datetime::Utc::now().timestamp();
            // expand calls expand_until with the service deadline. Only a
            // complete scan through the end of time can establish expiry.
            let dates = expand(&schedule, now, i64::MAX, MAX_OCCURRENCES);
            (dates.status == ExpansionStatus::Complete)
                .then(|| dates.occurrences.iter().map(|d| d.end).max().unwrap_or(now))
        }
    }
}

pub(crate) struct Incoming {
    summary: Summary,
    event: itip::Event,
}

pub(crate) fn read(
    message: &Message<'_>,
    zone: impl FnOnce() -> Result<Option<String>>,
) -> Option<Incoming> {
    // Embedded messages have their own parts vector. Containers only hold the
    // parts and do not count among the 20.
    let parts = message.parts.iter().enumerate();
    let parts = parts.filter(|(_, p)| !matches!(p.body, PartType::Multipart(_)));
    let zone = std::cell::LazyCell::new(zone);
    for (part, body) in parts.take(20) {
        if !candidate(body) {
            continue;
        }
        let Some(raw) = decoded(body) else { continue };
        // Without the account's zone a floating time would be read wrongly for good.
        let zone = (*zone).as_ref().ok()?.as_deref();
        let Ok(invite) = itip::read(&raw, zone) else {
            continue;
        };
        if invite.uid.len() > MAX_UID {
            continue;
        }
        let event = invite.event;
        let host = event.organiser.as_ref();
        let method = match invite.method {
            itip::Method::Request => "REQUEST",
            itip::Method::Publish => "PUBLISH",
            itip::Method::Reply => "REPLY",
            itip::Method::Cancel => "CANCEL",
        };
        let summary = Summary {
            method: method.into(),
            uid: invite.uid,
            sequence: event.version.sequence,
            stamp: event.version.stamp,
            occurrence: event.original.as_ref().map(WrittenTime::key),
            organiser: host.map(|p| p.address.clone()),
            sent_by: host.and_then(|p| p.sent_by.clone()),
            me: None,
            start: event.start.as_ref().map(WrittenTime::json),
            title: event
                .title
                .as_ref()
                .map(|t| t.chars().take(MAX_TITLE).collect()),
            original: event.original.as_ref().map(WrittenTime::json),
            end: last_end(&raw, zone, invite.last_end),
            part,
        };
        return Some(Incoming { summary, event });
    }
    None
}

/// A fault is an error, never an empty list: without its addresses an
/// account would look like a stranger to its own events.
async fn addresses(db: &Db, email: &str) -> Result<Vec<String>> {
    let listed = match db.aliases.get() {
        Some(store) => crate::props::aliases::sender_addresses(store.as_ref(), email).await?,
        None => vec![email.to_owned()],
    };
    // A guest line may have either form of an international domain.
    Ok(listed
        .iter()
        .flat_map(|a| crate::smtp::envelope::mailbox_addresses(a))
        .collect())
}

impl Incoming {
    pub(crate) async fn for_mailbox(mut self, db: &Db, email: &str) -> Option<String> {
        let addresses = addresses(db, email).await.ok()?;
        self.summary.me = self.event.guest(&addresses).map(|p| p.address.clone());
        serde_json::to_string(&self.summary).ok()
    }
}

struct Held {
    id: String,
    calendar: String,
    event: itip::Stored,
    history: History,
}

type Events = HashMap<String, Option<Held>>;

fn answer(guest: Option<&itip::Person>) -> Option<&'static str> {
    match guest?.answer? {
        itip::Answer::Yes => Some("yes"),
        itip::Answer::Maybe => Some("maybe"),
        itip::Answer::No => Some("no"),
        itip::Answer::Unanswered => None,
    }
}

fn own(host: Option<&String>, addresses: &[String]) -> bool {
    host.is_none_or(|host| addresses.iter().any(|a| a.to_lowercase() == *host))
}

struct Matched<'a> {
    event: &'a itip::Event,
    // The mail names one date and only its series is held.
    first_change: bool,
}

/// `None` when it can't be told, `Some(None)` when that date is not held.
fn matching<'a>(event: &'a itip::Stored, mail: &Summary) -> Option<Option<Matched<'a>>> {
    let main = &event.main;
    let held = |event| Matched {
        event,
        first_change: false,
    };
    let Some(original) = &mail.original else {
        return main.original.is_none().then(|| Some(held(main)));
    };
    let original = WrittenTime::from_json(original)?;
    // Without a series the dates are keyed in the zone of the first one, as in davproto.
    let start = main.original.as_ref().or(main.start.as_ref())?;
    let key = event.zones.original_key(&original, start)?;
    if let Some(date) = event.dates.get(&key) {
        return Some(Some(held(date)));
    }
    Some(main.original.is_none().then_some(Matched {
        event: main,
        first_change: true,
    }))
}

/// Another time at the version we hold is not the event the person answered.
fn same_start(mail: &Summary, held: &itip::Stored, event: &itip::Event) -> bool {
    let sent = mail.start.as_ref().and_then(WrittenTime::from_json);
    let (Some(sent), Some(start)) = (sent, &event.start) else {
        return true;
    };
    sent == *start
        || held
            .zones
            .instant(&sent, false)
            .zip(event.start_at)
            .is_none_or(|(a, b)| a == b)
}

/// First matching row wins. Junk and Trash are removed by the mail query.
/// Nothing here applies a change: `changed` says the calendar is behind the mail.
///
/// | Calendar / mail                                          | State            |
/// | Absent, REQUEST for me from somebody else                | ask              |
/// | Absent otherwise                                         | view             |
/// | Ambiguous, unreadable, ours or different organiser       | view             |
/// | One date, and only other dates of its series are held    | as if absent     |
/// | Neither REQUEST nor CANCEL                               | view             |
/// | Older organiser version, or lower document SEQUENCE     | old              |
/// | (first change also needs a stamp no later than series)  |                  |
/// | Newer, or a CANCEL of what is not cancelled              | changed          |
/// | Same version REQUEST, another start (except first change)| view             |
/// | Cancelled series or matching date                        | cancelled        |
/// | First change of one date, which the series lacks         | changed          |
/// | ACCEPTED / TENTATIVE / DECLINED on our guest line        | yes / maybe / no |
/// | Open guest line after a quiet add                       | added            |
/// | Our guest line is open                                   | ask              |
/// | We are not on the guest list                             | added            |
///
/// `ask` and `changed` become `view` once the mail's own event is over.
/// A document stamp can only prove newer mail. An organiser stamp counts both
/// ways until a phone uploads a higher sequence.
fn state(mail: &Summary, events: &Events, addresses: &[String], now: i64) -> (&'static str, Value) {
    let over = mail.end.is_some_and(|end| end <= now);
    let open = mail.method == "REQUEST"
        && mail.me.is_some()
        && !own(mail.organiser.as_ref(), addresses)
        && !over;
    let absent = (if open { "ask" } else { "view" }, Value::Null);
    let Some(held) = events.get(&mail.uid) else {
        return absent;
    };
    let Some(held) = held else {
        return ("view", Value::Null);
    };
    let main = &held.event.main;
    let matched = matching(&held.event, mail);
    let event = matched.as_ref().and_then(Option::as_ref);
    let event = event.map_or(main, |m| m.event);
    let host = main.organiser.as_ref().map(|p| &p.address);
    let foreign = addresses.is_empty()
        || own(host, addresses)
        || host != mail.organiser.as_ref()
        || event
            .organiser
            .as_ref()
            .is_some_and(|p| Some(&p.address) != host);
    // Such a mail says nothing about the event we hold, so it does not name it.
    if foreign {
        return ("view", Value::Null);
    }
    let matched = match matched {
        Some(Some(matched)) => matched,
        Some(None) => return absent,
        None => return ("view", Value::Null),
    };
    let guest = if event.guests.is_empty() { main } else { event }.guest(addresses);
    let answer = answer(guest);
    let key = date_key(&held.event, event).unwrap_or_default();
    let reference = json!({"id":held.id,"calendarId":held.calendar,"answer":answer,
        "told":held.history.public_told(&key)});
    let cancel = mail.method == "CANCEL";
    if !cancel && mail.method != "REQUEST" {
        return ("view", reference);
    }
    let version = itip::Version {
        sequence: mail.sequence,
        stamp: mail.stamp,
    };
    let known = held
        .history
        .versions
        .get(&key)
        .filter(|v| v.sequence >= event.version.sequence);
    let prior = known.map_or(event.version, |v| itip::Version {
        sequence: v.sequence,
        stamp: v.stamp,
    });
    let order = if matched.first_change {
        version.compare_to_series(prior)
    } else {
        version.compare(prior)
    };
    let cancelled = main.cancelled || event.cancelled;
    let state = if order.is_lt() && (known.is_some() || mail.sequence < prior.sequence) {
        "old"
    } else if order.is_gt() || cancel && !cancelled {
        "changed"
    } else if !cancel && !matched.first_change && !same_start(mail, &held.event, event) {
        "view"
    } else if cancelled {
        "cancelled"
    } else if matched.first_change {
        "changed"
    } else if let Some(answer) = answer {
        answer
    } else if guest.is_some() && !held.history.added {
        "ask"
    } else {
        "added"
    };
    let state = match state {
        "ask" | "changed" if over => "view",
        state => state,
    };
    (state, reference)
}

/// The key of the event itself: empty, or its date if it is one date of a series.
pub(super) fn main_key(raw: &str, zone: Option<&str>) -> String {
    itip::stored(raw, zone)
        .ok()
        .and_then(|doc| date_key(&doc, &doc.main))
        .unwrap_or_default()
}

fn date_key(doc: &itip::Stored, event: &itip::Event) -> Option<String> {
    let base = doc.main.original.as_ref().or(doc.main.start.as_ref())?;
    doc.zones.original_key(event.original.as_ref()?, base)
}

fn summaries(
    store: &SqliteMailStore,
    account: i32,
    ids: &[String],
) -> Result<HashMap<String, Summary>> {
    let set = crate::mailstore::account_id_to_setid(account);
    let ids = serde_json::to_string(ids)?;
    Ok(store.mds().with_set_read(&set, |conn| {
        let read = || -> rusqlite::Result<_> {
            let mut stmt = conn.prepare_cached(
                "SELECT item_id,invitation FROM mail_envelopes e
                 WHERE item_id IN (SELECT value FROM json_each(?1)) AND invitation IS NOT NULL
                 AND NOT EXISTS (SELECT 1 FROM membership m JOIN container c ON c.id=m.container_id
                     WHERE m.item_id=e.item_id AND json_extract(c.attrs,'$.special_use')
                     IN ('\\Junk','\\Trash'))",
            )?;
            let mut result = HashMap::new();
            let mut rows = stmt.query([ids])?;
            while let Some(row) = rows.next()? {
                if let Ok(raw) = row.get_ref(1)?.as_str()
                    && let Ok(mail) = serde_json::from_str(raw)
                {
                    result.insert(row.get(0)?, mail);
                }
            }
            Ok(result)
        };
        read().map_err(|e| mds::Error::Other(e.to_string()))
    })?)
}

#[derive(Clone, PartialEq)]
struct Row {
    history: Option<String>,
    metadata: [Option<String>; 5],
    uid: String,
    id: String,
    calendar: String,
    data: Option<String>,
    zone: Option<String>,
}

#[derive(PartialEq)]
struct CalendarPage {
    email: String,
    zone: Option<String>,
    rows: Vec<Row>,
}

/// A UID is unique only within a calendar. Never select an arbitrary winner,
/// or treat an unreadable document as an empty calendar.
fn held(rows: Vec<Row>) -> Events {
    let mut events = Events::new();
    for row in rows {
        if let Some(duplicate) = events.get_mut(&row.uid) {
            *duplicate = None;
            continue;
        }
        let data = row
            .data
            .and_then(|s| serde_json::from_str::<Value>(&s).ok());
        let event = data
            .as_ref()
            .and_then(|v| ical::raw_ical(v).ok().flatten())
            .and_then(|raw| itip::stored(raw, row.zone.as_deref()).ok());
        let event = event.map(|event| Held {
            id: row.id,
            calendar: row.calendar,
            history: row
                .history
                .as_deref()
                .and_then(|s| serde_json::from_str(s).ok())
                .unwrap_or_default(),
            event,
        });
        events.insert(row.uid, event);
    }
    events
}

fn calendars(conn: &rusqlite::Connection, account: i32, uids: &str) -> Result<CalendarPage> {
    let mut stmt = conn.prepare_cached(
        "SELECT a.email,a.zone,e.uid,e.id,e.calendar_id,e.data,coalesce(c.timezone,a.zone),
                h.data,e.title,e.start_dt,e.end_dt,e.updated_at,d.etag
         FROM accounts a LEFT JOIN calendar_events e ON e.account_id=a.id
             AND e.uid IN (SELECT value FROM json_each(?2))
         LEFT JOIN calendars c ON c.id=e.calendar_id AND c.account_id=a.id
         LEFT JOIN calendar_invitations h ON h.event_id=e.id
         LEFT JOIN calendar_dav_etag d ON d.event_id=e.id
         WHERE a.id=?1",
    )?;
    let mut rows = stmt.query(rusqlite::params![account, uids])?;
    let mut page = CalendarPage {
        email: String::new(),
        zone: None,
        rows: Vec::new(),
    };
    while let Some(row) = rows.next()? {
        page.email = row.get(0)?;
        page.zone = row.get(1)?;
        let Some(uid) = row.get::<_, Option<String>>(2)? else {
            continue;
        };
        page.rows.push(Row {
            uid,
            id: row.get(3)?,
            calendar: row.get(4)?,
            data: row.get_ref(5)?.as_str().ok().map(str::to_owned),
            zone: row.get(6)?,
            history: row.get(7)?,
            metadata: [
                row.get(8)?,
                row.get(9)?,
                row.get(10)?,
                row.get(11)?,
                row.get(12)?,
            ],
        });
    }
    Ok(page)
}

#[derive(Clone)]
pub(super) struct Card {
    offer: answer::Offer,
    over: bool,
    mail: Summary,
    state: &'static str,
    event: Value,
    zone: Option<String>,
}

pub(super) async fn cards(
    db: &Db,
    store: &Arc<SqliteMailStore>,
    account: i32,
    ids: Vec<String>,
    now: i64,
    actions: bool,
) -> Result<HashMap<String, Card>> {
    if ids.is_empty() {
        return Ok(HashMap::new());
    }
    let store = store.clone();
    let conn = db.conn.clone();
    let (mail, page) = tokio::task::spawn_blocking(move || -> Result<_> {
        let mail = summaries(&store, account, &ids)?;
        if mail.is_empty() {
            return Ok((mail, None));
        }
        let uids = serde_json::to_string(&mail.values().map(|m| &m.uid).collect::<Vec<_>>())?;
        let mut page = {
            let conn = conn.lock().map_err(|e| anyhow::anyhow!("{e}"))?;
            calendars(&conn, account, &uids)?
        };
        // The documents are read after the connection is free again.
        let events = held(std::mem::take(&mut page.rows));
        Ok((mail, Some((page, events))))
    })
    .await??;
    let Some((page, events)) = page else {
        return Ok(HashMap::new());
    };
    let addresses = addresses(db, &page.email).await?;
    let mut cards = HashMap::new();
    for (id, mail) in mail {
        let (state, event) = state(&mail, &events, &addresses, now);
        let mut offer = answer::offer(&mail, &events, &addresses, now);
        if actions && offer.would_send() {
            offer.allowed = answer::allowed(db, account, &mail, now).await?;
        }
        cards.insert(
            id,
            Card {
                offer,
                over: mail.end.is_some_and(|end| end <= now),
                mail,
                state,
                event,
                zone: page.zone.clone(),
            },
        );
    }
    Ok(cards)
}

pub(super) async fn decorate(
    db: &Db,
    store: &Arc<SqliteMailStore>,
    account: i32,
    reply: &mut Value,
) -> Result<()> {
    let now = reply["now"].as_i64().unwrap_or_default();
    let Some(rows) = reply
        .pointer_mut("/past/rows")
        .and_then(Value::as_array_mut)
    else {
        return Ok(());
    };
    let ids = rows
        .iter()
        .filter(|row| row["kind"] == "mail")
        .filter_map(|row| row["id"].as_str().map(str::to_owned))
        .collect();
    let cards = cards(db, store, account, ids, now.div_euclid(1000), false).await?;
    for row in rows {
        if row["kind"] == "mail"
            && let Some(card) = row["id"].as_str().and_then(|id| cards.get(id))
        {
            row["invitation"] = json!({
                "method":card.mail.method, "state":card.state,
                "start":card.mail.start, "title":card.mail.title
            });
        }
    }
    Ok(())
}

pub(super) async fn account_addresses(db: &Db, account: i32) -> Result<Vec<String>> {
    let Some(owner) = crate::db::account::get_by_id(&db.conn, account).await? else {
        return Ok(Vec::new());
    };
    addresses(db, &owner.email).await
}

pub(super) fn annotate(item: &mut Value, raw: &str, zone: Option<&str>, addresses: &[String]) {
    item["answer"] = Value::Null;
    // An event without an organiser is the account's own: nobody asked.
    if item["organiser"].is_object()
        && !addresses.is_empty()
        && let Ok(stored) = itip::stored(raw, zone)
    {
        item["organiser"]["me"] = json!(own(
            stored.main.organiser.as_ref().map(|p| &p.address),
            addresses
        ));
        item["answer"] = json!(answer(stored.main.guest(addresses)));
    }
}

fn text_only(value: &mut Value) {
    if let Some(fields) = value.as_object_mut() {
        for key in ["links", "relatedTo", "alarms"] {
            fields.remove(key);
        }
    }
}

impl Summary {
    fn document(
        &self,
        message: &Message<'_>,
        zone: Option<&str>,
    ) -> Option<(String, itip::Invitation)> {
        let raw = decoded(message.parts.get(self.part)?)?;
        let invite = itip::read(&raw, zone).ok()?;
        (invite.uid == self.uid).then(|| (raw.into_owned(), invite))
    }
}

impl Card {
    pub(super) fn project(self, message: &Message<'_>) -> Option<Value> {
        let (raw, invitation) = self.mail.document(message, self.zone.as_deref())?;
        let can = self.offer.can(&invitation, &self.event);
        let mut item = super::calendar::event_item(&raw, self.zone.as_deref(), None, true).ok()?;
        if item["uid"] != self.mail.uid {
            return None;
        }
        text_only(&mut item);
        if let Some(changes) = item["changes"].as_object_mut() {
            for change in changes.values_mut() {
                if let Some(patch) = change.get_mut("patch") {
                    text_only(patch);
                }
            }
        }
        let mut card = serde_json::to_value(self.mail).ok()?;
        for key in ["part", "end", "original"] {
            card.as_object_mut()?.remove(key);
        }
        card["item"] = item;
        card["state"] = json!(self.state);
        card["event"] = self.event;
        card["can"] = can;
        card["at"] = json!(invitation.event.start_at.map(|at| at * 1000));
        card["over"] = json!(self.over);
        if matches!(card["method"].as_str(), Some("REQUEST" | "CANCEL")) {
            card["conflict"] = json!(self.offer.conflict);
        }
        Some(card)
    }
}

#[cfg(test)]
mod tests;

#[cfg(test)]
mod cost {
    #[test]
    #[ignore = "manual timing of the incremental delivery work"]
    fn ordinary_mail() {
        use std::hint::black_box;
        let raw = concat!(
            "From: a@example.org\r\nTo: b@example.org\r\nSubject: Lunch\r\n",
            "Content-Type: multipart/alternative; boundary=x\r\n\r\n",
            "--x\r\nContent-Type: text/plain\r\n\r\nAt noon\r\n",
            "--x\r\nContent-Type: text/html\r\n\r\n<p>At noon</p>\r\n--x--\r\n"
        );
        let mail = mail_parser::MessageParser::default()
            .parse(raw.as_bytes())
            .unwrap();
        let start = std::time::Instant::now();
        for _ in 0..100_000 {
            assert!(super::read(black_box(&mail), || panic!("zone lookup")).is_none());
        }
        println!("ordinary mail: {:?} per walk", start.elapsed() / 100_000);
    }
}
