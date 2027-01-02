// SPDX-License-Identifier: MIT OR Apache-2.0

//! Prepare from an unlocked snapshot, then compare and commit under the queue lock.

use super::*;
use crate::db::calendar::{
    self,
    invitation::{Change, Told, Version},
};
use crate::jmap::{submission, types::SetError};
use crate::mailstore::MailStore;
use crate::smtp::{envelope, queue};
use anyhow::Context;
use rusqlite::OptionalExtension;
use uuid::Uuid;

#[derive(Debug, Clone, Copy)]
struct Refusal(&'static str, &'static str, &'static str);

impl std::fmt::Display for Refusal {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.2)
    }
}
impl std::error::Error for Refusal {}

const fn invalid(field: &'static str, reason: &'static str) -> Refusal {
    Refusal("invalidProperties", field, reason)
}

const UNREADABLE: Refusal = invalid(
    "invitation",
    "Cannot read this invitation. Ask the organiser to send it again.",
);
const OWN: Refusal = invalid(
    "invitation",
    "Has the id of one of your own events. Open your calendar instead.",
);
const OTHER: Refusal = invalid(
    "invitation",
    "Your calendar has this id from another organiser. Check with the organiser.",
);
const CANCELLED: Refusal = invalid(
    "answer",
    "This event is cancelled. Check with the organiser.",
);
const GUEST: Refusal = invalid(
    "answer",
    "You are not on the guest list. Add the event without telling the organiser.",
);
const OVER: Refusal = Refusal(
    "eventOver",
    "answer",
    "This event is over. Add it without telling the organiser.",
);
const DATE: Refusal = invalid("occurrence", "Choose an existing date of this series.");
const CALENDAR: Refusal = invalid(
    "calendarId",
    "Choose one of your calendars that takes events.",
);
const MISSING: Refusal = Refusal("notFound", "id", "Event not found. Refresh your calendar.");
const DUPLICATE: Refusal = invalid(
    "invitation",
    "Your calendar has this id more than once. Remove the duplicate first.",
);
const CHANGED: Refusal = Refusal(
    "invitationChanged",
    "invitation",
    "Your calendar has the earlier version. Apply the change first.",
);
const OLD: Refusal = invalid(
    "invitation",
    "An older version. Answer the event by its id.",
);
const OPEN: Refusal = invalid("resend", "There is no stored answer. Answer first.");

#[derive(Clone)]
pub(super) struct Offer {
    pub(super) conflict: Option<&'static str>,
    answer: Result<(), Refusal>,
    add: Result<(), Refusal>,
    pub(super) allowed: bool,
}

impl Offer {
    fn blocked(reason: Refusal, conflict: Option<&'static str>) -> Self {
        Self {
            conflict,
            answer: Err(reason),
            add: Err(reason),
            allowed: false,
        }
    }

    pub(super) fn would_send(&self) -> bool {
        self.allowed && self.answer.is_ok()
    }

    pub(super) fn can(&self, invite: &itip::Invitation, event: &Value) -> Value {
        let mut can = Vec::new();
        if !invite.event.cancelled {
            let send = self.would_send();
            if send {
                can.extend(["yes", "maybe", "no"]);
            }
            if self.add.is_ok() {
                can.push("add");
            }
            if send && event["answer"].is_string() {
                can.push("resend");
            }
        }
        json!(can)
    }
}

fn valid(address: &str) -> bool {
    envelope::valid_address(address, false) && ical::contact_address(address).is_some()
}

