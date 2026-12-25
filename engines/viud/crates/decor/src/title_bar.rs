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
        Some((true, _)) => "shown",
        Some((false, _)) => "hidden",
        None => "client",
    }
}

pub fn hidden(window: &Window) -> bool {
    resolved(window).is_some_and(|(show, _)| !show)
}

pub const NO_APP: (&str, &str) = (
    "This window has no app name",
    "omit remember to change this window only",
);

pub fn validate(
    window: &Window,
    remember: bool,
) -> Result<Option<String>, (&'static str, &'static str)> {
    if let Some(reason) = refusal(window) {
        return Err(reason);
    }
    if remember {
        return app(window).map(Some).ok_or(NO_APP);
    }
    Ok(None)
}

pub fn refusal(window: &Window) -> Option<(&'static str, &'static str)> {
    if !base::decorations_ssd() {
        Some((
            "Title bars are off for all windows",
            "the decorations_ssd preference is off (decoration.enabled in the comp snapshot); turn it on and reopen the window, it applies to windows opened afterwards",
        ))
    } else if !super::window::owns_frame(window) {
        Some((
            "This app draws its own title bar",
            "viud draws no title bar here, so it cannot hide or show one; if the app has a 'use system title bar' setting, turn it on and reopen the window. Super+drag still moves it.",
        ))
    } else {
        None
    }
}
