// SPDX-License-Identifier: MIT OR Apache-2.0

use super::{
    ContentLine, MAPS, RAW_VCARD_KEY, contact_to_vcf, map_property, parse_item, parse_vcf,
    property_lines, unfold,
};
use serde_json::{Map, Value};
use std::collections::{BTreeSet, HashMap, HashSet, VecDeque};

use super::binary::inline_media;
use super::properties::{outside_quotes, phone_type, unquote_parameter, wire_parameter};
use super::{Version, version::project_property};

/// Match repeatable properties by value first so reordering or deleting an
/// item does not change its JSContact key. Match remaining edits in wire order.
fn match_items(
    old: &[&Value],
    new: &[&Value],
    field: &str,
    match_by_order: bool,
) -> Vec<Option<usize>> {
    let mut used = vec![false; old.len()];
    let mut matched = vec![None; new.len()];
    for exact in [true, false] {
        let key = |value: &Value| {
            let value = if exact { value } else { &value[field] };
            (!value.is_null()).then(|| value.to_string())
        };
        let mut previous: HashMap<_, VecDeque<_>> = HashMap::new();
        for (i, value) in old.iter().enumerate() {
            if used.get(i) == Some(&false)
                && let Some(key) = key(value)
            {
                previous.entry(key).or_default().push_back(i);
            }
        }
        for (value, matched) in new.iter().zip(&mut matched) {
            if matched.is_none()
                && let Some(slot) = key(value).and_then(|key| previous.get_mut(&key)?.pop_front())
                && let Some(used) = used.get_mut(slot)
            {
                *used = true;
                *matched = Some(slot);
            }
        }
    }
    if match_by_order {
        let remaining = used
            .iter()
            .enumerate()
            .filter_map(|(i, used)| (!used).then_some(i));
        for (slot, i) in matched
            .iter_mut()
            .filter(|slot| slot.is_none())
            .zip(remaining)
        {
            *slot = Some(i);
        }
    }
    matched
}

fn projection(prop: &str, item: &Value, field: &str) -> Option<Value> {
    let line = property_lines(prop, item)?;
    Some(parse_item(&ContentLine::parse(&line)?, field))
}

/// Fill properties missing from an older JSContact projection. Match the raw
/// values to the stored IDs before adding siblings so an existing edit wins.
pub fn recover_legacy_properties(stored: &mut Value, parsed: &Value) {
    if let Some(name) = parsed.get("name") {
        if stored["name"].is_null() {
            stored["name"] = name.clone();
        } else if let (Some(target), Some(name)) =
            (stored["name"].as_object_mut(), name.as_object())
        {
            for (key, value) in name {
                target.entry(key).or_insert_with(|| value.clone());
            }
        }
    }
    if stored["kind"].is_null()
        && let Some(kind) = parsed.get("kind")
    {
        stored["kind"] = kind.clone();
    }
    for &(key, _, field) in MAPS {
        if !matches!(key, "emails" | "phones" | "organizations" | "addresses") {
            continue;
        }
        let Some(raw) = parsed[key].as_object() else {
            continue;
        };
        if stored[key].is_null() {
            stored[key] = parsed[key].clone();
            continue;
        }
        let Some(target) = stored[key]
            .as_object_mut()
            .filter(|items| !items.is_empty())
        else {
            continue;
        };
        let keys: Vec<_> = target.keys().cloned().collect();
        let before: Vec<_> = target.values().collect();
        let on_wire: Vec<_> = raw.values().collect();
        let matches = match_items(&before, &on_wire, field, true);
        let mut serial = 0;
        for ((raw_id, item), matched) in raw.iter().zip(matches) {
            if let Some(index) = matched {
                if let (Some(existing), Some(fields)) = (
                    keys.get(index)
                        .and_then(|key| target.get_mut(key))
                        .and_then(Value::as_object_mut),
                    item.as_object(),
                ) {
                    for (field, value) in fields {
                        existing.entry(field).or_insert_with(|| value.clone());
                    }
                }
            } else {
                let mut id = raw_id.clone();
                while target.contains_key(&id) {
                    id = format!("p{serial:07}");
                    serial += 1;
                }
                target.insert(id, item.clone());
            }
        }
    }
}

fn apply_delta(old: &Value, new: &Value, target: &mut Value, complete: bool) {
    if old == new {
        return;
    }
    match (old.as_object(), new.as_object(), target.as_object_mut()) {
        (Some(old), Some(new), Some(target)) => {
            if complete {
                for (key, value) in old {
                    if !new.contains_key(key) {
                        if key == "components"
                            && let (Some(before), Some(existing)) = (
                                value.as_array(),
                                target.get_mut(key).and_then(Value::as_array_mut),
                            )
                        {
                            merge_components(before, &[], existing);
                            if !existing.is_empty() {
                                continue;
                            }
                        }
                        target.remove(key);
                    }
                }
            }
            for (key, value) in new {
                if key == "components"
                    && let (Some(before), Some(after), Some(existing)) = (
                        old.get(key).and_then(Value::as_array),
                        value.as_array(),
                        target.get_mut(key).and_then(Value::as_array_mut),
                    )
                {
                    merge_components(before, after, existing);
                    continue;
                }
                apply_delta(
                    old.get(key).unwrap_or(&Value::Null),
                    value,
                    target.entry(key).or_insert(Value::Null),
                    complete,
                );
            }
        }
        _ => *target = new.clone(),
    }
}

fn merge_components(before: &[Value], after: &[Value], existing: &mut Vec<Value>) {
    fn by_kind(parts: &[Value]) -> HashMap<&str, Vec<&Value>> {
        let mut kinds: HashMap<_, Vec<_>> = HashMap::new();
        for part in parts {
            if let Some(kind) = part["kind"].as_str() {
                kinds.entry(kind).or_default().push(part);
            }
        }
        kinds
    }
    let before = by_kind(before);
    let after_kinds = by_kind(after);
    let changed: HashSet<_> = before
        .keys()
        .chain(after_kinds.keys())
        .copied()
        .collect::<HashSet<_>>()
        .into_iter()
        .filter(|kind| before.get(kind) != after_kinds.get(kind))
        .collect();
    let mut replaced = HashSet::new();
    let mut result = Vec::new();
    for part in std::mem::take(existing) {
        if let Some(kind) = part["kind"].as_str()
            && changed.contains(kind)
        {
            if replaced.insert(kind.to_owned())
                && let Some(parts) = after_kinds.get(kind)
            {
                result.extend(parts.iter().map(|part| (*part).clone()));
            }
        } else {
            result.push(part);
        }
    }
    for part in after {
        if part["kind"]
            .as_str()
            .is_some_and(|kind| changed.contains(kind) && !replaced.contains(kind))
        {
            result.push(part.clone());
        }
    }
    *existing = result;
}

