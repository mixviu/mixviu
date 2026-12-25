// SPDX-License-Identifier: MIT OR Apache-2.0
use super::*;
use crate::{DesignCompileResult, Mode, Scheme, SourceIdentity};

/// The roles and alphas a desktop follower holds for `context`.
fn follower(context: DesignContext) -> (Roles, DesignContext, Alphas) {
    let document = crate::parse_design_source(
        SourceIdentity::new("tuned-test"),
        crate::EMBEDDED_DEFAULT_SOURCE,
    )
    .unwrap();
    let context = crate::desktop_tint::context(&document, context);
    let DesignCompileResult::Success(compiled) =
        crate::compile_desktop_context(&document, context.clone())
    else {
        panic!("{context:?}")
    };
    let dictionary = compiled.candidate.dictionary();
    let accent = crate::resolved_accent_of(dictionary).unwrap().to_linear();
    let roles = Roles::resolve_with_override(
        dictionary,
        context.mode,
        context.contrast,
        crate::scale::DEFAULT_STRENGTH,
        accent,
        Some(accent),
    )
    .unwrap();
    let alphas = Alphas::of(&dictionary.style.expect("the desktop style"));
    (roles, context, alphas)
}

fn contexts() -> impl Iterator<Item = DesignContext> {
    Scheme::REVISION_ONE.into_iter().flat_map(|scheme| {
        Mode::ALL.into_iter().flat_map(move |mode| {
            [Contrast::Normal, Contrast::High]
                .into_iter()
                .map(move |contrast| DesignContext {
                    scheme,
                    mode,
                    contrast,
                    ..Default::default()
                })
        })
    })
}

fn compiled(roles: &Roles, slot: &str) -> StyleColour {
    StyleColour(roles.colour(role_of(slot).unwrap()).unwrap().to_srgba8())
}

fn tune(entries: &[(&str, StyleColour)]) -> BTreeMap<String, StyleColour> {
    entries
        .iter()
        .map(|(slot, colour)| ((*slot).to_owned(), *colour))
        .collect()
}

#[test]
fn every_chrome_role_has_one_slot() {
    let slots: Vec<_> = CHROME_SLOTS.iter().map(|(slot, _, _)| *slot).collect();
    let mut sorted = slots.clone();
    sorted.sort_unstable();
    let mut roles = crate::family::chrome::ROLES.to_vec();
    roles.sort_unstable();
    assert_eq!(sorted, roles);
    for (slot, name, _) in CHROME_SLOTS {
        assert_eq!(*name, format!("chrome.{slot}"));
        assert!(crate::tunables().iter().any(|t| t.name == *name), "{name}");
    }
}

#[test]
fn compiled_card_children_are_opaque() {
    let mix = Mode::ALL.into_iter().flat_map(|mode| {
        Contrast::ALL
            .into_iter()
            .map(move |contrast| DesignContext {
                scheme: Scheme::Mix,
                mode,
                contrast,
                ..Default::default()
            })
    });
    for context in contexts().chain(mix) {
        let (roles, context, _) = follower(context);
        for (name, tune, _) in CHROME_SLOTS {
            if chrome_card_child(tune) {
                assert_eq!(compiled(&roles, name).0[3], 255, "{context:?}: {name}");
            }
        }
    }
}

