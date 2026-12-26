// SPDX-License-Identifier: MIT OR Apache-2.0

use std::cell::{Cell, RefCell};
use std::collections::BTreeSet;
use std::rc::Rc;

use model::environment::preference::base;
use policy::title_bar::{Choices, Source, resolve};
use smithay::desktop::Window;

thread_local! {
    static HIDDEN_APPS: RefCell<BTreeSet<String>> = RefCell::new(base::title_bar_hidden_apps());
    static NOTIFY: RefCell<Option<Rc<dyn Fn() -> bool>>> = RefCell::new(None);
    static NOTIFIED: Cell<bool> = const { Cell::new(false) };
}

pub fn install_notifier(notify: impl Fn() -> bool + 'static) {
    NOTIFY.replace(Some(Rc::new(notify)));
}

pub fn notify_hidden() {
    if !NOTIFIED.get()
        && NOTIFY.with_borrow(|notify| notify.as_ref().is_some_and(|notify| notify()))
    {
        NOTIFIED.set(true);
    }
}

pub fn app(window: &Window) -> Option<String> {
    super::window::app_id(window)
        .map(|app| config::app_id::canonical(&app))
        .filter(|app| !app.is_empty())
}

pub fn app_hidden(app: &str) -> bool {
    HIDDEN_APPS.with_borrow(|apps| apps.contains(app))
}

pub fn remember(app: &str, hide: bool) -> Result<(), String> {
    if app_hidden(app) != hide {
        let apps = base::remember_title_bar(app, hide)?;
        HIDDEN_APPS.with_borrow_mut(|current| *current = apps);
    }
    Ok(())
}

pub fn choices(window: &Window) -> Choices {
    window
        .user_data()
        .get::<Cell<Choices>>()
        .map_or_else(Choices::default, Cell::get)
}

pub fn set_person(window: &Window, show: bool) {
    let mut choice = choices(window);
    choice.person = Some(show);
    window
        .user_data()
        .get_or_insert(Cell::<Choices>::default)
        .set(choice);
}

pub fn resolved(window: &Window) -> Option<(bool, Source)> {
    if refusal(window).is_some() {
        return None;
    }
    let choices = choices(window);
    let app_hide = choices.person.is_none()
        && choices.rule.is_none()
        && app(window).is_some_and(|app| app_hidden(&app));
    resolve(true, choices, app_hide)
}

pub fn state(window: &Window) -> &'static str {
    match resolved(window) {
        Some((true, Source::App)) if !super::window::owns_frame(window) => "client",
        Some((true, _)) => "shown",
        Some((false, _)) => "hidden",
        None => "client",
    }
}

/// A snapshot explains a hidden bar. The placement menu uses refusal alone
/// because an explanation of a choice must not disable the reverse command.
pub fn reason(window: &Window) -> Option<&'static str> {
    match resolved(window) {
        Some((false, source)) => Some(source.name()),
        Some((true, _)) => None,
        None => refusal(window).map(|(reason, _)| reason),
    }
}

pub fn hidden(window: &Window) -> bool {
    resolved(window).is_some_and(|(show, _)| !show)
}

pub const NO_APP: (&str, &str) = (
    "This window has no app name",
    "omit remember to change this window only",
);

pub const APP_TOO_LONG: (&str, &str) = (
    "This app's name is too long to remember",
    "app names over 255 bytes are not remembered, to keep preferences small; omit remember to change this window only",
);

pub const TOO_MANY_APPS: (&str, &str) = (
    "Too many apps hide their title bar",
    "at most 256 apps are remembered, to keep preferences small; show the title bar again with remember on a window of an app you no longer hide, or omit remember to change this window only",
);

/// Why the per-app memory cannot take `app` (to hide when `hide`), if it cannot.
pub fn remember_refusal(app: Option<&str>, hide: bool) -> Option<(&'static str, &'static str)> {
    HIDDEN_APPS.with_borrow(|apps| remember_refusal_in(app, hide, apps))
}

fn remember_refusal_in(
    app: Option<&str>,
    hide: bool,
    apps: &BTreeSet<String>,
) -> Option<(&'static str, &'static str)> {
    let Some(app) = app else {
        return Some(NO_APP);
    };
    if app.len() > base::TITLE_BAR_APP_MAX_BYTES {
        Some(APP_TOO_LONG)
    } else if hide && !apps.contains(app) && apps.len() >= base::TITLE_BAR_HIDDEN_APPS_MAX {
        Some(TOO_MANY_APPS)
    } else {
        None
    }
}

pub fn validate(
    window: &Window,
    remember: bool,
    show: bool,
) -> Result<Option<String>, (&'static str, &'static str)> {
    if let Some(reason) = refusal(window) {
        return Err(reason);
    }
    if remember {
        let app = app(window);
        return match remember_refusal(app.as_deref(), !show) {
            Some(reason) => Err(reason),
            None => Ok(app),
        };
    }
    Ok(None)
}

pub fn refusal(window: &Window) -> Option<(&'static str, &'static str)> {
    if !base::decorations_ssd() {
        Some((
            "Title bars are off for all windows",
            "the decorations_ssd preference is off (decoration.enabled in the comp snapshot); turn it on and reopen the window, it applies to windows opened afterwards",
        ))
    } else if !super::window::owns_frame(window)
        && (window.toplevel().is_none() || super::window::app_menu_target(window).is_none())
    {
        Some((
            "This app draws its own title bar",
            "viud draws no title bar here, so it cannot hide or show one; if the app has a 'use system title bar' setting, turn it on and reopen the window. Super+drag still moves it.",
        ))
    } else {
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn app_memory_refuses_long_names_and_a_full_list_with_a_hint() {
        let long = "a".repeat(base::TITLE_BAR_APP_MAX_BYTES + 1);
        let none = BTreeSet::new();
        assert_eq!(remember_refusal_in(None, true, &none), Some(NO_APP));
        for hide in [true, false] {
            assert_eq!(
                remember_refusal_in(Some(&long), hide, &none),
                Some(APP_TOO_LONG)
            );
        }
        let edge = "a".repeat(base::TITLE_BAR_APP_MAX_BYTES);
        assert_eq!(remember_refusal_in(Some(&edge), true, &none), None);
        let full: BTreeSet<String> = (0..base::TITLE_BAR_HIDDEN_APPS_MAX)
            .map(|n| format!("app.{n}"))
            .collect();
        assert_eq!(
            remember_refusal_in(Some("new.app"), true, &full),
            Some(TOO_MANY_APPS)
        );
        // A full list still shows an app again, and re-hides one it holds.
        assert_eq!(remember_refusal_in(Some("app.7"), false, &full), None);
        assert_eq!(remember_refusal_in(Some("app.7"), true, &full), None);
        assert_eq!(remember_refusal_in(Some("new.app"), false, &full), None);
        assert!(TOO_MANY_APPS.1.contains("omit remember"));
        assert!(APP_TOO_LONG.1.contains("omit remember"));
    }
}
