// SPDX-License-Identifier: MIT OR Apache-2.0

use std::ops::Range;

use super::super::{alarm, check_size, document::fold, utc_time};
use super::*;

// A copied component (especially an alarm) already has its physical lines.
#[derive(Default)]
pub(super) struct Edits(Vec<(Range<usize>, String)>);

impl Edits {
    pub(super) fn replace(&mut self, range: Range<usize>, text: String) {
        self.0.push((range, text));
    }

    pub(super) fn append(&mut self, parent: &Component, text: String) {
        self.replace(parent.end..parent.end, text);
    }

    fn property(&mut self, event: &Component, text: String) {
        let at = event.first_child.unwrap_or(event.end);
        self.replace(at..at, text);
    }

    pub(super) fn set(&mut self, event: &Component, name: &str, line: &str) {
        let mut text = String::new();
        if !line.is_empty() {
            fold(&mut text, line);
        }
        if let Some(p) = event.property(name) {
            self.replace(p.span.clone(), text);
        } else {
            self.property(event, text);
        }
    }

    pub(super) fn render(mut self, raw: &str, range: Range<usize>) -> Result<String> {
        self.0.sort_by_key(|(span, _)| (span.start, span.end));
        let mut out = String::new();
        let mut cursor = range.start;
        for (span, text) in self.0 {
            out.push_str(
                raw.get(cursor..span.start)
                    .context("overlapping calendar edits")?,
            );
            out.push_str(&text);
            check_size(out.len())?;
            cursor = span.end;
        }
        out.push_str(
            raw.get(cursor..range.end)
                .context("invalid calendar range")?,
        );
        check_size(out.len())?;
        Ok(out)
    }

    pub(super) fn finish(self, doc: &Document<'_>, zone: Option<&str>) -> Result<String> {
        let raw = self.render(doc.raw, 0..doc.raw.len())?;
        Calendar::parse(&raw, zone, false)?;
        Ok(raw)
    }
}

pub(super) fn strip(cal: &Calendar<'_>) -> Edits {
    let mut edits = Edits::default();
    for c in &cal.doc.components {
        if c.kind == "VALARM" {
            edits.replace(c.start..c.after_end, String::new());
            continue;
        }
        // Zones reads TZID, offsets, DTSTART, RRULE and RDATE, no X- hints.
        for p in &c.properties {
            if p.name == "METHOD" || p.name.starts_with("X-") {
                edits.replace(p.span.clone(), String::new());
            }
        }
    }
    edits
}

pub(super) fn guest<'a>(event: &'a Component, me: &str) -> Result<Option<&'a Property>> {
    let me = address(me);
    ensure!(contact_address(&me).is_some(), "invalid invited address");
    let mut found = attendees(event).filter(|p| mailbox(p) == me);
    let first = found.next();
    ensure!(found.next().is_none(), "ambiguous guest address");
    Ok(first)
}

fn line(p: &Property) -> String {
    format!("{}:{}", p.head, p.value)
}

fn answered(p: &Property, answer: Answer, reply: bool) -> String {
    let mut head = p
        .head_parts()
        .enumerate()
        .filter(|(index, part)| {
            if *index == 0 {
                return true;
            }
            let key = part
                .split('=')
                .next()
                .unwrap_or_default()
                .to_ascii_uppercase();
            if reply {
                matches!(
                    key.as_str(),
                    "CN" | "CUTYPE"
                        | "ROLE"
                        | "MEMBER"
                        | "DELEGATED-TO"
                        | "DELEGATED-FROM"
                        | "SENT-BY"
                        | "DIR"
                        | "LANGUAGE"
                )
            } else {
                !matches!(key.as_str(), "PARTSTAT" | "RSVP")
            }
        })
        .map(|(_, part)| part)
        .collect::<Vec<_>>()
        .join(";");
    head.push_str(";PARTSTAT=");
    head.push_str(answer.token());
    if reply && address(&p.value).starts_with("urn:") {
        format!("{head}:mailto:{}", mailbox(p))
    } else {
        format!("{head}:{}", p.value)
    }
}

pub(super) fn mark(edits: &mut Edits, event: &Component, p: &Property, answer: Answer) {
    let mut text = String::new();
    fold(&mut text, &answered(p, answer, false));
    if attendees(event).any(|own| std::ptr::eq(own, p)) {
        edits.replace(p.span.clone(), text);
    } else {
        edits.property(event, text);
    }
}