pub(super) fn offer(mail: &Summary, events: &Events, addresses: &[String], now: i64) -> Offer {
    let blocked = |reason| Offer::blocked(reason, None);
    if !matches!(mail.method.as_str(), "REQUEST" | "CANCEL" | "PUBLISH") {
        return blocked(invalid(
            "invitation",
            "This is a reply. Open the original invitation.",
        ));
    }
    let mut invited = true;
    let mut ours = mail.me.as_ref().is_some_and(|a| addresses.contains(a));
    if let Some(held) = events.get(&mail.uid) {
        let Some(held) = held else {
            return blocked(DUPLICATE);
        };
        let host = held.event.main.organiser.as_ref().map(|p| &p.address);
        if own(host, addresses) {
            return Offer::blocked(OWN, Some("own"));
        }
        if host != mail.organiser.as_ref() {
            return Offer::blocked(OTHER, Some("organiser"));
        }
        match matching(&held.event, mail) {
            None => return blocked(UNREADABLE),
            Some(None) if mail.method != "REQUEST" => return blocked(UNREADABLE),
            Some(None) => {}
            Some(Some(m)) => {
                if m.event
                    .organiser
                    .as_ref()
                    .is_some_and(|p| Some(&p.address) != host)
                {
                    return Offer::blocked(OTHER, Some("organiser"));
                }
                let guest = if m.event.guests.is_empty() {
                    &held.event.main
                } else {
                    m.event
                };
                // The invited alias may be gone since, with another line still ours.
                let another = guest.guest(addresses).is_some();
                invited = another
                    || mail
                        .me
                        .as_ref()
                        .is_some_and(|me| guest.guest(&[me]).is_some());
                ours |= another;
                match state(mail, events, addresses, i64::MIN).0 {
                    "changed" => return blocked(CHANGED),
                    "old" => return blocked(OLD),
                    "cancelled" => return blocked(CANCELLED),
                    "view" if mail.method == "REQUEST" => {
                        return blocked(invalid(
                            "invitation",
                            "The start differs from your calendar. Answer the event by its id.",
                        ));
                    }
                    _ => {}
                }
                if held.event.cancelled(m.event) {
                    return blocked(CANCELLED);
                }
            }
        }
    }
    if mail.method == "CANCEL" {
        return blocked(CANCELLED);
    }
    if own(mail.organiser.as_ref(), addresses) {
        return blocked(invalid(
            "invitation",
            "You cannot answer your own event. Open your calendar instead.",
        ));
    }
    let answer = if mail.method != "REQUEST" || !invited || mail.me.is_none() {
        Err(GUEST)
    } else if mail.end.is_some_and(|end| end <= now) {
        Err(OVER)
    } else if !mail.organiser.as_deref().is_some_and(valid)
        || !mail.me.as_deref().is_some_and(valid)
    {
        Err(UNREADABLE)
    } else {
        Ok(())
    };
    Offer {
        answer,
        add: Ok(()),
        conflict: None,
        allowed: ours,
    }
}

pub(super) async fn allowed(db: &Db, account: i32, mail: &Summary, now: i64) -> Result<bool> {
    use crate::submission_guard::{check_on, refuse_locked};
    let Some(host) = mail.organiser.clone() else {
        return Ok(false);
    };
    let conn = db.conn.clone();
    tokio::task::spawn_blocking(move || {
        let conn = conn
            .lock()
            .map_err(|_| anyhow::anyhow!("calendar unavailable"))?;
        Ok(refuse_locked(&conn, account)
            .and_then(|_| check_on(&conn, account, &[host], now, 1))
            .is_ok())
    })
    .await?
}

pub(in crate::jmap) fn requested(obj: &Value) -> bool {
    ["invitation", "answer", "resend", "occurrence"]
        .iter()
        .any(|k| obj.get(k).is_some())
}

#[derive(Clone)]
struct Request {
    id: Option<String>,
    mail: Option<String>,
    calendar: Option<String>,
    occurrence: Option<String>,
    response: Option<itip::Answer>,
    resend: bool,
    add: bool,
}

