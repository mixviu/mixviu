// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright 2026 Mark Constable <mc@mixviu.ai>
use super::*;
use crate::registry::tests::{concrete, sample_batch};
use crate::registry::{KeyDef, keys};

#[test]
fn gaps_follow_density_unless_authored_and_reset_restores_auto() {
    use serde_json::json;
    for (density, pixels, gap) in [
        ("compact", 0, false),
        ("comfortable", 0, false),
        ("spacious", 8, true),
    ] {
        let values = registry::apply(
            &Values::new(),
            &Values::from([("appearance.density".into(), json!(density))]),
            &[],
        )
        .unwrap();
        assert_eq!(Window::of(&values).gaps, pixels);
        for id in ["bottom", "left", "right"] {
            let p = Panels::of(&values);
            assert_eq!(p.get(id).unwrap().gap, gap);
        }
        assert!(!Panels::of(&values).top.gap);
        for (window, panel) in [(0, false), (4, true), (16, false)] {
            let changes = Values::from([
                ("window.gaps".into(), json!(window)),
                ("shell.panels.bottom.gap".into(), json!(panel)),
            ]);
            let authored = registry::apply(&values, &changes, &[]).unwrap();
            assert_eq!(authored["window.gaps"], json!(window));
            assert_eq!(authored["shell.panels.bottom.gap"], json!(panel));
            assert_eq!(Window::of(&authored).gaps, window);
            assert_eq!(Panels::of(&authored).bottom.gap, panel);
            assert_eq!(
                Panels::of(&authored).bottom.gap_px,
                if panel {
                    if window == 0 { 8 } else { window }
                } else {
                    0
                }
            );
            let reset = registry::apply(
                &authored,
                &Values::new(),
                &["window.gaps".into(), "shell.panels.bottom.gap".into()],
            )
            .unwrap();
            assert_eq!(reset, values);
            assert_eq!(Window::of(&reset).gaps, pixels);
            assert_eq!(Panels::of(&reset).bottom.gap, gap);
        }
    }
    for bad in [json!(-1), json!(501), json!(1.5), json!(true)] {
        assert!(
            registry::apply(
                &Values::new(),
                &Values::from([("window.gaps".into(), bad)]),
                &[]
            )
            .is_err()
        );
    }
}

#[test]
fn an_old_profile_with_every_removed_key_still_decodes_the_fixed_form() {
    let mut values = Values::new();
    for key in registry::theming::REMOVED {
        values.insert((*key).into(), serde_json::json!("old value"));
    }
    values.insert("appearance.scheme".into(), "adwaita".into());
    let appearance = Appearance::of(&values);
    assert_eq!(appearance.scheme, "mono");
    assert_eq!(appearance.style.as_deref(), Some("mixviu"));
    assert_eq!(appearance.accent, Accent::Auto);
    assert_eq!(appearance.window_bg, None);
    assert_eq!(appearance.container_bg, None);
    assert_eq!(appearance.text_tint, None);
    assert_eq!(appearance.control_tint, None);
    assert_eq!(appearance.accent_palette, None);
    assert_eq!(appearance.frosted.thickness, 6);
    assert_eq!(appearance.frosted.opacity, 0.5);
    assert!(
        !appearance.frosted.panel
            && !appearance.frosted.applets
            && !appearance.frosted.system
            && !appearance.frosted.windows
    );
}

/// Each view, decoded with a recording reader, by name: what it read and a
/// debug rendering of what it decoded.
fn each_view(values: &Values) -> Vec<(&'static str, BTreeSet<&'static str>, String)> {
    fn one<T: View + std::fmt::Debug>(
        name: &'static str,
        values: &Values,
    ) -> (&'static str, BTreeSet<&'static str>, String) {
        let r = Reader::recording(values);
        let view = T::read(&r);
        (name, r.seen().into_iter().collect(), format!("{view:?}"))
    }
    vec![
        one::<Appearance>("Appearance", values),
        one::<State>("State", values),
        one::<Window>("Window", values),
        one::<Panels>("Panels", values),
        one::<Wallpaper>("Wallpaper", values),
        one::<Workspaces>("Workspaces", values),
        one::<Displays>("Displays", values),
        one::<Input>("Input", values),
        one::<Keymaps>("Keymaps", values),
        one::<Sound>("Sound", values),
        one::<Power>("Power", values),
        one::<Time>("Time", values),
        one::<Region>("Region", values),
        one::<Accessibility>("Accessibility", values),
        one::<Applications>("Applications", values),
        one::<Xwayland>("Xwayland", values),
        one::<AgentSeat>("AgentSeat", values),
        one::<AppLooks>("AppLooks", values),
        one::<Tune>("Tune", values),
        one::<AppDomains>("AppDomains", values),
    ]
}

