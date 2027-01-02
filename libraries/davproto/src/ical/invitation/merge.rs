// SPDX-License-Identifier: MIT OR Apache-2.0

use super::super::{alarm, check_size};
use super::write::{Edits, guest, mark, strip};
use super::*;

fn previous<'a>(old: &'a Calendar<'_>, key: Option<&str>) -> Result<&'a Component> {
    if let Some(c) = old.find(key) {
        return Ok(c);
    }
    ensure!(key.is_some(), "missing stored master");
    old.doc.master()
}

fn order(old: &Calendar<'_>, new: &Calendar<'_>, c: &Component) -> Result<Ordering> {
    ensure!(
        old.main().value("UID") == new.main().value("UID"),
        "different invitation UID"
    );
    let key = old.key(c)?;
    let prior = previous(old, key.as_deref())?;
    Ok(Version::read(c)?.compare(Version::read(prior)?))
}

/// Order the incoming master (or first detached date) against its stored version.
pub fn compare(stored: &str, incoming: &str, zone: Option<&str>) -> Result<Ordering> {
    let old = Calendar::parse(stored, zone, false)?;
    let new = Calendar::parse(incoming, zone, true)?;
    order(&old, &new, new.main())
}

fn reminders(old: &Calendar<'_>, event: &Component, inherited: bool) -> String {
    let mut out = String::new();
    for a in old.alarms(event) {
        if !inherited || !a.value("TRIGGER").is_some_and(alarm::fixed) {
            out.push_str(&old.doc.raw[a.start..a.after_end]);
        }
    }
    for p in &event.properties {
        if p.name == "X-MOZ-LASTACK" {
            out.push_str(&old.doc.raw[p.span.clone()]);
        }
    }
    out
}

fn restore(
    old: &Calendar<'_>,
    event: &Component,
    key: Option<&str>,
    me: Option<&str>,
    edits: &mut Edits,
) -> Result<usize> {
    let prior = previous(old, key)?;
    let inherited = key.is_some() && prior.property("RECURRENCE-ID").is_none();
    let mut alarms = reminders(old, prior, inherited);
    if alarms.is_empty()
        && key.is_some()
        && prior
            .value("STATUS")
            .is_some_and(|s| s.eq_ignore_ascii_case("CANCELLED"))
    {
        alarms = reminders(old, old.main(), true);
    }
    let size = alarms.len();
    edits.append(event, alarms);
    if let Some(me) = me
        && let Some(p) = guest(event, me)?
    {
        let answer = if Version::read(event)?.sequence > Version::read(prior)?.sequence {
            Answer::Unanswered
        } else {
            guest(prior, me)?
                .or(guest(old.main(), me)?)
                .and_then(|p| person(p).answer)
                .unwrap_or(Answer::Unanswered)
        };
        mark(edits, p, answer);
    }
    Ok(size)
}

fn replace(
    old: &Calendar<'_>,
    new: &Calendar<'_>,
    me: Option<&str>,
    zone: Option<&str>,
) -> Result<String> {
    let mut edits = Edits::default();
    let mut size = 0;
    for c in new.doc.items() {
        let key = old.key(c)?;
        size += restore(old, c, key.as_deref(), me, &mut edits)?;
        check_size(size)?;
    }
    // Keep local alarms and per-date answers, but discard superseded moves.
    if new.main().property("RRULE").is_some() || new.main().property("RDATE").is_some() {
        for c in old.doc.items() {
            let Some(key) = new.key(c)? else { continue };
            if new.find(Some(&key)).is_some() {
                continue;
            }
            let keep_answer = if let Some(me) = me {
                Version::read(new.main())?.sequence == Version::read(c)?.sequence
                    && guest(c, me)?.and_then(|p| person(p).answer)
                        != guest(old.main(), me)?.and_then(|p| person(p).answer)
            } else {
                false
            };
            if !keep_answer && old.alarms(c).next().is_none() {
                continue;
            }
            let mut date = Edits::default();
            new.new_date(&key, &mut date)?;
            restore(old, new.main(), Some(&key), me, &mut date)?;
            let main = new.main();
            let text = date.render(new.doc.raw, main.start..main.after_end)?;
            size += text.len();
            check_size(size)?;
            edits.append(&new.doc.components[0], text);
        }
    }
    edits.finish(&new.doc, zone)
}