impl Request {
    fn parse(id: Option<&str>, obj: &Value) -> Result<Self, Refusal> {
        let create = id.is_none();
        let keys = if create {
            &["invitation", "calendarId", "answer", "occurrence"][..]
        } else {
            &["answer", "occurrence", "resend"][..]
        };
        if !obj
            .as_object()
            .is_some_and(|o| o.keys().all(|k| keys.contains(&k.as_str())))
        {
            return Err(invalid(
                "",
                "Send an invitation answer separately from item fields.",
            ));
        }
        let resend = match obj.get("resend") {
            None => false,
            Some(Value::Bool(value)) => *value,
            _ => return Err(invalid("resend", "Use true to resend an answer.")),
        };
        let response = match obj.get("answer").and_then(Value::as_str) {
            Some("yes") => Some(itip::Answer::Yes),
            Some("maybe") => Some(itip::Answer::Maybe),
            Some("no") => Some(itip::Answer::No),
            Some("add") if create => None,
            None if resend && obj.get("answer").is_none() => None,
            _ => {
                return Err(invalid(
                    "answer",
                    "Choose yes, maybe or no. Only create accepts add.",
                ));
            }
        };
        let occurrence = obj
            .get("occurrence")
            .map(|v| {
                v.as_str()
                    .filter(|s| !s.is_empty() && s.len() <= 32)
                    .map(str::to_owned)
                    .ok_or(DATE)
            })
            .transpose()?;
        let mail = if create {
            Some(
                obj["invitation"]
                    .as_str()
                    .and_then(|s| s.parse::<Uuid>().ok())
                    .ok_or(UNREADABLE)?
                    .to_string(),
            )
        } else {
            None
        };
        let calendar = if create {
            Some(obj["calendarId"].as_str().ok_or(CALENDAR)?.to_owned())
        } else {
            None
        };
        Ok(Self {
            id: id.map(str::to_owned),
            mail,
            calendar,
            occurrence,
            response,
            resend,
            add: create && response.is_none(),
        })
    }
}

struct Source {
    mail: Summary,
    incoming: itip::Invitation,
    sender: Option<String>,
    raw: String,
}

struct Snapshot {
    uid: String,
    page: CalendarPage,
    calendar: String,
    zone: Option<String>,
    source: Option<Source>,
}

fn snapshot(db: &Db, store: &SqliteMailStore, account: i32, request: &Request) -> Result<Snapshot> {
    let mail = if let Some(id) = &request.mail {
        Some(
            summaries(store, account, std::slice::from_ref(id))?
                .remove(id)
                .ok_or(UNREADABLE)?,
        )
    } else {
        None
    };
    let (uid, page, calendar, zone) = {
        let conn = db
            .conn
            .lock()
            .map_err(|_| anyhow::anyhow!("calendar unavailable"))?;
        let uid = match &mail {
            Some(m) => m.uid.clone(),
            None => conn
                .query_row(
                    "SELECT uid FROM calendar_events WHERE account_id=?1 AND id=?2",
                    rusqlite::params![account, request.id],
                    |r| r.get::<_, String>(0),
                )
                .optional()?
                .ok_or(MISSING)?,
        };
        let page = calendars(&conn, account, &json!([uid]).to_string())?;
        let (calendar, zone) = match page.rows.as_slice() {
            [] => {
                let id = request.calendar.clone().ok_or(MISSING)?;
                let zone =
                    calendar::invitation::destination(&conn, account, &id)?.ok_or(CALENDAR)?;
                (id, zone)
            }
            [row] => (row.calendar.clone(), row.zone.clone()),
            _ => return Err(DUPLICATE.into()),
        };
        (uid, page, calendar, zone)
    };
    let source = if let (Some(mail), Some(id)) = (mail, &request.mail) {
        let record = store.get_email(account, mds::ItemId(id.parse()?))?;
        let bytes =
            crate::attachments::read_message(store, &record.blob_hash).map_err(|_| UNREADABLE)?;
        let (_, raw) = crate::attachments::inspect_projected(&bytes, None, false, |message, _| {
            mail.document(message, page.zone.as_deref())
        })
        .map_err(|_| UNREADABLE)?;
        let (raw, incoming) = raw.ok_or(UNREADABLE)?;
        Some(Source {
            mail,
            incoming,
            sender: record.verified_from.map(|v| v.address),
            raw,
        })
    } else {
        None
    };
    Ok(Snapshot {
        uid,
        page,
        calendar,
        zone,
        source,
    })
}

impl Snapshot {
    fn current(&self, tx: &rusqlite::Transaction<'_>, account: i32) -> Result<bool> {
        let page = calendars(tx, account, &json!([self.uid]).to_string())?;
        Ok(page == self.page
            && (!page.rows.is_empty()
                || calendar::invitation::destination(tx, account, &self.calendar)?
                    == Some(self.zone.clone())))
    }
}