#[test]
fn an_opaque_field_failure_does_not_block_a_card_move() {
    let (roles, context, _) = follower(DesignContext {
        scheme: Scheme::Mono,
        mode: Mode::Dark,
        ..Default::default()
    });
    let page = Page::new(&roles, &context);
    let card = from_bytes([85, 90, 95, 255]);
    let field = from_bytes([119, 119, 119, 255]);
    let mut values = page.values(&BTreeMap::from([(CARD, card), (FIELD, field)]));
    // One fill can meet 7:1 against light ink. The field's two 7:1
    // requirements against opposite inks cannot both pass.
    let pairs = [
        ContrastPair::contrast("ink", CARD, 7.0, 7.0),
        ContrastPair::contrast("ink", FIELD, 7.0, 7.0),
        ContrastPair::contrast("on.accent", FIELD, 7.0, 7.0),
    ];
    let card_ratio =
        |values: &BTreeMap<&str, Role>| page.drawn(&pairs[0], &|name| values[name].colour);
    assert!(card_ratio(&values) < 7.0);
    assert!(
        Repair {
            pairs: &pairs,
            measure: &|pair, colour| page.drawn(pair, colour),
            backdrop: &|pair, name, fill| page.backdrop(pair, name, fill),
            movable: &|name| matches!(name, CARD | FIELD),
            passing_only: true,
        }
        .run(&mut values, context.contrast)
        .is_err(),
        "the field has no passing colour"
    );
    assert_eq!(values[FIELD].colour, field);
    assert!(card_ratio(&values) >= 7.0, "the card can still be repaired");
}

#[test]
fn every_compiled_colour_tuned_to_itself_comes_back_byte_for_byte() {
    for context in contexts() {
        let (roles, context, alphas) = follower(context);
        let tunes = CHROME_SLOTS
            .iter()
            .map(|(slot, _, _)| ((*slot).to_owned(), compiled(&roles, slot)))
            .collect();
        let tuned = repair(&roles, &context, &tunes, alphas, alphas);
        assert_eq!(tuned.chrome, tunes, "{context:?}");
        assert_eq!(tuned.alphas, alphas, "{context:?}");
        assert!(tuned.held.is_empty(), "{context:?}: {:?}", tuned.held);
    }
}

#[test]
fn a_hidden_ink_tune_is_held_with_its_ratios() {
    for context in contexts() {
        let (roles, context, alphas) = follower(context);
        let tunes = tune(&[("text", compiled(&roles, "chrome"))]);
        let tuned = repair(&roles, &context, &tunes, alphas, alphas);
        let held = tuned
            .held
            .iter()
            .find(|h| h.foreground == "chrome.text" && h.background == "surface")
            .unwrap_or_else(|| panic!("{context:?}: {:?}", tuned.held));
        assert!((held.authored - 1.0).abs() < 1e-9, "{context:?} {held:?}");
        assert!(held.served >= held.floor, "{context:?} {held:?}");
        for row in measure(&roles, &context, &tuned.chrome, alphas, tuned.alphas) {
            assert!(row.ratio >= row.floor, "{context:?} {row:?}");
        }
    }
}

#[test]
fn a_bad_fill_gives_way_and_leaves_the_compiled_inks_alone() {
    for context in contexts() {
        let (roles, context, alphas) = follower(context);
        let ink = compiled(&roles, "text");
        let tunes = tune(&[("card", ink), ("text", ink)]);
        let tuned = repair(&roles, &context, &tunes, alphas, alphas);
        assert_eq!(tuned.chrome["text"], ink, "{context:?}: the good ink stays");
        assert_ne!(tuned.chrome["card"], ink, "{context:?}");
        for row in measure(&roles, &context, &tuned.chrome, alphas, tuned.alphas) {
            assert!(row.ratio >= row.floor, "{context:?} {row:?}");
        }
    }
}

#[test]
fn tunes_that_fight_each_other_still_meet_every_floor() {
    for context in contexts() {
        let (roles, context, alphas) = follower(context);
        let surface = compiled(&roles, "chrome");
        let ink = compiled(&roles, "text");
        let viable = StyleColour(if context.mode == Mode::Dark {
            [255; 4]
        } else {
            [0, 0, 0, 255]
        });
        // Swapped wholesale: a light look over a dark one, or the reverse.
        let tunes = CHROME_SLOTS
            .iter()
            .map(|(slot, _, role)| {
                let colour = match *slot {
                    "text" => viable,
                    _ if *role == "surface" => ink,
                    _ => surface,
                };
                ((*slot).to_owned(), colour)
            })
            .collect();
        let tuned = repair(&roles, &context, &tunes, alphas, alphas);
        assert_eq!(tuned.chrome.len(), CHROME_SLOTS.len());
        assert_eq!(tuned.chrome["text"], viable, "{context:?}");
        for row in measure(&roles, &context, &tuned.chrome, alphas, tuned.alphas) {
            assert!(row.ratio >= row.floor, "{context:?} {row:?}");
        }
    }
}