/// Strip sender-controlled reminders and extensions. Pass None for a silent add.
pub fn prepare(raw: &str, response: Option<(&str, Answer)>) -> Result<String> {
    let cal = Calendar::parse(raw, None, true)?;
    ensure!(
        matches!(cal.method, Some(Method::Request | Method::Publish)),
        "expected REQUEST or PUBLISH"
    );
    let mut edits = strip(&cal);
    if let Some((me, answer)) = response {
        ensure!(cal.method == Some(Method::Request), "cannot answer PUBLISH");
        guest(cal.main(), me)?.context("address not invited")?;
        for c in cal.doc.items() {
            if let Some(p) = guest(c, me)? {
                mark(&mut edits, c, p, answer);
            }
        }
    }
    edits.finish(&cal.doc, None)
}

impl Calendar<'_> {
    pub(super) fn original(&self, key: &str) -> Result<WrittenTime> {
        let start = time_property(self.main(), "DTSTART").context("missing series start")?;
        ensure!(key.len() <= 32, "invalid occurrence key");
        let original = if matches!(start, WrittenTime::Date(_)) {
            WrittenTime::Date(key.parse().ok().context("invalid occurrence date")?)
        } else if let Some(utc) = key.strip_suffix('Z') {
            WrittenTime::Utc(utc.parse().ok().context("invalid UTC occurrence")?)
        } else {
            start.at(key.parse().ok().context("invalid occurrence time")?)
        };
        ensure!(
            self.zones.original_key(&original, &start).as_deref() == Some(key),
            "invalid occurrence key"
        );
        Ok(original)
    }

    pub(super) fn new_date(&self, key: &str, edits: &mut Edits) -> Result<()> {
        let master = self.doc.master()?;
        let date = self.original(key)?;
        for p in &master.properties {
            if matches!(
                p.name.as_str(),
                "RRULE" | "RDATE" | "EXDATE" | "EXRULE" | "DTEND"
            ) {
                edits.replace(p.span.clone(), String::new());
            }
        }
        edits.set(master, "RECURRENCE-ID", &date.line("RECURRENCE-ID"));
        edits.set(master, "DTSTART", &date.line("DTSTART"));
        if master.property("DTEND").is_some() {
            let d = duration(master, &self.zones).context("cannot preserve series length")?;
            edits.set(master, "DURATION", &format!("DURATION:{d}"));
        }
        Ok(())
    }

    pub(super) fn alarms<'a>(&'a self, event: &Component) -> impl Iterator<Item = &'a Component> {
        let index = self
            .doc
            .components
            .iter()
            .position(|c| std::ptr::eq(event, c));
        self.doc
            .components
            .iter()
            .filter(move |c| c.parent == index && c.kind == "VALARM")
    }
}

/// Set the stored response. A new date inherits the series details and relative alarms.
/// An answer to the series also goes to its dates that are open or had the same
/// answer as the series. A date with an answer of its own, or a cancelled one, stays.
pub fn set_answer(
    stored: &str,
    me: &str,
    answer: Answer,
    occurrence: Option<&str>,
    zone: Option<&str>,
    now: i64,
) -> Result<String> {
    set_answer_except(stored, me, answer, occurrence, zone, now, |_| false)
}

/// Keep separately answered dates even when they agree with the series.
pub fn set_answer_except(
    stored: &str,
    me: &str,
    answer: Answer,
    occurrence: Option<&str>,
    zone: Option<&str>,
    now: i64,
    keep: impl Fn(&str) -> bool,
) -> Result<String> {
    let cal = Calendar::parse(stored, zone, false)?;
    let existing = cal.find(occurrence);
    let event = existing.unwrap_or(cal.main());
    let mut edits = Edits::default();
    let p = guest(event, me)?
        .or(guest(cal.main(), me)?)
        .context("address not invited")?;
    mark(&mut edits, event, p, answer);
    if occurrence.is_none() {
        let before = person(p).answer;
        for c in cal.doc.items().filter(|c| !std::ptr::eq(*c, event)) {
            if let Some(p) = guest(c, me)?
                && !cancelled(c)
                && !cal.key(c)?.as_deref().is_some_and(&keep)
                && person(p)
                    .answer
                    .is_none_or(|a| a == Answer::Unanswered || Some(a) == before)
            {
                mark(&mut edits, c, p, answer);
            }
        }
    }
    if existing.is_none() {
        cal.new_date(occurrence.context("missing series master")?, &mut edits)?;
        if Version::read(event)?.stamp.is_none() {
            edits.set(event, "DTSTAMP", &utc_time(now)?.line("DTSTAMP"));
        }
        for a in cal.alarms(event) {
            if a.value("TRIGGER").is_some_and(alarm::fixed) {
                edits.replace(a.start..a.after_end, String::new());
            }
        }
        let date = edits.render(stored, event.start..event.after_end)?;
        edits = Edits::default();
        edits.append(&cal.doc.components[0], date);
    }
    edits.finish(&cal.doc, zone)
}

