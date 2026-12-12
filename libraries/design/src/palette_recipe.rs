// SPDX-License-Identifier: MIT OR Apache-2.0
//! One hue/chroma seed per scheme and one shared recipe per mode.
//! Expansion happens at source admission, before the existing compiler,
//! provenance, contrast solves and runtime appearance projection.
use std::collections::BTreeMap;

use serde::Deserialize;

use crate::{ColourSpace, DesignV1Source, ModifierAxis, ModifierBlockSource, OklchSource};

#[derive(Clone, Debug, PartialEq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct BaseColour {
    pub name: String,
    pub h: f64,
    pub c: f64,
}

/// A named primitive's recipe: L is absolute; C = min(base C * scale, cap).
/// Zero base chroma always produces zero chroma, including accents.
#[derive(Clone, Debug, PartialEq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Step {
    pub l: f64,
    /// Lightness follows base chroma, bounded to the display range. This
    /// expresses the brighter neutral / darker vivid accent endpoints.
    #[serde(default)]
    pub lightness_chroma_scale: f64,
    #[serde(default = "unit")]
    pub lightness_cap: f64,
    pub chroma_scale: f64,
    pub chroma_cap: f64,
}

fn unit() -> f64 {
    1.0
}

#[derive(Clone, Debug, PartialEq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Override {
    pub l: Option<f64>,
    pub c: Option<f64>,
    pub reason: String,
}

#[derive(Clone, Debug, PartialEq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PaletteSource {
    pub bases: BTreeMap<String, BaseColour>,
    pub recipe: BTreeMap<String, BTreeMap<String, Step>>,
    #[serde(default)]
    pub overrides: BTreeMap<String, BTreeMap<String, Override>>,
}

pub const NAMES: [&str; 10] = [
    "palette.background.1",
    "palette.background.2",
    "palette.background.3",
    "palette.background.muted",
    "palette.background.elevated",
    "palette.foreground.default",
    "palette.foreground.muted",
    "palette.foreground.quiet",
    "palette.accent.default",
    "palette.accent.hover",
];

impl PaletteSource {
    pub fn generate(
        &self,
        scheme: &str,
        mode: &str,
    ) -> Result<BTreeMap<String, OklchSource>, String> {
        let base = self.bases.get(scheme).ok_or("palette base missing")?;
        if base.name.is_empty()
            || !base.h.is_finite()
            || !(0.0..360.0).contains(&base.h)
            || !base.c.is_finite()
            || !(0.0..=0.4).contains(&base.c)
        {
            return Err(format!("invalid palette base {scheme}"));
        }
        let recipe = self.recipe.get(mode).ok_or("palette mode recipe missing")?;
        if recipe.len() != NAMES.len() || NAMES.iter().any(|name| !recipe.contains_key(*name)) {
            return Err(format!(
                "palette {mode} recipe must contain the ten named primitives"
            ));
        }
        let overrides = self.overrides.get(&format!("{scheme}.{mode}"));
        if let Some(overrides) = overrides {
            for (name, value) in overrides {
                if !NAMES.contains(&name.as_str())
                    || value.reason.trim().is_empty()
                    || (value.l.is_none() && value.c.is_none())
                {
                    return Err(format!("invalid palette override {scheme}.{mode}.{name}"));
                }
            }
        }
        recipe
            .iter()
            .map(|(name, step)| {
                if !step.l.is_finite()
                    || !(0.0..=1.0).contains(&step.l)
                    || !step.lightness_chroma_scale.is_finite()
                    || !step.lightness_cap.is_finite()
                    || !(0.0..=1.0).contains(&step.lightness_cap)
                    || !step.chroma_scale.is_finite()
                    || step.chroma_scale < 0.0
                    || !step.chroma_cap.is_finite()
                    || step.chroma_cap < 0.0
                {
                    return Err(format!("invalid palette chroma recipe {mode}.{name}"));
                }
                let mut value = OklchSource {
                    color_space: ColourSpace::Oklch,
                    l: (step.l + base.c * step.lightness_chroma_scale)
                        .clamp(0.0, step.lightness_cap),
                    c: (base.c * step.chroma_scale).min(step.chroma_cap),
                    h: base.h,
                    alpha: 1.0,
                };
                if let Some(pin) = overrides.and_then(|o| o.get(name)) {
                    value.l = pin.l.unwrap_or(value.l);
                    value.c = pin.c.unwrap_or(value.c);
                }
                if base.c == 0.0 && value.c != 0.0 {
                    return Err(format!(
                        "achromatic base cannot override chroma: {scheme}.{name}"
                    ));
                }
                crate::colour_model::derivation::oklch_to_linear_srgb(
                    value.l, value.c, value.h, 1.0,
                )?;
                Ok((name.clone(), value))
            })
            .collect()
    }
}

