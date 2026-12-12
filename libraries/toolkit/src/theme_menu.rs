// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright 2026 Mark Constable <mc@mixos.dev>
//! The Theme menu every app can add ([`Registry::theme_menu`]): a "Theme"
//! submenu of choice commands that picks the window's scheme, mode
//! and framing directly, each group ticking its current entry.
//!
//! | group | rows | ids |
//! |---|---|---|
//! | hue schemes | Ocean, Crimson, Stone, Forest, Sunset, Mono | `view.theme.<scheme>` |
//! | | Session theme (the scheme follows the session) | `view.theme.session` |
//! | modes | Light, Dark, Session mode (follows the session) | `view.mode.light`, `view.mode.dark`, `view.mode.session` |
//! | framing | Automatic title bar, App title bar (CSD), System title bar (SSD), Style default captions, Captions left, centre and right | `view.decorations.auto`, `view.decorations.csd`, `view.decorations.ssd`, `view.captions.auto`, `view.captions.left`, `view.captions.center`, `view.captions.right` |
//!
//! The app keeps the [`Choice`], `None` on an axis following the session,
//! and installs [`crate::Theme::with_choice`] when it changes. The framing
//! group has no session row: with no choice on the axis, its defaults tick
//! (automatic title bar, style default captions). Labels come
//! from the toolkit's own catalogue.

use crate::action::{Place, Registry};
pub use crate::theme::Choice;
use design::{CaptionSide, Mode, RequestedDecorations as Decorations, Scheme};

/// The submenu's label key.
pub const SUBMENU: &str = "toolkit-theme";

/// The command id of choosing `scheme`.
pub const fn scheme_id(scheme: Scheme) -> &'static str {
    match scheme {
        Scheme::Ocean => "view.theme.ocean",
        Scheme::Crimson => "view.theme.crimson",
        Scheme::Stone => "view.theme.stone",
        Scheme::Forest => "view.theme.forest",
        Scheme::Sunset => "view.theme.sunset",
        Scheme::Mono => "view.theme.mono",
        _ => panic!("retired schemes have no menu commands"),
    }
}

const fn scheme_label(scheme: Scheme) -> &'static str {
    match scheme {
        Scheme::Ocean => "toolkit-theme-ocean",
        Scheme::Crimson => "toolkit-theme-crimson",
        Scheme::Stone => "toolkit-theme-stone",
        Scheme::Forest => "toolkit-theme-forest",
        Scheme::Sunset => "toolkit-theme-sunset",
        Scheme::Mono => "toolkit-theme-mono",
        _ => panic!("retired schemes have no menu labels"),
    }
}

/// The command id of choosing `mode`.
pub const fn mode_id(mode: Mode) -> &'static str {
    match mode {
        Mode::Light => "view.mode.light",
        Mode::Dark => "view.mode.dark",
    }
}

const fn mode_label(mode: Mode) -> &'static str {
    match mode {
        Mode::Light => "toolkit-mode-light",
        Mode::Dark => "toolkit-mode-dark",
    }
}

/// Following the session's scheme, and its mode.
pub const SESSION_SCHEME: &str = "view.theme.session";
pub const SESSION_MODE: &str = "view.mode.session";

/// The command id of choosing `decorations`.
pub const fn decorations_id(decorations: Decorations) -> &'static str {
    match decorations {
        Decorations::Auto => "view.decorations.auto",
        Decorations::Client => "view.decorations.csd",
        Decorations::Server => "view.decorations.ssd",
    }
}

const fn decorations_label(decorations: Decorations) -> &'static str {
    match decorations {
        Decorations::Auto => "toolkit-decorations-auto",
        Decorations::Client => "toolkit-decorations-csd",
        Decorations::Server => "toolkit-decorations-ssd",
    }
}

