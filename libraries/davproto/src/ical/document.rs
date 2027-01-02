// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright 2026 Mark Constable <mc@mixviu.ai>
// Adapted from MailCraft crates/ical/src/patch.rs and lines.rs at
// 93d33b410953a9b64277beb4c0181b31cc4b64a7, copyright 2026 the MailCraft contributors.

use std::ops::Range;

use anyhow::{Context, Result, ensure};

use super::{
    ItemLimit, MAX_ALARMS, MAX_COMPONENTS, MAX_GUESTS, MAX_LINES, MAX_RECURRENCE_DATES, check_size,
};

pub(super) type Splice = (Range<usize>, Vec<String>);

#[cfg(test)]
thread_local! {
    pub(super) static PARSES: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

pub(super) struct Property {
    pub name: String,
    pub head: String,
    pub value: String,
    pub(super) span: Range<usize>,
}

impl Property {
    pub fn uri_link(&self) -> bool {
        self.parameter("VALUE")
            .is_none_or(|value| value.eq_ignore_ascii_case("URI"))
    }

    pub fn parameter(&self, name: &str) -> Option<&str> {
        self.parameters()
            .find(|(key, _)| key.eq_ignore_ascii_case(name))
            .map(|(_, value)| value)
    }

    pub(super) fn head_parts(&self) -> impl Iterator<Item = &str> {
        let mut quoted = false;
        self.head.split(move |ch| {
            if ch == '"' {
                quoted = !quoted;
            }
            ch == ';' && !quoted
        })
    }

    pub fn parameters(&self) -> impl Iterator<Item = (&str, &str)> {
        self.head_parts().skip(1).map(|part| {
            let (key, value) = part.split_once('=').unwrap_or((part, ""));
            (
                key,
                value
                    .strip_prefix('"')
                    .and_then(|value| value.strip_suffix('"'))
                    .unwrap_or(value),
            )
        })
    }
}

pub(super) struct Component {
    pub kind: String,
    pub parent: Option<usize>,
    pub properties: Vec<Property>,
    pub(super) start: usize,
    pub(super) first_child: Option<usize>,
    pub(super) end: usize,
    pub(super) after_end: usize,
}

impl Component {
    pub fn property(&self, name: &str) -> Option<&Property> {
        self.properties.iter().find(|p| p.name == name)
    }

    pub fn value(&self, name: &str) -> Option<&str> {
        self.property(name).map(|p| p.value.as_str())
    }
}

pub(super) struct Document<'a> {
    pub raw: &'a str,
    pub components: Vec<Component>,
}

