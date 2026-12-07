// SPDX-License-Identifier: MIT OR Apache-2.0
//! The live desktop's six colour families feed the retained tint derivation.
//! Historical design compilation and authored sources keep their own colours.
use crate::colour_model::derivation::{gamut_map_oklch, linear_srgb_to_oklch};
use crate::derive::{DerivedTheme, Seeds};
use crate::{DesignContext, DesignV1Source, LinearRgba, Mode, ResolvedDictionary, Scheme, SrgbColour};

pub fn is_family(scheme: Scheme) -> bool {
    matches!(scheme, Scheme::Ocean | Scheme::Crimson | Scheme::Stone | Scheme::Forest | Scheme::Sunset | Scheme::Mono)
}

/// Retain the family's neutral hue, accent and text seeds. The dark neutral
/// anchor occupies the legacy swatches' visible lightness/chroma band rather
/// than the almost-black authored endpoint. Mono remains achromatic.
pub fn seeds(dictionary: &ResolvedDictionary, mode: Mode) -> Seeds {
    let p = &dictionary.colours.primitives;
    let neutral = p[if mode == Mode::Dark { "palette.background.elevated" } else { "palette.background.2" }];
    let (l, c, h) = linear_srgb_to_oklch(neutral);
    let (_, accent_chroma, _) = linear_srgb_to_oklch(p["palette.accent.default"]);
    let chroma = if accent_chroma < 0.00001 { 0.0 } else { c.max(0.036) };
    let [red, green, blue] = gamut_map_oklch(l, chroma, h, 64);
    let background = SrgbColour::from_linear(LinearRgba { red, green, blue, alpha:1.0 });
    Seeds {
        bg_color: Some(background),
        // Derive the container from the same neutral ramp, as an auto
        // container did after a window swatch click.
        primary_container_bg: None,
        neutral_tint: Some(SrgbColour::from_linear(p["palette.accent.default"])),
        text_tint: Some(SrgbColour::from_linear(p["palette.foreground.default"])),
        accent: Some(SrgbColour::from_linear(p["palette.accent.default"])),
        ..Seeds::default()
    }
}

pub fn theme(dictionary: &ResolvedDictionary, context: &DesignContext) -> DerivedTheme {
    crate::derive::derive(&seeds(dictionary, context.mode), context.mode, context.contrast, &Default::default())
}

pub(crate) fn complete(source: &mut DesignV1Source, dictionary: &ResolvedDictionary, context: &DesignContext) {
    let t = theme(dictionary, context);
    for (name, from) in crate::seeds::ROLE_MAP {
        source.primitives.colors.insert(format!("chrome.{name}"), crate::seeds::oklch(from.pick(&t)));
    }
    for (name, from) in crate::seeds::SEMANTIC_MAP {
        source.primitives.colors.insert(name.into(), crate::seeds::oklch(from.pick(&t)));
    }
    source.primitives.colors.insert("palette.accent.default".into(), crate::seeds::oklch(crate::seeds::ring_safe_accent(&t)));
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn all_six_tints_compile_and_body_and_icon_keep_their_floors() {
        let doc = crate::parse_design_source(crate::SourceIdentity::new("desktop-tints"), crate::EMBEDDED_DEFAULT_SOURCE).unwrap();
        for mode in Mode::ALL {
            for contrast in [crate::Contrast::Normal, crate::Contrast::High] {
                for scheme in [Scheme::Ocean, Scheme::Crimson, Scheme::Stone, Scheme::Forest, Scheme::Sunset, Scheme::Mono] {
                    let context = DesignContext {scheme,mode,contrast,..Default::default()};
                    let result = crate::compile_desktop_context(&doc,context);
                    let crate::DesignCompileResult::Success(compiled) = result else {panic!("{scheme:?} {mode:?} {contrast:?}: {result:?}")};
                    let d = compiled.candidate.dictionary();
                    let (_, bg, fg) = crate::surface::shared(&d.colours,mode);
                    let icon = d.chrome.as_ref().unwrap().get("icon").unwrap();
                    let ratio = |ink| crate::contrast_ratio(bg.rendered(),ink);
                    println!("DESKTOP_TINT {scheme:?} {mode:?} {contrast:?} surface={:?} ink={:?} icon={:?} body_ratio={:.6} icon_ratio={:.6}",bg.to_srgba8(),fg.to_srgba8(),icon.to_srgba8(),ratio(fg),ratio(icon));
                    assert!(ratio(fg)>=7.0,"body");
                    assert!(ratio(icon)>=if contrast==crate::Contrast::High {7.0} else {4.5},"icon");
                }
            }
        }
    }
}
