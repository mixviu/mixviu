// SPDX-License-Identifier: MIT OR Apache-2.0

use ttf_parser::{
    Face,
    opentype_layout::{LayoutTable, LookupSubtable},
};

const MAX_LOOKUPS: usize = 4_096;
const MAX_SUBTABLES: usize = 32_768;
const MAX_FEATURES: usize = 4_096;
const MAX_VARIATIONS: usize = 256;
const MALFORMED_MORX: &str = "malformed morx table";

#[derive(Default)]
struct Counts {
    subtables: usize,
    features: usize,
    variations: usize,
}

fn limit(name: &str, count: usize, max: usize) -> Result<(), String> {
    if count > max {
        return Err(format!("{name} count {count} exceeds limit {max}"));
    }
    Ok(())
}

fn charge(remaining: &mut usize, records: usize) -> Result<(), String> {
    *remaining = remaining
        .checked_sub(records)
        .ok_or("font layout tables exceed the SVG shaping scan budget")?;
    Ok(())
}

// Check the Extension wrapper while visiting the offsets. Its inner kind
// cannot itself be Extension, which ttf-parser would otherwise parse recursively.
struct SubtableHeader {
    nested_extension: Option<u16>,
}

impl LookupSubtable<'_> for SubtableHeader {
    fn parse(data: &[u8], kind: u16) -> Option<Self> {
        Some(Self {
            nested_extension: (matches!(kind, 7 | 9)
                && data.get(..4) == Some(&[0, 1, 0, kind as u8]))
            .then_some(kind),
        })
    }
}

fn check_layout(
    name: &str,
    table: LayoutTable<'_>,
    data: &[u8],
    counts: &mut Counts,
    remaining: &mut usize,
) -> Result<(), String> {
    let lookups = usize::from(table.lookups.len());
    if lookups > MAX_LOOKUPS {
        return limit(&format!("{name} lookup"), lookups, MAX_LOOKUPS);
    }
    counts.features += usize::from(table.features.len());
    limit("font layout feature", counts.features, MAX_FEATURES)?;

    // ttf-parser exposes the optional variation table but hides its length.
    let malformed = || format!("malformed {name} FeatureVariations");
    let variations = if data.get(2..4).ok_or_else(malformed)? != [0, 0] {
        let offset = u32::from_be_bytes(
            *data
                .get(10..)
                .and_then(|tail| tail.first_chunk())
                .ok_or_else(malformed)?,
        ) as usize;
        if offset == 0 {
            0
        } else {
            let data = data.get(offset..).ok_or_else(malformed)?;
            let ([0, 1, _, _, a, b, c, d], records) =
                data.split_first_chunk().ok_or_else(malformed)?
            else {
                return Err(malformed());
            };
            let count = u32::from_be_bytes([*a, *b, *c, *d]) as usize;
            limit(
                "font layout FeatureVariations record",
                counts.variations + count,
                MAX_VARIATIONS,
            )?;
            if records.len() / 8 < count {
                return Err(malformed());
            }
            count
        }
    } else {
        0
    };
    counts.variations += variations;
    charge(
        remaining,
        lookups + usize::from(table.features.len()) + variations,
    )?;

    let extension_kind = if name == "GSUB" { 7 } else { 9 };
    for index in 0..table.lookups.len() {
        let lookup = table
            .lookups
            .get(index)
            .ok_or_else(|| format!("malformed {name} lookup"))?;
        let len = lookup.subtables.len();
        counts.subtables += usize::from(len);
        limit("font layout subtable", counts.subtables, MAX_SUBTABLES)?;
        charge(remaining, usize::from(len))?;
        for index in 0..len {
            let header = lookup
                .subtables
                .get::<SubtableHeader>(index)
                .ok_or_else(|| format!("malformed {name} lookup subtable"))?;
            if header.nested_extension == Some(extension_kind) {
                return Err(format!("font has a nested {name} extension"));
            }
        }
    }
    Ok(())
}

fn check_morx(data: &[u8], counts: &mut Counts, remaining: &mut usize) -> Result<(), String> {
    let (header, mut chains) = data.split_first_chunk::<8>().ok_or(MALFORMED_MORX)?;
    let [0, 2 | 3, 0, 0, a, b, c, d] = *header else {
        return Err(MALFORMED_MORX.into());
    };
    let count = u32::from_be_bytes([a, b, c, d]) as usize;
    charge(remaining, count)?;
    for _ in 0..count {
        let (header, _) = chains.split_first_chunk::<16>().ok_or(MALFORMED_MORX)?;
        let [_, _, _, _, a, b, c, d, e, f, g, h, i, j, k, l] = *header;
        let length = u32::from_be_bytes([a, b, c, d]) as usize;
        let features = u32::from_be_bytes([e, f, g, h]) as usize;
        let subtables = u32::from_be_bytes([i, j, k, l]) as usize;
        counts.features += features;
        counts.subtables += subtables;
        limit("font layout feature", counts.features, MAX_FEATURES)?;
        limit("font layout subtable", counts.subtables, MAX_SUBTABLES)?;
        charge(remaining, features + subtables)?;
        let (body, rest) = chains.split_at_checked(length).ok_or(MALFORMED_MORX)?;
        chains = rest;
        let mut entries = body.get(16 + features * 12..).ok_or(MALFORMED_MORX)?;
        for _ in 0..subtables {
            let (size, _) = entries.split_first_chunk::<4>().ok_or(MALFORMED_MORX)?;
            let length = u32::from_be_bytes(*size) as usize;
            if length < 12 {
                return Err(MALFORMED_MORX.into());
            }
            entries = entries.get(length..).ok_or(MALFORMED_MORX)?;
        }
    }
    Ok(())
}

pub(crate) fn check_face(data: &[u8], index: u32) -> Result<(), String> {
    let face = Face::parse(data, index).map_err(|_| "could not parse font face")?;
    // Offsets can alias each other. Bound the records visited independently
    // of the size of the font file.
    let mut remaining = 65_536;
    let mut counts = Counts::default();
    let mut seen = [false; 3];
    for record in face.raw_face().table_records {
        let (slot, name, layout) = match &record.tag.to_bytes() {
            b"GSUB" => (0, "GSUB", face.tables().gsub),
            b"GPOS" => (1, "GPOS", face.tables().gpos),
            b"morx" => (2, "morx", None),
            _ => continue,
        };
        if std::mem::replace(&mut seen[slot], true) {
            return Err(format!("font has duplicate {name} tables"));
        }
        let malformed = || format!("malformed {name} table");
        let table = data
            .get(record.offset as usize..)
            .and_then(|tail| tail.get(..record.length as usize))
            .ok_or_else(malformed)?;
        if name == "morx" {
            check_morx(table, &mut counts, &mut remaining)?;
        } else {
            check_layout(
                name,
                layout.ok_or_else(malformed)?,
                table,
                &mut counts,
                &mut remaining,
            )?;
        }
    }
    Ok(())
}