fn document(
    snapshot: &Snapshot,
    req: &Request,
    addresses: &[String],
    now: i64,
) -> Result<(String, History, bool)> {
    let row = snapshot.page.rows.first();
    let raw = row
        .map(|row| -> Result<String> {
            let data: Value = serde_json::from_str(row.data.as_deref().ok_or(UNREADABLE)?)
                .map_err(|_| UNREADABLE)?;
            Ok(ical::raw_ical(&data)
                .ok()
                .flatten()
                .ok_or(UNREADABLE)?
                .to_owned())
        })
        .transpose()?;
    let history = row
        .and_then(|r| r.history.as_deref())
        .map(serde_json::from_str)
        .transpose()?
        .unwrap_or_default();
    let Some(source) = &snapshot.source else {
        return Ok((raw.ok_or(MISSING)?, history, false));
    };
    let events = held(snapshot.page.rows.clone());
    if events.get(&snapshot.uid).is_some_and(Option::is_none) {
        return Err(UNREADABLE.into());
    }
    let offer = offer(&source.mail, &events, addresses, now);
    if req.add {
        offer.add?;
    } else {
        offer.answer?;
    }
    let zone = snapshot.zone.as_deref();
    let incoming = &source.incoming;
    if incoming.event.cancelled {
        return Err(CANCELLED.into());
    }
    let Some(raw) = raw else {
        return Ok((
            itip::prepare(&source.raw, None).map_err(|_| UNREADABLE)?,
            history,
            true,
        ));
    };
    if let Some(Some(held)) = events.get(&snapshot.uid)
        && let Some(None) = matching(&held.event, &source.mail)
    {
        // apply may replace other dates in a batch. Only a single new date is admissible here.
        if !incoming.changes.is_empty() {
            return Err(CHANGED.into());
        }
        let merged = itip::apply(&raw, &source.raw, source.mail.me.as_deref(), zone)
            .map_err(|_| UNREADABLE)?;
        return Ok((merged, history, true));
    }
    Ok((raw, history, false))
}

fn key_for(
    snapshot: &Snapshot,
    req: &Request,
    doc: &itip::Stored,
    raw: &str,
) -> Result<Option<String>> {
    let mailed = snapshot
        .source
        .as_ref()
        .and_then(|s| s.mail.original.as_ref());
    let implicit = if let Some(original) = mailed {
        let original = WrittenTime::from_json(original).ok_or(DATE)?;
        let base = doc
            .main
            .original
            .as_ref()
            .or(doc.main.start.as_ref())
            .ok_or(DATE)?;
        Some(doc.zones.original_key(&original, base).ok_or(DATE)?)
    } else if doc.main.original.is_some() && req.occurrence.is_none() {
        if doc.dates.len() != 1 {
            return Err(DATE.into());
        }
        date_key(doc, &doc.main)
    } else {
        None
    };
    if let Some(key) = &req.occurrence {
        // A cancelled date exists too: `plan` says that it is cancelled.
        if implicit.as_ref().is_some_and(|i| i != key)
            || !doc.dates.contains_key(key)
                && !itip::has_date(raw, snapshot.zone.as_deref(), key).unwrap_or(false)
        {
            return Err(DATE.into());
        }
        return Ok(Some(key.clone()));
    }
    Ok(implicit)
}

fn remember(history: &mut History, source: &Source, id: &str, doc: &itip::Stored, inserted: bool) {
    // Who forwards an invitation isn't trusted with changes to the event.
    if history.mail.is_none() && source.mail.me.is_some() {
        history.sender = source.sender.clone();
        history.mail = Some(id.to_owned());
    }
    if inserted && doc.main.original.is_none() {
        for (key, date) in &doc.dates {
            history.versions.entry(key.clone()).or_insert(Version {
                sequence: date.version.sequence,
                stamp: date.version.stamp,
            });
        }
    }
    let key = if source.mail.occurrence.is_none() {
        String::new()
    } else if let Some(Some(m)) = matching(doc, &source.mail)
        && let Some(key) = date_key(doc, m.event)
    {
        key
    } else {
        return;
    };
    let version = Version {
        sequence: source.mail.sequence,
        stamp: source.mail.stamp,
    };
    if history
        .versions
        .get(&key)
        .is_none_or(|prior| prior.sequence < version.sequence)
    {
        history.versions.insert(key, version);
    }
}

struct Reply {
    from: String,
    to: String,
    bytes: Vec<u8>,
    key: String,
}