impl<'a> Document<'a> {
    pub fn parse(raw: &'a str) -> Result<Self> {
        #[cfg(test)]
        PARSES.set(PARSES.get() + 1);
        check_size(raw.len())?;
        super::check_text(raw)?;
        ensure!(
            raw.bytes()
                .all(|byte| byte >= 32 || matches!(byte, b'\r' | b'\n' | b'\t')),
            "invalid calendar control character"
        );
        let mut groups: Vec<(Range<usize>, String)> = Vec::new();
        let mut offset = 0;
        for (line_number, physical) in raw.split_inclusive('\n').enumerate() {
            ensure!(line_number < MAX_LINES, ItemLimit("content line"));
            let start = offset;
            offset += physical.len();
            let line = physical.trim_end_matches(['\r', '\n']);
            if line.starts_with([' ', '\t']) {
                let (span, unfolded) = groups.last_mut().context("orphan folded line")?;
                span.end = offset;
                unfolded.push_str(&line[1..]);
            } else if !line.is_empty() {
                let line = if start == 0 {
                    line.trim_start_matches('\u{feff}')
                } else {
                    line
                };
                groups.push((start..offset, line.to_owned()));
            }
        }

        let mut components: Vec<Component> = Vec::new();
        let mut stack: Vec<(usize, usize)> = Vec::new();
        let mut dates = 0;
        for (span, line) in groups {
            let colon = value_separator(&line).context("missing property value")?;
            let head = &line[..colon];
            let value = &line[colon + 1..];
            let name = head
                .split(';')
                .next()
                .unwrap_or_default()
                .to_ascii_uppercase();
            match name.as_str() {
                "BEGIN" => {
                    ensure!(
                        stack.len() < 8 && components.len() < MAX_COMPONENTS,
                        ItemLimit("component")
                    );
                    if value.eq_ignore_ascii_case("VALARM")
                        && let Some((_, alarms)) = stack.last_mut()
                    {
                        *alarms += 1;
                        ensure!(*alarms <= MAX_ALARMS, ItemLimit("alarm"));
                    }
                    ensure!(
                        !stack.is_empty()
                            || (components.is_empty() && value.eq_ignore_ascii_case("VCALENDAR")),
                        "expected one VCALENDAR"
                    );
                    let index = components.len();
                    if let Some(&(parent, _)) = stack.last() {
                        components[parent].first_child.get_or_insert(span.start);
                    }
                    components.push(Component {
                        kind: value.to_ascii_uppercase(),
                        parent: stack.last().map(|&(index, _)| index),
                        properties: Vec::new(),
                        start: span.start,
                        first_child: None,
                        end: 0,
                        after_end: 0,
                    });
                    stack.push((index, 0));
                }
                "END" => {
                    let (index, _) = stack.pop().context("unexpected END")?;
                    ensure!(
                        components[index].kind.eq_ignore_ascii_case(value),
                        "unbalanced calendar component"
                    );
                    components[index].end = span.start;
                    components[index].after_end = span.end;
                }
                _ => {
                    let &(index, _) = stack.last().context("property outside VCALENDAR")?;
                    if matches!(name.as_str(), "RDATE" | "EXDATE") {
                        dates += value.bytes().filter(|b| *b == b',').count() + 1;
                        ensure!(dates <= MAX_RECURRENCE_DATES, ItemLimit("recurrence date"));
                    }
                    let property = Property {
                        name,
                        head: head.to_owned(),
                        value: value.to_owned(),
                        span,
                    };
                    ensure!(
                        (property.name != "TZID" || super::time::valid_tzid(&property.value))
                            && property
                                .parameters()
                                .filter(|(name, _)| name.eq_ignore_ascii_case("TZID"))
                                .all(|(_, zone)| super::time::valid_tzid(zone)),
                        "invalid calendar TZID"
                    );
                    components[index].properties.push(property);
                }
            }
        }
        ensure!(
            stack.is_empty() && !components.is_empty(),
            "incomplete VCALENDAR"
        );
        Ok(Self { raw, components })
    }

    pub fn validate_guest_limits(&self) -> Result<()> {
        for component in &self.components {
            let guests = component.properties.iter().filter(|p| p.name == "ATTENDEE");
            ensure!(
                guests.take(MAX_GUESTS + 1).count() <= MAX_GUESTS,
                ItemLimit("guest")
            );
        }
        Ok(())
    }

    pub fn items(&self) -> impl Iterator<Item = &Component> {
        self.components.iter().filter(|c| {
            c.parent == Some(0) && matches!(c.kind.as_str(), "VEVENT" | "VTODO" | "VJOURNAL")
        })
    }

    pub fn master(&self) -> Result<&Component> {
        let mut masters = self
            .items()
            .filter(|c| c.property("RECURRENCE-ID").is_none());
        let master = masters
            .next()
            .context("calendar item has no master component")?;
        ensure!(
            masters.next().is_none(),
            "calendar item has more than one master component"
        );
        ensure!(
            self.items()
                .all(|c| c.kind == master.kind && c.value("UID") == master.value("UID")),
            "calendar item has multiple kinds or UIDs"
        );
        Ok(master)
    }

    pub fn dav_item(&self) -> Result<&Component> {
        self.master().or_else(|_| {
            self.items()
                .find(|item| item.kind == "VEVENT")
                .or_else(|| self.items().next())
                .context("calendar document has no supported component")
        })
    }

    /// The master, or the first original date of an event saved without one.
    pub(super) fn schedule_item(&self) -> Result<(&Component, bool)> {
        if let Ok(master) = self.master() {
            return Ok((master, false));
        }
        let first = self
            .items()
            .next()
            .context("calendar item has no components")?;
        ensure!(
            first.kind == "VEVENT"
                && self.items().all(|item| item.kind == "VEVENT"
                    && item.value("UID") == first.value("UID")
                    && item.property("RECURRENCE-ID").is_some()),
            "invalid detached calendar event"
        );
        Ok((first, true))
    }

