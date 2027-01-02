// SPDX-License-Identifier: MIT OR Apache-2.0

//! iTIP documents carried by mail. Sender verification and delivery belong to the caller.

use std::cmp::Ordering;
use std::collections::{HashMap, HashSet};

use anyhow::{Context, Result, bail, ensure};

use super::document::{Component, Document, Property};
use super::model::{self, cancelled, duration, time_property};
use super::{Schedule, WrittenTime, Zones, contact_address, unescape_text};

mod end;
mod merge;
mod write;

pub use merge::{apply, compare};
pub use write::{prepare, reply, set_answer, set_answer_except};

#[cfg(test)]
mod tests;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Method {
    Request,
    Publish,
    Cancel,
    Reply,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Answer {
    Yes,
    Maybe,
    No,
    Unanswered,
}

impl Answer {
    pub(super) fn parse(value: &str) -> Option<Self> {
        match value.to_ascii_uppercase().as_str() {
            "ACCEPTED" => Some(Self::Yes),
            "TENTATIVE" => Some(Self::Maybe),
            "DECLINED" => Some(Self::No),
            "NEEDS-ACTION" => Some(Self::Unanswered),
            _ => None,
        }
    }

    pub fn label(self) -> Option<&'static str> {
        match self {
            Self::Yes => Some("yes"),
            Self::Maybe => Some("maybe"),
            Self::No => Some("no"),
            Self::Unanswered => None,
        }
    }