/// Apply a DAV edit to the JSContact projection, retaining IDs and fields
/// outside that projection. The caller supplies the card previously served.
pub fn merge_dav_edit(
    stored: &mut Value,
    previous: &str,
    incoming: &Value,
    complete: bool,
) -> anyhow::Result<()> {
    let old = parse_vcf(previous)?.data;
    let legacy_view = Version::of(previous) == Some(Version::V3);
    let target = stored
        .as_object_mut()
        .ok_or_else(|| anyhow::anyhow!("invalid stored card"))?;
    for key in [
        "name", "kind", "members", "prodId", "language", "keywords", "created", "updated",
    ] {
        if key == "members"
            && incoming["kind"] != "group"
            && (complete || incoming.get("kind").is_some())
        {
            target.remove(key);
        } else if let Some(value) = incoming.get(key) {
            if key == "members" {
                target.insert(key.into(), value.clone());
            } else if old[key] != *value {
                apply_delta(
                    &old[key],
                    value,
                    target.entry(key).or_insert(Value::Null),
                    complete,
                );
            }
        } else if complete && !old[key].is_null() {
            target.remove(key);
        }
    }
    for &(key, prop, field) in MAPS {
        let original = target
            .get(key)
            .and_then(Value::as_object)
            .cloned()
            .unwrap_or_default();
        let old_items: Vec<_> = old[key]
            .as_object()
            .into_iter()
            .flat_map(|m| m.values())
            .collect();
        let new_items: Vec<_> = incoming[key]
            .as_object()
            .into_iter()
            .flat_map(|m| m.values())
            .collect();
        if old_items.is_empty() && new_items.is_empty() {
            continue;
        }
        let originals: Vec<_> = original
            .iter()
            .filter_map(|(key, item)| projection(prop, item, field).map(|parsed| (key, parsed)))
            .collect();
        let projected: Vec<_> = originals.iter().map(|(_, item)| item).collect();
        let old_keys = match_items(&projected, &old_items, field, true);
        let matched = match_items(
            &old_items,
            &new_items,
            field,
            complete || incoming["uid"].is_string(),
        );
        let mut items = original.clone();
        if complete {
            for i in old_keys.iter().flatten() {
                if let Some((key, _)) = originals.get(*i) {
                    items.remove(*key);
                }
            }
        }
        let mut serial = 0;
        for (item, slot) in new_items.into_iter().zip(matched) {
            if let Some((prior, (key, _))) = slot.and_then(|slot| {
                Some((
                    *old_items.get(slot)?,
                    originals.get(old_keys.get(slot).copied().flatten()?)?,
                ))
            }) {
                let Some(stored) = original.get(key.as_str()) else {
                    continue;
                };
                let mut value = stored.clone();
                apply_delta(prior, item, &mut value, complete);
                if prop == "ADR"
                    && legacy_view
                    && replaced_numbered_street(prior, item, stored)
                    && let Some(parts) = value["components"].as_array_mut()
                {
                    parts.retain(|part| part["kind"] != "number");
                }
                items.insert((*key).clone(), value);
            } else {
                let key = loop {
                    let key = if serial == 0 {
                        "default".into()
                    } else {
                        format!("p{serial:07}")
                    };
                    serial += 1;
                    if !items.contains_key(&key) && !original.contains_key(&key) {
                        break key;
                    }
                };
                items.insert(key, item.clone());
            }
        }
        if items.is_empty() {
            target.remove(key);
        } else {
            target.insert(key.into(), items.into());
        }
    }
    let incoming = incoming[RAW_VCARD_KEY].as_str().unwrap_or_default();
    if complete
        && !incoming.is_empty()
        && let Some(name) = target.get_mut("name").and_then(Value::as_object_mut)
        && name.contains_key("components")
    {
        let has_n = |card: &str| {
            unfold(card)
                .lines()
                .filter_map(ContentLine::parse)
                .any(|line| line.name == "N")
        };
        if has_n(previous) && !has_n(incoming) {
            name.remove("components");
        }
    }
    let rewritten = if complete {
        preserve_unmapped(previous, incoming)
    } else {
        incoming.to_owned()
    };
    target.insert(RAW_VCARD_KEY.into(), rewritten.into());
    Ok(())
}

fn replaced_numbered_street(before: &Value, after: &Value, stored: &Value) -> bool {
    fn streets(address: &Value) -> impl Iterator<Item = &Value> {
        address["components"]
            .as_array()
            .into_iter()
            .flatten()
            .filter(|part| part["kind"] == "name")
    }
    if streets(before).eq(streets(after))
        || !stored["components"]
            .as_array()
            .is_some_and(|parts| parts.iter().any(|part| part["kind"] == "number"))
    {
        return false;
    }
    property_lines("ADR", stored)
        .and_then(|line| Some(project_property(&ContentLine::parse(&line)?, Version::V3)))
        .and_then(|line| Some(parse_item(&ContentLine::parse(&line)?, "full")))
        .is_some_and(|projected| streets(before).eq(streets(&projected)))
}

pub fn preserve_unmapped(previous: &str, incoming: &str) -> String {
    let old = unfold(previous);
    let new = unfold(incoming);
    let names: HashSet<_> = new
        .lines()
        .filter_map(ContentLine::parse)
        .map(|line| line.name)
        .collect();
    let mut extra = old
        .lines()
        .filter(|line| {
            ContentLine::parse(line)
                .is_some_and(|line| unmapped(&line) && !names.contains(&line.name))
        })
        .peekable();
    if extra.peek().is_none() {
        return incoming.into();
    }
    let mut out = String::new();
    for line in new.lines() {
        if end_property(line) {
            append_lines(&mut out, extra.by_ref());
        }
        out.push_str(line);
        out.push_str("\r\n");
    }
    append_lines(&mut out, extra);
    out
}