fn cancel(old: &Calendar<'_>, c: &Component, key: Option<&str>, edits: &mut Edits) -> Result<()> {
    edits.set(c, "STATUS", "STATUS:CANCELLED");
    if let Some(key) = key
        && c.property("RECURRENCE-ID").is_none()
    {
        old.new_date(key, edits)?;
        for a in old.alarms(c) {
            edits.replace(a.start..a.after_end, String::new());
        }
    }
    Ok(())
}

fn changed_date(
    old: &Calendar<'_>,
    new: &Calendar<'_>,
    c: &Component,
    key: Option<&str>,
    me: Option<&str>,
    cancelled: bool,
) -> Result<String> {
    let mut edits = Edits::default();
    if cancelled {
        let prior = previous(old, key)?;
        cancel(old, prior, key, &mut edits)?;
        let version = Version::read(c)?;
        edits.set(prior, "SEQUENCE", &format!("SEQUENCE:{}", version.sequence));
        if let Some(stamp) = version.stamp {
            edits.set(
                prior,
                "DTSTAMP",
                &super::super::utc_time(stamp)?.line("DTSTAMP"),
            );
        }
        return edits.render(old.doc.raw, prior.start..prior.after_end);
    }
    restore(old, c, key, me, &mut edits)?;
    edits.render(new.doc.raw, c.start..c.after_end)
}

fn merge_dates(
    old: &Calendar<'_>,
    new: &Calendar<'_>,
    me: Option<&str>,
    zone: Option<&str>,
    cancelled: bool,
) -> Result<String> {
    let mut edits = Edits::default();
    let mut seen = HashSet::new();
    let mut size = 0;
    for c in new.doc.items() {
        let key = old.key(c)?;
        ensure!(seen.insert(key.clone()), "duplicate stored recurrence date");
        if order(old, new, c)? != Ordering::Greater {
            continue;
        }
        let text = changed_date(old, new, c, key.as_deref(), me, cancelled)?;
        size += text.len();
        check_size(size)?;
        if let Some(prior) = old.find(key.as_deref()) {
            edits.replace(prior.start..prior.after_end, text);
        } else {
            edits.append(&old.doc.components[0], text);
        }
    }
    if !cancelled && size > 0 {
        for c in new.doc.components.iter().filter(|c| c.kind == "VTIMEZONE") {
            let name = c.value("TZID").context("missing zone name")?;
            if !old.doc.components.iter().any(|prior| {
                prior.kind == "VTIMEZONE"
                    && prior
                        .value("TZID")
                        .is_some_and(|n| n.eq_ignore_ascii_case(name))
            }) {
                edits.append(
                    &old.doc.components[0],
                    new.doc.raw[c.start..c.after_end].to_owned(),
                );
            }
        }
    }
    edits.finish(&old.doc, zone)
}

/// Apply a confirmed change. The caller verifies sender and organiser first.
/// A higher REQUEST sequence reopens the answer. CANCEL keeps it and records
/// the cancellation version so a stale request cannot undo it.
pub fn apply(stored: &str, incoming: &str, me: Option<&str>, zone: Option<&str>) -> Result<String> {
    let old = Calendar::parse(stored, zone, false)?;
    let mail = Calendar::parse(incoming, zone, true)?;
    match mail.method {
        Some(Method::Cancel) => merge_dates(&old, &mail, me, zone, true),
        Some(Method::Request) => {
            let full = mail.main().property("RECURRENCE-ID").is_none();
            if full && order(&old, &mail, mail.main())? != Ordering::Greater {
                return Ok(stored.to_owned());
            }
            let clean = strip(&mail).finish(&mail.doc, zone)?;
            let new = Calendar::parse(&clean, zone, false)?;
            if full {
                replace(&old, &new, me, zone)
            } else {
                merge_dates(&old, &new, me, zone, false)
            }
        }
        _ => bail!("expected REQUEST or CANCEL"),
    }
}
