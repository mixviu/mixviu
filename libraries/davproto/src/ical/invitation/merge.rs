// SPDX-License-Identifier: MIT OR Apache-2.0

use std::time::{Duration, Instant};

use super::super::{Rule, alarm, check_size};
use super::write::{Edits, guest, mark, strip};
use super::*;

fn same_uid(old: &Calendar<'_>, new: &Calendar<'_>) -> Result<()> {
    ensure!(
        old.main().value("UID") == new.main().value("UID"),
        "different invitation UID"
    );
    Ok(())
}

fn date_order(
    date: &Component,
    matched: Option<&Component>,
    master: Option<&Component>,
) -> Result<Ordering> {
    let version = Version::read(date)?;
    Ok(match (matched, master) {
        (Some(previous), _) => version.compare(Version::read(previous)?),
        (None, Some(series)) => version.compare_to_series(Version::read(series)?),
        (None, None) => Ordering::Greater,
    })
}

fn order(old: &Calendar<'_>, new: &Calendar<'_>) -> Result<Ordering> {
    let key = old.key_from(new.main(), new)?;
    let master = old.find(None);
    if key.is_some() || master.is_some() {
        // A series is compared with the series itself, never as a date of it.
        let stored = old.find(key.as_deref());
        return date_order(new.main(), stored, master);
    }
    // No stored master. A full update can supersede any of the detached dates.
    let version = Version::read(new.main())?;
    let mut best = Ordering::Less;
    for date in old.doc.items() {
        best = best.max(version.compare(Version::read(date)?));
    }
    Ok(best)
}

/// Order the incoming master (or first detached date) against its stored version.
/// This does not compare the other dates in the message. Use apply for that.
pub fn compare(stored: &str, incoming: &str, zone: Option<&str>) -> Result<Ordering> {
    let old = Calendar::parse(stored, zone, false)?;
    let new = Calendar::parse(incoming, zone, true)?;
    same_uid(&old, &new)?;
    order(&old, &new)
}

fn cancelled(c: &Component) -> bool {
    c.value("STATUS")
        .is_some_and(|s| s.eq_ignore_ascii_case("CANCELLED"))
}

fn reminders(old: &Calendar<'_>, event: &Component, inherited: bool) -> String {
    let mut out = String::new();
    for p in &event.properties {
        if p.name == "X-MOZ-LASTACK" {
            out.push_str(&old.doc.raw[p.span.clone()]);
        }
    }
    for a in old.alarms(event) {
        if !inherited || !a.value("TRIGGER").is_some_and(alarm::fixed) {
            out.push_str(&old.doc.raw[a.start..a.after_end]);
        }
    }
    out
}

fn restore(
    old: &Calendar<'_>,
    event: &Component,
    master: Option<&Component>,
    matched: Option<&Component>,
    me: Option<&str>,
    edits: &mut Edits,
) -> Result<usize> {
    // Without a stored series there may be nothing to compare with: another
    // date's answer is not the answer to this one.
    let series = old.find(None);
    let prior = matched.or(series);
    if let Some(me) = me
        && let Some(p) = guest(event, me)?.or(guest(master.unwrap_or(event), me)?)
    {
        let mut answer = Answer::Unanswered;
        if let Some(prior) = prior
            && Version::read(event)?.sequence <= Version::read(prior)?.sequence
        {
            let held = match (guest(prior, me)?, series) {
                (None, Some(series)) => guest(series, me)?,
                (held, _) => held,
            };
            answer = held.and_then(|p| person(p).answer).unwrap_or(answer);
        }
        mark(edits, event, p, answer);
    }
    let mut alarms = matched.map_or_else(String::new, |c| reminders(old, c, false));
    if alarms.is_empty()
        && !cancelled(event)
        && let Some(series) = series
        && matched.is_none_or(cancelled)
    {
        alarms = reminders(old, series, true);
    }
    let size = alarms.len();
    edits.append(event, alarms);
    Ok(size)
}

