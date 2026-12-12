// SPDX-License-Identifier: MIT OR Apache-2.0
//! Frozen menu specimen for the existing chrome snapshot. Live menu choices
//! are tested separately; retiring choices must not re-pin chrome pixels.
use super::Fixture;
use toolkit::action::{Place, Registry};

pub const FTL: &str = "\
toolkit-theme-pro = Pro
toolkit-theme-studio = Studio
toolkit-theme-classic = Classic
toolkit-theme-breeze = Breeze
toolkit-theme-adwaita = Adwaita
toolkit-theme-mixos = MixViu
toolkit-style-plain = Plain style
toolkit-style-pro = Pro style
toolkit-style-studio = Studio style
toolkit-style-classic = Classic style
toolkit-style-breeze = Breeze style
toolkit-style-adwaita = Adwaita style
";

pub fn register(r: &mut Registry<Fixture>) {
    for (id, label, group) in [
        ("view.theme.ocean", "toolkit-theme-ocean", 0),
        ("view.theme.crimson", "toolkit-theme-crimson", 0),
        ("view.theme.stone", "toolkit-theme-stone", 0),
        ("view.theme.forest", "toolkit-theme-forest", 0),
        ("view.theme.sunset", "toolkit-theme-sunset", 0),
        ("view.theme.mono", "toolkit-theme-mono", 0),
        ("view.theme.pro", "toolkit-theme-pro", 1),
        ("view.theme.studio", "toolkit-theme-studio", 1),
        ("view.theme.classic", "toolkit-theme-classic", 1),
        ("view.theme.breeze", "toolkit-theme-breeze", 1),
        ("view.theme.adwaita", "toolkit-theme-adwaita", 1),
        ("view.theme.mixos", "toolkit-theme-mixos", 1),
        ("view.theme.session", "toolkit-theme-session", 2),
        ("view.mode.light", "toolkit-mode-light", 3),
        ("view.mode.dark", "toolkit-mode-dark", 3),
        ("view.mode.session", "toolkit-mode-session", 3),
        ("view.style.own", "toolkit-style-own", 4),
        ("view.style.plain", "toolkit-style-plain", 4),
        ("view.style.pro", "toolkit-style-pro", 4),
        ("view.style.studio", "toolkit-style-studio", 4),
        ("view.style.classic", "toolkit-style-classic", 4),
        ("view.style.breeze", "toolkit-style-breeze", 4),
        ("view.style.adwaita", "toolkit-style-adwaita", 4),
        ("view.style.session", "toolkit-style-session", 4),
        ("view.decorations.auto", "toolkit-decorations-auto", 5),
        ("view.decorations.csd", "toolkit-decorations-csd", 5),
        ("view.decorations.ssd", "toolkit-decorations-ssd", 5),
        ("view.captions.auto", "toolkit-captions-auto", 5),
        ("view.captions.left", "toolkit-captions-left", 5),
        ("view.captions.center", "toolkit-captions-center", 5),
        ("view.captions.right", "toolkit-captions-right", 5),
    ] {
        r.add_choice(
            Place {
                id,
                label,
                group,
                menu: Some("menu-view"),
                submenu: Some("toolkit-theme"),
            },
            |_| {},
            move |_| {
                matches!(
                    id,
                    "view.theme.forest"
                        | "view.mode.session"
                        | "view.style.session"
                        | "view.decorations.csd"
                        | "view.captions.auto"
                )
            },
        );
    }
}