fn end_property(raw: &str) -> bool {
    ContentLine::parse(raw).is_some_and(|line| line.name == "END")
}

fn append_lines(out: &mut String, lines: impl IntoIterator<Item = impl AsRef<str>>) {
    for line in lines {
        out.push_str(line.as_ref());
        out.push_str("\r\n");
    }
}

fn unmapped(line: &ContentLine<'_>) -> bool {
    map_property(&line.name).is_none()
        && !matches!(
            line.name.as_str(),
            "BEGIN"
                | "END"
                | "VERSION"
                | "UID"
                | "FN"
                | "N"
                | "KIND"
                | "MEMBER"
                | "X-ADDRESSBOOKSERVER-KIND"
                | "X-ADDRESSBOOKSERVER-MEMBER"
                | "CATEGORIES"
                | "LANGUAGE"
                | "PRODID"
                | "CREATED"
                | "REV"
        )
}

fn replace_unmapped(stored: &str, incoming: &str) -> String {
    let view = unfold(incoming);
    let source = unfold(stored);
    let version = Version::of(stored).unwrap_or_default();
    let view_version = Version::of(incoming).unwrap_or_default();
    let mut by_name: HashMap<_, VecDeque<_>> = HashMap::new();
    let mut replacements = Vec::new();
    for raw in view.lines() {
        if let Some(line) = ContentLine::parse(raw).filter(unmapped) {
            let projected = project_property(&line, version);
            by_name
                .entry(line.name)
                .or_default()
                .push_back(replacements.len());
            replacements.push(Some(projected));
        }
    }
    let mut out = String::with_capacity(stored.len());
    let mut changed = false;
    for raw in source.lines() {
        if let Some(line) = ContentLine::parse(raw) {
            if let Some(queue) = by_name.get_mut(&line.name) {
                if let Some(replacement) = queue
                    .pop_front()
                    .and_then(|index| replacements.get_mut(index))
                    .and_then(Option::take)
                {
                    if replacement == project_property(&line, version)
                        || ContentLine::parse(&replacement).is_some_and(|sent| {
                            project_property(&sent, view_version)
                                == project_property(&line, view_version)
                        })
                    {
                        append_lines(&mut out, [raw]);
                    } else {
                        changed = true;
                        append_lines(&mut out, [replacement]);
                    }
                } else {
                    changed = true;
                }
                continue;
            }
            if line.name == "END" {
                changed |= replacements.iter().any(Option::is_some);
                append_lines(&mut out, replacements.iter_mut().filter_map(Option::take));
            }
        }
        out.push_str(raw);
        out.push_str("\r\n");
    }
    changed |= replacements.iter().any(Option::is_some);
    append_lines(&mut out, replacements.into_iter().flatten());
    if changed { out } else { stored.into() }
}

/// Patch an edited DAV view into the stored version. Some properties only
/// have a wire representation, so the JSContact delta cannot carry them.
pub fn patch_dav_card(
    raw: &str,
    old: &Value,
    new: &Value,
    incoming: &str,
    complete: bool,
) -> anyhow::Result<String> {
    let patched = patch_card(raw, old, new)?;
    let patched = if complete {
        replace_unmapped(&patched, incoming)
    } else {
        replace_view_lines(&patched, incoming, false, 0, unmapped)
    };
    let mut patched = replace_view_lines(&patched, incoming, complete, 0, inline_media);
    for name in ["FN", "N"] {
        patched = replace_view_lines(&patched, incoming, complete, 1, |line| line.name == name);
    }
    Ok(restore_line_bytes(raw, apply_dav_types(&patched, incoming)))
}

fn restore_line_bytes(raw: &str, patched: String) -> String {
    if raw == patched {
        return patched;
    }
    let ending = if raw.lines().next().is_some_and(|first| {
        raw.get(first.len()..)
            .is_some_and(|rest| rest.starts_with("\r\n"))
    }) {
        "\r\n"
    } else {
        "\n"
    };
    let mut originals: HashMap<_, VecDeque<_>> = HashMap::new();
    let mut lines = raw.split_inclusive('\n').peekable();
    let mut start = 0;
    while let Some(first) = lines.next() {
        let mut end = start + first.len();
        while lines
            .peek()
            .is_some_and(|line| line.starts_with([' ', '\t']))
        {
            end += lines.next().map_or(0, str::len);
        }
        let physical = &raw[start..end];
        let logical = unfold(physical);
        let key = logical
            .strip_suffix("\r\n")
            .or_else(|| logical.strip_suffix('\n'))
            .unwrap_or(&logical);
        originals
            .entry(key.to_owned())
            .or_default()
            .push_back(physical);
        start = end;
    }
    let mut out = String::with_capacity(patched.len());
    let mut lines = patched.lines().peekable();
    while let Some(line) = lines.next() {
        if let Some(physical) = originals.get_mut(line).and_then(VecDeque::pop_front) {
            out.push_str(physical);
            if !physical.ends_with('\n') && lines.peek().is_some() {
                out.push_str(ending);
            }
        } else {
            out.push_str(line);
            out.push_str(ending);
        }
    }
    out
}