/// The command id of choosing the caption side.
pub const fn captions_id(side: CaptionSide) -> &'static str {
    match side {
        CaptionSide::Auto => "view.captions.auto",
        CaptionSide::Center => "view.captions.center",
        CaptionSide::Left => "view.captions.left",
        CaptionSide::Right => "view.captions.right",
    }
}

const fn captions_label(side: CaptionSide) -> &'static str {
    match side {
        CaptionSide::Auto => "toolkit-captions-auto",
        CaptionSide::Center => "toolkit-captions-center",
        CaptionSide::Left => "toolkit-captions-left",
        CaptionSide::Right => "toolkit-captions-right",
    }
}

impl<S: 'static> Registry<S> {
    /// Add the Theme submenu to `menu` (a Fluent menu key, usually View):
    /// `get` reads the app's choice, `set` stores one.
    pub fn theme_menu(
        &mut self,
        menu: &'static str,
        get: fn(&S) -> Choice,
        set: fn(&mut S, Choice),
    ) -> &mut Self {
        let place = |id, label, group| Place {
            id,
            label,
            menu: Some(menu),
            submenu: Some(SUBMENU),
            group,
        };
        let choose = move |s: &mut S, change: fn(&mut Choice)| {
            let mut choice = get(s);
            change(&mut choice);
            set(s, choice);
        };
        self.add_choice(
            Place {
                id: "view.mode",
                label: "toolkit-toggle-mode",
                menu: None,
                submenu: None,
                group: 0,
            },
            move |s| {
                let mut choice = get(s);
                let mode = choice.mode.unwrap_or_else(|| crate::Theme::load().mode());
                choice.mode = Some(if mode == Mode::Dark {
                    Mode::Light
                } else {
                    Mode::Dark
                });
                set(s, choice);
            },
            |_| false,
        );
        for scheme in Scheme::REVISION_ONE {
            self.add_choice(
                place(scheme_id(scheme), scheme_label(scheme), 0),
                move |s| {
                    let mut choice = get(s);
                    choice.scheme = Some(scheme);
                    set(s, choice);
                },
                move |s| get(s).scheme == Some(scheme),
            );
        }
        self.add_choice(
            place(SESSION_SCHEME, "toolkit-theme-session", 2),
            move |s| choose(s, |c| c.scheme = None),
            move |s| get(s).scheme.is_none(),
        );
        for mode in Mode::ALL {
            self.add_choice(
                place(mode_id(mode), mode_label(mode), 3),
                move |s| {
                    let mut choice = get(s);
                    choice.mode = Some(mode);
                    set(s, choice);
                },
                move |s| get(s).mode == Some(mode),
            );
        }
        self.add_choice(
            place(SESSION_MODE, "toolkit-mode-session", 3),
            move |s| choose(s, |c| c.mode = None),
            move |s| get(s).mode.is_none(),
        );
        for decorations in Decorations::ALL {
            self.add_choice(
                place(
                    decorations_id(decorations),
                    decorations_label(decorations),
                    5,
                ),
                move |s| {
                    let mut choice = get(s);
                    choice.decorations = Some(decorations);
                    set(s, choice);
                },
                move |s| get(s).decorations.unwrap_or_default() == decorations,
            );
        }
        for side in CaptionSide::ALL {
            self.add_choice(
                place(captions_id(side), captions_label(side), 5),
                move |s| {
                    let mut choice = get(s);
                    choice.captions = Some(side);
                    set(s, choice);
                },
                move |s| get(s).captions.unwrap_or_default() == side,
            );
        }
        self
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{action::Origin, strings::Strings};

    #[derive(Default)]
    struct App {
        choice: Choice,
    }

    fn registry() -> Registry<App> {
        let mut r = Registry::new();
        r.theme_menu(
            "menu-view",
            |a: &App| a.choice,
            |a, choice| a.choice = choice,
        );
        r
    }

    #[test]
    fn only_six_colours_modes_and_framing_are_selectable() {
        let r = registry();
        let strings = Strings::new("menu-view = View\n");
        let app = App::default();
        let described = r.describe(&app, &strings);
        let schemes: Vec<_> = described
            .iter()
            .filter(|d| d.id.starts_with("view.theme."))
            .map(|d| d.id)
            .collect();
        assert_eq!(
            schemes,
            [
                "view.theme.ocean",
                "view.theme.crimson",
                "view.theme.stone",
                "view.theme.forest",
                "view.theme.sunset",
                "view.theme.mono",
                SESSION_SCHEME,
            ]
        );
        assert!(!described.iter().any(|d| d.id.starts_with("view.style.")));
        for name in [
            "pro", "studio", "classic", "breeze", "adwaita", "plain", "mixos",
        ] {
            assert!(r.search(name, &app, &strings).is_empty(), "{name}");
            let mut app = App::default();
            for axis in ["theme", "style"] {
                assert!(
                    r.execute(&format!("view.{axis}.{name}"), &mut app, Origin::Bus)
                        .is_err()
                );
            }
        }
        let model = r.model(&egui::Context::default(), &app, &strings);
        let theme = model[0].entries[0].row().unwrap();
        let ticked: Vec<_> = theme
            .children
            .iter()
            .filter_map(|entry| entry.row())
            .filter(|row| row.checked == Some(true))
            .map(|row| row.label.as_str())
            .collect();
        assert_eq!(
            ticked,
            [
                "Session theme",
                "Session mode",
                "App title bar (CSD)",
                "Style default captions"
            ]
        );
    }

    #[test]
    fn choices_set_one_axis_and_session_rows_restore_the_session() {
        let r = registry();
        let mut app = App::default();
        for id in [
            "view.theme.forest",
            "view.mode.dark",
            "view.decorations.ssd",
            "view.captions.left",
        ] {
            r.execute(id, &mut app, Origin::Bus).unwrap();
        }
        assert_eq!(
            app.choice,
            Choice {
                scheme: Some(Scheme::Forest),
                mode: Some(Mode::Dark),
                decorations: Some(Decorations::Server),
                captions: Some(CaptionSide::Left),
                ..Choice::default()
            }
        );
        for id in [SESSION_SCHEME, SESSION_MODE] {
            r.execute(id, &mut app, Origin::Bus).unwrap();
        }
        assert_eq!(
            (app.choice.scheme, app.choice.mode, app.choice.style),
            (None, None, None)
        );
        assert_eq!(app.choice.decorations, Some(Decorations::Server));
        let strings = Strings::new("menu-view = View\n");
        let described = r.describe(&app, &strings);
        assert_eq!(
            described
                .iter()
                .find(|d| d.id == SESSION_SCHEME)
                .unwrap()
                .checked,
            Some(true)
        );
    }

    #[test]
    fn session_choices_preserve_a_custom_design() {
        let custom = design::EMBEDDED_DEFAULT_SOURCE.replacen(
            "\"chrome.shade.shadow\": { color_space: \"oklch\", l: 0.0, c: 0.0, h: 0.0, alpha: 0.2 }",
            "\"chrome.shade.shadow\": { color_space: \"oklch\", l: 0.0, c: 0.0, h: 0.0, alpha: 0.3 }", 1,
        );
        let session = crate::Theme::from_source("custom", &custom).unwrap();
        let r = registry();
        let mut app = App::default();
        for id in ["view.theme.forest", "view.mode.light"] {
            r.execute(id, &mut app, Origin::Bus).unwrap();
        }
        assert_ne!(
            session.with_choice(&app.choice).unwrap().dictionary(),
            session.dictionary()
        );
        for id in [SESSION_SCHEME, SESSION_MODE] {
            r.execute(id, &mut app, Origin::Bus).unwrap();
        }
        assert_eq!(
            session.with_choice(&app.choice).unwrap().dictionary(),
            session.dictionary()
        );
    }
}
