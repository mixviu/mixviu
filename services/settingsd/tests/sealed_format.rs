// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright 2026 Mark Constable <mc@mixos.dev>
//! The sealed format is untouched by the in-memory accent sidecar. The digests
//! below pin the serialised bytes of the default desktop's `Snapshot` and
//! `Effective`. A change to `Snapshot` or `Effective` that alters those bytes
//! changes these digests and fails here, so a re-pin must be deliberate.
//!
//! Re-pinned 2026-10-18: the default design gained the token
//! `icon.stroke_width` (1.5, commit 93dfa3fa, "design: author a 1.5 Lucide
//! stroke baseline"). That token is part of the default effective map, so the
//! pinned bytes moved. The store format is unchanged; only the default design
//! changed.
//!
//! Re-pinned 2026-10-21 for the final modern-style source. A synthetic CBC2
//! comparison of 0ec2119 and feec5277 found that the default desktop's
//! resolved values are byte-identical except for the embedded source identity
//! in seven effective contexts and the snapshot header. The identity changes
//! because the embedded source now contains Breeze and Adwaita; the store
//! format and old selected/default values do not change. The bridge test below
//! keeps the previous pins active after replacing only those identity fields.
//!
//! Re-pinned 2026-10-23: the embedded source dropped 13 dead panel tokens
//! (clean break, theming amendment). Only the source identity moved: the
//! snapshot length is unchanged and the bridge test still reaches the
//! pre-modern pins once the identity fields are replaced.
//!
//! Re-pinned 2026-10-24 for Plasma-sized default UI and mono text. The prior
//! source fixture keeps the pre-modern byte bridge below meaningful: the new
//! source deliberately changes resolved typography as well as its identity.
//!
//! Re-pinned 2026-10-24 for the busviewer -> workshop clean rename. Only
//! the effective context key changes (one byte shorter); the source and
//! resolved values are unchanged. Restore that key as well as the prior
//! source identity/typography below to keep the older byte pins active.
//!
//! Re-pinned 2026-10-31 for settings key space v2 step S2: the embedded
//! source gained the roundness and density tokens, the `mixos` style binding
//! and its terminal tables. Only the source identity moved: the snapshot
//! length is unchanged, and `the_s2_source_changes_only_the_identity`
//! reaches the previous pins once the identity fields are replaced.
//!
//! #470 changes four light-terminal ANSI entries. Historical pins below stay
//! on their original fixtures. The shipped-default pins move separately: the
//! pinned pre-#470 source and its explicit delta proof show nothing else changed.
//!
//! #610 quiets the house look's Adwaita scroll bars. Its pre-change fixture
//! freezes the #470 pins; the scroll delta and current byte pins are separate.
use settings::v1::{resolve, resolve_with_embedded};
use settings::*;

/// `settings::digest` of the default desktop's effective map.
const EFFECTIVE_DIGEST_PINNED: &str =
    "574f5e6d1fc20d6b3b229b5373a2fcd373ba05d4cda14894a8ecb5434a0b69f4";
/// `settings::digest` of the fixed default-desktop `Snapshot`.
const SNAPSHOT_DIGEST_PINNED: &str =
    "2dbc23f68d1006f770b9227e5ea6a5687b4c66eed4467f985907773a58b5d1d9";
/// Serialised byte length of that `Snapshot`.
const SNAPSHOT_JSON_LEN_PINNED: usize = 529_654;
const PRE_MODERN_SOURCE_DIGEST: &str =
    "b69369a6e36b10fd44a418df78cb1f2a99a40649e78027ce057af9993f648630";
const MODERN_SOURCE_DIGEST: &str =
    "492eb727a7d90320fba75babfd39934f0e63760c5ef7efbeb432928647267540";
/// The embedded source before S2, and the pins it had.
const BEFORE_S2_SOURCE_DIGEST: &str =
    "74862423fc063d63e38cc20ed3264f9d9808dcf64f28b2073cfa73006ec32a4c";
const BEFORE_S2_EFFECTIVE_DIGEST: &str =
    "2021004311c4062a87733cd1c36119413f707591b4349bb6c671b2644a67efae";
const BEFORE_S2_SNAPSHOT_DIGEST: &str =
    "f8f5ad0ef813a69b9d08281d900a44f89683a364877ec3981b4d2bb77b0a862a";
