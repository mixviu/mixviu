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
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub held: bool,
    pub hex: String,
    pub oklch: [f64; 3],
    pub alpha: f64,
    pub origin: &'static str,
    /// Includes pairs where this role is either foreground or background.
    pub pairs: Vec<PairResult>,
}

#[derive(Clone, Debug, Serialize)]
pub struct PaletteDetail {
    pub ink_tint: f64,
    pub border_tint: f64,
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
        let controls = roles.tint_controls;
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
                        held: roles.tint_held.contains(name),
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
            ink_tint: controls.ink.get(),
            border_tint: controls.border.get(),
            roles,
            pairs,
            duplicates,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[derive(Clone, Debug, serde::Deserialize)]
    #[serde(deny_unknown_fields)]
    struct KnownMiss {
        context: String,
        foreground: String,
        background: String,
        value: f64,
        floor: f64,
        reason: String,
    }

    impl KnownMiss {
        fn key(&self) -> String {
            format!(
                "{}: {} on {}",
                self.context, self.foreground, self.background
            )
        }
    }

    fn baseline() -> Vec<KnownMiss> {
        serde_json::from_str(include_str!("../tests/fixtures/colour-pair-misses.json")).unwrap()
    }

    // This is test debt only. Runtime pair results keep their real floors and
    // FAIL badges. Remove an entry when its pair passes; never refresh this
    // fixture to bless a new miss or a changed default.
    fn baseline_errors(known: &[KnownMiss], misses: &[KnownMiss]) -> Vec<String> {
        let mut errors = Vec::new();
        let mut remaining = BTreeMap::new();
        for entry in known {
            if entry.reason.trim().is_empty()
                || !entry.value.is_finite()
                || !entry.floor.is_finite()
                || entry.value >= entry.floor
            {
                errors.push(format!("invalid baseline entry: {}", entry.key()));
            }
            if remaining.insert(entry.key(), entry).is_some() {
                errors.push(format!("duplicate baseline entry: {}", entry.key()));
            }
        }
        for miss in misses {
            let Some(entry) = remaining.remove(&miss.key()) else {
                errors.push(format!(
                    "new miss: {} {:.9} < {}",
                    miss.key(),
                    miss.value,
                    miss.floor
                ));
                continue;
            };
            // Baseline values are recorded to nine decimals. This tolerance
            // covers decimal rounding only, not a change in quantised colours.
            if !miss.value.is_finite()
                || (miss.value - entry.value).abs() > 1e-9
                || miss.floor != entry.floor
            {
                errors.push(format!(
                    "changed miss: {} {:.9} < {} (baseline {:.9} < {}; {})",
                    miss.key(),
                    miss.value,
                    miss.floor,
                    entry.value,
                    entry.floor,
                    entry.reason
                ));
            }
        }
        for entry in remaining.into_values() {
            errors.push(format!(
                "stale baseline entry (pair now passes or was removed): {}; remove it",
                entry.key()
            ));
        }
        errors
    }

    #[test]
    fn pair_ratchet_rejects_new_changed_and_stale_misses() {
        // Synthetic debt keeps the ratchet tested after the solver clears
        // every shipped miss; the real baseline is now empty.
        let known = vec![KnownMiss {
            context: "Ocean/Dark/Normal".into(),
            foreground: "ink.muted".into(),
            background: "highlight".into(),
            value: 3.6,
            floor: 4.5,
            reason: "synthetic ratchet test".into(),
        }];
        assert!(baseline_errors(&known, &known).is_empty());
        let mut changed = known.clone();
        changed[0].context = "Ocean/Light/Normal".into();
        assert!(
            baseline_errors(&known, &changed)
                .iter()
                .any(|e| e.starts_with("new miss:"))
        );
        changed = known.clone();
        changed[0].value -= 0.01;
        assert!(
            baseline_errors(&known, &changed)
                .iter()
                .any(|e| e.starts_with("changed miss:"))
        );
        changed = known.clone();
        changed[0].floor -= 0.1;
        assert!(
            baseline_errors(&known, &changed)
                .iter()
                .any(|e| e.starts_with("changed miss:"))
        );
        assert!(
            baseline_errors(&known, &known[1..])
                .iter()
                .any(|e| e.starts_with("stale baseline entry"))
        );
    }

    #[test]
    fn every_desktop_pair_meets_its_floor_or_exact_known_miss() {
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
                            failures.push(KnownMiss {
                                context: format!("{scheme:?}/{mode:?}/{contrast:?}"),
                                foreground: pair.foreground.into(),
                                background: pair.background.into(),
                                value: pair.value,
                                floor: pair.floor,
                                reason: String::new(),
                            });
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
        let errors = baseline_errors(&baseline(), &failures);
        assert!(
            errors.is_empty(),
            "Pair floor ratchet:\n{}",
            errors.join("\n")
        );
    }
}