fn apply_dav_types(stored: &str, incoming: &str) -> String {
    let version = Version::of(stored).unwrap_or_default();
    let view_version = Version::of(incoming).unwrap_or_default();
    let source = unfold(stored);
    let view = unfold(incoming);
    let collect = |text: &str, projected: bool| {
        let mut properties: HashMap<_, Vec<_>> = HashMap::new();
        for (index, line) in text.lines().enumerate() {
            let Some(line) = ContentLine::parse(line) else {
                continue;
            };
            let Some((key, field)) = map_property(&line.name) else {
                continue;
            };
            if inline_media(&line) {
                continue;
            }
            let value = if projected {
                let projected = project_property(&line, view_version);
                let Some(projected) = ContentLine::parse(&projected) else {
                    continue;
                };
                parse_item(&projected, field)
            } else {
                parse_item(&line, field)
            };
            let converted = project_property(&line, version);
            let Some(converted) = ContentLine::parse(&converted) else {
                continue;
            };
            let types = line_types(&converted);
            properties
                .entry((key, field))
                .or_default()
                .push((index, value, types));
        }
        properties
    };
    let current = collect(&source, true);
    let mut changes = HashMap::new();
    for ((key, field), sent) in collect(&view, false) {
        let Some(saved) = current.get(&(key, field)) else {
            continue;
        };
        let prior: Vec<_> = saved.iter().map(|(_, value, _)| value).collect();
        let next: Vec<_> = sent.iter().map(|(_, value, _)| value).collect();
        let matched = match_items(&prior, &next, field, false);
        for ((_, _, types), index) in sent.into_iter().zip(matched) {
            if let Some((slot, _, previous)) = index.and_then(|i| saved.get(i))
                && (previous.len() != types.len()
                    || previous
                        .iter()
                        .zip(&types)
                        .any(|(before, after)| !before.eq_ignore_ascii_case(after)))
            {
                changes.insert(*slot, types);
            }
        }
    }
    if changes.is_empty() {
        return stored.into();
    }
    let mut out = String::with_capacity(stored.len());
    for (index, line) in source.lines().enumerate() {
        if let Some(types) = changes.get(&index)
            && let Some(property) = ContentLine::parse(line)
        {
            out.push_str(property.header.split(';').next().unwrap_or_default());
            for (name, value) in property
                .parameters()
                .filter(|(key, _)| !key.eq_ignore_ascii_case("TYPE"))
            {
                out.push_str(&format!(";{name}={value}"));
            }
            for value in types {
                out.push_str(&format!(";TYPE={value}"));
            }
            out.push(':');
            out.push_str(property.value);
        } else {
            out.push_str(line);
        }
        out.push_str("\r\n");
    }
    out
}

fn line_types(line: &ContentLine<'_>) -> Vec<String> {
    line.parameters()
        .filter(|(key, _)| key.eq_ignore_ascii_case("TYPE"))
        .map(|(_, value)| value.to_owned())
        .collect()
}

fn property_group<'a>(line: &ContentLine<'a>) -> &'a str {
    line.header
        .split(';')
        .next()
        .and_then(|base| base.rsplit_once('.'))
        .map_or("", |(group, _)| group)
}

fn comparable_header(line: &ContentLine<'_>) -> String {
    let mut header = line
        .header
        .split(';')
        .next()
        .unwrap_or_default()
        .to_ascii_lowercase();
    for (name, value) in line.parameters() {
        header.push_str(&format!(";{}={value}", name.to_ascii_lowercase()));
    }
    header
}

fn replace_view_lines(
    stored: &str,
    incoming: &str,
    complete: bool,
    skip: usize,
    select: impl Fn(&ContentLine<'_>) -> bool,
) -> String {
    let version = Version::of(stored).unwrap_or_default();
    let view_version = Version::of(incoming).unwrap_or_default();
    let has_hidden_name_fields = version == Version::V4 && view_version == Version::V3;
    let source = unfold(stored);
    let view = unfold(incoming);
    let mut next = view
        .lines()
        .filter_map(ContentLine::parse)
        .filter(&select)
        .peekable();
    let skip_prior = if complete && next.peek().is_none() {
        0
    } else {
        skip
    };
    let next: Vec<_> = next.skip(skip).collect();
    let prior: Vec<_> = source
        .lines()
        .enumerate()
        .filter_map(|(i, raw)| Some((i, ContentLine::parse(raw)?)))
        .filter(|(_, line)| select(line))
        .skip(skip_prior)
        .collect();
    let mut claimed = vec![false; prior.len()];
    let mut matches = vec![None; next.len()];
    let mut counts = HashMap::new();
    let identity =
        |line: &ContentLine<'_>| (property_group(line).to_ascii_lowercase(), line.name.clone());
    for (_, line) in &prior {
        *counts.entry(identity(line)).or_insert(0) += 1;
    }
    let comparable = |rendered: &str| {
        ContentLine::parse(rendered).map_or_else(
            || rendered.to_owned(),
            |line| format!("{}:{}", comparable_header(&line), line.value),
        )
    };

    // Claim unchanged lines first, then matching headers. Pair remaining
    // alternate names in wire order when they may have hidden fields.
    for stage in 0..4 {
        let key = |line: &ContentLine<'_>| {
            let allow_order = complete || (has_hidden_name_fields && line.name == "N");
            match stage {
                0 => Some(comparable(&project_property(line, view_version))),
                1 => {
                    let projected = project_property(line, view_version);
                    ContentLine::parse(&projected).map(|line| comparable_header(&line))
                }
                2 => {
                    let key = identity(line);
                    (allow_order || counts.get(&key) == Some(&1))
                        .then(|| format!("{}.{}", key.0, key.1))
                }
                _ if allow_order => Some(line.name.clone()),
                _ => None,
            }
        };
        let mut candidates: HashMap<_, VecDeque<_>> = HashMap::new();
        for (i, (_, line)) in prior.iter().enumerate() {
            if claimed.get(i) == Some(&false)
                && let Some(key) = key(line)
            {
                candidates.entry(key).or_default().push_back(i);
            }
        }
        for (line, slot) in next.iter().zip(&mut matches) {
            if slot.is_none()
                && let Some(i) = key(line).and_then(|key| candidates.get_mut(&key)?.pop_front())
                && let Some(claimed) = claimed.get_mut(i)
            {
                *claimed = true;
                *slot = Some(i);
            }
        }
    }

    let mut changes = HashMap::new();
    let mut append = Vec::new();
    for (line, slot) in next.into_iter().zip(matches) {
        let projected = project_property(&line, version);
        if let Some((i, previous)) = slot.and_then(|slot| prior.get(slot)) {
            if comparable(&project_property(&line, view_version))
                == comparable(&project_property(previous, view_version))
            {
                continue;
            }
            let replacement = if has_hidden_name_fields
                && previous.name == "N"
                && let Some(converted) = ContentLine::parse(&projected)
            {
                let fields = super::split_escaped(previous.value, ';');
                let mut visible = super::split_escaped(line.value, ';');
                visible.resize(5, "");
                visible.extend(fields.into_iter().skip(5));
                format!("{}:{}", converted.header, visible.join(";"))
            } else {
                projected
            };
            if replacement != project_property(previous, version) {
                changes.insert(*i, Some(replacement));
            }
        } else {
            append.push(projected);
        }
    }
    if complete {
        for ((i, _), used) in prior.iter().zip(claimed) {
            if !used {
                changes.insert(*i, None);
            }
        }
    }
    if changes.is_empty() && append.is_empty() {
        return stored.to_owned();
    }
    let mut out = String::with_capacity(stored.len());
    for (i, raw) in source.lines().enumerate() {
        if !append.is_empty() && end_property(raw) {
            append_lines(&mut out, append.drain(..));
        }
        let line = changes.get(&i).map_or(Some(raw), Option::as_deref);
        if let Some(line) = line {
            out.push_str(line);
            out.push_str("\r\n");
        }
    }
    append_lines(&mut out, append);
    out
}

