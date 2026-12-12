// SPDX-License-Identifier: MIT OR Apache-2.0
//! Read-only, quantised semantic-role inspection. No colour policy runs here.
use super::*;
use serde::Serialize;

#[derive(Clone, Debug, Serialize)]
pub struct PairResult {
    pub foreground: &'static str,
    pub background: &'static str,
    pub kind: PairKind,
    /// WCAG ratio, or absolute OKLCH L difference, according to `kind`.
    pub value: f64,
    pub floor: f64,
    pub pass: bool,
}

#[derive(Clone, Debug, Serialize)]
pub struct RoleDetail {
    pub hex: String,
    pub oklch: [f64; 3],
    pub alpha: f64,
    pub origin: &'static str,
    /// Includes pairs where this role is either foreground or background.
    pub pairs: Vec<PairResult>,
}

#[derive(Clone, Debug, Serialize)]
pub struct PaletteDetail {
    pub roles: BTreeMap<&'static str, RoleDetail>,
    pub pairs: Vec<PairResult>,
    /// Exact sRGB8 RGBA equality, including alpha; no near-duplicate merging.
    pub duplicates: Vec<Vec<&'static str>>,
}

impl PaletteDetail {
    pub fn of(roles: &Roles, contrast: Contrast) -> Self {
        let pairs: Vec<_> = PAIRS
            .iter()
            .map(|pair| {
                let value = pair.measure(
                    roles.colour(pair.foreground).expect("pair foreground"),
                    roles.colour(pair.background).expect("pair background"),
                );
                let floor = pair.floor_at(contrast);
                PairResult {
                    foreground: pair.foreground,
                    background: pair.background,
                    kind: pair.kind,
                    value,
                    floor,
                    pass: value >= floor,
                }
            })
            .collect();
        let mut equal = BTreeMap::<[u8; 4], Vec<&'static str>>::new();
        let roles = roles
            .values
            .iter()
            .map(|(&name, role)| {
                let bytes @ [r, g, b, a] = role.colour.to_srgba8();
                equal.entry(bytes).or_default().push(name);
                let (l, c, h) =
                    crate::colour_model::derivation::linear_srgb_to_oklch(from_bytes(bytes));
                (
                    name,
                    RoleDetail {
                        hex: format!("#{r:02x}{g:02x}{b:02x}{a:02x}"),
                        oklch: [l, c, h],
                        alpha: f64::from(a) / 255.0,
                        // Canonical roles are all outputs of Roles::resolve, even
                        // when a derived output happens to equal an input seed.
                        origin: "derived",
                        pairs: pairs
                            .iter()
                            .filter(|pair| pair.foreground == name || pair.background == name)
                            .cloned()
                            .collect(),
                    },
                )
            })
            .collect();
        let mut duplicates: Vec<_> = equal
            .into_values()
            .filter(|group| group.len() > 1)
            .collect();
        duplicates.sort();
        Self {
            roles,
            pairs,
            duplicates,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_desktop_pair_meets_its_declared_floor() {
        let doc = crate::parse_design_source(
            crate::SourceIdentity::new("colour-pairs"),
            crate::EMBEDDED_DEFAULT_SOURCE,
        )
        .unwrap();
        let mut failures = Vec::new();
        for scheme in crate::Scheme::REVISION_ONE {
            for mode in Mode::ALL {
                for contrast in Contrast::ALL {
                    let crate::DesignCompileResult::Success(compiled) =
                        crate::compile_desktop_context(
                            &doc,
                            crate::DesignContext {
                                scheme,
                                mode,
                                contrast,
                                ..Default::default()
                            },
                        )
                    else {
                        panic!("compile")
                    };
                    let d = compiled.candidate.dictionary();
                    let accent = crate::resolved_accent_of(d).unwrap().to_linear();
                    let roles = Roles::resolve_with_override(
                        d,
                        mode,
                        contrast,
                        crate::scale::DEFAULT_STRENGTH,
                        accent,
                        Some(accent),
                    )
                    .unwrap();
                    let before = roles.values.clone();
                    let detail = PaletteDetail::of(&roles, contrast);
                    assert_eq!(before, roles.values, "inspection must not mutate colours");
                    assert_eq!(detail.roles.len(), roles.values.len());
                    for pair in &detail.pairs {
                        if !pair.pass {
                            failures.push(format!(
                                "{scheme:?}/{mode:?}/{contrast:?}: {} on {} {:?} {:.9} < {}",
                                pair.foreground, pair.background, pair.kind, pair.value, pair.floor
                            ));
                        }
                    }
                    for (name, role) in &detail.roles {
                        assert_eq!(
                            crate::Colour8::from_hex(&role.hex).unwrap().0,
                            roles.colour(name).unwrap().to_srgba8()
                        );
                        assert!(role.oklch.iter().all(|v| v.is_finite()));
                        for other in detail.roles.keys() {
                            if name == other {
                                continue;
                            }
                            let grouped = detail
                                .duplicates
                                .iter()
                                .any(|g| g.contains(name) && g.contains(other));
                            assert_eq!(grouped, role.hex == detail.roles[other].hex);
                        }
                    }
                }
            }
        }
        assert!(
            failures.is_empty(),
            "Pair floors (defaults left unchanged):\n{}",
            failures.join("\n")
        );
    }
}