/// The values of `def` set to a valid non-default sample, with any
/// companion its constraints need.
fn sampled(def: &KeyDef) -> Values {
    let changes = sample_batch(def).into_iter().collect();
    registry::apply(&Values::new(), &changes, &[]).unwrap_or_else(|e| panic!("{}: {e:?}", def.path))
}

/// §1.6: every registry key is read by exactly one view, unless it is
/// `export_only` (the Mix exporters read it over the Bus) or live (never
/// stored, so no view may read it). Read means more than looked up: setting
/// the key to a non-default value changes what its view decodes, and no
/// other view's.
#[test]
fn every_key_is_read_by_exactly_one_view() {
    let defaults = each_view(&Values::new());
    for def in keys() {
        let path = concrete(def.path);
        if def.is_live() {
            let readers: Vec<&str> = defaults
                .iter()
                .filter(|(_, seen, _)| seen.contains(def.path))
                .map(|(name, _, _)| *name)
                .collect();
            assert!(readers.is_empty(), "{path}: live, read by {readers:?}");
            continue;
        }
        if matches!(def.kind, registry::Kind::Enum(names) if names.len() == 1) {
            assert_eq!(
                defaults
                    .iter()
                    .filter(|(_, seen, _)| seen.contains(def.path))
                    .count(),
                1,
                "{path}"
            );
            continue;
        }
        let values = sampled(def);
        let views = each_view(&values);
        let readers: Vec<&str> = views
            .iter()
            .filter(|(_, seen, _)| seen.contains(def.path))
            .map(|(name, _, _)| *name)
            .collect();
        if def.kind == registry::Kind::ImportMarker {
            assert!(readers.is_empty(), "{path}: authority bookkeeping");
            continue;
        }
        if def.path == "shell.edges.<edge>.mode" {
            assert_eq!(def.tier, Some("internal"));
            assert!(readers.is_empty(), "{path}: reserved until panel cutover");
            continue;
        }
        if def.export_only {
            assert!(
                readers.is_empty(),
                "{path}: export only, read by {readers:?}"
            );
            continue;
        }
        if path == "appearance.density" {
            assert_eq!(readers, ["Appearance", "Window", "Panels"]);
        } else {
            assert_eq!(readers.len(), 1, "{path}: read by {readers:?}");
        }
        // The companions of a constrained sample are other keys; only the
        // reader of this one, and of those, may decode differently.
        let companions: BTreeSet<&str> = values
            .keys()
            .filter_map(|k| registry::lookup(k).ok().map(|m| m.def.path))
            .collect();
        for ((name, seen, decoded), (_, _, default)) in views.iter().zip(&defaults) {
            if *name == readers[0] {
                if matches!(def.kind, registry::Kind::Enum([_])) {
                    assert_eq!(decoded, default, "{path}: its sole value is the default");
                } else {
                    assert_ne!(decoded, default, "{path}: {name} ignores the value");
                }
            } else if seen.is_disjoint(&companions) {
                assert_eq!(decoded, default, "{path}: {name} changed too");
            }
        }
    }
}

#[test]
fn defaults_decode_as_the_registry_and_today_s_model_have_them() {
    let v = Views::of(&Values::new());
    assert_eq!(
        (v.appearance.mode.as_str(), v.appearance.scheme.as_str()),
        ("dark", "mono")
    );
    assert_eq!(v.appearance.accent, Accent::Auto);
    assert_eq!(v.appearance.density, Density::Standard);
    assert_eq!(v.appearance.density.name(), "comfortable");
    assert_eq!(v.appearance.roundness, Roundness::Round);
    assert_eq!(v.window.framing.style, "mac");
    assert_eq!(v.window.framing.decorations, "csd");
    assert_eq!((v.window.active_hint, v.window.gaps), (3, 0));
    assert!(!v.panels.top.enabled && v.panels.bottom.enabled);
    assert_eq!(
        (v.panels.top.thickness, v.panels.bottom.thickness),
        (32, 40)
    );
    assert_eq!(v.panels.bottom.edge, "bottom");
    assert_eq!(v.panels.bottom.applets, Applets::default(), "Quoin's own");
    assert_eq!(
        v.input.keyboard.layouts,
        vec![("us".to_owned(), String::new())]
    );
    assert_eq!(v.input.mouse.speed, 57);
    assert_eq!(v.accessibility.text_scale, 1.0);
    assert_eq!(v.time.zone, None, "the owner's until authored");
    assert_eq!(v.wallpaper.slideshow.interval_s, 600);
    assert!(v.displays.0.is_empty());
    assert_eq!(v.displays.get("DP-1"), Display::default());
    assert_eq!(v.app_domains, AppDomains::default());
    assert_eq!(v.state, State::default());
}