    pub(super) fn token(self) -> &'static str {
        match self {
            Self::Yes => "ACCEPTED",
            Self::Maybe => "TENTATIVE",
            Self::No => "DECLINED",
            Self::Unanswered => "NEEDS-ACTION",
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Version {
    pub sequence: u32,
    /// UTC seconds since 1970.
    pub stamp: Option<i64>,
}

impl Version {
    fn read(event: &Component) -> Result<Self> {
        let sequence = event
            .value("SEQUENCE")
            .unwrap_or("0")
            .parse()
            .ok()
            .context("invalid SEQUENCE")?;
        let stamp = time_property(event, "DTSTAMP")
            .filter(|t| matches!(t, WrittenTime::Utc(_)))
            .and_then(|t| super::zones::utc_seconds(&t));
        Ok(Self { sequence, stamp })
    }

    /// A missing stamp cannot win a tie or establish that a change is later.
    pub fn compare(self, stored: Self) -> Ordering {
        self.sequence.cmp(&stored.sequence).then_with(|| {
            self.stamp
                .zip(stored.stamp)
                .map_or(Ordering::Equal, |(a, b)| a.cmp(&b))
        })
    }

    /// Order the first change of one date against its series. Some programs
    /// count SEQUENCE for each date on its own, so the stamps decide first.
    pub fn compare_to_series(self, series: Self) -> Ordering {
        self.stamp
            .zip(series.stamp)
            .map_or(Ordering::Equal, |(a, b)| a.cmp(&b))
            .then(self.sequence.cmp(&series.sequence))
    }
}

#[derive(Debug)]
pub struct Person {
    pub address: String,
    pub name: Option<String>,
    pub sent_by: Option<String>,
    pub role: Option<String>,
    pub answer: Option<Answer>,
}

fn address(value: &str) -> String {
    let value = value.trim().to_lowercase();
    value.strip_prefix("mailto:").unwrap_or(&value).to_owned()
}

pub(super) fn mailbox(p: &Property) -> String {
    let value = address(&p.value);
    // Some clients use a directory URI and supply the mailbox separately.
    if value.starts_with("urn:")
        && let Some(email) = p.parameter("EMAIL")
    {
        return address(email);
    }
    value
}

fn person(p: &Property) -> Person {
    Person {
        address: mailbox(p),
        name: p.parameter("CN").map(str::to_owned),
        sent_by: p.parameter("SENT-BY").map(address),
        role: p.parameter("ROLE").map(str::to_owned),
        answer: p.parameter("PARTSTAT").and_then(Answer::parse),
    }
}

pub(super) fn attendees(event: &Component) -> impl Iterator<Item = &Property> {
    event.properties.iter().filter(|p| p.name == "ATTENDEE")
}

#[derive(Debug)]
pub struct Event {
    pub cancelled: bool,
    pub version: Version,
    pub original: Option<WrittenTime>,
    pub organiser: Option<Person>,
    pub guests: Vec<Person>,
    pub start: Option<WrittenTime>,
    pub start_at: Option<i64>,
    pub title: Option<String>,
}

impl Event {
    /// The mailbox comes first, followed by aliases in the caller's order.
    pub fn guest(&self, addresses: &[impl AsRef<str>]) -> Option<&Person> {
        addresses.iter().find_map(|a| {
            let key = address(a.as_ref());
            contact_address(&key)?;
            self.guests.iter().find(|p| p.address == key)
        })
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum End {
    /// Last explicit end, in UTC seconds since 1970.
    At(i64),
    /// The caller must expand the master's RRULE, even if it has a COUNT or UNTIL.
    Repeats,
    Unknown,
}

#[derive(Debug)]
pub struct Invitation {
    pub method: Method,
    pub uid: String,
    /// Master first, or the first detached date when there is no master.
    pub event: Event,
    pub changes: Vec<Event>,
    pub repeats: bool,
    pub last_end: End,
}

#[derive(Debug)]
pub struct Reply {
    pub uid: String,
    pub guest: String,
    pub answer: Answer,
    pub version: Version,
    pub original: Option<WrittenTime>,
}

struct Calendar<'a> {
    doc: Document<'a>,
    zones: Zones,
    method: Option<Method>,
    primary: usize,
    dates: HashMap<String, usize>,
}

fn method(doc: &Document<'_>, mail: bool) -> Result<Option<Method>> {
    let mut methods = doc.components.iter().enumerate().flat_map(|(i, c)| {
        c.properties
            .iter()
            .filter_map(move |p| (p.name == "METHOD").then_some((i, p.value.as_str())))
    });
    let first = methods.next();
    if !mail {
        ensure!(first.is_none(), "stored calendar has METHOD");
        return Ok(None);
    }
    let Some((0, value)) = first else {
        bail!("expected METHOD on VCALENDAR");
    };
    ensure!(methods.next().is_none(), "multiple METHOD lines");
    Ok(Some(match value.to_ascii_uppercase().as_str() {
        "REQUEST" => Method::Request,
        "PUBLISH" => Method::Publish,
        "CANCEL" => Method::Cancel,
        "REPLY" => Method::Reply,
        _ => bail!("unsupported invitation METHOD"),
    }))
}

fn validate_event(event: &Component, method: Option<Method>) -> Result<()> {
    let mut seen = HashSet::new();
    for p in &event.properties {
        match p.name.as_str() {
            "UID" | "ORGANIZER" | "SEQUENCE" | "DTSTAMP" | "RECURRENCE-ID" | "DTSTART"
            | "DTEND" | "DURATION" | "STATUS" => {
                ensure!(
                    seen.insert(&p.name),
                    "duplicate event identity, time or status"
                );
            }
            "DUE" | "COMPLETED" => bail!("to-do fields on VEVENT"),
            _ => {}
        }
        if matches!(p.name.as_str(), "DTSTART" | "DTEND" | "RECURRENCE-ID") {
            ensure!(WrittenTime::property(p).is_some(), "invalid event date");
        }
    }
    ensure!(
        event.value("UID").is_some_and(|v| !v.trim().is_empty()),
        "missing VEVENT UID"
    );
    ensure!(
        event.property("DTEND").is_none() || event.property("DURATION").is_none(),
        "both DTEND and DURATION"
    );
    if matches!(method, Some(Method::Request | Method::Publish))
        || method.is_none() && event.property("RECURRENCE-ID").is_none()
    {
        ensure!(event.property("DTSTART").is_some(), "missing DTSTART");
    }
    Version::read(event)?;
    Ok(())
}

impl<'a> Calendar<'a> {
    fn parse(raw: &'a str, zone: Option<&str>, mail: bool) -> Result<Self> {
        let doc = Document::parse(raw)?;
        doc.validate_guest_limits()?;
        let method = method(&doc, mail)?;
        let mut master = None;
        let mut first = None;
        let mut uid = None;
        let mut names = HashSet::new();
        for (i, c) in doc.components.iter().enumerate() {
            if c.kind != "VEVENT" && c.kind != "VALARM" {
                ensure!(c.property("UID").is_none(), "UID outside VEVENT");
                ensure!(attendees(c).next().is_none(), "ATTENDEE outside VEVENT");
            }
            if i == 0 {
                continue;
            }
            let parent = c.parent.context("missing component parent")?;
            match (doc.components[parent].kind.as_str(), c.kind.as_str()) {
                ("VCALENDAR", "VEVENT") => {
                    validate_event(c, method)?;
                    first.get_or_insert(i);
                    if c.property("RECURRENCE-ID").is_none() {
                        ensure!(master.replace(i).is_none(), "multiple master events");
                    }
                    ensure!(
                        uid.is_none() || uid == c.value("UID"),
                        "multiple event UIDs"
                    );
                    uid = c.value("UID");
                }
                ("VCALENDAR", "VTIMEZONE") => {
                    let name = c.value("TZID").context("missing zone TZID")?;
                    ensure!(names.insert(name.to_lowercase()), "duplicate VTIMEZONE");
                }
                ("VTIMEZONE", "STANDARD" | "DAYLIGHT") | ("VEVENT", "VALARM") => {}
                _ => bail!("unexpected invitation component"),
            }
        }
        let primary = master.or(first).context("missing VEVENT")?;
        let zones = Zones::from_document(&doc, zone);
        model::validate_components(&doc, &zones)
            .map_err(|_| anyhow::anyhow!("invalid event duration or end (maximum 732 days)"))?;
        let mut calendar = Self {
            doc,
            zones,
            method,
            primary,
            dates: HashMap::new(),
        };
        for (i, c) in calendar.doc.components.iter().enumerate() {
            if c.kind == "VEVENT"
                && let Some(key) = calendar.key(c)?
            {
                ensure!(
                    calendar.dates.insert(key, i).is_none(),
                    "duplicate recurrence date"
                );
            }
        }
        Ok(calendar)
    }

    fn main(&self) -> &Component {
        &self.doc.components[self.primary]
    }

    fn find(&self, key: Option<&str>) -> Option<&Component> {
        match key {
            Some(key) => self.dates.get(key).map(|&i| &self.doc.components[i]),
            None => self
                .doc
                .items()
                .find(|c| c.property("RECURRENCE-ID").is_none()),
        }
    }

    fn key(&self, event: &Component) -> Result<Option<String>> {
        self.key_from(event, self)
    }

    fn key_from(&self, event: &Component, source: &Calendar<'_>) -> Result<Option<String>> {
        let Some(id) = time_property(event, "RECURRENCE-ID") else {
            return Ok(None);
        };
        // Without a master use the first original date's zone, never its moved start.
        let start = time_property(self.main(), "RECURRENCE-ID")
            .or_else(|| time_property(self.main(), "DTSTART"));
        // A sparse CANCEL can name the master and dates without giving a start.
        // apply resolves those dates against the stored series zone.
        let Some(start) = start else {
            return Ok(Some(id.key()));
        };
        let id = if matches!(id, WrittenTime::Local(..))
            && !std::ptr::eq(self, source)
            && source.zones.zone_known(&id)
        {
            let instant = source
                .zones
                .instant(&id, false)
                .context("unknown date zone")?;
            super::utc_time(instant)?
        } else {
            id
        };
        Ok(Some(
            self.zones
                .original_key(&id, &start)
                .context("unknown recurrence zone")?,
        ))
    }

    fn event(&self, c: &Component) -> Result<Event> {
        let start = time_property(c, "DTSTART");
        Ok(Event {
            cancelled: model::cancelled(c),
            version: Version::read(c)?,
            original: time_property(c, "RECURRENCE-ID"),
            organiser: c.property("ORGANIZER").map(person),
            guests: attendees(c).map(person).collect(),
            start_at: start.as_ref().and_then(|t| self.zones.instant(t, false)),
            start,
            title: c.value("SUMMARY").map(unescape_text),
        })
    }
}

/// The same item projection as CalendarEvent, including mail with no master.
pub fn item(raw: &str, zone: Option<&str>) -> Result<serde_json::Value> {
    let cal = Calendar::parse(raw, zone, true)?;
    Ok(model::project(&cal.doc, cal.main(), &cal.zones))
}

/// Project a saved invitation even when it consists only of detached dates.
///
/// Takes every document that `Schedule` takes: a row in the calendar's index
/// can always be shown, also when it would be refused as an invitation.
pub fn stored_item(raw: &str, zone: Option<&str>) -> Result<serde_json::Value> {
    let doc = Document::parse(raw)?;
    let (main, _) = doc.schedule_item()?;
    let zones = Zones::from_document(&doc, zone);
    Ok(model::project(&doc, main, &zones))
}

/// End of a stored event, with the same expansion rules as incoming mail.
pub fn stored_end(raw: &str, zone: Option<&str>) -> Result<End> {
    Ok(end::last(Calendar::parse(raw, zone, false)?))
}

/// Explicit dates count too. An unknown or timed out rule proves nothing.
pub fn has_date(raw: &str, zone: Option<&str>, key: &str) -> Result<bool> {
    let cal = Calendar::parse(raw, zone, false)?;
    if let Some(date) = cal.find(Some(key)) {
        return Ok(!cancelled(date));
    }
    let main = cal.main();
    if main.property("RRULE").is_none() && main.property("RDATE").is_none() {
        return Ok(false);
    }
    Ok(merge::recurring(&cal, zone, HashSet::from([key.to_owned()])).contains(key))
}

pub struct Stored {
    pub main: Event,
    pub dates: HashMap<String, Event>,
    pub zones: Zones,
}

impl Stored {
    /// A cancelled series ends all its dates. Without a series, `main` is only
    /// the first date and speaks for itself.
    pub fn cancelled(&self, event: &Event) -> bool {
        event.cancelled || self.main.original.is_none() && self.main.cancelled
    }
}

/// Keep each exception's own version and people, even on cancelled dates.
pub fn stored(raw: &str, zone: Option<&str>) -> Result<Stored> {
    let cal = Calendar::parse(raw, zone, false)?;
    let main = cal.event(cal.main())?;
    let mut dates = HashMap::new();
    for (key, &index) in &cal.dates {
        dates.insert(key.clone(), cal.event(&cal.doc.components[index])?);
    }
    Ok(Stored {
        main,
        dates,
        zones: cal.zones,
    })
}

/// Read a calendar part without requiring a master for detached dates.
pub fn read(raw: &str, zone: Option<&str>) -> Result<Invitation> {
    let cal = Calendar::parse(raw, zone, true)?;
    let main = cal.main();
    let event = cal.event(main)?;
    let changes = cal
        .doc
        .items()
        .filter(|c| !std::ptr::eq(*c, main))
        .map(|c| cal.event(c))
        .collect::<Result<Vec<_>>>()?;
    let method = cal.method.context("missing METHOD")?;
    let uid = unescape_text(main.value("UID").context("missing UID")?);
    let repeats = event.original.is_some()
        || !changes.is_empty()
        || main.property("RRULE").is_some()
        || main.property("RDATE").is_some();
    let last_end = end::last(cal);
    Ok(Invitation {
        method,
        uid,
        event,
        changes,
        repeats,
        last_end,
    })
}

/// Read exactly one guest's answer. Authenticating the guest is the caller's job.
pub fn read_reply(raw: &str) -> Result<Reply> {
    let cal = Calendar::parse(raw, None, true)?;
    ensure!(cal.method == Some(Method::Reply), "expected METHOD:REPLY");
    ensure!(cal.doc.items().count() == 1, "expected one reply event");
    let event = cal.main();
    let mut guests = attendees(event);
    let guest = guests.next().context("reply has no guest")?;
    ensure!(guests.next().is_none(), "reply has multiple guests");
    let mut answers = guest
        .parameters()
        .filter(|(k, _)| k.eq_ignore_ascii_case("PARTSTAT"));
    let answer = answers
        .next()
        .and_then(|(_, value)| Answer::parse(value))
        .filter(|answer| *answer != Answer::Unanswered)
        .context("invalid reply PARTSTAT")?;
    ensure!(answers.next().is_none(), "multiple reply PARTSTAT values");
    let guest = mailbox(guest);
    ensure!(contact_address(&guest).is_some(), "invalid guest address");
    Ok(Reply {
        uid: unescape_text(event.value("UID").context("missing UID")?),
        guest,
        answer,
        version: Version::read(event)?,
        original: time_property(event, "RECURRENCE-ID"),
    })
}