const PRE_FONT_SOURCE_DIGEST: &str =
    "9ab8ab77799f670087a2f37c2ef0652d1795ef1a2ad25164212544d455ef07c7";
const PRE_MODERN_EFFECTIVE_DIGEST: &str =
    "7cd941ce5897d03a0ec10d4f2431214bfa7b3287fc1513d7d7c2c9bd09344147";
const PRE_MODERN_SNAPSHOT_DIGEST: &str =
    "5008077faa8a239b06904d9a85f2d1c7528a007df4a7b6ea0677e12a2a09c922";

// Frozen wire pins use the source that produced them, rather than whichever
// form the current release ships. The bridge below checks the current source.
const PINNED_SOURCE: &str = include_str!("fixtures/2026-12-07-before-s4.theme.conf.mix");
// Captured from main ea14a0c833b5, after S4 and before #470's ANSI change.
const BEFORE_470_SOURCE: &str = include_str!("fixtures/2026-12-10-before-470.theme.conf.mix");
const BEFORE_470_SOURCE_DIGEST: &str =
    "059203db2dbcd778d083017cce4d6990ac2fbd111c3722615e2c9afa10cf623a";
const BEFORE_610_SOURCE: &str =
    include_str!("fixtures/2026-12-11-before-610-scroll.theme.conf.mix");
const BEFORE_610_SOURCE_DIGEST: &str =
    "b249849a13301f12361c61c28f086368a407f4e5034508fc8e6c063ddb6f3523";
const SHIPPED_SOURCE_DIGEST: &str =
    "e306f9f2345e350a319c19c6fa3cbebdaaea2b3b6aae38e14e58effe805a22ad";
// Freeze #610's authored layout before S8a moves retired styles into
// compatibility data. Its historical delta proof remains unchanged.
const AFTER_610_SOURCE: &str = include_str!("fixtures/2026-12-12-before-s8a.theme.conf.mix");
const S8A_SOURCE_DIGEST: &str = "2f418c18f1a60d00564357a669922a08432b686258b763f1ee7c74160c05d330";

fn fixed_snapshot() -> Snapshot {
    snapshot_with_source(PINNED_SOURCE)
}

fn snapshot_with_source(source: &str) -> Snapshot {
    let desktop = Desktop::default();
    let effective = resolve_with_embedded(&desktop, source).unwrap();
    Snapshot {
        schema: SCHEMA,
        // Pin the historical, revision-absent wire bytes. Current producers
        // carry the revision; that header does not change sealed store maps.
        interpretation_revision: 0,
        binding: Binding {
            instance: "fixed".into(),
            profile: "default".into(),
        },
        incarnation: "00000000-0000-0000-0000-000000000001".into(),
        revision: Revision(1),
        design_revision: Revision(1),
        source_digest: source_digest(source),
        desktop,
        effective,
        values: Default::default(),
    }
}

#[test]
fn effective_and_snapshot_bytes_match_the_pinned_format() {
    let snapshot = fixed_snapshot();
    assert_eq!(snapshot.desktop.appearance.window_style, "mac");
    assert!(snapshot.effective.values().all(|e| e.window_style == "mac"));
    assert_eq!(
        (
            digest(&snapshot.effective).unwrap(),
            digest(&snapshot).unwrap(),
            serde_json::to_string(&snapshot).unwrap().len(),
            snapshot.source_digest.clone(),
        ),
        (
            EFFECTIVE_DIGEST_PINNED.to_owned(),
            SNAPSHOT_DIGEST_PINNED.to_owned(),
            SNAPSHOT_JSON_LEN_PINNED,
            MODERN_SOURCE_DIGEST.to_owned(),
        )
    );
}

#[test]
fn the_s4_source_changes_only_the_frozen_default_identity() {
    // S4's result, before #470 deliberately changed resolved terminal values.
    let mut snapshot = snapshot_with_source(BEFORE_470_SOURCE);
    let shipped_identity = snapshot.source_digest.clone();
    assert_eq!(shipped_identity, BEFORE_470_SOURCE_DIGEST);
    assert_ne!(shipped_identity, MODERN_SOURCE_DIGEST);
    for effective in snapshot.effective.values_mut() {
        assert_eq!(effective.design.source, shipped_identity);
        effective.design.source = MODERN_SOURCE_DIGEST.into();
    }
    snapshot.source_digest = MODERN_SOURCE_DIGEST.into();
    assert_eq!(
        digest(&snapshot.effective).unwrap(),
        EFFECTIVE_DIGEST_PINNED
    );
    assert_eq!(digest(&snapshot).unwrap(), SNAPSHOT_DIGEST_PINNED);
    assert_eq!(
        serde_json::to_string(&snapshot).unwrap().len(),
        SNAPSHOT_JSON_LEN_PINNED
    );
}

