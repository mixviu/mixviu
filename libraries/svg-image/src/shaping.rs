// SPDX-License-Identifier: MIT OR Apache-2.0

use std::collections::HashSet;
use ttf_parser::{
    Face, Tag,
    gsub::SubstitutionSubtable,
    opentype_layout::{Feature, FeatureList, LookupSubtable, RecordListItem},
};

const LIMIT: &str = "font substitution tables exceed the SVG shaping budget";
const MALFORMED_VARIATIONS: &str = "malformed GSUB FeatureVariations";
const MALFORMED_MORX: &str = "malformed morx table";

// Use the same parser as rustybuzz, with an explicit limit of one Extension
// wrapper. Nested Extensions are invalid and the parser would recurse.
enum Subtable<'a> {
    Normal(SubstitutionSubtable<'a>),
    NestedExtension,
}

impl<'a> LookupSubtable<'a> for Subtable<'a> {
    fn parse(mut data: &'a [u8], mut kind: u16) -> Option<Self> {
        if kind == 7 {
            let header: [u8; 8] = data.get(..8)?.try_into().ok()?;
            let [0, 1, high, low, a, b, c, d] = header else {
                return None;
            };
            kind = u16::from_be_bytes([high, low]);
            if kind == 7 {
                return Some(Self::NestedExtension);
            }
            data = data.get(u32::from_be_bytes([a, b, c, d]) as usize..)?;
        }
        SubstitutionSubtable::parse(data, kind).map(Self::Normal)
    }
}

fn charge(remaining: &mut usize, records: impl Into<usize>) -> Result<(), &'static str> {
    *remaining = remaining.checked_sub(records.into()).ok_or(LIMIT)?;
    Ok(())
}

fn records<const N: usize>(data: &[u8], count: usize) -> Result<&[[u8; N]], &'static str> {
    let data = data.get(..count * N).ok_or(MALFORMED_VARIATIONS)?;
    Ok(data.as_chunks().0)
}

// An alternate Feature table inherits the tag of its FeatureList entry and
// references the same LookupList. The policy scans both lists independently.
// Validate the variation records without resolving conditions or modelling
// how the shaper applies the alternate tables.
fn check_variations(
    gsub: &[u8],
    features: FeatureList<'_>,
    remaining: &mut usize,
) -> Result<(), &'static str> {
    if gsub.get(2..4).ok_or(MALFORMED_VARIATIONS)? == [0, 0] {
        return Ok(());
    }
    let offset = u32::from_be_bytes(
        *gsub
            .get(10..)
            .and_then(|data| data.first_chunk())
            .ok_or(MALFORMED_VARIATIONS)?,
    );
    if offset == 0 {
        return Ok(());
    }
    let data = gsub.get(offset as usize..).ok_or(MALFORMED_VARIATIONS)?;
    let ([0, 1, _, _, a, b, c, d], rest) = data.split_first_chunk().ok_or(MALFORMED_VARIATIONS)?
    else {
        return Err(MALFORMED_VARIATIONS);
    };
    let count = u32::from_be_bytes([*a, *b, *c, *d]) as usize;
    charge(remaining, count)?;
    let mut seen = HashSet::new();
    for &[a, b, c, d, e, f, g, h] in records::<8>(rest, count)? {
        let conditions = u32::from_be_bytes([a, b, c, d]) as usize;
        if conditions != 0 {
            let set = data.get(conditions..).ok_or(MALFORMED_VARIATIONS)?;
            let (count, rest) = set.split_first_chunk().ok_or(MALFORMED_VARIATIONS)?;
            let count = u16::from_be_bytes(*count);
            charge(remaining, count)?;
            records::<4>(rest, usize::from(count))?;
        }
        let offset = u32::from_be_bytes([e, f, g, h]) as usize;
        if offset == 0 {
            continue;
        }
        let table = data.get(offset..).ok_or(MALFORMED_VARIATIONS)?;
        let ([0, 1, _, _, a, b], rest) = table.split_first_chunk().ok_or(MALFORMED_VARIATIONS)?
        else {
            return Err(MALFORMED_VARIATIONS);
        };
        let count = u16::from_be_bytes([*a, *b]);
        charge(remaining, count)?;
        seen.clear();
        for &[a, b, c, d, e, f] in records::<6>(rest, usize::from(count))? {
            let index = u16::from_be_bytes([a, b]);
            let default = features.get(index).ok_or(MALFORMED_VARIATIONS)?;
            let offset = u32::from_be_bytes([c, d, e, f]) as usize;
            let alternate = table
                .get(offset..)
                .and_then(|data| Feature::parse(default.tag, data))
                .ok_or(MALFORMED_VARIATIONS)?;
            charge(remaining, alternate.lookup_indices.len())?;
            if !seen.insert(index) {
                return Err(MALFORMED_VARIATIONS);
            }
        }
    }
    Ok(())
}