#[test]
fn a_translucent_primary_fill_gives_way_when_no_hover_alpha_passes() {
    let (roles, mut context, design) = follower(DesignContext {
        scheme: Scheme::Mono,
        mode: Mode::Dark,
        ..Default::default()
    });
    // Keep the compiled roles and put a primary button on a darker settings sidebar.
    context.tints.container_bg = Some(crate::Colour8([0, 0, 0, 255]));
    let tunes = tune(&[("primary_bg", StyleColour([255, 255, 255, 112]))]);
    let page = Page::new(&roles, &context);
    for row in page.colour_rows(&active(&tunes)) {
        assert!(row.ratio >= row.floor, "the resting fill passes: {row:?}");
    }
    let authored = Alphas {
        primary_hover: 0.7,
        ..design
    };
    for step in 0..=100 {
        let alphas = Alphas {
            primary_hover: f64::from(step) / 100.0,
            ..authored
        };
        assert!(
            measure(&roles, &context, &tunes, design, alphas)
                .iter()
                .any(|row| row.foreground == PRIMARY_HOVER && row.ratio < row.floor)
        );
    }
    let served = repair(&roles, &context, &tunes, design, authored);
    assert_eq!(served.chrome["primary_bg"], compiled(&roles, "primary_bg"));
    for row in measure(&roles, &context, &served.chrome, design, served.alphas) {
        assert!(row.ratio >= row.floor, "{row:?}");
    }
}

#[test]
fn a_blend_rounds_each_contribution_before_adding() {
    let ink = from_bytes([7, 7, 7, 140]);
    let fill = from_bytes([254, 254, 254, 255]);
    let rendered = over(ink, fill);
    assert_eq!(rendered.to_srgba8(), [119, 119, 119, 255]);
    assert!(ratio(rendered, fill) < 4.5);
    assert!(ratio(from_bytes([118, 118, 118, 255]), fill) >= 4.5);
}

#[test]
fn a_colour_tune_gives_way_before_an_untuned_weak_alpha_moves() {
    let (roles, context, alphas) = follower(DesignContext {
        scheme: Scheme::Mono,
        mode: Mode::Dark,
        ..Default::default()
    });
    let (ink, tunes) = (0..255)
        .find_map(|byte| {
            let ink = StyleColour([byte, byte, byte, 255]);
            let tunes = tune(&[("text", ink)]);
            let page = Page::new(&roles, &context);
            let live = active(&tunes);
            (page.colour_rows(&live).iter().all(|r| r.ratio >= r.floor)
                && page
                    .alpha_rows(&live, alphas, alphas)
                    .iter()
                    .any(|r| r.foreground == WEAK && r.ratio < r.floor))
            .then_some((ink, tunes))
        })
        .expect("an ink that passes at full strength and fails faded");
    let served = repair(&roles, &context, &tunes, alphas, alphas);
    assert_eq!(served.alphas, alphas);
    assert_ne!(served.chrome["text"], ink);
    assert!(
        served
            .held
            .iter()
            .any(|row| row.foreground == WEAK && row.served >= row.floor)
    );
}

#[test]
fn a_fade_keeps_the_ink_when_either_reversion_clears_the_row() {
    let (roles, context, mut design) = follower(DesignContext {
        scheme: Scheme::Mono,
        mode: Mode::Dark,
        ..Default::default()
    });
    design.weak = 0.6;
    let page = Page::new(&roles, &context);
    let colours = active(&tune(&[
        ("text", StyleColour([232, 232, 232, 255])),
        ("card", StyleColour([60, 60, 60, 255])),
    ]));
    let weak_on_card = |active: &Active| {
        page.alpha_rows(active, design, design)
            .into_iter()
            .find(|row| row.foreground == WEAK && row.background == CARD)
            .unwrap()
    };
    let failed = weak_on_card(&colours);
    assert!(failed.ratio < failed.floor);
    for (name, role) in [(CARD, "surface"), ("chrome.text", "ink")] {
        let mut trial = colours.clone();
        trial.insert(name, page.compiled(role));
        let row = weak_on_card(&trial);
        assert!(row.ratio >= row.floor, "{name}: {row:?}");
    }
    let mut live = colours.keys().copied().collect();
    page.give_way_for_alpha(failed, &colours, design, &mut live);
    assert_eq!(live, BTreeSet::from(["chrome.text"]));
}