/// S2 changed the embedded source but no default resolved value: with the
/// identity fields put back to the previous source, the post-S2 snapshot
/// is byte for byte the one pinned before S2.
#[test]
fn the_s2_source_changes_only_the_identity() {
    let before = include_str!("fixtures/2026-10-31-before-s2.theme.conf.mix");
    assert_eq!(source_digest(before), BEFORE_S2_SOURCE_DIGEST);
    // A store sealed before S2 pins that source, and `interpretation()`
    // re-derives from the pinned source: through this compiler it must give
    // back exactly the sealed bytes.
    let sealed = snapshot_with_source(before);
    assert_eq!(
        digest(&sealed.effective).unwrap(),
        BEFORE_S2_EFFECTIVE_DIGEST
    );
    assert_eq!(digest(&sealed).unwrap(), BEFORE_S2_SNAPSHOT_DIGEST);
    let mut snapshot = fixed_snapshot();
    for effective in snapshot.effective.values_mut() {
        assert_eq!(effective.design.source, MODERN_SOURCE_DIGEST);
        effective.design.source = BEFORE_S2_SOURCE_DIGEST.into();
    }
    snapshot.source_digest = BEFORE_S2_SOURCE_DIGEST.into();
    assert_eq!(
        digest(&snapshot.effective).unwrap(),
        BEFORE_S2_EFFECTIVE_DIGEST
    );
    assert_eq!(digest(&snapshot).unwrap(), BEFORE_S2_SNAPSHOT_DIGEST);
    assert_eq!(
        serde_json::to_string(&snapshot).unwrap().len(),
        SNAPSHOT_JSON_LEN_PINNED
    );
}

#[test]
fn modern_embedded_source_changes_identity_but_no_default_resolved_value() {
    let mut snapshot =
        snapshot_with_source(include_str!("fixtures/2026-10-23-default.theme.conf.mix"));
    assert_eq!(snapshot.source_digest, PRE_FONT_SOURCE_DIGEST);
    for effective in snapshot.effective.values_mut() {
        assert_eq!(effective.design.source, PRE_FONT_SOURCE_DIGEST);
        effective.design.source = PRE_MODERN_SOURCE_DIGEST.into();
    }
    snapshot.source_digest = PRE_MODERN_SOURCE_DIGEST.into();
    restore_retired_context(&mut snapshot);
    assert_eq!(
        digest(&snapshot.effective).unwrap(),
        PRE_MODERN_EFFECTIVE_DIGEST
    );
    assert_eq!(digest(&snapshot).unwrap(), PRE_MODERN_SNAPSHOT_DIGEST);
}

fn restore_retired_context(snapshot: &mut Snapshot) {
    let effective = snapshot.effective.remove("app:workshop").unwrap();
    assert!(
        snapshot
            .effective
            .insert("app:busviewer".into(), effective)
            .is_none()
    );
}

#[test]
fn workshop_rename_changes_only_the_default_context_key() {
    let mut snapshot = fixed_snapshot();
    restore_retired_context(&mut snapshot);
    assert_eq!(
        digest(&snapshot.effective).unwrap(),
        "514f662317c7f82750f4517130228f5f12131df4e33f0ba480509b7c4a44cad1"
    );
    assert_eq!(
        digest(&snapshot).unwrap(),
        "f12125d3fd0fd7b103df5e05e65da8375795818ae0bd528cab266767b808c760"
    );
    assert_eq!(serde_json::to_string(&snapshot).unwrap().len(), 529_655);
}