fn merge_header(previous: &ContentLine<'_>, next: &str) -> String {
    let Some(next) = ContentLine::parse(next) else {
        return next.into();
    };
    let base = previous.header.split(';').next().unwrap_or_default();
    let group = base.rsplit_once('.').map_or("", |(group, _)| group);
    let mut header = if group.is_empty() {
        next.header.to_owned()
    } else {
        format!("{group}.{}", next.header)
    };
    let supplied: HashSet<_> = next
        .parameters()
        .filter(|(key, _)| key.eq_ignore_ascii_case("TYPE"))
        .flat_map(|(_, values)| outside_quotes(values, ','))
        .map(|value| unquote_parameter(value).to_ascii_lowercase())
        .collect();
    for (key, value) in previous.parameters() {
        if key.eq_ignore_ascii_case("TYPE") {
            let additional: Vec<_> = outside_quotes(value, ',')
                .map(unquote_parameter)
                .filter(|part| {
                    let kind = part.to_ascii_lowercase();
                    !matches!(kind.as_str(), "home" | "work" | "pref")
                        && (previous.name != "TEL" || phone_type(&kind).is_none())
                        && !supplied.contains(&kind)
                })
                .map(wire_parameter)
                .collect();
            if !additional.is_empty() {
                header.push_str(&format!(";TYPE={}", additional.join(",")));
            }
            continue;
        }
        if !matches!(
            key.to_ascii_uppercase().as_str(),
            "PREF"
                | "VALUE"
                | "LABEL"
                | "CC"
                | "GEO"
                | "TZ"
                | "MEDIATYPE"
                | "AUTHOR"
                | "AUTHOR-NAME"
                | "CREATED"
                | "CALSCALE"
                | "SERVICE-TYPE"
                | "USERNAME"
                | "LEVEL"
                | "INDEX"
                | "SORT-AS"
        ) && !next
            .parameters()
            .any(|(param, _)| key.eq_ignore_ascii_case(param))
        {
            header.push_str(&format!(";{key}={value}"));
        }
    }
    format!("{header}:{}", next.value)
}