fn render(me: &str, host: &str, title: &str, response: &str, calendar: String) -> Result<Vec<u8>> {
    use mail_builder::{MessageBuilder, headers::content_type::ContentType, mime::MimePart};
    let (prefix, text) = match response {
        "yes" => ("Accepted", "I accept your invitation."),
        "maybe" => ("Tentative", "I may be able to attend."),
        _ => ("Declined", "I decline your invitation."),
    };
    let title: String = title
        .chars()
        .filter(|c| !c.is_control() && !matches!(c, '\u{2028}' | '\u{2029}'))
        .take(MAX_TITLE)
        .collect();
    let subject = format!("{prefix}: {title}");
    let domain = me.rsplit_once('@').ok_or(GUEST)?.1;
    let id = format!("{}@{domain}", Uuid::new_v4());
    let plain = MimePart::new(
        ContentType::new("text/plain").attribute("charset", "utf-8"),
        text,
    );
    let part = MimePart::new(
        ContentType::new("text/calendar")
            .attribute("method", "REPLY")
            .attribute("charset", "utf-8"),
        calendar,
    );
    Ok(MessageBuilder::new()
        .from(me)
        .to(host)
        .subject(subject.as_str())
        .message_id(id.as_str())
        .body(MimePart::new(
            ContentType::new("multipart/alternative"),
            vec![plain, part],
        ))
        .write_to_vec()?)
}

fn response(event: &itip::Event, me: &str) -> Option<itip::Answer> {
    event
        .guest(&[me])?
        .answer
        .filter(|a| *a != itip::Answer::Unanswered)
}

fn series_changes(doc: &itip::Stored, history: &History, me: &str, target: itip::Answer) -> bool {
    let prior = response(&doc.main, me);
    prior != Some(target)
        || doc.dates.iter().any(|(key, date)| {
            !date.cancelled
                && !history.told.contains_key(key)
                && date.guest(&[me]).is_some()
                && response(date, me).is_none()
        })
}

/// Does the date keep this answer when the series gets another one? If not,
/// it is written and told once, even though the series already says the same.
fn stands_alone(
    doc: &itip::Stored,
    history: &History,
    me: &str,
    target: itip::Answer,
    key: &str,
) -> bool {
    doc.dates
        .get(key)
        .is_some_and(|date| date.guest(&[me]).is_some())
        && (doc.main.original.is_some()
            || history.told.contains_key(key)
            || response(&doc.main, me) != Some(target))
}

struct Target<'a> {
    doc: &'a itip::Stored,
    guests: &'a itip::Event,
    event: &'a itip::Event,
    host: &'a str,
    id: Uuid,
    zone: Option<&'a str>,
    key: Option<String>,
    now: i64,
    inserted: bool,
}

impl Target<'_> {
    fn apply(
        self,
        req: &Request,
        raw: &mut String,
        history: &mut History,
    ) -> Result<(Option<Reply>, bool)> {
        let Self {
            doc,
            guests,
            host,
            event,
            key,
            id,
            zone,
            now,
            inserted,
        } = self;
        let mut reply = None;
        let mut changed = inserted;
        if req.add {
            history.added = history
                .me
                .as_ref()
                .is_none_or(|a| response(guests, a).is_none());
        } else {
            if last_end(
                raw,
                zone,
                itip::stored_end(raw, zone).map_err(|_| UNREADABLE)?,
            )
            .is_some_and(|end| end <= now)
            {
                return Err(OVER.into());
            }
            let me = history.me.as_deref().ok_or(GUEST)?;
            if !valid(me) || !valid(host) || guests.guest(&[me]).is_none() {
                return Err(GUEST.into());
            }
            let current = response(guests, me);
            let target = req.response.or(current).ok_or(OPEN)?;
            let changes = if req.response.is_none() {
                false
            } else if inserted {
                true
            } else if let Some(k) = &key {
                current != Some(target) || !stands_alone(doc, history, me, target, k)
            } else {
                series_changes(doc, history, me, target)
            };
            if changes || req.resend {
                let stamp = now.max(history.last_stamp.unwrap_or_default().saturating_add(1));
                let marked =
                    itip::set_answer_except(raw, me, target, key.as_deref(), zone, stamp, |k| {
                        history.told.contains_key(k)
                    })
                    .map_err(|_| UNREADABLE)?;
                let calendar = itip::reply(&marked, me, key.as_deref(), zone, stamp)
                    .map_err(|_| UNREADABLE)?;
                if changes {
                    *raw = marked;
                    changed = true;
                }
                let label = match target {
                    itip::Answer::Yes => "yes",
                    itip::Answer::Maybe => "maybe",
                    itip::Answer::No => "no",
                    itip::Answer::Unanswered => return Err(OPEN.into()),
                };
                history.n = history
                    .n
                    .checked_add(1)
                    .context("reply counter exhausted")?;
                history.last_stamp = Some(stamp);
                history.told.insert(
                    key.unwrap_or_default(),
                    Told {
                        answer: label.into(),
                        sequence: event.version.sequence,
                        n: history.n,
                        at: now,
                    },
                );
                let title = event
                    .title
                    .as_ref()
                    .or(doc.main.title.as_ref())
                    .map_or("", String::as_str);
                reply = Some(Reply {
                    from: me.into(),
                    to: host.to_owned(),
                    bytes: render(me, host, title, label, calendar)?,
                    key: format!("invitation:{id}:{}", history.n),
                });
            }
            if history.added {
                let stored = itip::stored(raw, zone).map_err(|_| UNREADABLE)?;
                history.end_quiet_add(&stored.main);
            }
        }
        Ok((reply, changed))
    }
}

