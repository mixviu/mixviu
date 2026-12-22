// SPDX-License-Identifier: MIT OR Apache-2.0

use std::collections::{HashMap, HashSet};
use ttf_parser::{
    Face, LazyArray16, Tag,
    gsub::SubstitutionSubtable,
    morx::SubtableKind,
    opentype_layout::{
        ChainedContextLookup, ContextLookup, Feature, FeatureList, LookupSubtable, RecordListItem,
        ScriptList, SequenceLookupRecord,
    },
};

const LIMIT: &str = "font substitution tables exceed the SVG shaping budget";
const MALFORMED_VARIATIONS: &str = "malformed GSUB FeatureVariations";
const REQUIRED_EXPANSION: &str = "font uses required GSUB feature glyph expansion";

pub(crate) enum GrowthError {
    Font(&'static str),
    Variation(&'static str),
}

impl From<&'static str> for GrowthError {
    fn from(cause: &'static str) -> Self {
        Self::Font(cause)
    }
}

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

fn charge(remaining: &mut usize, records: impl Into<usize>) -> Result<(), &'static str> {
    *remaining = remaining.checked_sub(records.into()).ok_or(LIMIT)?;
    Ok(())
}

fn required_features(
    scripts: ScriptList<'_>,
    remaining: &mut usize,
) -> Result<HashSet<u16>, &'static str> {
    let mut required = HashSet::new();
    charge(remaining, scripts.len())?;
    for script in (0..scripts.len()).filter_map(|i| scripts.get(i)) {
        charge(remaining, script.languages.len())?;
        let languages = (0..script.languages.len()).filter_map(|i| script.languages.get(i));
        required.extend(
            script
                .default_language
                .into_iter()
                .chain(languages)
                .filter_map(|language| language.required_feature),
        );
    }
    Ok(required)
}

fn feature_growth(
    features: FeatureList<'_>,
    substitutions: &HashMap<u16, Feature<'_>>,
    required: &HashSet<u16>,
    lengths: &[usize],
    remaining: &mut usize,
) -> Result<usize, &'static str> {
    charge(remaining, features.len())?;
    let mut seen = HashSet::new();
    let mut growth = 1usize;
    for feature_index in 0..features.len() {
        let Some(feature) = substitutions
            .get(&feature_index)
            .copied()
            .or_else(|| features.get(feature_index))
        else {
            continue;
        };
        // rustybuzz 0.20.1 src/hb/ot_map.rs, collect_lookup_stages:
        // lookup indices are merged within a stage and can recur across stages.
        // The same tag has one stage. ccmp and locl also share a stage in each
        // shaper (ot_shape.rs and ot_shaper_*.rs). Other tags may run separately.
        let stage = match &feature.tag.to_bytes() {
            b"locl" => Tag::from_bytes(b"ccmp"),
            _ => feature.tag,
        };
        charge(remaining, feature.lookup_indices.len())?;
        for index in feature.lookup_indices {
            let length = lengths.get(usize::from(index)).copied().unwrap_or(1);
            if length <= 1 {
                continue;
            }
            // A required feature can add an application outside the stage
            // inferred from its tag, even if this lookup has already been seen.
            if required.contains(&feature_index) {
                return Err(REQUIRED_EXPANSION);
            }
            if seen.insert((stage, index)) {
                growth = growth.checked_mul(length).ok_or(LIMIT)?;
            }
        }
    }
    Ok(growth)
}

fn records<const N: usize>(data: &[u8], count: usize) -> Result<&[[u8; N]], &'static str> {
    let data = data.get(..count * N).ok_or(MALFORMED_VARIATIONS)?;
    Ok(data.as_chunks().0)
}

fn variations_growth(
    gsub: &[u8],
    features: FeatureList<'_>,
    required: &HashSet<u16>,
    lengths: &[usize],
    remaining: &mut usize,
    mut growth: usize,
) -> Result<usize, &'static str> {
    let mut substitutions = HashMap::new();
    if gsub.get(2..4).ok_or(MALFORMED_VARIATIONS)? == [0, 0] {
        return Ok(growth);
    }
    let offset = u32::from_be_bytes(
        *gsub.get(10..)
            .and_then(|data| data.first_chunk())
            .ok_or(MALFORMED_VARIATIONS)?,
    );
    if offset == 0 {
        return Ok(growth);
    }
    // ttf-parser exposes selection by coordinates but keeps the records
    // private. Read the offsets to enumerate every possible substitution set.
    let data = gsub.get(offset as usize..).ok_or(MALFORMED_VARIATIONS)?;
    let ([0, 1, _, _, a, b, c, d], rest) = data.split_first_chunk().ok_or(MALFORMED_VARIATIONS)?
    else {
        return Err(MALFORMED_VARIATIONS);
    };
    let count = u32::from_be_bytes([*a, *b, *c, *d]) as usize;
    charge(remaining, count)?;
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
        substitutions.clear();
        for &[a, b, c, d, e, f] in records::<6>(rest, usize::from(count))? {
            let index = u16::from_be_bytes([a, b]);
            let default = features.get(index).ok_or(MALFORMED_VARIATIONS)?;
            let offset = u32::from_be_bytes([c, d, e, f]) as usize;
            let alternate = table
                .get(offset..)
                .and_then(|data| Feature::parse(default.tag, data))
                .ok_or(MALFORMED_VARIATIONS)?;
            if substitutions.insert(index, alternate).is_some() {
                return Err(MALFORMED_VARIATIONS);
            }
        }
        growth = growth.max(feature_growth(
            features,
            &substitutions,
            required,
            lengths,
            remaining,
        )?);
    }
    Ok(growth)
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