// Only rebuild dates the new master demonstrably generates. One bounded walk
// covers all candidates. A timeout or day limit leaves unseen dates out.
fn recurring(
    new: &Calendar<'_>,
    zone: Option<&str>,
    mut wanted: HashSet<String>,
) -> HashSet<String> {
    let mut found = HashSet::new();
    if wanted.is_empty() {
        return found;
    }
    let zones = Zones::from_document(&new.doc, zone);
    let schedule = Schedule::from_document(&new.doc, new.main(), zones);
    let Some(start) = &schedule.start else {
        return found;
    };
    if schedule.unsupported || schedule.unknown_zone || schedule.cancelled {
        return found;
    }
    let zones = &schedule.zones;
    for date in &schedule.excluded {
        let Some(key) = zones.original_key(date, start) else {
            return found;
        };
        wanted.remove(&key);
    }
    for date in std::iter::once(start).chain(&schedule.added) {
        if let Some(key) = zones.original_key(date, start)
            && wanted.remove(&key)
        {
            found.insert(key);
        }
    }
    if !wanted.is_empty()
        && let Some(rule) = schedule.rule.as_deref().and_then(|r| Rule::parse(r, start))
    {
        let deadline = Instant::now() + Duration::from_millis(20);
        let last = wanted.iter().max().cloned().unwrap_or_default();
        rule.visit(start, zones, i64::MIN, i64::MAX, deadline, |date| {
            let key = date.key();
            if wanted.remove(&key) {
                found.insert(key.clone());
            }
            key >= last
        });
    }
    found
}

fn copy_zones(from: &Calendar<'_>, to: &Calendar<'_>, edits: &mut Edits) -> Result<()> {
    for c in from.doc.components.iter().filter(|c| c.kind == "VTIMEZONE") {
        let name = c.value("TZID").context("missing zone name")?;
        if !to.doc.components.iter().any(|prior| {
            prior.kind == "VTIMEZONE"
                && prior
                    .value("TZID")
                    .is_some_and(|n| n.eq_ignore_ascii_case(name))
        }) {
            edits.append(
                &to.doc.components[0],
                from.doc.raw[c.start..c.after_end].to_owned(),
            );
        }
    }
    Ok(())
}

fn replace(
    old: &Calendar<'_>,
    new: &Calendar<'_>,
    me: Option<&str>,
    zone: Option<&str>,
) -> Result<String> {
    let mut edits = Edits::default();
    let main = new.main();
    let version = Version::read(main)?;
    let series = main.property("RRULE").is_some() || main.property("RDATE").is_some();
    let master = old.find(None);
    let mut size = restore(old, main, None, master, me, &mut edits)?;
    let mut prior = std::collections::BTreeMap::new();
    for c in old.doc.items() {
        if let Some(key) = new.key_from(c, old)? {
            ensure!(prior.insert(key, c).is_none(), "duplicate stored date");
        }
    }
    let mut kept = false;
    for c in new.doc.items() {
        let Some(key) = new.key(c)? else { continue };
        let matched = prior.remove(&key);
        // A date we never stored belongs to this newer series whatever its own sequence.
        if let Some(p) = matched
            && !date_order(c, Some(p), None)?.is_gt()
        {
            kept = true;
            edits.replace(
                c.start..c.after_end,
                old.doc.raw[p.start..p.after_end].to_owned(),
            );
        } else {
            size += restore(old, c, Some(main), matched, me, &mut edits)?;
            check_size(size)?;
        }
    }
    let mut wanted = HashSet::new();
    for (key, &c) in &prior {
        let previous = Version::read(c)?;
        if !version.compare(previous).is_gt() {
            kept = true;
            edits.append(
                &new.doc.components[0],
                old.doc.raw[c.start..c.after_end].to_owned(),
            );
            continue;
        }
        if series {
            let keep_answer = if let Some(me) = me {
                // No PARTSTAT and no stored series both mean: not answered.
                let answer = |p: Option<&Property>| {
                    p.and_then(|p| person(p).answer)
                        .unwrap_or(Answer::Unanswered)
                };
                let usual = master.map(|m| guest(m, me)).transpose()?.flatten();
                let own = guest(c, me)?;
                version.sequence == previous.sequence && answer(own) != answer(usual)
            } else {
                false
            };
            if keep_answer || old.alarms(c).next().is_some() {
                wanted.insert(key.clone());
            }
        }
    }
    let found = recurring(new, zone, wanted);
    for (key, &c) in prior.iter().filter(|(key, _)| found.contains(*key)) {
        let mut date = Edits::default();
        new.new_date(key, &mut date)?;
        restore(old, main, None, Some(c), me, &mut date)?;
        let text = date.render(new.doc.raw, main.start..main.after_end)?;
        size += text.len();
        check_size(size)?;
        edits.append(&new.doc.components[0], text);
    }
    if kept {
        copy_zones(old, new, &mut edits)?;
    }
    edits.finish(&new.doc, zone)
}