fn check_morx(data: &[u8], remaining: &mut usize) -> Result<(), String> {
    let (header, mut chains) = data.split_first_chunk::<8>().ok_or(MALFORMED_MORX)?;
    let [0, 2 | 3, 0, 0, a, b, c, d] = *header else {
        return Err(MALFORMED_MORX.into());
    };
    let count = u32::from_be_bytes([a, b, c, d]) as usize;
    charge(remaining, count)?;
    for chain in 0..count {
        let (header, _) = chains.split_first_chunk::<16>().ok_or(MALFORMED_MORX)?;
        let [_, _, _, _, a, b, c, d, e, f, g, h, i, j, k, l] = *header;
        let length = u32::from_be_bytes([a, b, c, d]) as usize;
        let features = u32::from_be_bytes([e, f, g, h]) as usize;
        let subtables = u32::from_be_bytes([i, j, k, l]) as usize;
        charge(remaining, features)?;
        charge(remaining, subtables)?;
        let (body, rest) = chains.split_at_checked(length).ok_or(MALFORMED_MORX)?;
        chains = rest;
        let mut entries = body.get(16 + features * 12..).ok_or(MALFORMED_MORX)?;
        // Read subtable headers directly. The parser's iterator can stop at
        // an unknown or malformed subtable before reaching an Insertion.
        for index in 0..subtables {
            let (header, _) = entries.split_first_chunk::<12>().ok_or(MALFORMED_MORX)?;
            let [a, b, c, d, _, _, _, kind, ..] = *header;
            let length = u32::from_be_bytes([a, b, c, d]) as usize;
            if kind == 5 {
                return Err(format!(
                    "morx chain {chain} subtable {index} (Insertion) can add glyphs"
                ));
            }
            if length < header.len() {
                return Err(MALFORMED_MORX.into());
            }
            entries = entries.get(length..).ok_or(MALFORMED_MORX)?;
        }
    }
    Ok(())
}

pub(crate) fn check_face(data: &[u8], index: u32) -> Result<(), String> {
    let face = Face::parse(data, index).map_err(|_| "could not parse font face")?;

    // Offsets can alias each other. Bound the number of records visited
    // independently of the size of the font file.
    let mut remaining = 65_536;
    let mut gsub_data = None;
    for record in face.raw_face().table_records {
        let tag = record.tag.to_bytes();
        if !matches!(&tag, b"GSUB" | b"morx") {
            continue;
        }
        let table = data
            .get(record.offset as usize..)
            .and_then(|tail| tail.get(..record.length as usize));
        if &tag == b"morx" {
            check_morx(table.ok_or(MALFORMED_MORX)?, &mut remaining)?;
        } else if gsub_data
            .replace(table.ok_or("malformed GSUB table")?)
            .is_some()
        {
            return Err("font has duplicate GSUB tables".into());
        }
    }
    let Some(data) = gsub_data else {
        return Ok(());
    };
    let gsub = face.tables().gsub.ok_or("malformed GSUB table")?;
    charge(&mut remaining, gsub.features.len())?;
    for index in 0..gsub.features.len() {
        let feature = gsub.features.get(index).ok_or("malformed GSUB feature")?;
        // The Arabic/Syriac shaper can repeat glyphs during stch processing.
        if feature.tag == Tag::from_bytes(b"stch") {
            return Err("GSUB feature stch can add glyphs".into());
        }
        charge(&mut remaining, feature.lookup_indices.len())?;
    }

    charge(&mut remaining, gsub.lookups.len())?;
    for index in 0..gsub.lookups.len() {
        let lookup = gsub.lookups.get(index).ok_or("malformed GSUB lookup")?;
        charge(&mut remaining, lookup.subtables.len())?;
        for subtable in 0..lookup.subtables.len() {
            match lookup
                .subtables
                .get(subtable)
                .ok_or("malformed GSUB lookup subtable")?
            {
                Subtable::NestedExtension => return Err("font has a nested GSUB extension".into()),
                Subtable::Normal(SubstitutionSubtable::Multiple(multiple)) => {
                    charge(&mut remaining, multiple.sequences.len())?;
                    for sequence in 0..multiple.sequences.len() {
                        let sequence = multiple
                            .sequences
                            .get(sequence)
                            .ok_or("malformed GSUB MultipleSubst sequence")?;
                        if sequence.substitutes.len() > 1 {
                            return Err(format!(
                                "GSUB lookup {index} (MultipleSubst) can add glyphs"
                            ));
                        }
                    }
                }
                Subtable::Normal(_) => {}
            }
        }
    }
    check_variations(data, gsub.features, &mut remaining)?;
    Ok(())
}