// rustybuzz 0.20.1 src/hb/buffer.rs:380-383,1297-1304: max_len is 64 times
// the input length, with a 16,384 floor and no ceiling on successful
// multiplication. 0x3fff_ffff is the default. This exceeds the SVG budget.
// replace_glyphs and output_glyph (706,742) use make_room_for (1215) and
// ensure (1199), which marks the buffer unsuccessful and refuses growth.
// sync (655) can discard partial output. The public API returns a GlyphBuffer
// (src/hb/shape.rs:38,80) and rewinding can assert after failed growth
// (buffer.rs:1182-1185,1232-1236). Bound substitutions before shaping.
pub(crate) fn growth(data: &[u8], index: u32) -> Result<usize, GrowthError> {
    let face = Face::parse(data, index).map_err(|_| "could not parse font face")?;
    if let Some(morx) = &face.tables().morx {
        for chain in morx.chains {
            if chain
                .subtables
                .into_iter()
                .any(|subtable| matches!(subtable.kind, SubtableKind::Insertion(_)))
            {
                return Err("font uses AAT insertion outside the SVG shaping budget".into());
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
                Some(Subtable::NestedExtension) => {
                    return Err("font has a nested GSUB extension".into());
                }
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
    if lengths
        .iter()
        .zip(contextual_targets)
        .any(|(&length, contextual)| length > 1 && contextual)
    {
        return Err("font uses contextual glyph expansion outside the SVG shaping budget".into());
    }
    let required = required_features(gsub.scripts, &mut remaining)?;
    let growth = feature_growth(
        gsub.features,
        &HashMap::new(),
        &required,
        &lengths,
        &mut remaining,
    )?;
    let data = face
        .raw_face()
        .table(Tag::from_bytes(b"GSUB"))
        .ok_or("could not read GSUB")?;
    variations_growth(
        data,
        gsub.features,
        &required,
        &lengths,
        &mut remaining,
        growth,
    )
    .map_err(GrowthError::Variation)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn required_gsub_features_reject_expanding_lookup_lengths() {
        const FONT: &[u8] = include_bytes!("../../../share/fonts/LiberationSans-Regular.ttf");
        // Metadata only. The empty LookupList contains no glyph substitutions.
        // The default LangSys requires feature 0 and the named one requires 1.
        let mut gsub = b"\0\x01\0\x01\0\x0e\0\x2c\0\x46\0\0\0\x48".to_vec();
        gsub.extend_from_slice(b"\0\x01DFLT\0\x08\0\x0a\0\x01ENG \0\x10");
        gsub.extend_from_slice(b"\0\0\0\0\0\0\0\0\0\x01\0\0");
        gsub.extend_from_slice(b"\0\x02ccmp\0\x0elocl\0\x14");
        gsub.extend_from_slice(b"\0\0\0\x01\0\0\0\0\0\x01\0\x01\0\0");
        assert_eq!(gsub.len(), 72);
        // An alternate table changes feature 1 to reference lookup 2.
        let variation = [1u16, 0, 0, 1, 0, 0, 0, 16, 1, 0, 1, 1, 0, 12, 0, 1, 2];
        gsub.extend(variation.into_iter().flat_map(u16::to_be_bytes));
        let mut font = FONT.to_vec();
        let table_count = usize::from(u16::from_be_bytes([font[4], font[5]]));
        let offset = u32::try_from(font.len()).unwrap().to_be_bytes();
        let record = font[12..12 + 16 * table_count]
            .chunks_exact_mut(16)
            .find(|record| &record[..4] == b"GSUB")
            .unwrap();
        record[8..12].copy_from_slice(&offset);
        record[12..16].copy_from_slice(&u32::try_from(gsub.len()).unwrap().to_be_bytes());
        font.extend_from_slice(&gsub);
        let face = Face::parse(&font, 0).unwrap();
        let table = face.tables().gsub.unwrap();
        let mut remaining = 128;
        let required = required_features(table.scripts, &mut remaining).unwrap();
        assert_eq!(required, HashSet::from([0, 1]));
        let substitutions = HashMap::new();
        for lengths in [[2, 1, 1], [1, 2, 1]] {
            assert_eq!(
                feature_growth(
                    table.features,
                    &substitutions,
                    &required,
                    &lengths,
                    &mut remaining,
                ),
                Err(REQUIRED_EXPANSION)
            );
        }
        assert_eq!(
            variations_growth(
                &gsub,
                table.features,
                &required,
                &[1, 1, 2],
                &mut remaining,
                1,
            ),
            Err(REQUIRED_EXPANSION)
        );

        // A font with no growing lookup does not need variation inspection.
        let variation_offset = usize::try_from(u32::from_be_bytes(offset)).unwrap() + 10;
        font[variation_offset..variation_offset + 4].fill(0xff);
        assert!(matches!(growth(&font, 0), Ok(1)));
    }
}
