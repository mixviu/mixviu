// SPDX-License-Identifier: MIT OR Apache-2.0
use super::*;

#[test]
fn strength_none_preserves_every_unexempted_panel_pixel() {
    for scheme in [
        design::Scheme::Ocean,
        design::Scheme::Crimson,
        design::Scheme::Stone,
        design::Scheme::Forest,
        design::Scheme::Sunset,
        design::Scheme::Mono,
    ] {
        for mode in design::Mode::ALL {
            let theme = toolkit::Theme::for_context(design::DesignContext {
                scheme,
                mode,
                ..Default::default()
            });
            let roles = roles(&theme, 0.0).unwrap();
            for name in [
                "background",
                "raised",
                "foreground",
                "muted",
                "accent",
                "accent-soft",
                "warning",
                "danger",
                "success",
                "hover",
            ] {
                let expected = reference::legacy_colour(&theme, &format!("panel.{name}")).unwrap();
                assert_eq!(
                    linear(roles.panel(name).unwrap()),
                    expected,
                    "{scheme:?} {mode:?} {name}"
                );
            }
            // r6 explicitly exempts ordinary borders in addition to the four
            // selection roles. Their old values failed in all twelve rows.
            assert!(
                design::roles::ratio(
                    roles.values["surface"].colour,
                    roles.values["border"].colour
                ) >= 1.3
            );
        }
    }
}

#[test]
fn explicit_accent_still_colours_selection_until_s6() {
    for mode in design::Mode::ALL {
        let make = |name| {
            toolkit::Theme::for_context(design::DesignContext {
                scheme: design::Scheme::Adwaita,
                mode,
                accent: design::AccentChoice::from_name(name).unwrap(),
                ..Default::default()
            })
        };
        let blue = make("#3584e4");
        let red = make("#e43535");
        for name in [
            "panel.selected",
            "panel.selected-hover",
            "panel.selected-foreground",
        ] {
            assert_ne!(
                scene_colour(&blue, name),
                scene_colour(&red, name),
                "{mode:?} {name}"
            );
            assert!(scene_colour(&blue, name).is_some());
        }
    }
}

#[test]
fn every_scheme_keeps_resolvable_panel_aliases() {
    for scheme in design::Scheme::ALL {
        for mode in design::Mode::ALL {
            let theme = toolkit::Theme::for_context(design::DesignContext {
                scheme,
                mode,
                ..Default::default()
            });
            for name in [
                "background",
                "raised",
                "foreground",
                "muted",
                "border",
                "accent",
                "accent-soft",
                "hover",
                "selected",
                "selected-hover",
                "selected-foreground",
                "selected-border",
                "selected-hover-border",
                "link",
                "focus",
                "danger",
                "warning",
                "success",
            ] {
                assert!(
                    scene_colour(&theme, &format!("panel.{name}")).is_some(),
                    "{scheme:?} {mode:?} {name}"
                );
            }
        }
    }
}

const FURNITURE: &[&str] = &[
    include_str!("../../../../share/scenes/panel/scene.mix"),
    include_str!("../../../../share/scenes/topbar/scene.mix"),
    include_str!("../../../../share/scenes/toast/scene.mix"),
    include_str!("../../../../share/scenes/launcher/scene.mix"),
    include_str!("../../../../share/scenes/notes/scene.mix"),
    include_str!("../../../../share/scenes/network/scene.mix"),
    include_str!("../../../../share/scenes/volume/scene.mix"),
    include_str!("../../../../share/scenes/calendar/scene.mix"),
    include_str!("../../../../share/scenes/settings/scene.mix"),
    include_str!("../../../../share/scenes/workspace-rename/scene.mix"),
];

#[test]
fn furniture_colour_ports_and_expression_literals_are_semantic() {
    fn role(value: &Value) {
        let Some(value) = value.as_str() else { return };
        if value.starts_with("= ") {
            for quote in ['\'', '"'] {
                for literal in value.split(quote).skip(1).step_by(2) {
                    assert!(
                        literal.starts_with("panel.") || literal == "#00000000",
                        "{value}"
                    );
                }
            }
        } else {
            assert!(
                value.starts_with("panel.") || value == "#00000000",
                "{value}"
            );
        }
    }
    for source in FURNITURE {
        let doc = scene::parse(source).unwrap();
        assert_eq!(doc.nodes["root"].ports["background"], "panel.background");
        for node in doc.nodes.values() {
            for (port, value) in &node.ports {
                if [
                    "background",
                    "hover",
                    "color",
                    "border",
                    "fill_color",
                    "stroke",
                ]
                .contains(&port.as_str())
                {
                    role(value);
                }
            }
        }
        // Includes the initial models, not only static ports.
        for word in source.split('"').chain(source.split('\'')) {
            if word.starts_with('#') && word.chars().skip(1).all(|c| c.is_ascii_hexdigit()) {
                assert_eq!(word, "#00000000");
            }
        }
    }
    let models = include_str!("../../../../share/scenes/lib/models.mix");
    for word in models.split('"') {
        if word.starts_with('#') {
            assert_eq!(word, "#00000000");
        }
    }
}