#[test]
fn term_470_changes_only_four_light_terminal_ansi_entries() {
    assert_eq!(
        (
            source_digest(BEFORE_470_SOURCE),
            source_digest(BEFORE_610_SOURCE)
        ),
        (
            BEFORE_470_SOURCE_DIGEST.into(),
            BEFORE_610_SOURCE_DIGEST.into()
        )
    );
    let before: serde_json::Value = strict::from_str(BEFORE_470_SOURCE).unwrap();
    let mut after: serde_json::Value = strict::from_str(BEFORE_610_SOURCE).unwrap();
    for (scheme, white, bright_white) in [
        ("breeze.light", "#5a6068", "#21252a"),
        ("adwaita.light", "#5e5e66", "#303036"),
    ] {
        for (index, old, new) in [(7, "#e7e7e7", white), (15, "#f8f8f8", bright_white)] {
            assert_eq!(
                before["design"]["v1"]["families"]["terminal"][scheme]["ansi"][index],
                old
            );
            let entry = &mut after["design"]["v1"]["families"]["terminal"][scheme]["ansi"][index];
            assert_eq!(entry, new);
            *entry = old.into();
        }
    }
    assert_eq!(after, before, "no other authored value changed");

    let document = |source| {
        design::parse_design_source(design::SourceIdentity::new("term-470"), source).unwrap()
    };
    let before = document(BEFORE_470_SOURCE);
    let after = document(BEFORE_610_SOURCE);
    let mut changed = 0;
    for scheme in design::Scheme::ALL.into_iter().chain([
        design::Scheme::Pro,
        design::Scheme::Studio,
        design::Scheme::Classic,
        design::Scheme::Breeze,
        design::Scheme::Adwaita,
        design::Scheme::Mixos,
    ]) {
        for mode in design::Mode::ALL {
            let context = design::DesignContext {
                scheme,
                mode,
                ..Default::default()
            };
            let compile = |document| {
                let design::DesignCompileResult::Success(result) =
                    design::compile_design(document, context.clone())
                else {
                    panic!("{scheme:?}/{mode:?} must compile");
                };
                result.candidate
            };
            let old = compile(&before);
            let new = compile(&after);
            let mut dictionary = new.dictionary().clone();
            if mode == design::Mode::Light
                && matches!(scheme, design::Scheme::Breeze | design::Scheme::Adwaita)
            {
                let old_terminal = old.dictionary().terminal.as_ref().unwrap();
                let terminal = dictionary.terminal.as_mut().unwrap();
                let (white, bright_white) = if scheme == design::Scheme::Breeze {
                    ("#5a6068", "#21252a")
                } else {
                    ("#5e5e66", "#303036")
                };
                for (index, expected) in [(7, white), (15, bright_white)] {
                    assert_eq!(terminal.ansi[index], expected);
                    assert_ne!(terminal.ansi[index], old_terminal.ansi[index]);
                    terminal.ansi[index] = old_terminal.ansi[index].clone();
                    changed += 1;
                }
            }
            assert_eq!(&dictionary, old.dictionary(), "{scheme:?}/{mode:?}");
            // The projection also covers resolved typography and button tables.
            assert_eq!(new.read_projection(), old.read_projection());
        }
    }
    assert_eq!(changed, 4);
}

#[test]
fn shipped_default_bytes_match_the_term_470_pins() {
    let mut snapshot = snapshot_with_source(BEFORE_610_SOURCE);
    // Only the shipped source identity moves in these sealed projections;
    // terminal dictionaries are checked separately by the four-entry proof.
    assert_eq!(
        (
            digest(&snapshot.effective).unwrap(),
            digest(&snapshot).unwrap(),
            serde_json::to_string(&snapshot).unwrap().len()
        ),
        (
            "a7b2a17b5d308b2207969c49d8d3d14442333eef40074d991ab5204f4d3b61bb".into(),
            "cd9f510a488ecc32a901af78d0da9127c1649409d590b646a10d8a76db6cc8c2".into(),
            SNAPSHOT_JSON_LEN_PINNED
        )
    );
    let before = snapshot_with_source(BEFORE_470_SOURCE);
    for effective in snapshot.effective.values_mut() {
        assert_eq!(effective.design.source, BEFORE_610_SOURCE_DIGEST);
        effective.design.source = BEFORE_470_SOURCE_DIGEST.into();
    }
    snapshot.source_digest = BEFORE_470_SOURCE_DIGEST.into();
    assert_eq!(digest(&snapshot).unwrap(), digest(&before).unwrap());
}