/// Apply only JMAP fields that changed. Untouched vCard properties keep their
/// parameters and values, including data outside the JSContact projection.
pub fn patch_card(raw: &str, old: &Value, new: &Value) -> anyhow::Result<String> {
    let mut changes = Map::new();
    let mut append = Vec::new();
    let unfolded = unfold(raw);
    let legacy = Version::of(&unfolded) == Some(Version::V3);
    let render_item = |prop, item: &Value| {
        let line = property_lines(prop, item)?;
        Some(if legacy {
            project_property(&ContentLine::parse(&line)?, Version::V3)
        } else {
            line
        })
    };
    for &(key, prop, field) in MAPS {
        if old[key] == new[key] {
            continue;
        }
        let old_items: Vec<_> = old[key]
            .as_object()
            .into_iter()
            .flatten()
            .filter_map(|(key, item)| projection(prop, item, field).map(|value| (key, value)))
            .collect();
        let raw_items: Vec<_> = unfolded
            .lines()
            .enumerate()
            .filter_map(|(i, line)| {
                let line = ContentLine::parse(line)?;
                if map_property(&line.name)?.0 != key {
                    return None;
                }
                if inline_media(&line)
                    && !old_items
                        .iter()
                        .any(|(_, item)| item["uri"].as_str() == Some(line.value))
                {
                    return None;
                }
                let value = parse_item(&line, field);
                (!value.is_null()).then_some((i, value))
            })
            .collect();
        let before: Vec<_> = old_items.iter().map(|(_, v)| v).collect();
        let on_wire: Vec<_> = raw_items.iter().map(|(_, v)| v).collect();
        let mut added: BTreeSet<_> = new[key]
            .as_object()
            .into_iter()
            .flat_map(|items| items.keys())
            .collect();
        for ((index, _), matched) in raw_items
            .iter()
            .zip(match_items(&before, &on_wire, field, true))
        {
            let Some((id, _)) = matched.and_then(|slot| old_items.get(slot)) else {
                continue;
            };
            let id = *id;
            added.remove(id);
            if old[key][id] != new[key][id] {
                changes.insert(
                    index.to_string(),
                    render_item(prop, &new[key][id])
                        .filter(|_| !new[key][id].is_null())
                        .into(),
                );
            }
        }
        append.extend(
            added
                .into_iter()
                .filter_map(|id| render_item(prop, &new[key][id])),
        );
    }

    let generated = contact_to_vcf(
        new["uid"].as_str().unwrap_or_default(),
        None,
        None,
        None,
        new,
    )?;
    let changed_properties: HashSet<_> = [
        ("FN", &old["name"]["full"], &new["name"]["full"]),
        ("N", &old["name"]["components"], &new["name"]["components"]),
        ("KIND", &old["kind"], &new["kind"]),
        ("MEMBER", &old["members"], &new["members"]),
        ("PRODID", &old["prodId"], &new["prodId"]),
        ("LANGUAGE", &old["language"], &new["language"]),
        ("CREATED", &old["created"], &new["created"]),
        ("REV", &old["updated"], &new["updated"]),
        ("CATEGORIES", &old["keywords"], &new["keywords"]),
    ]
    .into_iter()
    .filter_map(|(name, before, after)| (before != after).then_some(name))
    .collect();
    fn standard_name(name: &str) -> &str {
        match name {
            "X-ADDRESSBOOKSERVER-KIND" => "KIND",
            "X-ADDRESSBOOKSERVER-MEMBER" => "MEMBER",
            _ => name,
        }
    }
    let changed = |name: &str| changed_properties.contains(standard_name(name));
    let mut scalar: Vec<_> = generated
        .lines()
        .filter_map(|line| {
            let parsed = ContentLine::parse(line)?;
            if !changed(&parsed.name) {
                return None;
            }
            let rendered = if legacy {
                project_property(&parsed, Version::V3)
            } else {
                line.to_owned()
            };
            Some((parsed.name, Some(rendered)))
        })
        .collect();
    let mut slots: HashMap<_, VecDeque<_>> = HashMap::new();
    for (i, (name, rendered)) in scalar.iter().enumerate() {
        let value = if name == "MEMBER" {
            let Some(line) = rendered.as_deref().and_then(ContentLine::parse) else {
                continue;
            };
            line.value.to_owned()
        } else {
            String::new()
        };
        slots.entry((name.clone(), value)).or_default().push_back(i);
    }
    let mut edited_names = HashSet::new();
    for (index, raw_line) in unfolded.lines().enumerate() {
        let Some(line) = ContentLine::parse(raw_line) else {
            continue;
        };
        if !changed(&line.name) {
            continue;
        }
        let name = standard_name(&line.name);
        let name_property = matches!(name, "FN" | "N");
        if name_property && !edited_names.insert(name.to_owned()) {
            continue;
        }
        let value = if name == "MEMBER" { line.value } else { "" };
        let replacement = slots
            .get_mut(&(name.to_owned(), value.to_owned()))
            .and_then(VecDeque::pop_front)
            .and_then(|slot| scalar.get_mut(slot)?.1.take());
        changes.insert(
            index.to_string(),
            replacement
                .map(|value| {
                    if name == "MEMBER" {
                        raw_line.to_owned()
                    } else if name_property {
                        ContentLine::parse(&value).map_or_else(
                            || raw_line.to_owned(),
                            |edited| format!("{}:{}", line.header, edited.value),
                        )
                    } else {
                        merge_header(&line, &value)
                    }
                })
                .into(),
        );
    }
    append.extend(scalar.into_iter().filter_map(|(_, rendered)| rendered));
    if changes.is_empty() && append.is_empty() {
        return Ok(raw.into());
    }
    let mut out = String::new();
    for (i, line) in unfolded.lines().enumerate() {
        if let Some(prop) = ContentLine::parse(line) {
            if prop.name == "END" {
                append_lines(&mut out, append.drain(..));
            } else if let Some(change) = changes.get(&i.to_string()) {
                if let Some(change) = change.as_str() {
                    if changed(&prop.name) {
                        out.push_str(change);
                    } else {
                        out.push_str(&merge_header(&prop, change));
                    }
                    out.push_str("\r\n");
                }
                continue;
            }
        }
        out.push_str(line);
        out.push_str("\r\n");
    }
    append_lines(&mut out, append);
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn unguarded_grouped_edits_match_case_insensitive_names() {
        let raw = "BEGIN:VCARD\r\nVERSION:3.0\r\nUID:test\r\nFN:Example\r\nitem1.X-ABLabel;X-ROLE=old:replace\r\nitem1.X-ABLabel;X-ROLE=other:stay\r\nitem2.X-ABLabel;X-ROLE=old:other-old\r\nitem3.X-ABLabel;X-ROLE=old:not-sent\r\nEND:VCARD\r\n";
        let incoming = "BEGIN:VCARD\r\nVERSION:4.0\r\nUID:test\r\nFN:Example\r\nITEM1.x-ablabel;x-role=old:edited\r\nITEM2.x-ablabel;x-role=new:other-new\r\nEND:VCARD\r\n";
        let old = parse_vcf(raw).unwrap().data;
        let patched = patch_dav_card(raw, &old, &old, incoming, false)
            .unwrap()
            .to_ascii_lowercase();
        for line in [
            "item1.x-ablabel;x-role=old:edited",
            "item1.x-ablabel;x-role=other:stay",
            "item2.x-ablabel;x-role=new:other-new",
            "item3.x-ablabel;x-role=old:not-sent",
        ] {
            assert_eq!(
                patched.lines().filter(|raw| *raw == line).count(),
                1,
                "{patched}"
            );
        }
        assert!(
            !patched.contains(":replace\r\n") && !patched.contains(":other-old\r\n"),
            "{patched}"
        );
    }

    #[test]
    fn jmap_edits_keep_each_quoted_type_value() {
        let raw = "BEGIN:VCARD\r\nVERSION:4.0\r\nFN:Example\r\nEMAIL;TYPE=\"e,f\",home,X-Desk:old@example.com\r\nEND:VCARD\r\n";
        let old = parse_vcf(raw).unwrap().data;
        let mut new = crate::vcard::inspect_vcf(raw).data;
        new["emails"]["default"]["address"] = json!("new@example.com");
        let patched = patch_card(raw, &old, &new).unwrap();
        assert!(
            patched
                .lines()
                .any(|line| line == "EMAIL;TYPE=home;TYPE=\"e,f\",X-Desk:new@example.com"),
            "{patched}"
        );
        assert_eq!(
            parse_vcf(&patched).unwrap().email.as_deref(),
            Some("new@example.com")
        );
    }

    #[test]
    fn cross_version_raw_edits_keep_stored_forms_and_noop_bytes() {
        let raw = "BEGIN:VCARD\nVERSION:3.0\nUID:test\nFN:Example\nN:Example;;;;\nN;TYPE=PREF:Alt;;;;\nX-FOO;TYPE=PREF:1\nEND:VCARD\n";
        let view = crate::vcard::convert_version(raw, Version::V4);
        let old = parse_vcf(raw).unwrap().data;
        for complete in [true, false] {
            let no_op = patch_dav_card(raw, &old, &old, &view, complete).unwrap();
            assert_eq!(no_op, raw);
            let edit = view
                .replace("PREF=1:1", "PREF=1:2")
                .replace("PREF=1:Alt", "PREF=1:Other");
            let patched = patch_dav_card(raw, &old, &old, &edit, complete).unwrap();
            assert!(patched.contains("X-FOO;TYPE=PREF:2\n"), "{patched}");
            assert!(patched.contains("N;TYPE=PREF:Other;;;;\n"), "{patched}");
            assert!(!patched.contains(";PREF=1"), "{patched}");
        }
    }

    #[test]
    fn additions_survive_an_odd_or_missing_end() {
        let base = "BEGIN:VCARD\r\nVERSION:3.0\r\nUID:test\r\nFN:Example\r\n";
        let additions = "X-NEW:unknown\r\nPHOTO;ENCODING=b:BBBB\r\nNOTE:listed\r\n";
        for end in ["eNd:vCaRd \r\n", ""] {
            let raw = format!("{base}{end}");
            let incoming = format!("{}{additions}END:VCARD\r\n", base.replace("3.0", "4.0"));
            let old = parse_vcf(&raw).unwrap().data;
            let new = crate::vcard::inspect_vcf(&incoming).data;
            let patched = patch_dav_card(&raw, &old, &new, &incoming, true).unwrap();
            let body = patched.strip_suffix(end).unwrap();
            for line in [
                "X-NEW:unknown",
                "PHOTO;ENCODING=b;TYPE=OCTET-STREAM:BBBB",
                "NOTE:listed",
            ] {
                assert_eq!(
                    body.lines().filter(|raw| *raw == line).count(),
                    1,
                    "{patched}"
                );
            }
        }
    }

    #[test]
    fn oddly_written_cards_round_trip_without_panicking() {
        use crate::vcard::convert_version;

        let mut seed = 0xab73_54f1_90de_22c1_u64;
        let mut choose = |n: usize| {
            seed = seed.wrapping_mul(6364136223846793005).wrapping_add(1);
            ((seed >> 32) as usize) % n
        };
        let props = [
            "EMAIL",
            "tel",
            "item1.X-ABLabel",
            "item2.url",
            "PHOTO",
            "N",
            "x-test",
        ];
        let params = [
            "TYPE=\"a\"b",
            "type=\"a:b;z,w\",home",
            "TyPe=\"a",
            "PREF=1",
            "type=work,voice",
            "X-P=\"hi;there\"",
            "TYPE=\"a\"\"b\"",
            "x-p=a,b",
        ];
        let values = [
            "x@example.com",
            "a:b;c,d",
            "é,Zoë",
            "Family;Given;;;;Other;",
            "https://example.com/",
        ];
        for i in 0..256 {
            let eol = ["\r\n", "\n"][choose(2)];
            let version = ["3.0", "4.0"][i % 2];
            let mut raw =
                format!("BEGIN:VCARD{eol}VERSION:{version}{eol}UID:test{eol}FN:Example{eol}");
            raw.push_str(&format!("EMAIL;TYPE=\"a\"b:x@example.com{eol}"));
            raw.push_str(&format!("X-ODD;TYPE=\"unclosed:retained{eol}"));
            for _ in 0..8 {
                let (prop, param, value) = (
                    props[choose(props.len())],
                    params[choose(params.len())],
                    values[choose(values.len())],
                );
                let fold = if choose(2) == 0 {
                    format!("{eol} ")
                } else {
                    String::new()
                };
                raw.push_str(&format!("{prop};{param}:{fold}{value}{eol}"));
            }
            if choose(3) != 0 {
                raw.push_str(&format!("END:VCARD{eol}"));
            }
            let old = parse_vcf(&raw).unwrap().data;
            for version in [Version::V3, Version::V4] {
                let view = convert_version(&raw, version);
                assert!(
                    parse_vcf(&view).unwrap().data["emails"]
                        .as_object()
                        .unwrap()
                        .values()
                        .any(|item| item["address"] == "x@example.com")
                );
                let edit = view.replace("FN:Example", "FN:Edited");
                let incoming = parse_vcf(&edit).unwrap();
                for complete in [false, true] {
                    let mut new = old.clone();
                    merge_dav_edit(&mut new, &view, &incoming.data, complete).unwrap();
                    new.as_object_mut().unwrap().remove(RAW_VCARD_KEY);
                    let patched = patch_dav_card(&raw, &old, &new, &edit, complete).unwrap();
                    assert_eq!(
                        parse_vcf(&patched).unwrap().full_name.as_deref(),
                        Some("Edited")
                    );
                }
                assert!(view.contains("X-ODD;TYPE=\"unclosed:retained"));
            }
        }
    }

    #[test]
    fn large_group_and_component_edits_scale_with_input() {
        use std::time::{Duration, Instant};

        fn edit(size: usize) -> Duration {
            use std::fmt::Write;
            let mut raw =
                String::from("BEGIN:VCARD\r\nVERSION:4.0\r\nFN:Group\r\nUID:g\r\nKIND:group\r\n");
            for i in 0..size {
                writeln!(raw, "MEMBER:urn:uuid:member-{i:05}\r").unwrap();
            }
            raw.push_str("END:VCARD\r\n");
            let old = parse_vcf(&raw).unwrap().data;
            let mut new = old.clone();
            new.as_object_mut().unwrap().remove(RAW_VCARD_KEY);
            new["members"]
                .as_object_mut()
                .unwrap()
                .remove(&format!("urn:uuid:member-{:05}", size - 1));
            let components: Vec<_> = (0..size)
                .map(|i| json!({"kind":"given","value":i.to_string()}))
                .collect();
            let mut after = components.clone();
            after.last_mut().unwrap()["value"] = json!("edited");
            let mut existing = components.clone();
            let start = Instant::now();
            let patched = patch_card(&raw, &old, &new).unwrap();
            merge_components(&components, &after, &mut existing);
            let elapsed = start.elapsed();
            assert_eq!(existing, after);
            assert_eq!(patched.matches("MEMBER:").count(), size - 1);
            elapsed
        }

        let small = (0..3).map(|_| edit(600)).max().unwrap();
        let large = (0..2).map(|_| edit(12_000)).min().unwrap();
        assert!(
            large < 90 * small.max(Duration::from_millis(2)),
            "600 entries: {small:?}, 12000 entries: {large:?}"
        );
    }

    #[test]
    fn changing_a_combined_street_drops_the_old_visible_number() {
        let raw = "BEGIN:VCARD\r\nVERSION:4.0\r\nUID:a\r\nFN:Test\r\nN:;;;;\r\nADR:;;123 Main St;Town;;;;;;;Main St;123;;;;;;\r\nEND:VCARD\r\n";
        let view = crate::vcard::convert_version(raw, Version::V3);
        let mut data = parse_vcf(raw).unwrap().data;
        let incoming = parse_vcf(&view.replace("123 Main St", "456 New St")).unwrap();
        merge_dav_edit(&mut data, &view, &incoming.data, true).unwrap();
        assert_eq!(
            data["addresses"]["default"]["components"],
            json!([
                {"kind":"locality","value":"Town"}, {"kind":"name","value":"456 New St"}
            ])
        );
    }

    #[test]
    fn name_edits_keep_the_selected_headers_and_other_variants() {
        let raw = "BEGIN:VCARD\r\nVERSION:4.0\r\nUID:a\r\n\
            item1.FN;ALTID=1;LANGUAGE=en;PREF=1:Old\r\nFN;ALTID=1;LANGUAGE=ja:別名\r\n\
            item1.N;ALTID=2;LANGUAGE=en;SORT-AS=Earlier:Family;Old;;;\r\nN;ALTID=2;LANGUAGE=ja:山田;太郎;;;\r\nEND:VCARD\r\n";
        let old = parse_vcf(raw).unwrap().data;
        let new = json!({"uid":"a","name":{"full":"New","components":[
            {"kind":"surname","value":"Family"},{"kind":"given","value":"New"}
        ]}});
        let result = patch_card(raw, &old, &new).unwrap();
        assert_eq!(
            result,
            raw.replace(":Old\r\n", ":New\r\n")
                .replace(";Old;;;", ";New;;;")
        );
    }

    #[test]
    fn edits_preserve_unknown_type_and_recognise_mobile() {
        let raw = "BEGIN:VCARD\r\nVERSION:4.0\r\nFN:Test\r\nTEL;TYPE=work,mobile,X-Desk:111\r\nEND:VCARD\r\n";
        let old = parse_vcf(raw).unwrap().data;
        assert_eq!(old["phones"]["default"]["features"]["mobile"], true);
        let mut new = old.clone();
        new.as_object_mut().unwrap().remove(RAW_VCARD_KEY);
        new["phones"]["default"]["number"] = json!("222");
        let result = patch_card(raw, &old, &new).unwrap();
        assert!(
            result
                .lines()
                .any(|line| line == "TEL;TYPE=work,cell;TYPE=X-Desk:222"),
            "{result}"
        );
    }

    #[test]
    fn vcard_three_edits_keep_plain_preferences_and_seven_address_components() {
        use crate::vcard::{convert_version, split_escaped};

        let raw = "BEGIN:VCARD\r\nVERSION:3.0\r\nUID:a\r\nFN:Test\r\nN:;;;;\r\nADR;TYPE=PREF:;;First Street,Second Street;Old Town;;;\r\nTEL;TYPE=PREF:111\r\nEND:VCARD\r\n";
        let old = parse_vcf(raw).unwrap().data;
        let mut new = old.clone();
        new.as_object_mut().unwrap().remove(RAW_VCARD_KEY);
        new["phones"]["default"]["number"] = json!("222");
        new["addresses"]["default"]["components"][2]["value"] = json!("New Town");
        let patched = patch_card(raw, &old, &new).unwrap();
        let v4 = contact_to_vcf("a", None, None, None, &new).unwrap();
        let converted = convert_version(&v4, Version::V3);
        for vcard in [patched.as_str(), converted.as_ref()] {
            assert!(vcard.contains("TEL;TYPE=PREF:222"), "{vcard}");
            assert!(!vcard.contains("PREF="), "{vcard}");
            let address = vcard
                .lines()
                .filter_map(ContentLine::parse)
                .find(|line| line.name == "ADR")
                .unwrap();
            assert_eq!(
                split_escaped(address.value, ';'),
                ["", "", "First Street,Second Street", "New Town", "", "", ""]
            );
        }
        let address = v4
            .lines()
            .filter_map(ContentLine::parse)
            .find(|line| line.name == "ADR")
            .unwrap();
        assert_eq!(split_escaped(address.value, ';').len(), 18);
    }

    #[test]
    fn folded_version_is_detected_without_a_second_version_line() {
        let raw = "BEGIN:VCARD\r\nVERSION:3.\r\n 0\r\nFN:Test\r\nX-ADDRESSBOOKSERVER-KIND:group\r\nEND:VCARD\r\n";
        assert_eq!(Version::of(raw), Some(Version::V3));
        let converted = crate::vcard::convert_version(raw, Version::V4);
        assert_eq!(converted.matches("VERSION:").count(), 1);
        assert!(converted.contains("VERSION:4.0\r\n"));
        assert!(converted.contains("\r\nKIND:group\r\n"));
        assert_eq!(crate::vcard::convert_version(raw, Version::V3), raw);
    }

    #[test]
    fn changing_a_visible_name_component_keeps_extensions_of_the_four_view() {
        let stored = "BEGIN:VCARD\r\nVERSION:4.0\r\nUID:a\r\nFN:Example\r\nN:Family,Other;Old;;;;Other;\r\nEND:VCARD\r\n";
        let viewed = crate::vcard::convert_version(stored, Version::V3);
        let mut data = parse_vcf(stored).unwrap().data;
        let incoming = parse_vcf(&viewed.replace(";Old;", ";New;")).unwrap();
        merge_dav_edit(&mut data, &viewed, &incoming.data, true).unwrap();
        assert_eq!(
            data["name"]["components"],
            json!([
                {"kind":"surname","value":"Family"}, {"kind":"given","value":"New"}, {"kind":"surname2","value":"Other"}
            ])
        );
    }
}