fn reply_lines(cal: &Calendar<'_>, me: &str, key: Option<&str>, now: i64) -> Result<Vec<String>> {
    let master = cal.main();
    let event = cal.find(key).context("no stored answer for this date")?;
    let p = guest(event, me)?.context("address not invited")?;
    let answer = person(p)
        .answer
        .filter(|a| *a != Answer::Unanswered)
        .context("guest has no answer")?;
    let organiser = event
        .property("ORGANIZER")
        .or_else(|| master.property("ORGANIZER"))
        .context("missing organiser")?;
    ensure!(
        contact_address(&mailbox(organiser)).is_some(),
        "invalid organiser address"
    );
    let mut lines = vec![
        "BEGIN:VEVENT".to_owned(),
        line(event.property("UID").context("missing UID")?),
        utc_time(now)?.line("DTSTAMP"),
        format!("SEQUENCE:{}", Version::read(event)?.sequence),
        line(organiser),
        answered(p, answer, true),
    ];
    if let Some(summary) = event
        .property("SUMMARY")
        .or_else(|| master.property("SUMMARY"))
    {
        lines.push(line(summary));
    } else {
        lines.push("SUMMARY:".to_owned());
    }
    if let Some(key) = key {
        let id = if master.property("RECURRENCE-ID").is_some() {
            time_property(event, "RECURRENCE-ID").context("missing recurrence date")?
        } else {
            cal.original(key)?
        };
        lines.push(id.line("RECURRENCE-ID"));
    }
    lines.push(line(
        event.property("DTSTART").context("missing reply start")?,
    ));
    if let Some(p) = event
        .property("DTEND")
        .or_else(|| event.property("DURATION"))
    {
        lines.push(line(p));
    } else if let Some(d) = duration(master, &cal.zones) {
        lines.push(format!("DURATION:{d}"));
    } else if matches!(time_property(event, "DTSTART"), Some(WrittenTime::Date(_))) {
        lines.push("DURATION:P1D".to_owned());
    } else {
        lines.push("DURATION:PT0S".to_owned());
    }
    lines.push("END:VEVENT".to_owned());
    Ok(lines)
}

/// Build a METHOD:REPLY from the saved answer, using UTC seconds for now.
pub fn reply(
    stored: &str,
    me: &str,
    occurrence: Option<&str>,
    zone: Option<&str>,
    now: i64,
) -> Result<String> {
    let cal = Calendar::parse(stored, zone, false)?;
    let event = cal.find(occurrence).context("missing reply event")?;
    let mut times = ["DTSTART", "DTEND"]
        .into_iter()
        .filter_map(|name| time_property(event, name))
        .collect::<Vec<_>>();
    if occurrence.is_some() {
        let master = cal.main();
        times.extend(if master.property("RECURRENCE-ID").is_some() {
            time_property(event, "RECURRENCE-ID")
        } else {
            time_property(master, "DTSTART")
        });
    }
    let mut out = String::from(
        "BEGIN:VCALENDAR\r\nVERSION:2.0\r\nPRODID:-//MixViu//maild//EN\r\nMETHOD:REPLY\r\n",
    );
    for c in cal.doc.components.iter().filter(|c| c.kind == "VTIMEZONE") {
        if let Some(id) = c.value("TZID")
            && times
                .iter()
                .any(|t| matches!(t, WrittenTime::Local(_, name) if name.eq_ignore_ascii_case(id)))
        {
            out.push_str(&stored[c.start..c.after_end]);
        }
    }
    for line in reply_lines(&cal, me, occurrence, now)? {
        fold(&mut out, &line);
    }
    out.push_str("END:VCALENDAR\r\n");
    read_reply(&out)?;
    Ok(out)
}