fn plan(
    snapshot: &Snapshot,
    req: &Request,
    addresses: &[String],
) -> Result<(Change, Option<Reply>)> {
    let now = datetime::Utc::now().timestamp();
    let zone = snapshot.zone.as_deref();
    let (mut raw, mut history, inserted) = document(snapshot, req, addresses, now)?;
    let row = snapshot.page.rows.first();
    let id = match row {
        Some(row) => row.id.parse()?,
        None => Uuid::new_v4(),
    };
    let prior = history.clone();
    let doc = itip::stored(&raw, zone).map_err(|_| UNREADABLE)?;
    // First, since a cancelled series has no dates left to choose from.
    if doc.main.original.is_none() && doc.main.cancelled {
        return Err(CANCELLED.into());
    }
    let key = key_for(snapshot, req, &doc, &raw)?;
    let date = key.as_ref().and_then(|k| doc.dates.get(k));
    let event = date.unwrap_or(&doc.main);
    if doc.cancelled(event) {
        return Err(CANCELLED.into());
    }
    let host = doc.main.organiser.as_ref().map(|h| &h.address);
    if own(host, addresses) {
        return Err(OWN.into());
    }
    let host = host.ok_or(OWN)?;
    if doc
        .dates
        .values()
        .any(|d| d.organiser.as_ref().is_some_and(|p| p.address != *host))
    {
        return Err(OTHER.into());
    }
    let guests = if event.guests.is_empty() {
        &doc.main
    } else {
        event
    };
    if let (Some(source), Some(mail)) = (&snapshot.source, &req.mail) {
        remember(&mut history, source, mail, &doc, inserted);
        history.me = source.mail.me.clone().or(history.me);
    }
    // The invited alias may be gone since. Another guest line may still be ours.
    if !history
        .me
        .as_ref()
        .is_some_and(|a| addresses.contains(a) && guests.guest(&[a]).is_some())
        && let Some(guest) = guests.guest(addresses)
    {
        history.me = Some(guest.address.clone());
    }
    let target = Target {
        doc: &doc,
        guests,
        host,
        event,
        key,
        id,
        zone,
        now,
        inserted,
    };
    let (reply, changed) = target.apply(req, &mut raw, &mut history)?;
    let document = if changed {
        let mut parsed = ical::parse_dav_ics(&raw, zone).map_err(|_| UNREADABLE)?;
        if parsed.uid.as_deref() != Some(&snapshot.uid) {
            return Err(UNREADABLE.into());
        }
        if let Some(data) = row.and_then(|r| r.data.as_deref()) {
            parsed.data = serde_json::from_str(data)?;
            parsed.data[ical::RAW_ICAL_KEY] = json!(raw);
        }
        Some(parsed)
    } else {
        None
    };
    let history = (row.is_none_or(|r| r.history.is_none()) || history != prior).then_some(history);
    Ok((
        Change {
            id,
            calendar: snapshot.calendar.clone(),
            uid: snapshot.uid.clone(),
            zone: snapshot.zone.clone(),
            new: row.is_none(),
            document,
            history,
        },
        reply,
    ))
}

