// SPDX-License-Identifier: MIT OR Apache-2.0

use ttf_parser::{
    Face, LazyArray16,
    gsub::SubstitutionSubtable,
    morx::SubtableKind,
    opentype_layout::{ChainedContextLookup, ContextLookup, LookupSubtable, SequenceLookupRecord},
};

const LIMIT: &str = "font substitution tables exceed the SVG shaping budget";

// Use the same parser as rustybuzz. Extension lookups may wrap one ordinary
// lookup, so inspecting them does not require recursively following offsets.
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

fn charge(remaining: &mut usize, records: u16) -> Result<(), &'static str> {
    *remaining = remaining.checked_sub(usize::from(records)).ok_or(LIMIT)?;
    Ok(())
}

fn mark_targets(
    remaining: &mut usize,
    targets: &mut [bool],
    records: LazyArray16<'_, SequenceLookupRecord>,
) -> Result<(), &'static str> {
    charge(remaining, records.len())?;
    for record in records {
        if let Some(target) = targets.get_mut(usize::from(record.lookup_list_index)) {
            *target = true;
        }
    }
    Ok(())
}

pub(crate) fn growth(data: &[u8], index: u32) -> Result<usize, &'static str> {
    let face = Face::parse(data, index).map_err(|_| "could not parse font face")?;
    if let Some(morx) = &face.tables().morx {
        for chain in morx.chains {
            if chain
                .subtables
                .into_iter()
                .any(|subtable| matches!(subtable.kind, SubtableKind::Insertion(_)))
            {
                return Err("font uses AAT insertion outside the SVG shaping budget");
            }
        }
    }
    let Some(gsub) = face.tables().gsub else {
        return Ok(1);
    };

    // The same offsets can alias each other. Bound the number of records
    // visited independently of the size of the font file.
    let mut remaining = 65_536;
    let mut lengths = vec![1; usize::from(gsub.lookups.len())];
    let mut contextual_targets = vec![false; lengths.len()];
    for index in 0..gsub.lookups.len() {
        let Some(lookup) = gsub.lookups.get(index) else {
            continue;
        };
        charge(&mut remaining, lookup.subtables.len())?;
        for index_in_lookup in 0..lookup.subtables.len() {
            let subtable = match lookup.subtables.get(index_in_lookup) {
                Some(Subtable::Normal(subtable)) => subtable,
                Some(Subtable::NestedExtension) => return Err("font has a nested GSUB extension"),
                None => continue,
            };
            match subtable {
                SubstitutionSubtable::Multiple(multiple) => {
                    charge(&mut remaining, multiple.sequences.len())?;
                    let largest = (0..multiple.sequences.len())
                        .filter_map(|index| multiple.sequences.get(index))
                        .map(|sequence| usize::from(sequence.substitutes.len()))
                        .max()
                        .unwrap_or(1);
                    lengths[usize::from(index)] = lengths[usize::from(index)].max(largest);
                }
                SubstitutionSubtable::Context(
                    ContextLookup::Format1 { sets, .. } | ContextLookup::Format2 { sets, .. },
                ) => {
                    charge(&mut remaining, sets.len())?;
                    for set in (0..sets.len()).filter_map(|index| sets.get(index)) {
                        charge(&mut remaining, set.len())?;
                        for rule in (0..set.len()).filter_map(|index| set.get(index)) {
                            mark_targets(&mut remaining, &mut contextual_targets, rule.lookups)?;
                        }
                    }
                }
                SubstitutionSubtable::ChainContext(
                    ChainedContextLookup::Format1 { sets, .. }
                    | ChainedContextLookup::Format2 { sets, .. },
                ) => {
                    charge(&mut remaining, sets.len())?;
                    for set in (0..sets.len()).filter_map(|index| sets.get(index)) {
                        charge(&mut remaining, set.len())?;
                        for rule in (0..set.len()).filter_map(|index| set.get(index)) {
                            mark_targets(&mut remaining, &mut contextual_targets, rule.lookups)?;
                        }
                    }
                }
                SubstitutionSubtable::Context(ContextLookup::Format3 { lookups, .. })
                | SubstitutionSubtable::ChainContext(ChainedContextLookup::Format3 {
                    lookups,
                    ..
                }) => {
                    mark_targets(&mut remaining, &mut contextual_targets, lookups)?;
                }
                _ => {}
            }
        }
    }
    if lengths.iter().all(|&length| length <= 1) {
        return Ok(1);
    }
    if gsub.variations.is_some()
        || lengths
            .iter()
            .zip(contextual_targets)
            .any(|(&length, contextual)| length > 1 && contextual)
    {
        return Err(
            "font uses contextual or variable glyph expansion outside the SVG shaping budget",
        );
    }

    // One pass through a lookup grows each glyph by at most its longest
    // replacement. Multiply across all feature references so successive
    // lookups (or repeats in different shaping stages) cannot bypass the cap.
    let mut growth = 1usize;
    for feature in (0..gsub.features.len()).filter_map(|index| gsub.features.get(index)) {
        charge(&mut remaining, feature.lookup_indices.len())?;
        for index in feature.lookup_indices {
            growth = growth.saturating_mul(lengths.get(usize::from(index)).copied().unwrap_or(1));
        }
    }
    Ok(growth)
}