pub(crate) fn expand(source: &mut DesignV1Source) -> Result<(), String> {
    let Some(palette) = &source.palette else {
        return Ok(());
    };
    if palette.recipe.len() != 2
        || !palette.recipe.contains_key("light")
        || !palette.recipe.contains_key("dark")
    {
        return Err("palette needs exactly light and dark recipes".into());
    }
    for key in palette.overrides.keys() {
        let Some((scheme, mode)) = key.rsplit_once('.') else {
            return Err(format!("invalid override context {key}"));
        };
        if !palette.bases.contains_key(scheme) || !palette.recipe.contains_key(mode) {
            return Err(format!("unknown override context {key}"));
        }
    }
    // Declare the vocabulary in the base for the compiler's overlay validator.
    let first = palette
        .bases
        .get_key_value("ocean")
        .map(|(name, _)| name)
        .or_else(|| palette.bases.keys().next())
        .ok_or("palette has no bases")?;
    source
        .primitives
        .colors
        .extend(palette.generate(first, "light")?);
    for scheme in palette.bases.keys() {
        for mode in ["light", "dark"] {
            let when = BTreeMap::from([
                (ModifierAxis::Scheme, scheme.clone()),
                (ModifierAxis::Mode, mode.into()),
            ]);
            let mut colours = palette.generate(scheme, mode)?;
            colours.retain(|name, value| source.primitives.colors.get(name) != Some(value));
            if !colours.is_empty() {
                source.modifiers.push(ModifierBlockSource {
                    palette_generated: true,
                    when,
                    primitives: crate::PrimitiveSource {
                        colors: colours,
                        ..Default::default()
                    },
                    semantics: Default::default(),
                    families: false,
                    typography: false,
                });
            }
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{Contrast, DesignCompileResult, DesignContext, Mode, Scheme, SourceIdentity};

    fn document() -> crate::DesignSourceDocument {
        crate::parse_design_source(
            SourceIdentity::new("palette-test"),
            crate::EMBEDDED_DEFAULT_SOURCE,
        )
        .unwrap()
    }

    #[test]
    #[ignore = "temporary fit evidence"]
    fn day2_fit_probe() {
        let doc = document();
        let mut palettes = BTreeMap::new();
        for scheme in Scheme::REVISION_ONE {
            for mode in Mode::ALL {
                let key = format!("{}/{}", scheme.name(), mode.name());
                let result = crate::palette::desktop_palette(
                    &doc,
                    &DesignContext {
                        scheme,
                        mode,
                        style: Some(crate::Style::Adwaita),
                        ..Default::default()
                    },
                    &Default::default(),
                    &Default::default(),
                );
                match result {
                    Ok(palette) => {
                        palettes.insert(key, serde_json::to_value(palette).unwrap());
                    }
                    Err(error) => println!("PROBE_ERROR {key} {error:?}"),
                }
            }
        }
        println!(
            "DAY2_PALETTES {}",
            serde_json::to_string(&palettes).unwrap()
        );
    }

    #[test]
    fn regenerates_all_120_primitives_and_ratchets_exceptions() {
        let doc = document();
        let palette = doc.v1.palette.as_ref().unwrap();
        let reference: BTreeMap<String, BTreeMap<String, OklchSource>> =
            strict::from_str(include_str!("defaults/day2-palette-reference.conf.mix")).unwrap();
        let mut count = 0;
        assert!(palette.overrides.values().map(BTreeMap::len).sum::<usize>() <= 12);
        for (context, expected) in reference {
            let (scheme, mode) = context.split_once('.').unwrap();
            let generated = palette.generate(scheme, mode).unwrap();
            assert_eq!(generated.len(), 10);
            for (name, before) in expected {
                let after = generated[&name];
                assert!(
                    (after.l - before.l).abs() <= 0.03 + 1e-12,
                    "{context} {name} L"
                );
                assert!(
                    (after.c - before.c).abs() <= 0.015 + 1e-12,
                    "{context} {name} C"
                );
                assert_eq!(after.h, before.h, "{context} {name} H");
                if scheme == "mono" {
                    assert_eq!(after.c, 0.0);
                }
                count += 1;
            }
        }
        assert_eq!(count, 120);
    }

    #[test]
    fn seventh_base_needs_no_overrides_and_passes_every_pair() {
        let mut doc = document();
        let palette = doc.v1.palette.as_mut().unwrap();
        palette.bases.insert(
            "violet".into(),
            BaseColour {
                name: "Violet".into(),
                h: 280.0,
                c: 0.12,
            },
        );
        for mode in [Mode::Light, Mode::Dark] {
            let colours = palette.generate("violet", mode.name()).unwrap();
            // Reuse a context slot: the fixed Scheme enum is the Alpha's UI
            // vocabulary; generation itself accepts any named base.
            let mut specimen = document();
            for block in &mut specimen.v1.modifiers {
                if block.when.get(&ModifierAxis::Scheme).map(String::as_str) == Some("forest")
                    && block.when.get(&ModifierAxis::Mode).map(String::as_str) == Some(mode.name())
                {
                    block.primitives.colors.extend(colours.clone());
                }
            }
            for contrast in [Contrast::Normal, Contrast::High] {
                let result = crate::compile_desktop_context(
                    &specimen,
                    DesignContext {
                        scheme: Scheme::Forest,
                        mode,
                        contrast,
                        ..Default::default()
                    },
                );
                let DesignCompileResult::Success(compiled) = result else {
                    panic!("violet {mode:?} {contrast:?} compile: {result:?}")
                };
                let d = compiled.candidate.dictionary();
                let accent = d.colours.primitives["palette.accent.default"];
                let roles = crate::roles::Roles::resolve(
                    d,
                    mode,
                    contrast,
                    crate::scale::DEFAULT_STRENGTH,
                    accent,
                )
                .unwrap();
                for pair in crate::roles::PAIRS {
                    let actual = pair.measure(
                        roles.values[pair.foreground].colour,
                        roles.values[pair.background].colour,
                    );
                    // Only inherited misses recorded for this mode/contrast
                    // in the unchanged ratchet may be skipped for a new base.
                    let misses: serde_json::Value = serde_json::from_str(include_str!(
                        "../tests/fixtures/colour-pair-misses.json"
                    ))
                    .unwrap();
                    let suffix = format!("/{mode:?}/{contrast:?}");
                    let inherited = misses.as_array().unwrap().iter().any(|miss| {
                        miss["context"].as_str().unwrap().ends_with(&suffix)
                            && miss["foreground"] == pair.foreground
                            && miss["background"] == pair.background
                    });
                    assert!(
                        inherited || actual >= pair.floor_at(contrast),
                        "violet {mode:?} {contrast:?} {} / {}: {actual} < {}",
                        pair.foreground,
                        pair.background,
                        pair.floor_at(contrast)
                    );
                }
            }
        }
    }
}
