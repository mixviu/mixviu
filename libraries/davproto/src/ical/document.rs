// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright 2026 Mark Constable <mc@mixviu.ai>
// Adapted from MailCraft crates/ical/src/patch.rs and lines.rs at
// 93d33b410953a9b64277beb4c0181b31cc4b64a7, copyright 2026 the MailCraft contributors.

use std::ops::Range;

use anyhow::{Context, Result, ensure};

pub(super) struct Property {
    pub name: String,
    pub head: String,
    pub value: String,
    span: Range<usize>,
}

pub(super) struct Component {
    pub kind: String,
    pub parent: Option<usize>,
    pub properties: Vec<Property>,
    end: usize,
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
        ensure!(raw.len() <= 1024 * 1024, "calendar document exceeds 1 MiB");
        let mut groups: Vec<(Range<usize>, String)> = Vec::new();
        let mut offset = 0;
        for physical in raw.split_inclusive('\n') {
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
        let mut stack = Vec::new();
        for (span, line) in groups {
            let colon = value_separator(&line).context("missing property value")?;
            let head = &line[..colon];
            let value = &line[colon + 1..];
            let name = head.split(';').next().unwrap_or_default().to_ascii_uppercase();
            match name.as_str() {
                "BEGIN" => {
                    ensure!(stack.len() < 8 && components.len() < 256, "too many calendar components");
                    ensure!(!stack.is_empty() || (components.is_empty() && value.eq_ignore_ascii_case("VCALENDAR")), "expected one VCALENDAR");
                    let index = components.len();
                    components.push(Component {
                        kind: value.to_ascii_uppercase(),
                        parent: stack.last().copied(),
                        properties: Vec::new(),
                        end: 0,
                    });
                    stack.push(index);
                }
                "END" => {
                    let index = stack.pop().context("unexpected END")?;
                    ensure!(components[index].kind.eq_ignore_ascii_case(value), "unbalanced calendar component");
                    components[index].end = span.start;
                }
                _ => {
                    let index = *stack.last().context("property outside VCALENDAR")?;
                    components[index].properties.push(Property {
                        name,
                        head: head.to_owned(),
                        value: value.to_owned(),
                        span,
                    });
                }
            }
        }
        ensure!(stack.is_empty() && !components.is_empty(), "incomplete VCALENDAR");
        Ok(Self { raw, components })
    }

    pub fn items(&self) -> impl Iterator<Item = &Component> {
        self.components.iter().filter(|c| {
            c.parent == Some(0) && matches!(c.kind.as_str(), "VEVENT" | "VTODO" | "VJOURNAL")
        })
    }

    pub fn master(&self) -> Result<&Component> {
        let mut masters = self.items().filter(|c| c.property("RECURRENCE-ID").is_none());
        let master = masters.next().context("calendar item has no master component")?;
        ensure!(masters.next().is_none(), "calendar item has more than one master component");
        ensure!(
            self.items().all(|c| c.kind == master.kind && c.value("UID") == master.value("UID")),
            "calendar item has multiple kinds or UIDs"
        );
        Ok(master)
    }

    /// Replace the physical lines of each edited property in the selected
    /// component, inserting missing properties before its END.
    pub fn patch(&self, component: &Component, edits: &[(&str, Vec<String>)]) -> String {
        let mut spans = Vec::new();
        for (name, lines) in edits {
            let mut properties = component.properties.iter().filter(|p| p.name == *name);
            if let Some(first) = properties.next() {
                spans.push((first.span.clone(), lines.as_slice()));
                spans.extend(properties.map(|p| (p.span.clone(), &[][..])));
            } else if !lines.is_empty() {
                spans.push((component.end..component.end, lines.as_slice()));
            }
        }
        spans.sort_by_key(|(span, _)| span.start);
        let mut out = String::with_capacity(self.raw.len());
        let mut cursor = 0;
        for (span, lines) in spans {
            out.push_str(&self.raw[cursor..span.start]);
            for line in lines {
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

fn fold(out: &mut String, line: &str) {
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
