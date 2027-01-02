// SPDX-License-Identifier: MIT OR Apache-2.0

use super::super::{alarm, check_size};
use super::write::{Edits, guest, mark, strip};
use super::*;

fn previous<'a>(old: &'a Calendar<'_>, key: Option<&str>) -> Result<&'a Component> {
    if let Some(c) = old.find(key) {
        return Ok(c);
    }
    if key.is_none() && old.dates.len() == 1 {
        return Ok(old.main());
    }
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
    matched: Option<&Component>,
    me: Option<&str>,
    edits: &mut Edits,
) -> Result<usize> {
    let prior = matched.unwrap_or(old.main());
    let mut alarms = matched.map_or_else(String::new, |c| reminders(old, c, false));
    if alarms.is_empty()
        && old.main().property("RECURRENCE-ID").is_none()
        && (matched.is_none()
            || prior
                .value("STATUS")
                .is_some_and(|s| s.eq_ignore_ascii_case("CANCELLED")))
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
    let series = new.main().property("RRULE").is_some() || new.main().property("RDATE").is_some();
    // Match in the new series zone even when the stored invitation was a UTC date.
    let mut prior = HashMap::new();
    for c in old.doc.items() {
        prior.insert(new.key(c)?, c);
    }
    if !series {
        prior.entry(None).or_insert(old.main());
    }
    for c in new.doc.items() {
        let matched = prior.get(&new.key(c)?).copied();
        size += restore(old, c, matched, me, &mut edits)?;
        check_size(size)?;
    }
    // Keep local alarms and per-date answers, but discard superseded moves.
    if series {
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
            restore(old, new.main(), Some(c), me, &mut date)?;
            let main = new.main();
            let text = date.render(new.doc.raw, main.start..main.after_end)?;
            size += text.len();
            check_size(size)?;
            edits.append(&new.doc.components[0], text);
        }
    }
    edits.finish(&new.doc, zone)
}

fn cancel(c: &Component, version: Version, edits: &mut Edits) -> Result<()> {
    let prior = Version::read(c)?;
    if !c
        .value("STATUS")
        .is_some_and(|s| s.eq_ignore_ascii_case("CANCELLED"))
    {
        edits.set(c, "STATUS", "STATUS:CANCELLED");
    }
    if version.sequence != prior.sequence {
        edits.set(c, "SEQUENCE", &format!("SEQUENCE:{}", version.sequence));
    }
    if let Some(stamp) = version.stamp
        && prior.stamp != Some(stamp)
    {
        let time = super::super::utc_time(stamp)?;
        edits.set(c, "DTSTAMP", &time.line("DTSTAMP"));
    }
    Ok(())
}

fn cancel_date(old: &Calendar<'_>, key: &str, version: Version) -> Result<String> {
    let master = old.doc.master()?;
    let mut edits = Edits::default();
    cancel(master, version, &mut edits)?;
    old.new_date(key, &mut edits)?;
    for a in old.alarms(master) {
        edits.replace(a.start..a.after_end, String::new());
    }
    edits.render(old.doc.raw, master.start..master.after_end)
}

fn cancellations(old: &Calendar<'_>, new: &Calendar<'_>, zone: Option<&str>) -> Result<String> {
    let mut edits = Edits::default();
    let mut whole = None;
    let mut dates = HashMap::new();
    let mut added = Vec::new();
    for c in new.doc.items() {
        if order(old, new, c)? != Ordering::Greater {
            continue;
        }
        let version = Version::read(c)?;
        let Some(key) = old.key(c)? else {
            whole = Some(version);
            continue;
        };
        ensure!(
            dates.insert(key.clone(), version).is_none(),
            "duplicate stored recurrence date"
        );
        if old.find(Some(&key)).is_none() {
            added.push((key, version));
        }
    }
    // A CANCEL can name both the series and individual dates. Edit each span once.
    for c in old.doc.items() {
        let prior = Version::read(c)?;
        let mut version = whole.filter(|v| v.compare(prior) != Ordering::Less);
        if let Some(key) = old.key(c)?
            && let Some(date) = dates.get(&key)
            && version.is_none_or(|v| date.compare(v) == Ordering::Greater)
        {
            version = Some(*date);
        }
        if let Some(version) = version {
            cancel(c, version, &mut edits)?;
        }
    }
    let mut size = 0;
    for (key, date) in added {
        let version = whole.filter(|v| v.compare(date).is_gt()).unwrap_or(date);
        let text = cancel_date(old, &key, version)?;
        size += text.len();
        check_size(size)?;
        edits.append(&old.doc.components[0], text);
    }
    edits.finish(&old.doc, zone)
}

fn merge_dates(
    old: &Calendar<'_>,
    new: &Calendar<'_>,
    me: Option<&str>,
    zone: Option<&str>,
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
        let prior = old.find(key.as_deref());
        let mut date = Edits::default();
        restore(old, c, prior, me, &mut date)?;
        let text = date.render(new.doc.raw, c.start..c.after_end)?;
        size += text.len();
        check_size(size)?;
        if let Some(prior) = prior {
            edits.replace(prior.start..prior.after_end, text);
        } else {
            edits.append(&old.doc.components[0], text);
        }
    }
    if size > 0 {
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
        Some(Method::Cancel) => cancellations(&old, &mail, zone),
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
                merge_dates(&old, &new, me, zone)
            }
        }
        _ => bail!("expected REQUEST or CANCEL"),
    }
}