#[test]
fn scroll_610_changes_only_the_house_adwaita_scroll_tokens() {
    assert_eq!(source_digest(BEFORE_610_SOURCE), BEFORE_610_SOURCE_DIGEST);
    assert_eq!(source_digest(AFTER_610_SOURCE), SHIPPED_SOURCE_DIGEST);
    let before: serde_json::Value = strict::from_str(BEFORE_610_SOURCE).unwrap();
    let mut after: serde_json::Value = strict::from_str(AFTER_610_SOURCE).unwrap();
    let path = "/design/v1/families/style/styles/adwaita";
    for (token, old, new) in [
        ("scroll_handle_alpha_rest", 0.6, 0.12),
        ("scroll_handle_alpha_hot", 1.0, 0.22),
        ("scroll_handle_alpha_active", 0.6, 0.28),
        ("scroll_track_alpha_rest", 0.0, 0.03),
        ("scroll_track_alpha_hot", 0.4, 0.06),
        ("scroll_track_alpha_active", 0.0, 0.08),
    ] {
        let old_entry = &before.pointer(path).unwrap()[token];
        assert_eq!(old_entry.as_f64(), Some(old));
        let entry = &mut after.pointer_mut(path).unwrap()[token];
        assert_eq!(entry.as_f64(), Some(new));
        *entry = old_entry.clone();
    }
    assert_eq!(before.pointer(path).unwrap()["scroll_bars"], "thin");
    assert_eq!(after.pointer(path).unwrap()["scroll_bars"], "solid");
    after.pointer_mut(path).unwrap()["scroll_bars"] = "thin".into();
    assert_eq!(after, before, "no other authored value changed");

    let document = |source| {
        design::parse_design_source(design::SourceIdentity::new("scroll-610"), source).unwrap()
    };
    let before = document(BEFORE_610_SOURCE);
    let after = document(AFTER_610_SOURCE);
    for scheme in design::Scheme::ALL {
        for mode in design::Mode::ALL {
            // None covers each scheme's binding; Some covers the explicit
            // Adwaita selection used on desks, plus every other legacy style.
            for style in std::iter::once(None).chain(design::Style::ALL.map(Some)) {
                let context = design::DesignContext {
                    scheme,
                    mode,
                    style,
                    ..Default::default()
                };
                let compile = |document| {
                    let design::DesignCompileResult::Success(result) =
                        design::compile_design(document, context.clone())
                    else {
                        panic!("{scheme:?}/{mode:?}/{style:?} must compile");
                    };
                    result.candidate
                };
                let old = compile(&before);
                let new = compile(&after);
                let mut dictionary = new.dictionary().clone();
                let old_style = old.dictionary().style.unwrap();
                let tokens = dictionary.style.as_mut().unwrap();
                if style == Some(design::Style::Adwaita)
                    || (style.is_none()
                        && matches!(scheme, design::Scheme::Adwaita | design::Scheme::Mixos))
                {
                    use design::family::style::ScrollBars;
                    assert_eq!(tokens.scroll_bars, ScrollBars::Solid);
                    assert_eq!(tokens.scroll_handle_alpha_rest, 0.12);
                    assert_eq!(tokens.scroll_handle_alpha_hot, 0.22);
                    assert_eq!(tokens.scroll_handle_alpha_active, 0.28);
                    assert_eq!(tokens.scroll_track_alpha_rest, 0.03);
                    assert_eq!(tokens.scroll_track_alpha_hot, 0.06);
                    assert_eq!(tokens.scroll_track_alpha_active, 0.08);
                    tokens.scroll_bars = old_style.scroll_bars;
                    tokens.scroll_handle_alpha_rest = old_style.scroll_handle_alpha_rest;
                    tokens.scroll_handle_alpha_hot = old_style.scroll_handle_alpha_hot;
                    tokens.scroll_handle_alpha_active = old_style.scroll_handle_alpha_active;
                    tokens.scroll_track_alpha_rest = old_style.scroll_track_alpha_rest;
                    tokens.scroll_track_alpha_hot = old_style.scroll_track_alpha_hot;
                    tokens.scroll_track_alpha_active = old_style.scroll_track_alpha_active;
                }
                assert_eq!(
                    &dictionary,
                    old.dictionary(),
                    "{scheme:?}/{mode:?}/{style:?}"
                );
            }
        }
    }
}