/// `Look` is a composition: each member is exactly the view it names, and
/// it reads no key beyond theirs.
#[test]
fn the_look_is_composed_of_the_look_views() {
    let changes = [
        ("appearance.mode", serde_json::json!("auto")),
        ("state.appearance.daylight", true.into()),
        ("appearance.scheme", "forest".into()),
        ("appearance.roundness", "square".into()),
        ("appearance.density", "compact".into()),
        ("window.style", "win11".into()),
        ("accessibility.text_scale", serde_json::json!(1.5)),
        ("accessibility.reduced_motion", true.into()),
        ("apps.term.mode", "light".into()),
        (
            "tune.style.radius",
            crate::registry::tests::tunable_sample("tune.style.radius"),
        ),
    ]
    .into_iter()
    .map(|(k, v)| (k.to_owned(), v))
    .collect();
    let values = registry::apply(&Values::new(), &changes, &[]).unwrap();
    let v = Views::of(&values);
    let r = Reader::recording(&values);
    let look = Look::read(&r);
    assert_eq!(look.appearance, v.appearance);
    assert_eq!(look.state, v.state);
    assert_eq!(look.framing, v.window.framing);
    assert_eq!(look.text_scale, v.accessibility.text_scale);
    assert_eq!(look.reduced_motion, v.accessibility.reduced_motion);
    assert_eq!(look.apps, v.app_looks);
    assert_eq!(look.tune, v.tune);
    assert_eq!(
        look.mode(),
        (
            crate::resolve::values::Mode::Light,
            "state.appearance.daylight"
        )
    );
    assert_eq!(
        look.geometry(),
        design::geometry::Geometry {
            roundness: Roundness::Square,
            density: Density::Compact,
        }
    );
    // Every key it read belongs to one of its member views.
    let members: BTreeSet<&str> = each_view(&values)
        .into_iter()
        .filter(|(name, _, _)| {
            [
                "Appearance",
                "State",
                "Window",
                "Accessibility",
                "AppLooks",
                "Tune",
            ]
            .contains(name)
        })
        .flat_map(|(_, seen, _)| seen)
        .collect();
    let read: BTreeSet<&str> = r.seen().into_iter().collect();
    assert!(read.is_subset(&members), "{:?}", read.difference(&members));
    // Of `Accessibility`'s keys, only the two look keys.
    let accessibility: Vec<&str> = read
        .iter()
        .copied()
        .filter(|k| k.starts_with("accessibility."))
        .collect();
    assert_eq!(
        accessibility,
        ["accessibility.reduced_motion", "accessibility.text_scale"]
    );
    // On the wire (S7's look topic) in the registry's names, and back.
    let wire = serde_json::to_value(&look).unwrap();
    assert_eq!(wire["appearance"]["accent"], "auto");
    assert_eq!(wire["appearance"]["roundness"], "square");
    assert_eq!(wire["appearance"]["density"], "compact");
    assert_eq!(wire["tune"]["style.radius"], look.tune.0["style.radius"]);
    let back: Look = serde_json::from_value(wire).unwrap();
    assert_eq!(back, look);
}

#[test]
fn families_decode_by_member() {
    let changes = [
        ("displays.DP-2.scale", serde_json::json!(150)),
        ("displays.HDMI-A-1.enabled", false.into()),
        ("wallpaper.same_on_all", false.into()),
        ("wallpaper.image", "/srv/walls/a.png".into()),
        ("wallpaper.outputs.DP-2.image", "/srv/walls/b.png".into()),
        ("apps.term.mode", "light".into()),
        ("keymaps.dopus.nav.parent", serde_json::json!(["Ctrl+U"])),
        (
            "keymaps.comp.spawn.browser",
            serde_json::json!({"command": ["firefox"], "bindings": ["Super+B"]}),
        ),
        ("terminal.font.size", serde_json::json!(15.0)),
    ]
    .into_iter()
    .map(|(k, v)| (k.to_owned(), v))
    .collect();
    let values = registry::apply(&Values::new(), &changes, &[]).unwrap();
    let v = Views::of(&values);
    assert_eq!(v.displays.get("DP-2").scale, Some(150));
    assert!(!v.displays.get("HDMI-A-1").enabled);
    assert_eq!(v.wallpaper.image_for("DP-2"), Some("/srv/walls/b.png"));
    assert_eq!(v.wallpaper.image_for("eDP-1"), Some("/srv/walls/a.png"));
    assert_eq!(v.app_looks.0["term"].mode.as_deref(), Some("light"));
    assert_eq!(v.keymaps.app("dopus")["nav.parent"], ["Ctrl+U"]);
    assert!(
        !v.keymaps.apps.contains_key("comp"),
        "spawn entries are apart"
    );
    assert_eq!(v.keymaps.spawn["browser"].command, ["firefox"]);
    assert_eq!(v.app_domains.terminal.font.size, 15.0);
}