#[derive(Clone, Copy)]
pub(in crate::jmap) struct Mail<'a> {
    pub store: &'a Arc<SqliteMailStore>,
    pub aliases: &'a Arc<::props::Runtime>,
}

async fn attempt(
    db: &Db,
    mail: Mail<'_>,
    account: i32,
    request: Request,
    expected: Option<String>,
) -> Result<Option<Value>> {
    let store = mail.store.clone();
    let reader = db.clone();
    let req = request.clone();
    let state = expected.clone();
    let snapshot = tokio::task::spawn_blocking(move || {
        {
            let conn = reader
                .conn
                .lock()
                .map_err(|_| anyhow::anyhow!("calendar unavailable"))?;
            calendar::check_event_state(&conn, account, state)?;
        }
        snapshot(&reader, &store, account, &req)
    })
    .await??;
    let addresses = addresses(db, &snapshot.page.email).await?;
    let (snapshot, change, reply) = tokio::task::spawn_blocking(move || -> Result<_> {
        let (change, reply) = plan(&snapshot, &request, &addresses)?;
        Ok((snapshot, change, reply))
    })
    .await??;
    let submission = if let Some(reply) = reply {
        Some(
            submission::Prepared::invitation(
                db,
                mail.store,
                mail.aliases,
                account,
                reply.from,
                reply.to,
                reply.bytes,
                reply.key,
            )
            .await?,
        )
    } else {
        None
    };
    let result = json!({"id":change.id,"calendarId":change.calendar,"uid":change.uid,
        "sent":submission.is_some()});
    #[cfg(test)]
    crate::jmap::state_write::pause(crate::jmap::state_write::Point::BeforeAnswer).await;
    let effects = queue::enqueue_transaction(db, move |tx| {
        calendar::check_event_state(tx, account, expected)?;
        if !snapshot.current(tx, account)? {
            return Ok((None, false));
        }
        let queued = submission.is_some();
        if let Some(submission) = submission {
            submission.queue_reply(tx)?;
        }
        Ok((Some(change.write(tx, account)?), queued))
    })
    .await?;
    if let Some(effects) = effects {
        effects.committed(db, account);
        Ok(Some(result))
    } else {
        Ok(None)
    }
}

fn refusal(error: Refusal, obj: &Value) -> SetError {
    let Refusal(kind, field, description) = error;
    let properties = if field.is_empty() {
        obj.as_object()
            .into_iter()
            .flat_map(|map| map.keys().cloned())
            .collect()
    } else if kind == "invalidProperties" {
        vec![field.to_owned()]
    } else {
        Vec::new()
    };
    SetError {
        error_type: kind.into(),
        description: Some(description.into()),
        properties,
        ..Default::default()
    }
}

pub(in crate::jmap) async fn set(
    db: &Db,
    mail: Option<Mail<'_>>,
    account: i32,
    id: Option<&str>,
    obj: &Value,
    expected: Option<String>,
) -> Result<Result<Value, SetError>> {
    let request = match Request::parse(id, obj) {
        Ok(request) => request,
        Err(error) => return Ok(Err(refusal(error, obj))),
    };
    if let Some(mail) = mail {
        for _ in 0..3 {
            match attempt(db, mail, account, request.clone(), expected.clone()).await {
                Ok(Some(result)) => return Ok(Ok(result)),
                Ok(None) => continue,
                Err(error) if error.is::<calendar::EventStateMismatch>() => {
                    return Err(crate::jmap::calendar::state_mismatch());
                }
                Err(error) => {
                    return Ok(Err(match error.downcast_ref::<Refusal>() {
                        Some(reason) => refusal(*reason, obj),
                        None => submission::submission_error(&error),
                    }));
                }
            }
        }
    }
    Ok(Err(SetError {
        error_type: "serverFail".into(),
        description: Some("Cannot save this answer. Please try again.".into()),
        ..Default::default()
    }))
}