#[test]
fn shipped_default_bytes_match_the_quiet_scroll_pins() {
    let mut snapshot = snapshot_with_source(AFTER_610_SOURCE);
    assert_eq!(
        (
            snapshot.source_digest.clone(),
            digest(&snapshot.effective).unwrap(),
            digest(&snapshot).unwrap(),
            serde_json::to_string(&snapshot).unwrap().len(),
        ),
        (
            SHIPPED_SOURCE_DIGEST.into(),
            "54ff8f3c924dcff25af737b3b85e951910b12623636d9a0004253ada8e2a3351".into(),
            "988aa502ebb9aa403401734cdde4368ab69302d22ce4d0125543cb15aa8297e3".into(),
            SNAPSHOT_JSON_LEN_PINNED,
        )
    );
    let before = snapshot_with_source(BEFORE_610_SOURCE);
    for effective in snapshot.effective.values_mut() {
        assert_eq!(effective.design.source, SHIPPED_SOURCE_DIGEST);
        effective.design.source = BEFORE_610_SOURCE_DIGEST.into();
    }
    snapshot.source_digest = BEFORE_610_SOURCE_DIGEST.into();
    assert_eq!(digest(&snapshot).unwrap(), digest(&before).unwrap());
}

#[test]
fn s8a_changes_only_the_shipped_source_identity() {
    // S8 deletes current authored palettes; keep S8a's historical bytes pinned.
    let mut snapshot = snapshot_with_source(include_str!(
        "fixtures/2026-12-13-before-s8-deletion.theme.conf.mix"
    ));
    assert_eq!(
        (
            snapshot.source_digest.clone(),
            digest(&snapshot.effective).unwrap(),
            digest(&snapshot).unwrap(),
            serde_json::to_string(&snapshot).unwrap().len(),
        ),
        (
            S8A_SOURCE_DIGEST.into(),
            "d8cab85b91804bb1d23af3830dd4990ec56854ae593af0737730bdb60388aa61".into(),
            "856f60423490f88685410756958c36be3bb7704f82d25f7bb18a3397d5231460".into(),
            SNAPSHOT_JSON_LEN_PINNED,
        )
    );
    for effective in snapshot.effective.values_mut() {
        assert_eq!(effective.design.source, S8A_SOURCE_DIGEST);
        effective.design.source = SHIPPED_SOURCE_DIGEST.into();
    }
    snapshot.source_digest = SHIPPED_SOURCE_DIGEST.into();
    let before = snapshot_with_source(AFTER_610_SOURCE);
    assert_eq!(digest(&snapshot).unwrap(), digest(&before).unwrap());
}

#[test]
fn resolve_and_the_accent_variant_agree_on_the_effective_map() {
    let desktop = Desktop::default();
    let plain = resolve(&desktop).unwrap();
    let (with_accents, accents) =
        v1::resolve_with_embedded_and_accents(&desktop, EMBEDDED_DEFAULT_SOURCE).unwrap();
    assert_eq!(plain, with_accents);
    assert!(accents.contains_key("desktop"));
}

#[test]
fn window_style_defaults_preserve_existing_fixture_seals() {
    for text in [
        include_str!("fixtures/before-axes/desktop.conf.mix"),
        include_str!("fixtures/before-axes/desktop.previous.conf.mix"),
        include_str!("fixtures/authored-legacy/desktop.conf.mix"),
        include_str!("../../../libraries/design/tests/fixtures/sealed-profile.conf.mix"),
    ] {
        let mut accepted: settingsd::format4::Record = strict::from_str(text).unwrap();
        assert_eq!(accepted.desktop.appearance.window_style, "mac");
        assert_eq!(accepted.desktop.appearance.menu_style, "bar");
        assert_eq!(accepted.desktop.appearance.menu_side, "left");
        assert_eq!(accepted.desktop.appearance.caption_side, "auto");
        assert_eq!(accepted.desktop.appearance.title_align, "auto");
        assert_eq!(accepted.desktop.appearance.actions_align, "right");
        assert_eq!(accepted.desktop.appearance.actions_place, "row");
        accepted.check(&accepted.binding).unwrap();
        let sealed = accepted.content_digest.clone();
        accepted.seal().unwrap();
        assert_eq!(accepted.content_digest, sealed);
        let saved = serde_json::to_value(&accepted).unwrap();
        assert!(saved["desktop"]["appearance"].get("window_style").is_none());
        assert!(saved["desktop"]["appearance"].get("menu_style").is_none());
        assert!(saved["desktop"]["appearance"].get("menu_side").is_none());
        for key in [
            "caption_side",
            "title_align",
            "actions_align",
            "actions_place",
        ] {
            assert!(saved["desktop"]["appearance"].get(key).is_none());
        }
    }
}