fn cancel(c: &Component, version: Version, edits: &mut Edits) -> Result<()> {
    let prior = Version::read(c)?;
    if !cancelled(c) {
        edits.set(c, "STATUS", "STATUS:CANCELLED");
    }
    if version.sequence != prior.sequence {
        edits.set(c, "SEQUENCE", &format!("SEQUENCE:{}", version.sequence));
    }
    // An event must have a stamp: without a new one the old one stays.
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

// A missing stamp cannot break a tie. Keep the known stamp when the two
// cancellations name the same sequence, whichever component supplied it.
fn combined(whole: Option<Version>, date: Version) -> Version {
    match whole {
        Some(v) if v.sequence == date.sequence => Version {
            sequence: v.sequence,
            stamp: v.stamp.max(date.stamp),
        },
        Some(v) if v.sequence > date.sequence => v,
        _ => date,
    }
}

fn cancellations(old: &Calendar<'_>, new: &Calendar<'_>, zone: Option<&str>) -> Result<String> {
    let mut edits = Edits::default();
    let whole = new.find(None).map(Version::read).transpose()?;
    let mut dates = HashMap::new();
    let mut added = Vec::new();
    for c in new.doc.items() {
        let Some(key) = old.key_from(c, new)? else {
            continue;
        };
        let version = combined(whole, Version::read(c)?);
        ensure!(
            dates.insert(key.clone(), version).is_none(),
            "duplicate stored recurrence date"
        );
        if old.find(Some(&key)).is_none()
            && let Some(master) = old.find(None)
            && version
                .compare_to_series(Version::read(master)?)
                .is_gt()
        {
            added.push((key, version));
        }
    }
    for c in old.doc.items() {
        let key = old.key(c)?;
        let version = key.as_ref().and_then(|k| dates.get(k)).copied().or(whole);
        if let Some(version) = version
            && version.compare(Version::read(c)?).is_gt()
        {
            cancel(c, version, &mut edits)?;
        }
    }
    let mut size = 0;
    for (key, version) in added {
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
    let master = old.find(None);
    for c in new.doc.items() {
        let Some(key) = old.key_from(c, new)? else {
            continue;
        };
        let prior = old.find(Some(&key));
        ensure!(seen.insert(key), "duplicate stored recurrence date");
        if !date_order(c, prior, master)?.is_gt() {
            continue;
        }
        let mut date = Edits::default();
        restore(old, c, master, prior, me, &mut date)?;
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
        copy_zones(new, old, &mut edits)?;
    }
    edits.finish(&old.doc, zone)
}

/// Apply a confirmed change. The caller verifies sender and organiser first.
/// A higher REQUEST sequence reopens the answer. CANCEL keeps it and records
/// the cancellation version so a stale request cannot undo it.
/// If nothing changed, the result is byte for byte identical to `stored`.
pub fn apply(stored: &str, incoming: &str, me: Option<&str>, zone: Option<&str>) -> Result<String> {
    let old = Calendar::parse(stored, zone, false)?;
    let mail = Calendar::parse(incoming, zone, true)?;
    same_uid(&old, &mail)?;
    match mail.method {
        Some(Method::Cancel) => cancellations(&old, &mail, zone),
        Some(Method::Request) => {
            let full = mail.find(None).is_some() && order(&old, &mail)?.is_gt();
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