#[test]
fn a_background_that_breaks_weak_text_gives_way_before_viable_ink() {
    let (mut roles, context, mut alphas) = follower(DesignContext {
        scheme: Scheme::Mono,
        mode: Mode::Dark,
        ..Default::default()
    });
    // Leave room for the card to pass its colour floors independently of
    // weak text. Use the same design fade with and without the card tune.
    roles.values.get_mut("border.strong").unwrap().colour = LinearRgba::WHITE;
    alphas.weak = 0.4;
    let ink = StyleColour([239, 239, 239, 255]);
    let page = Page::new(&roles, &context);
    let text_only = tune(&[("text", ink)]);
    assert!(
        measure(&roles, &context, &text_only, alphas, alphas)
            .iter()
            .all(|row| row.ratio >= row.floor)
    );
    let tunes = (47..90)
        .find_map(|byte| {
            let tunes = tune(&[
                ("text", ink),
                ("card", StyleColour([byte, byte, byte, 255])),
            ]);
            let live = active(&tunes);
            (page
                .colour_rows(&live)
                .iter()
                .all(|row| row.ratio >= row.floor)
                && page.alpha_rows(&live, alphas, alphas).iter().any(|row| {
                    row.foreground == WEAK && row.background == CARD && row.ratio < row.floor
                }))
            .then_some(tunes)
        })
        .expect("a card that passes its colour floors but fails weak text");
    let served = repair(&roles, &context, &tunes, alphas, alphas);
    assert_eq!(served.chrome["text"], ink);
    assert_eq!(served.chrome["card"], compiled(&roles, "card"));
    assert!(
        measure(&roles, &context, &served.chrome, alphas, served.alphas)
            .iter()
            .all(|row| row.ratio >= row.floor)
    );
}

#[test]
fn a_moved_translucent_ink_keeps_its_alpha_when_lightness_can_fix_it() {
    let (roles, context, alphas) = follower(DesignContext {
        scheme: Scheme::Mono,
        mode: Mode::Dark,
        ..Default::default()
    });
    let ink = StyleColour([80, 80, 80, 248]);
    let tunes = tune(&[("text_dim", ink)]);
    let served = repair(&roles, &context, &tunes, alphas, alphas);
    assert_ne!(served.chrome["text_dim"], ink);
    assert_eq!(served.chrome["text_dim"].0[3], ink.0[3]);
    assert!(
        measure(&roles, &context, &served.chrome, alphas, served.alphas)
            .iter()
            .all(|row| row.ratio >= row.floor)
    );
}

#[test]
fn a_translucent_ink_tune_is_measured_blended() {
    let (roles, context, alphas) = follower(DesignContext {
        mode: Mode::Dark,
        ..Default::default()
    });
    let faint = tune(&[("text", StyleColour([255, 255, 255, 0x20]))]);
    let surface = roles.colour("surface").unwrap();
    let row = measure(&roles, &context, &faint, alphas, alphas)
        .into_iter()
        .find(|r| r.foreground == "chrome.text" && r.background == "surface")
        .unwrap();
    // White alone would pass; white at 0x20 over the surface does not.
    assert!(ratio(LinearRgba::WHITE, surface) >= row.floor);
    assert!(row.ratio < 2.0, "{row:?}");
    let tuned = repair(&roles, &context, &faint, alphas, alphas);
    assert_eq!(tuned.chrome["text"].0[3], 255);
    for row in measure(&roles, &context, &tuned.chrome, alphas, tuned.alphas) {
        assert!(row.ratio >= row.floor, "{row:?}");
    }
    // A translucent tune that passes blended keeps its alpha.
    let readable = tune(&[("text", StyleColour([255, 255, 255, 0xf8]))]);
    let tuned = repair(&roles, &context, &readable, alphas, alphas);
    assert_eq!(tuned.chrome, readable);
}