    /// Replace the physical lines of each edited property in the selected
    /// component, inserting missing properties before its END.
    pub fn patch(&self, component: &Component, edits: &[(&str, Vec<String>)]) -> String {
        let mut spans = Vec::new();
        Self::patch_properties(component, edits, &mut spans);
        self.splice(spans)
    }

    pub fn patch_properties(
        component: &Component,
        edits: &[(&str, Vec<String>)],
        spans: &mut Vec<Splice>,
    ) {
        for (name, lines) in edits {
            if matches!(*name, "CONTACT" | "LINK" | "RELATED-TO") {
                Self::patch_list(component, name, lines, spans);
                continue;
            }
            let mut properties = component.properties.iter().filter(|p| p.name == *name);
            if let Some(first) = properties.next() {
                spans.push((first.span.clone(), lines.clone()));
                spans.extend(properties.map(|p| (p.span.clone(), Vec::new())));
            } else if !lines.is_empty() {
                Self::append_lines(component, lines.clone(), spans);
            }
        }
    }

    fn patch_list(component: &Component, name: &str, lines: &[String], spans: &mut Vec<Splice>) {
        let listed = |value: &str| {
            if name == "LINK" {
                value.to_owned()
            } else {
                super::unescape_text(value)
            }
        };
        let mut wanted = std::collections::HashMap::<String, Vec<usize>>::new();
        for (index, line) in lines.iter().enumerate().rev() {
            if let Some((_, value)) = line.split_once(':') {
                wanted.entry(listed(value)).or_default().push(index);
            }
        }
        let mut added = vec![true; lines.len()];
        for property in component.properties.iter().filter(|p| p.name == name) {
            if name == "LINK" && !property.uri_link() {
                continue;
            }
            if let Some(index) = wanted.get_mut(&listed(&property.value)).and_then(Vec::pop) {
                added[index] = false;
            } else {
                spans.push((property.span.clone(), Vec::new()));
            }
        }
        let lines: Vec<_> = lines
            .iter()
            .zip(added)
            .filter(|(_, added)| *added)
            .map(|(line, _)| line.clone())
            .collect();
        if !lines.is_empty() {
            Self::append_lines(component, lines, spans);
        }
    }

    pub fn append_lines(component: &Component, lines: Vec<String>, spans: &mut Vec<Splice>) {
        spans.push((component.end..component.end, lines));
    }

    pub fn remove(component: &Component, spans: &mut Vec<Splice>) {
        spans.push((component.start..component.after_end, Vec::new()));
    }

    pub fn replace_children(
        &self,
        parent: &Component,
        kind: &str,
        lines: Vec<String>,
        spans: &mut Vec<Splice>,
    ) {
        let index = self.components.iter().position(|c| std::ptr::eq(c, parent));
        let mut children = self
            .components
            .iter()
            .filter(|c| c.parent == index && c.kind == kind);
        let Some(first) = children.next() else {
            return Self::append_lines(parent, lines, spans);
        };
        spans.push((first.start..first.after_end, lines));
        spans.extend(children.map(|c| (c.start..c.after_end, Vec::new())));
    }

    pub fn splice(&self, mut spans: Vec<Splice>) -> String {
        spans.sort_by_key(|(span, _)| span.start);
        let mut out = String::with_capacity(self.raw.len());
        let mut cursor = 0;
        for (span, lines) in spans {
            out.push_str(&self.raw[cursor..span.start]);
            for line in &lines {
                fold(&mut out, line);
            }
            cursor = span.end;
        }
        out.push_str(&self.raw[cursor..]);
        out
    }
}

fn value_separator(line: &str) -> Option<usize> {
    let mut quoted = false;
    for (i, byte) in line.bytes().enumerate() {
        match byte {
            b'"' => quoted = !quoted,
            b':' if !quoted => return Some(i),
            _ => {}
        }
    }
    None
}

pub(super) fn fold(out: &mut String, line: &str) {
    let mut bytes = 0;
    for ch in line.chars() {
        if bytes + ch.len_utf8() > 75 {
            out.push_str("\r\n ");
            bytes = 1;
        }
        out.push(ch);
        bytes += ch.len_utf8();
    }
    out.push_str("\r\n");
}