/// The five tunes of the toolkit's house-renderer snapshot.
#[test]
fn independent_role_tunes_are_held_only_where_they_break_a_floor() {
    let (roles, context, alphas) = follower(DesignContext {
        scheme: Scheme::Ocean,
        mode: Mode::Dark,
        ..Default::default()
    });
    let tunes = tune(&[
        ("field", StyleColour([83, 42, 51, 255])),
        ("canvas", StyleColour([20, 38, 59, 255])),
        ("canvas_dot", StyleColour([50, 185, 132, 255])),
        ("accent", StyleColour([210, 129, 65, 255])),
        ("row_selected", StyleColour([78, 65, 139, 255])),
    ]);
    let tuned = repair(&roles, &context, &tunes, alphas, alphas);
    let held: Vec<_> = tuned
        .held
        .iter()
        .map(|h| (h.foreground, h.background))
        .collect();
    assert_eq!(
        held,
        [
            ("ink.faint", "chrome.field"),
            ("border.strong", "chrome.field"),
            ("selected.ink", "chrome.row_selected"),
            ("raised", "chrome.field"),
        ]
    );
    assert!(tuned.held.iter().all(|h| h.served >= h.floor));
    for slot in ["accent", "canvas", "canvas_dot"] {
        assert_eq!(tuned.chrome[slot], tunes[slot], "{slot}");
    }
    for slot in ["field", "row_selected"] {
        assert_ne!(tuned.chrome[slot], tunes[slot], "{slot}");
    }
    for row in measure(&roles, &context, &tuned.chrome, alphas, tuned.alphas) {
        assert!(row.ratio >= row.floor, "{row:?}");
    }
}

/// A text colour that is readable everywhere at full strength is the one the
/// user sees, in every shipped scheme and mode.
#[test]
fn a_readable_text_tune_is_kept() {
    let mut lost = Vec::new();
    for context in contexts() {
        let (roles, context, alphas) = follower(context);
        let page = Page::new(&roles, &context);
        let (mut passing, mut kept) = (0, 0);
        for r in (0..=255u8).step_by(51) {
            for g in (0..=255u8).step_by(51) {
                for b in (0..=255u8).step_by(51) {
                    let ink = StyleColour([r, g, b, 255]);
                    let tunes = tune(&[("text", ink)]);
                    let rows = page.colour_rows(&active(&tunes));
                    if rows.iter().any(|row| row.ratio < row.floor) {
                        continue;
                    }
                    passing += 1;
                    let served = repair(&roles, &context, &tunes, alphas, alphas);
                    if served.chrome["text"] == ink {
                        kept += 1;
                    }
                }
            }
        }
        if kept < passing {
            lost.push(format!(
                "{:?} {:?} {:?}: {kept} of {passing} kept, weak {}",
                context.scheme, context.mode, context.contrast, alphas.weak
            ));
        }
    }
    assert!(lost.is_empty(), "{lost:#?}");
}

#[test]
fn the_yellow_text_tune_of_26_december() {
    let (roles, context, alphas) = follower(DesignContext {
        scheme: Scheme::Mono,
        mode: Mode::Dark,
        ..Default::default()
    });
    let yellow = StyleColour([0xff, 0xd7, 0x5f, 255]);
    let served = repair(&roles, &context, &tune(&[("text", yellow)]), alphas, alphas);
    assert_eq!(served.chrome["text"], yellow, "{:#?}", served.held);
}

#[test]
fn nothing_tuned_measures_nothing() {
    let (roles, context, alphas) = follower(DesignContext::default());
    assert!(measure(&roles, &context, &BTreeMap::new(), alphas, alphas).is_empty());
}
