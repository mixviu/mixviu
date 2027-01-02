// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright 2026 Mark Constable <mc@mixviu.ai>
//! Menu bars and their drop-down menus (chrome specification §3.3–3.6).
//!
//! The toolkit draws its menus itself rather than through egui's `MenuBar`,
//! because the specified behaviour needs things egui's menus do not do: one
//! highlight shared by pointer and keyboard, menus that open on press and
//! run an item on a press-drag-release, and hover switching between titles
//! that a resting pointer cannot undo.
//!
//! - [`Menu`], [`Entry`], [`Row`]: the model, built each frame (the command
//!   registry builds it from its commands, [`crate::action::Registry::menus`]).
//! - [`Nav`]: which menu is open and which row of each level is highlighted,
//!   with the keyboard rules of §3.6. Pure data, tested without egui.
//! - [`bar`]: draws the titles into the current row and each open level as a
//!   foreground area, and returns the command chosen this frame.
//!
//! Pointer rules: a press on a closed title opens its menu at once, and the
//! release that ends that press never counts as a click outside; releasing
//! over an enabled row (after a press-drag or a click) runs it; a press
//! outside every menu closes them; a click inside on anything but an enabled
//! row closes them too. While a menu is open, moving the pointer onto another
//! title opens that one instead, and moving onto a row highlights it.
//!
//! One menu bar per window: its state lives in the context under one id, so
//! [`is_open`] can hold back global shortcuts while a menu has the keyboard.

use crate::chrome::Chrome;
use crate::field;
use egui::emath::GuiRounding;
use egui::{
    Area, Color32, Context, Frame, Id, Key, Modifiers, Order, PointerButton, Pos2, Rect, Role,
    ScrollArea, Sense, Stroke, Ui, UiKind, Vec2, WidgetInfo, pos2, text::Galley, vec2,
};
use std::{borrow::Cow, sync::Arc};

/// Text equivalent of the painted submenu arrow.
pub const SUBMENU_ARROW: &str = "⏵";

/// The command-menu frame. egui's default radius is shared with other popups.
pub fn frame(ui: &Ui) -> Frame {
    Frame::menu(ui.style()).corner_radius(Chrome::of(ui.ctx()).style.menu_radius)
}

/// A command menu anchored to a button.
pub fn button_popup(ui: &Ui, response: &egui::Response) -> egui::Popup<'static> {
    egui::Popup::menu(response).frame(frame(ui))
}

/// Use the command-menu frame with egui's menu and submenu buttons.
pub fn button<'a, R>(
    ui: &mut Ui,
    label: impl egui::IntoAtoms<'a>,
    content: impl FnOnce(&mut Ui) -> R,
) -> egui::InnerResponse<Option<R>> {
    use egui::menu::{MenuButton, MenuConfig, SubMenuButton, is_in_menu, menu_style};

    let radius = Chrome::of(ui.ctx()).style.menu_radius;
    let config = MenuConfig::find(ui).style(move |style: &mut egui::Style| {
        menu_style(style);
        style.visuals.menu_corner_radius = egui::CornerRadius::same(radius);
    });
    let (response, inner) = if is_in_menu(ui) {
        SubMenuButton::new(label).config(config).ui(ui, content)
    } else {
        MenuButton::new(label).config(config).ui(ui, content)
    };
    egui::InnerResponse::new(inner.map(|inner| inner.inner), response)
}

/// The tick of a ticked choice row, in a gutter before the label (§3.5:
/// "✔" and a space; every label of a level with choices indents by it).
pub const TICK: &str = "✔";
const TICK_GUTTER: &str = "✔ ";

/// One line of a menu.
#[derive(Clone, Debug, PartialEq)]
pub enum Entry {
    Row(Row),
    /// A hairline between groups (§3.5).
    Separator,
}

impl Entry {
    pub fn row(&self) -> Option<&Row> {
        match self {
            Self::Row(row) => Some(row),
            Self::Separator => None,
        }
    }
}

/// A command row, or a row that opens a submenu.
#[derive(Clone, Debug, PartialEq)]
pub struct Row {
    /// The command run by this row; `None` for a submenu row.
    pub id: Option<Cow<'static, str>>,
    pub label: String,
    /// Already formatted for the platform ("Ctrl+Alt+Shift+O").
    pub shortcut: Option<String>,
    pub enabled: bool,
    /// A choice row's tick (§3.5, check rows): `Some(true)` ticked,
    /// `Some(false)` not; `None` for a row that is no choice.
    pub checked: Option<bool>,
    /// The submenu's entries; empty for a command row.
    pub children: Vec<Entry>,
}

impl Row {
    pub fn command(
        id: &'static str,
        label: impl Into<String>,
        shortcut: Option<String>,
        enabled: bool,
    ) -> Self {
        Self {
            id: Some(Cow::Borrowed(id)),
            label: label.into(),
            shortcut,
            enabled,
            checked: None,
            children: Vec::new(),
        }
    }

    /// A choice row, ticked when `checked`.
    pub fn choice(
        id: &'static str,
        label: impl Into<String>,
        shortcut: Option<String>,
        enabled: bool,
        checked: bool,
    ) -> Self {
        Self {
            checked: Some(checked),
            ..Self::command(id, label, shortcut, enabled)
        }
    }

    /// A submenu row: enabled when any of its children is (§3.5).
    pub fn submenu(label: impl Into<String>, children: Vec<Entry>) -> Self {
        let enabled = children.iter().filter_map(Entry::row).any(|r| r.enabled);
        Self {
            id: None,
            label: label.into(),
            shortcut: None,
            enabled,
            checked: None,
            children: tidy(children),
        }
    }

    pub fn is_submenu(&self) -> bool {
        !self.children.is_empty()
    }
}

/// A top-level menu.
#[derive(Clone, Debug, PartialEq)]
pub struct Menu {
    pub title: String,
    pub entries: Vec<Entry>,
}

/// `entries` with every separator that would come first, last or straight
/// after another removed (§3.5).
pub fn tidy(entries: Vec<Entry>) -> Vec<Entry> {
    let mut out: Vec<Entry> = Vec::with_capacity(entries.len());
    for entry in entries {
        if entry == Entry::Separator && matches!(out.last(), None | Some(Entry::Separator)) {
            continue;
        }
        out.push(entry);
    }
    if out.last() == Some(&Entry::Separator) {
        out.pop();
    }
    out
}

/// A search field at the top of one top-level menu (§3.5: Help).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Search {
    /// The index of the menu that carries it.
    pub menu: usize,
    pub hint: String,
    /// Shown, weak, when nothing matches.
    pub empty: String,
}

impl Search {
    /// Toolkit-localised menu search, shared by registry and data-authored bars.
    pub fn new(menu: usize) -> Self {
        Self {
            menu,
            hint: crate::strings::own("search-menus"),
            empty: crate::strings::own("no-matching-commands"),
        }
    }
}

/// The most results a search lists (§3.5).
pub const SEARCH_RESULTS: usize = 15;

/// Joins a result's menu path (§3.5).
pub const PATH_SEPARATOR: &str = " › ";

/// The command rows of `menus` matching `query` (case-insensitive), each
/// labelled with its menu path joined by [`PATH_SEPARATOR`], ranked: the
/// label starts with the query, then a word of it does, then the label
/// contains it, then the path does (§3.5). At most [`SEARCH_RESULTS`].
pub fn matching(menus: &[Menu], query: &str) -> Vec<Row> {
    let query = query.trim().to_lowercase();
    if query.is_empty() {
        return Vec::new();
    }
    fn walk<'a>(
        entries: &'a [Entry],
        path: &mut Vec<&'a str>,
        out: &mut Vec<(Vec<&'a str>, &'a Row)>,
    ) {
        for row in entries.iter().filter_map(Entry::row) {
            if row.is_submenu() {
                path.push(&row.label);
                walk(&row.children, path, out);
                path.pop();
            } else if row.id.is_some() {
                out.push((path.clone(), row));
            }
        }
    }
    let mut all = Vec::new();
    for menu in menus {
        walk(&menu.entries, &mut vec![menu.title.as_str()], &mut all);
    }
    let rank = |path: &[&str], row: &Row| {
        let label = row.label.to_lowercase();
        if label.starts_with(&query) {
            Some(0)
        } else if label
            .split_whitespace()
            .any(|word| word.starts_with(&query))
        {
            Some(1)
        } else if label.contains(&query) {
            Some(2)
        } else if path.join(PATH_SEPARATOR).to_lowercase().contains(&query) {
            Some(3)
        } else {
            None
        }
    };
    let mut ranked: Vec<(u8, String, &Row)> = all
        .into_iter()
        .filter_map(|(path, row)| {
            let rank = rank(&path, row)?;
            let mut shown = path.join(PATH_SEPARATOR);
            shown.push_str(PATH_SEPARATOR);
            shown.push_str(&row.label);
            Some((rank, shown, row))
        })
        .collect();
    // Stable: menu order within a rank.
    ranked.sort_by_key(|(rank, ..)| *rank);
    ranked
        .into_iter()
        .take(SEARCH_RESULTS)
        .map(|(_, shown, row)| Row {
            label: shown,
            ..row.clone()
        })
        .collect()
}

/// A navigation key (§3.6). Space acts as [`NavKey::Enter`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum NavKey {
    Up,
    Down,
    Home,
    End,
    Left,
    Right,
    Enter,
    Escape,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum NarrowForm {
    #[default]
    DrillIn,
    Accordion,
    Cascade,
}

impl NarrowForm {
    pub(crate) fn from_name(name: &str) -> Self {
        match name {
            "accordion" => Self::Accordion,
            "cascade" => Self::Cascade,
            _ => Self::DrillIn,
        }
    }
}

mod narrow;

// Layer passes identify foreign input directly. Native windows match
// winit's merged pointer events to the Wayland seat on each viewport.
#[derive(Clone, Copy, PartialEq, Eq)]
enum PointerOrigin {
    Personal,
    Other,
    Unknown,
}

fn pointer_origin(ctx: &Context) -> PointerOrigin {
    if crate::drive::input_request(ctx).is_some() {
        return PointerOrigin::Other;
    }
    let layer = crate::other_seat_input_id();
    let native = layer.with(ctx.viewport_id());
    ctx.data(|d| match d.get_temp(layer).or_else(|| d.get_temp(native)) {
        Some(true) => PointerOrigin::Other,
        Some(false) => PointerOrigin::Personal,
        None => PointerOrigin::Unknown,
    })
}

// Compare only the person's positions. egui's delta mixes seats and is
// zero both on entry and when another pointer leaves in the same pass.
fn hover_origin(ctx: &Context, id: Id, standalone: bool) -> Option<PointerOrigin> {
    use egui::Event::{PointerGone, PointerMoved};
    let (motion, gone) = ctx.input(|i| {
        let motion = i.events.iter().rposition(|e| matches!(e, PointerMoved(_)));
        let before = motion.map_or(i.events.as_slice(), |n| &i.events[..n]);
        let gone = before.contains(&PointerGone);
        (motion.and(i.pointer.interact_pos()), gone)
    });
    if gone {
        ctx.data_mut(|d| d.remove::<Option<Pos2>>(id));
    }
    let pos = motion?;
    let origin = pointer_origin(ctx);
    let ppp = ctx.pixels_per_point();
    let latest = ctx.pointer_latest_pos();
    match origin {
        PointerOrigin::Other => None,
        PointerOrigin::Unknown => {
            (standalone || ctx.input(|i| i.pointer.delta() != Vec2::ZERO)).then_some(origin)
        }
        PointerOrigin::Personal => ctx.data_mut(|d| {
            let last = d.get_temp_mut_or_default::<Option<Pos2>>(id);
            let moved = last.is_none_or(|p| p.distance(pos) * ppp >= 1.0);
            if moved || latest.is_none() {
                *last = latest;
            }
            moved.then_some(origin)
        }),
    }
}

/// What a navigation step did.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Outcome {
    /// The menus are still open (possibly a different one).
    Stay,
    /// The command was chosen; every menu is now closed.
    Run(Cow<'static, str>),
    /// Every menu is now closed.
    Closed,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct LevelState {
    /// A pointer may show the row without choosing it for a later key.
    preview: bool,
    /// One sizing discard per open level, consumed even if egui denies it.
    just_opened: bool,
}

impl LevelState {
    const NEW: Self = Self {
        preview: false,
        just_opened: true,
    };
}

/// The open menu and its highlight. Level 0 is the top-level menu; level
/// `n + 1` is the submenu of level `n`'s highlighted row, open while
/// `highlight` is longer than `n + 1`. `depth` is the level the keyboard
/// acts on: a submenu opened by hovering leaves it on the parent level.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Nav {
    open: Option<usize>,
    highlight: Vec<Option<usize>>,
    state: Vec<LevelState>,
    depth: usize,
    vertical_root: bool,
}

impl Nav {
    pub fn key_vertical(&mut self, key: NavKey, menus: &[Menu]) -> Outcome {
        self.vertical_root = true;
        match key {
            NavKey::Left if self.depth == 0 => Outcome::Stay,
            NavKey::Right
                if !self
                    .current(menus)
                    .is_some_and(|row| row.enabled && self.submenu(row, self.depth)) =>
            {
                Outcome::Stay
            }
            _ => self.key(key, menus),
        }
    }

    fn submenu(&self, row: &Row, level: usize) -> bool {
        row.is_submenu() || (self.vertical_root && level == 0 && row.id.is_none())
    }

    /// The open top-level menu.
    pub fn open_menu(&self) -> Option<usize> {
        self.open
    }

    /// The highlighted entry of each open level.
    pub fn highlight(&self) -> &[Option<usize>] {
        &self.highlight
    }

    /// The level the keyboard acts on.
    pub fn depth(&self) -> usize {
        self.depth
    }

    /// Open top-level menu `menu` with nothing highlighted. The highlight is
    /// per top-level menu: opening any menu starts it afresh.
    pub fn open(&mut self, menu: usize) {
        *self = Self {
            open: Some(menu),
            highlight: vec![None],
            state: vec![LevelState::NEW],
            depth: 0,
            vertical_root: self.vertical_root,
        };
    }

    pub fn close(&mut self) {
        *self = Self::default();
    }

    /// Drop whatever `menus` (rebuilt each frame) no longer has: an open
    /// menu past the end, a highlight on a row that is gone or disabled, a
    /// level whose parent row is no longer a submenu, and the levels below.
    pub fn validate(&mut self, menus: &[Menu]) {
        let Some(open) = self.open else { return };
        if open >= menus.len() {
            self.close();
            return;
        }
        for level in 0..self.highlight.len() {
            // (enabled, is a submenu) of the level's highlighted row.
            let lit = self.highlight[level]
                .and_then(|index| self.level(menus, level)?.get(index)?.row())
                .map(|r| (r.enabled, self.submenu(r, level)));
            if self.highlight[level].is_some() && !lit.is_some_and(|(enabled, _)| enabled) {
                self.highlight[level] = None;
            }
            if level + 1 < self.highlight.len() && lit != Some((true, true)) {
                self.highlight.truncate(level + 1);
                self.state.truncate(level + 1);
                break;
            }
        }
        self.depth = self.depth.min(self.highlight.len() - 1);
    }

    /// Close the submenus below level `level`.
    fn close_below(&mut self, level: usize) {
        self.highlight.truncate(level + 1);
        self.state.truncate(level + 1);
        self.depth = self.depth.min(level);
    }

    /// How many levels are showing.
    pub fn levels(&self) -> usize {
        if self.open.is_some() {
            self.highlight.len()
        } else {
            0
        }
    }

    /// The entries of open level `level`.
    pub fn level<'a>(&self, menus: &'a [Menu], level: usize) -> Option<&'a [Entry]> {
        let mut entries = menus.get(self.open?)?.entries.as_slice();
        for parent in 0..level {
            let row = entries.get((*self.highlight.get(parent)?)?)?.row()?;
            if !self.submenu(row, parent) {
                return None;
            }
            entries = &row.children;
        }
        Some(entries)
    }

    /// Whether level `level`'s highlighted row has its submenu showing.
    pub fn submenu_open(&self, level: usize) -> bool {
        self.highlight.len() > level + 1
    }

    fn current<'a>(&self, menus: &'a [Menu]) -> Option<&'a Row> {
        let entries = self.level(menus, self.depth)?;
        entries.get((*self.highlight.get(self.depth)?)?)?.row()
    }

    /// Apply `key` (§3.6).
    pub fn key(&mut self, key: NavKey, menus: &[Menu]) -> Outcome {
        let Some(open) = self.open else {
            return Outcome::Stay;
        };
        let count = menus.len().max(1);
        match key {
            NavKey::Down | NavKey::Up | NavKey::Home | NavKey::End => {
                let Some(entries) = self.level(menus, self.depth) else {
                    return Outcome::Stay;
                };
                let from = match key {
                    NavKey::Home | NavKey::End => None,
                    _ => self.highlight[self.depth],
                };
                let next = step(entries, from, matches!(key, NavKey::Down | NavKey::Home));
                self.highlight.truncate(self.depth + 1);
                self.state.truncate(self.depth + 1);
                self.highlight[self.depth] = next;
                self.state[self.depth].preview = false;
            }
            NavKey::Right => {
                if self
                    .current(menus)
                    .is_some_and(|row| row.enabled && self.submenu(row, self.depth))
                {
                    self.enter(menus);
                } else {
                    self.open((open + 1) % count);
                }
            }
            NavKey::Left => {
                if self.depth > 0 {
                    self.highlight.truncate(self.depth);
                    self.state.truncate(self.depth);
                    self.depth -= 1;
                } else {
                    self.open((open + count - 1) % count);
                }
            }
            NavKey::Enter if self.state[self.depth].preview => return Outcome::Stay,
            NavKey::Enter => match self.current(menus) {
                Some(row) if row.enabled && self.submenu(row, self.depth) => self.enter(menus),
                Some(Row {
                    id: Some(id),
                    enabled: true,
                    ..
                }) => {
                    let id = id.clone();
                    self.close();
                    return Outcome::Run(id);
                }
                _ => {}
            },
            NavKey::Escape => {
                self.close();
                return Outcome::Closed;
            }
        }
        Outcome::Stay
    }

    /// Open the highlighted row's submenu (or move into it, when hovering
    /// already opened it) and highlight its first enabled row.
    fn enter(&mut self, menus: &[Menu]) {
        self.highlight.truncate(self.depth + 1);
        self.depth += 1;
        self.highlight.push(None);
        self.state.resize(self.depth + 1, LevelState::NEW);
        let first = self
            .level(menus, self.depth)
            .and_then(|entries| step(entries, None, true));
        self.highlight[self.depth] = first;
        self.state[self.depth].preview = false;
    }

    // Expanding the person's current row leaves their choice intact on
    // return from the child. A different row needs its own confirmation.
    fn preview(&self, level: usize, index: usize, origin: PointerOrigin) -> bool {
        origin != PointerOrigin::Personal
            && (self.highlight[level] != Some(index) || self.state[level].preview)
    }

    /// The pointer moved onto entry `index` of level `level`: highlight it
    /// (a disabled row or a separator clears the level's highlight), close
    /// deeper levels, and show the row's submenu if it has one.
    pub fn hover(&mut self, level: usize, index: usize, menus: &[Menu]) {
        if level >= self.levels() {
            return;
        }
        self.state[level].preview = false;
        if self.highlight[level] == Some(index) && self.submenu_open(level) {
            self.depth = level;
            return;
        }
        let row = self
            .level(menus, level)
            .and_then(|entries| entries.get(index))
            .and_then(Entry::row);
        self.highlight.truncate(level + 1);
        self.state.truncate(level + 1);
        self.depth = level;
        match row {
            Some(row) if row.enabled => {
                self.highlight[level] = Some(index);
                if self.submenu(row, level) {
                    self.highlight.push(None);
                    self.state.push(LevelState::NEW);
                }
            }
            _ => self.highlight[level] = None,
        }
    }
}

/// The next (or previous) enabled row after `from`, wrapping; from nothing,
/// the first (or last).
fn step(entries: &[Entry], from: Option<usize>, forward: bool) -> Option<usize> {
    let n = entries.len();
    if n == 0 {
        return None;
    }
    let start = from.unwrap_or(if forward { n - 1 } else { 0 });
    (1..=n)
        .map(|k| {
            if forward {
                (start + k) % n
            } else {
                (start + n - k) % n
            }
        })
        .find(|&i| entries[i].row().is_some_and(|row| row.enabled))
}

/// The open menu as labels, for tests and for UI state over the Bus.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Current {
    /// The open top-level menu's title.
    pub menu: String,
    /// The highlighted row's label at each open level.
    pub path: Vec<Option<String>>,
    /// The level the keyboard acts on.
    pub depth: usize,
}

#[derive(Clone, Default)]
struct State {
    layer: Option<egui::LayerId>,
    panel_context: bool,
    nav: Nav,
    /// The current press began on a menu title (the opening press).
    title_press: bool,
    /// The current press began inside an open menu.
    inside_press: bool,
    /// The current press began on a level's scroll bar: its release
    /// neither runs a row nor closes the menus.
    scroll_press: bool,
    /// Each level's frame, last frame: lets the pointer travel diagonally
    /// to a submenu across other rows.
    frames: Vec<Rect>,
    current: Option<Current>,
    /// The search field's text, cleared each time its menu opens.
    query: String,
    /// The last popup's field and separator, independent of the result count.
    search_header: Option<SearchHeader>,
    /// The search menu just opened: give its field the keyboard once the
    /// pointer settles.
    focus_search: bool,
    /// What had the keyboard when the menus opened. It gets it back when they
    /// close, unless something else has taken it by then.
    opener: Option<Id>,
    /// The menus were open last frame, so `opener` is recorded.
    opened: bool,
    /// Keyboard events held back to the next frame: a navigation key typed
    /// after text in one frame, and the keys and text after it.
    deferred: Vec<egui::Event>,
    /// The menu those keys were typed in.
    deferred_menu: Option<usize>,
    /// The menus drawn last frame (the whole model, not a search view), for
    /// the drive commands that list, open and close them.
    menus: Vec<Menu>,
    compact: bool,
    vertical: bool,
    popup_anchor: Option<Rect>,
    /// A popup opened for the right side hangs left from its anchor.
    popup_right: bool,
    alt_down: bool,
    alt_used: bool,
    alt_gate: AltGate,
    search_active: bool,
    context: Option<(Id, Pos2, u64)>,
    context_rows: Vec<(Cow<'static, str>, Rect)>,
}

#[derive(Clone, Copy, Default, PartialEq, Eq)]
enum AltBlock {
    #[default]
    None,
    UntilRelease,
    /// The window has the focus, but not yet the modifiers held at that point.
    UntilFocusModifiers,
}

/// Whether Alt may start the bare-Alt gesture: not if it went down before the
/// window had the focus.
#[derive(Clone, Copy, Default)]
struct AltGate {
    block: AltBlock,
    /// The frame already followed: every bar of the window shares the gate.
    frame: Option<u64>,
}

impl AltGate {
    /// Follow a frame's focus and modifier events, in order. Returns whether
    /// a gesture begun before them is over.
    fn follow(&mut self, frame: u64, input: &egui::InputState) -> bool {
        if self.frame.replace(frame) == Some(frame) {
            return false;
        }
        let mut over = !input.focused;
        for event in &input.events {
            match event {
                egui::Event::WindowFocused(focused) => {
                    over = true;
                    self.block = if *focused {
                        AltBlock::UntilFocusModifiers
                    } else {
                        AltBlock::UntilRelease
                    };
                }
                egui::Event::ModifiersChanged(modifiers) if !modifiers.alt => {
                    // Alt goes up before the modifiers clear. Still down, it is
                    // the window losing the keyboard, not a tap.
                    over |= input.key_down(Key::AltLeft) || input.key_down(Key::AltRight);
                    self.block = AltBlock::None;
                }
                egui::Event::ModifiersChanged(_) if self.block == AltBlock::UntilFocusModifiers => {
                    self.block = AltBlock::UntilRelease;
                }
                _ => {}
            }
        }
        // The modifiers can come before the focus, or frames after it. Until
        // then, Alt not being held is no evidence that it is up.
        if !input.focused || (self.block == AltBlock::UntilFocusModifiers && input.modifiers.alt) {
            self.block = AltBlock::UntilRelease;
        }
        over
    }
}

fn state_id(ctx: &Context) -> Id {
    crate::window_id(ctx.viewport_id(), "toolkit.menu")
}

/// Whether a menu is open (and so has the keyboard) on `ctx`.
pub fn is_open(ctx: &Context) -> bool {
    let state_key = state_id(ctx);
    let viewport = ctx.viewport_id();
    let frame = ctx.cumulative_frame_nr();
    ctx.data(|d| d.get_temp::<bool>(crate::window_id(viewport, "toolkit.anchored-open")))
        .unwrap_or(false)
        || ctx
            .data(|d| d.get_temp::<State>(state_key))
            .is_some_and(|s| {
                s.nav.open.is_some()
                    && s.context
                        .is_none_or(|(_, _, seen)| frame.saturating_sub(seen) <= 1)
            })
}

/// A release or keyboard activation from an icon-anchored menu.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Pick {
    pub id: &'static str,
    pub edit: bool,
}

#[derive(Clone)]
struct AnchoredInput {
    id: Id,
    menus: Vec<Menu>,
    result: Option<Pick>,
    handled: bool,
    keyed: bool,
    frame: Rect,
    anchor: Rect,
}

#[derive(Clone, Default)]
struct TitleInput {
    bounds: Option<Rect>,
    enter: bool,
    close: bool,
}

/// Like the bar, dismiss on an outside press and leave the pointer event
/// available to the underlying control. This is deliberately not a modal.
fn outside_press(ctx: &Context, inside: impl Fn(Pos2) -> bool) -> bool {
    ctx.input(|i| {
        i.pointer.primary_pressed() && i.pointer.interact_pos().is_some_and(|pos| !inside(pos))
    })
}

pub(crate) fn open_title(ctx: &Context) {
    let id = crate::window_id(ctx.viewport_id(), "toolkit.anchored-title");
    ctx.data_mut(|d| d.insert_temp(id, TitleInput::default()));
}

pub(crate) fn title_bounds(ctx: &Context, bounds: Rect) {
    let id = crate::window_id(ctx.viewport_id(), "toolkit.anchored-title");
    let mut state = ctx
        .data(|d| d.get_temp::<TitleInput>(id))
        .unwrap_or_default();
    state.bounds = Some(bounds);
    ctx.data_mut(|d| d.insert_temp(id, state));
}

pub(crate) fn close_title(ctx: &Context) {
    let id = crate::window_id(ctx.viewport_id(), "toolkit.anchored-title");
    ctx.data_mut(|d| d.remove::<TitleInput>(id));
}

fn title_keyboard(ctx: &Context) -> bool {
    let id = crate::window_id(ctx.viewport_id(), "toolkit.anchored-title");
    let Some(mut state) = ctx.data(|d| d.get_temp::<TitleInput>(id)) else {
        return false;
    };
    state.enter |= ctx.input_mut(|i| i.consume_key(Modifiers::NONE, Key::Enter));
    state.close |= ctx.input_mut(|i| i.consume_key(Modifiers::NONE, Key::Escape));
    state.close |= state
        .bounds
        .is_some_and(|bounds| outside_press(ctx, |pos| bounds.contains(pos)));
    if state.close {
        anchored_open(ctx, false);
    }
    ctx.data_mut(|d| d.insert_temp(id, state));
    true
}

pub(crate) fn title_keys(ctx: &Context) -> (bool, bool) {
    title_keyboard(ctx);
    let id = crate::window_id(ctx.viewport_id(), "toolkit.anchored-title");
    let mut state = ctx
        .data(|d| d.get_temp::<TitleInput>(id))
        .unwrap_or_default();
    let keys = (state.enter, state.close);
    state.enter = false;
    state.close = false;
    ctx.data_mut(|d| d.insert_temp(id, state));
    keys
}

pub(crate) fn dismiss_anchored(ctx: &Context) {
    let id = crate::window_id(ctx.viewport_id(), "toolkit.anchored-input");
    if let Some(cache) = ctx.data(|d| d.get_temp::<AnchoredInput>(id)) {
        ctx.data_mut(|d| d.remove::<Nav>(cache.id));
    }
    ctx.data_mut(|d| d.remove::<AnchoredInput>(id));
    anchored_open(ctx, false);
}

fn take_keyboard(ctx: &Context) {
    let viewport = ctx.viewport_id();
    let input_id = crate::window_id(viewport, "toolkit.anchored-input");
    let title_id = crate::window_id(viewport, "toolkit.anchored-title");
    ctx.data_mut(|d| {
        if let Some(mut cache) = d.get_temp::<AnchoredInput>(input_id) {
            cache.handled = true;
            cache.result = None;
            d.insert_temp(cache.id, Nav::default());
            d.insert_temp(input_id, cache);
        }
        if let Some(mut title) = d.get_temp::<TitleInput>(title_id) {
            title.close = true;
            d.insert_temp(title_id, title);
        }
    });
    anchored_open(ctx, false);
}

/// Space belongs to the window menu, so its removal must not turn the
/// remaining modifier edges into the application menu's bare-Alt gesture.
pub(crate) fn window_menu_keyboard(ctx: &Context) {
    close(ctx);
    take_keyboard(ctx);
    cancel_alt_gesture(ctx);
}

pub(crate) fn cancel_alt_gesture(ctx: &Context) {
    let key = state_id(ctx);
    ctx.data_mut(|d| {
        let mut state: State = d.get_temp(key).unwrap_or_default();
        state.alt_down = false;
        state.alt_used = true;
        state.alt_gate.block = AltBlock::UntilRelease;
        d.insert_temp(key, state);
    });
}

/// Called by the title bar before application content gets its keys. The
/// anchored menu is painted by its owner later, but shares the bar's input
/// priority. In particular a focused app editor must never eat menu letters.
pub(crate) fn anchored_keyboard(ctx: &Context) {
    if title_keyboard(ctx) {
        return;
    }
    let viewport = ctx.viewport_id();
    let cache_id = crate::window_id(viewport, "toolkit.anchored-input");
    let Some(mut cache) = ctx.data(|d| d.get_temp::<AnchoredInput>(cache_id)) else {
        return;
    };
    let Some(mut nav) = ctx.data(|d| d.get_temp::<Nav>(cache.id)) else {
        return;
    };
    if nav.open_menu().is_none() {
        return;
    }
    let (result, keyed) =
        if outside_press(ctx, |p| cache.frame.contains(p) || cache.anchor.contains(p)) {
            nav.close();
            (None, false)
        } else {
            anchored_keys(ctx, &mut nav, &cache.menus)
        };
    anchored_open(ctx, nav.open_menu().is_some());
    cache.result = result;
    cache.keyed = keyed;
    cache.handled = true;
    ctx.data_mut(|d| {
        d.insert_temp(cache.id, nav);
        d.insert_temp(cache_id, cache);
    });
}

/// egui turns the frame's last arrow or Tab press into a focus move before the
/// frame begins. An arrow pressed while a menu is open belongs to the menu,
/// also one it has no use for; otherwise the focus wanders through the content
/// behind it. This follows the events in order and says whose the last was.
fn note_focus_key(event: &egui::Event, menu_open: bool, menus_arrow: &mut bool) {
    if let egui::Event::Key {
        key, pressed: true, ..
    } = event
    {
        match key {
            Key::ArrowUp | Key::ArrowDown | Key::ArrowLeft | Key::ArrowRight => {
                *menus_arrow = menu_open;
            }
            Key::Tab => *menus_arrow = false,
            _ => {}
        }
    }
}

fn keep_content_focus(ctx: &Context) {
    ctx.memory_mut(|m| m.move_focus(egui::FocusDirection::None));
}

fn anchored_keys(ctx: &Context, nav: &mut Nav, menus: &[Menu]) -> (Option<Pick>, bool) {
    let mut pick = None;
    let mut keyed = false;
    let mut menus_arrow = false;
    ctx.input_mut(|input| {
        input.events.retain(|event| {
            note_focus_key(event, nav.open_menu().is_some(), &mut menus_arrow);
            if nav.open_menu().is_none() {
                return true;
            }
            match event {
                egui::Event::Text(text) => {
                    if let Some(ch) = text.chars().next().filter(|c| c.is_alphabetic()) {
                        nav.jump(ch, menus);
                        keyed = true;
                    }
                    false
                }
                egui::Event::Key {
                    key,
                    pressed: true,
                    modifiers,
                    ..
                } if !modifiers.ctrl && !modifiers.alt && !modifiers.command => {
                    let key = match key {
                        Key::ArrowUp | Key::ArrowLeft if !modifiers.shift => NavKey::Up,
                        Key::ArrowDown | Key::ArrowRight if !modifiers.shift => NavKey::Down,
                        Key::Enter => {
                            pick = nav.activate(menus, modifiers.shift);
                            return false;
                        }
                        Key::Escape => NavKey::Escape,
                        _ => return true,
                    };
                    nav.key(key, menus);
                    keyed = true;
                    false
                }
                _ => true,
            }
        })
    });
    if menus_arrow {
        keep_content_focus(ctx);
    }
    (pick, keyed)
}

impl Nav {
    /// Jump forward, wrapping, to the next enabled title with this initial.
    pub fn jump(&mut self, letter: char, menus: &[Menu]) {
        let Some(entries) = self.level(menus, self.depth) else {
            return;
        };
        let count = entries.len();
        let from = self.highlight[self.depth]
            .filter(|_| !self.state[self.depth].preview)
            .unwrap_or(count.saturating_sub(1));
        let next = (1..=count).map(|n| (from + n) % count).find(|&i| {
            entries[i].row().is_some_and(|r| {
                r.enabled
                    && r.label
                        .to_lowercase()
                        .starts_with(letter.to_lowercase().to_string().as_str())
            })
        });
        if let Some(index) = next {
            self.hover(self.depth, index, menus);
        }
    }

    pub fn activate(&mut self, menus: &[Menu], edit: bool) -> Option<Pick> {
        match self.key(NavKey::Enter, menus) {
            Outcome::Run(Cow::Borrowed(id)) => Some(Pick { id, edit }),
            _ => None,
        }
    }
}

/// Share shortcut ownership with the menu bar, including a transient title field.
pub fn anchored_open(ctx: &Context, open: bool) {
    let viewport = ctx.viewport_id();
    ctx.data_mut(|d| d.insert_temp(crate::window_id(viewport, "toolkit.anchored-open"), open));
}

pub(crate) fn anchored_rect(anchor: Rect, outer: Vec2, bounds: Rect) -> Rect {
    let top = anchor.bottom().max(bounds.top());
    let size = outer.min(vec2(bounds.width(), (bounds.bottom() - top).max(0.0)));
    let left = if anchor.left() + size.x > bounds.right() {
        anchor.right() - size.x
    } else {
        anchor.left()
    };
    Rect::from_min_size(
        pos2(left.clamp(bounds.left(), bounds.right() - size.x), top),
        size,
    )
}

/// The same measured frame used by the drop-down and its inline title entry.
pub(crate) fn anchored_menu_rect(ui: &Ui, anchor: Rect, menu: &Menu) -> Rect {
    let chrome = Chrome::of(ui.ctx());
    let layout = Layout::new(ui, &chrome, &menu.entries, chrome.metrics.menu_min_width);
    anchored_content_rect(ui, anchor, layout.size)
}

fn anchored_content_rect(ui: &Ui, anchor: Rect, content: Vec2) -> Rect {
    let chrome = Chrome::of(ui.ctx());
    let margin = Frame::menu(ui.style()).total_margin().sum();
    let bounds = ui.ctx().content_rect().shrink(chrome.metrics.edge_gap);
    let mut outer = content + margin;
    if outer.y > (bounds.bottom() - anchor.bottom()).max(0.0) {
        outer.x += ui.spacing().scroll.allocated_width();
    }
    anchored_rect(anchor, outer, bounds)
}

/// A single-level menu below an arbitrary icon. Uses the bar's navigation,
/// layout, painting and scrolling; the caller owns its transient open flag.
pub fn anchored(
    ui: &mut Ui,
    id: Id,
    anchor: Rect,
    open: &mut bool,
    menu: Menu,
    tooltips: &[(&'static str, String)],
) -> Option<Pick> {
    let ctx = ui.ctx().clone();
    let viewport = ctx.viewport_id();
    let id = id.with(ctx.viewport_id());
    let mut nav: Nav = ctx.data(|d| d.get_temp(id)).unwrap_or_default();
    let cache_id = crate::window_id(viewport, "toolkit.anchored-input");
    // Read then remove: remove_temp needs Default, which AnchoredInput
    // (an egui Id plus menus) has no sensible value for.
    let prior = ctx.data_mut(|d| {
        let prior = d.get_temp::<AnchoredInput>(cache_id);
        d.remove::<AnchoredInput>(cache_id);
        prior
    });
    if let Some(prior) = &prior
        && prior.handled
        && nav.open_menu().is_none()
    {
        *open = false;
        anchored_open(&ctx, false);
        return prior.result;
    }
    let opening = *open && nav.open_menu().is_none();
    if !*open {
        nav.close();
        ctx.data_mut(|d| d.insert_temp(id, nav));
        anchored_open(&ctx, false);
        return None;
    }
    if opening {
        close(&ctx);
        nav.open(0);
    }
    let menus = [menu];
    nav.validate(&menus);
    let (mut pick, mut keyed) = anchored_keys(&ctx, &mut nav, &menus);
    keyed |= prior.as_ref().is_some_and(|p| p.keyed);
    let mut frame = Rect::NOTHING;
    if nav.open_menu().is_some() {
        let chrome = Chrome::of(&ctx);
        let layout = Layout::new(
            ui,
            &chrome,
            &menus[0].entries,
            chrome.metrics.menu_min_width,
        );
        let margin = Frame::menu(ui.style()).total_margin().sum();
        let rect = anchored_content_rect(ui, anchor, layout.size);
        ctx.data_mut(|d| {
            d.insert_temp(
                crate::window_id(viewport, "toolkit.anchored-tooltips"),
                tooltips.to_vec(),
            )
        });
        let shown = show_level(
            &ctx,
            &chrome,
            0,
            &menus[0].entries,
            &layout,
            rect,
            &mut nav,
            &menus,
            View {
                max_height: (rect.height() - margin.y).max(0.0),
                max_width: Some((rect.width() - margin.x).max(0.0)),
                hover: hover_origin(&ctx, id, false),
                keyed,
                ..Default::default()
            },
            None,
        );
        frame = shown.frame;
        ctx.data_mut(|d| {
            d.remove::<Vec<(&'static str, String)>>(crate::window_id(
                viewport,
                "toolkit.anchored-tooltips",
            ))
        });
        let (outside, released, secondary) = ctx.input(|i| {
            (
                !opening
                    && i.pointer.primary_pressed()
                    && i.pointer
                        .interact_pos()
                        .is_some_and(|p| !shown.frame.contains(p) && !anchor.contains(p)),
                i.pointer.button_released(PointerButton::Primary)
                    || i.pointer.button_released(PointerButton::Secondary),
                i.pointer.button_released(PointerButton::Secondary),
            )
        });
        if outside {
            nav.close();
        } else if ((released && !opening) || shown.activated.is_some())
            && let Some(index) = shown.activated.or(shown.under)
            && !ctx.input(|i| {
                i.pointer
                    .interact_pos()
                    .is_some_and(|p| shown.bar.is_some_and(|r| r.contains(p)))
            })
        {
            nav.hover(0, index, &menus);
            pick = nav.activate(&menus, secondary);
        }
    }
    *open = nav.open_menu().is_some();
    anchored_open(&ctx, *open);
    ctx.data_mut(|d| d.insert_temp(id, nav));
    ctx.data_mut(|d| {
        d.insert_temp(
            cache_id,
            AnchoredInput {
                id,
                menus: menus.to_vec(),
                result: None,
                handled: false,
                keyed: false,
                frame,
                anchor,
            },
        )
    });
    pick
}

/// The open menu and its highlight, as of the last frame.
pub fn current(ctx: &Context) -> Option<Current> {
    let state_key = state_id(ctx);
    ctx.data(|d| d.get_temp::<State>(state_key))
        .and_then(|s| s.current)
}

/// The open menu and its highlight as labels.
fn current_of(nav: &Nav, menus: &[Menu]) -> Option<Current> {
    nav.open.map(|m| Current {
        menu: menus[m].title.clone(),
        path: (0..nav.levels())
            .map(|level| {
                let index = nav.highlight().get(level).copied().flatten()?;
                nav.level(menus, level)?
                    .get(index)?
                    .row()
                    .map(|r| r.label.clone())
            })
            .collect(),
        depth: nav.depth,
    })
}

fn current_in_form(nav: &Nav, menus: &[Menu], vertical: bool) -> Option<Current> {
    let mut current = current_of(nav, menus)?;
    if vertical && let Some(Some(title)) = current.path.first() {
        current.menu = title.clone();
        current.path.remove(0);
        current.depth = current.depth.saturating_sub(1);
    }
    Some(current)
}

/// The menus drawn last frame: every title, row, shortcut, tick and
/// submenu, as the drive's `ui.menu.list` reports them.
pub fn model(ctx: &Context) -> Vec<Menu> {
    let state_key = state_id(ctx);
    ctx.data(|d| d.get_temp::<State>(state_key))
        .map(|s| s.menus)
        .unwrap_or_default()
}

/// The same menus, with their titles forming the first vertical level.
pub fn compact_model(menus: &[Menu]) -> Vec<Menu> {
    vec![Menu {
        title: crate::strings::own("window-menu"),
        entries: menus
            .iter()
            .map(|menu| {
                Entry::Row(Row {
                    enabled: true,
                    ..Row::submenu(menu.title.clone(), menu.entries.clone())
                })
            })
            .collect(),
    }]
}

pub fn form(ctx: &Context) -> serde_json::Value {
    let chrome = Chrome::of(ctx);
    let service = crate::drive::menu_service(ctx);
    serde_json::json!({
        "style": chrome.menu_style.name(),
        "side": chrome.menu_side.name(),
        "effective": effective(ctx).name(),
        "hosted": effective(ctx) == design::MenuStyle::Titlebar,
        "service": service,
    })
}

pub fn effective(ctx: &Context) -> design::MenuStyle {
    let chrome = Chrome::of(ctx);
    let style = chrome.menu_style.effective(chrome.decorations);
    if (style == design::MenuStyle::Bar && ctx.content_rect().width() < 640.0)
        || (style == design::MenuStyle::Titlebar
            && (!design::decorations::has_host() || crate::drive::menu_service(ctx).is_none()))
    {
        // The existing compact menu keeps every command reachable when a
        // full menu row would overlap the title-bar controls in a small tile.
        design::MenuStyle::Button
    } else {
        style
    }
}

/// Open at the top of the content, independent of the selected menu form.
pub fn popup(ctx: &Context, side: Option<design::MenuSide>, x: Option<f32>) -> Result<(), String> {
    let state_key = state_id(ctx);
    let mut st: State = ctx.data(|d| d.get_temp(state_key)).unwrap_or_default();
    if st.menus.is_empty() {
        return Err("this window has no menus".into());
    }
    take_keyboard(ctx);
    let bounds = ctx.content_rect();
    let side = side.unwrap_or(Chrome::of(ctx).menu_side);
    let x = x
        .unwrap_or(match side {
            design::MenuSide::Left => bounds.left(),
            design::MenuSide::Center => bounds.center().x,
            design::MenuSide::Right => bounds.right(),
        })
        .clamp(bounds.left(), bounds.right());
    st.popup_anchor = Some(Rect::from_min_max(
        pos2(x, bounds.top()),
        pos2(x, bounds.top()),
    ));
    st.popup_right = side == design::MenuSide::Right;
    st.vertical = true;
    st.nav.vertical_root = true;
    st.nav.open(0);
    st.query.clear();
    st.current = current_in_form(&st.nav, &compact_model(&st.menus), true);
    ctx.data_mut(|d| d.insert_temp(state_key, st));
    ctx.request_repaint();
    Ok(())
}

/// Toggle the compact native menu from an embedding frame's menu button.
pub fn toggle(ctx: &Context) {
    let state_key = state_id(ctx);
    let mut st: State = ctx.data(|d| d.get_temp(state_key)).unwrap_or_default();
    st.popup_anchor = None;
    st.vertical = true;
    st.nav.vertical_root = true;
    if st.nav.open_menu().is_some() {
        st.nav.close();
    } else {
        st.nav.open(0);
        take_keyboard(ctx);
    }
    st.title_press = true;
    ctx.data_mut(|d| d.insert_temp(state_key, st));
    ctx.request_repaint();
}

/// Whether two labels name the same menu or row: case and a trailing
/// ellipsis aside.
fn same_label(a: &str, b: &str) -> bool {
    let plain = |s: &str| s.trim().trim_end_matches(['…', '.']).trim().to_lowercase();
    plain(a) == plain(b)
}

/// The entry of `entries` labelled `label`: an exact label first, so `New`
/// and `New…` side by side stay distinct; else the lenient [`same_label`].
fn find_label(entries: &[Entry], label: &str) -> Option<usize> {
    let row = |e: &Entry| e.row().map(|r| r.label.clone());
    entries
        .iter()
        .position(|e| row(e).as_deref() == Some(label))
        .or_else(|| {
            entries
                .iter()
                .position(|e| row(e).is_some_and(|l| same_label(&l, label)))
        })
}

/// Open the menu `path` names: a top-level title, then the label of a row
/// at each level below it. A submenu row opens its submenu; the last row
/// named is highlighted, and the keyboard acts on the deepest open level.
/// Answers what is open, as [`current`] will report it.
///
/// # Errors
/// An empty path, a title or label no menu has, a disabled row, or a row
/// before the last that opens no submenu.
pub fn open_path(ctx: &Context, path: &[String]) -> Result<Current, String> {
    let state_key = state_id(ctx);
    let mut st: State = ctx.data(|d| d.get_temp(state_key)).unwrap_or_default();
    let vertical = st.compact || st.popup_anchor.is_some();
    let menus = if vertical {
        compact_model(&st.menus)
    } else {
        st.menus.clone()
    };
    let (title, rows) = path.split_first().ok_or("the path names no menu")?;
    let menu = st
        .menus
        .iter()
        .position(|m| m.title == *title)
        .or_else(|| st.menus.iter().position(|m| same_label(&m.title, title)))
        .ok_or_else(|| format!("no menu {title:?}"))?;
    // A search typed into an open menu would show results, not the rows
    // named here: opening by path starts without one, as a click does.
    st.query.clear();
    st.nav.vertical_root = vertical;
    st.nav.open(if vertical { 0 } else { menu });
    st.vertical = vertical;
    if vertical {
        st.nav.hover(0, menu, &menus);
    }
    for (index_in_path, label) in rows.iter().enumerate() {
        let level = index_in_path + usize::from(vertical);
        let entries = st
            .nav
            .level(&menus, level)
            .ok_or_else(|| format!("{label:?}: no submenu is open above it"))?;
        let index = find_label(entries, label).ok_or_else(|| format!("no row {label:?}"))?;
        let row = entries[index].row().expect("a row");
        if !row.enabled {
            return Err(format!("{label:?} is disabled"));
        }
        if index_in_path + 1 < rows.len() && !row.is_submenu() {
            return Err(format!("{label:?} opens no submenu"));
        }
        st.nav.hover(level, index, &menus);
    }
    st.nav.depth = st.nav.levels().saturating_sub(1);
    let current = current_in_form(&st.nav, &menus, vertical).expect("a menu is open");
    st.current = Some(current.clone());
    take_keyboard(ctx);
    ctx.data_mut(|d| d.insert_temp(state_key, st));
    ctx.request_repaint();
    Ok(current)
}

/// Close every open menu. Answers whether one was open.
pub fn close(ctx: &Context) -> bool {
    let state_key = state_id(ctx);
    let mut st: State = ctx.data(|d| d.get_temp(state_key)).unwrap_or_default();
    let was = st.nav.open.is_some();
    st.nav.close();
    st.current = None;
    st.context = None;
    st.popup_anchor = None;
    st.vertical = st.compact;
    ctx.data_mut(|d| d.insert_temp(state_key, st));
    ctx.request_repaint();
    was
}

const KEYS: [(Key, NavKey); 9] = [
    (Key::ArrowDown, NavKey::Down),
    (Key::ArrowUp, NavKey::Up),
    (Key::Home, NavKey::Home),
    (Key::End, NavKey::End),
    (Key::ArrowLeft, NavKey::Left),
    (Key::ArrowRight, NavKey::Right),
    (Key::Enter, NavKey::Enter),
    (Key::Space, NavKey::Enter),
    (Key::Escape, NavKey::Escape),
];

/// Draw `menus` as a menu bar into the current (left-to-right) row of `ui`
/// and any open menu above everything, and return the command chosen this
/// frame. Titles are packed edge to edge (§3.3).
pub fn bar(ui: &mut Ui, menus: &[Menu]) -> Option<&'static str> {
    bar_with(ui, menus, None)
}

/// Whether `event` edits the search field's text.
fn edits_text(event: &egui::Event) -> bool {
    match event {
        egui::Event::Text(_)
        | egui::Event::Paste(_)
        | egui::Event::PasteImage(_)
        | egui::Event::Cut
        | egui::Event::Ime(_) => true,
        egui::Event::Key {
            key, pressed: true, ..
        } => matches!(key, Key::Backspace | Key::Delete),
        _ => false,
    }
}

/// Keyboard and text input that a menu must take before a focused field.
pub fn keyboard_event(event: &egui::Event) -> bool {
    matches!(
        event,
        egui::Event::Key { .. }
            | egui::Event::Text(_)
            | egui::Event::Paste(_)
            | egui::Event::PasteImage(_)
            | egui::Event::Cut
            | egui::Event::Copy
            | egui::Event::Ime(_)
    )
}

/// The results are built from the query before this frame's typing reaches
/// it, so a navigation key after typing in the same frame would act on the
/// old results: take it, and the keyboard events after it, out of this
/// frame to replay first in the next, when the query includes the typing.
/// Pointer and wheel events stay: egui has already applied them this frame.
fn defer_after_typing(ui: &mut Ui) -> Vec<egui::Event> {
    ui.input_mut(|i| {
        let mut typed = false;
        let cut = i.events.iter().position(|event| {
            let navigation = matches!(
                event,
                egui::Event::Key {
                    key: Key::Enter | Key::ArrowUp | Key::ArrowDown,
                    pressed: true,
                    ..
                }
            );
            if navigation && typed {
                return true;
            }
            typed |= edits_text(event);
            false
        });
        let Some(at) = cut else { return Vec::new() };
        let tail = i.events.split_off(at);
        let (deferred, kept): (Vec<_>, Vec<_>) = tail.into_iter().partition(keyboard_event);
        i.events.extend(kept);
        deferred
    })
}

/// The id of the search field (§3.5), for focus and tests.
pub fn search_field_id() -> Id {
    crate::window_id(egui::ViewportId::ROOT, "toolkit.menu").with("search")
}

/// [`bar`] with a search field at the top of one menu (§3.5). While the
/// field has the keyboard, typing, Space, Left and Right edit the query;
/// Up and Down move the highlight over the results; Enter runs the
/// highlighted result, else the first enabled one; Escape closes. A click
/// inside that menu never closes it.
pub fn bar_with(ui: &mut Ui, menus: &[Menu], search: Option<&Search>) -> Option<&'static str> {
    bar_picked(ui, menus, search).map(|(id, _)| id)
}

/// [`bar_with`], also saying whether the command was picked from the
/// search results (true) or from a menu (false).
pub fn bar_picked(
    ui: &mut Ui,
    menus: &[Menu],
    search: Option<&Search>,
) -> Option<(&'static str, bool)> {
    render_picked(ui, menus, search, None, None).and_then(static_pick)
}

fn static_pick((id, searched): (Cow<'static, str>, bool)) -> Option<(&'static str, bool)> {
    match id {
        Cow::Borrowed(id) => Some((id, searched)),
        Cow::Owned(_) => None,
    }
}

/// The same native menu/input/drive path for data-authored command identities.
/// Owned ids live with the bounded menu model; no strings are leaked or interned.
pub fn data_picked(ui: &mut Ui, menus: &[Menu], search: Option<&Search>) -> Option<String> {
    render_picked(ui, menus, search, None, None).map(|(id, _)| id.into_owned())
}

/// Data-authored counterpart of the native compact form.
pub fn data_compact_picked(
    ui: &mut Ui,
    menus: &[Menu],
    search: Option<&Search>,
    anchor: Rect,
) -> Option<String> {
    render_picked(ui, menus, search, Some(anchor), None).map(|(id, _)| id.into_owned())
}

/// Data-owned commands with the same palette-origin bit as the static API.
pub fn data_picked_with_origin(
    ui: &mut Ui,
    menus: &[Menu],
    search: Option<&Search>,
    anchor: Option<Rect>,
) -> Option<(String, bool)> {
    render_picked(ui, menus, search, anchor, None).map(|(id, palette)| (id.into_owned(), palette))
}

/// Draw the nested vertical form from a button, or a content-edge anchor.
pub fn compact_picked(
    ui: &mut Ui,
    menus: &[Menu],
    search: Option<&Search>,
    anchor: Rect,
) -> Option<(&'static str, bool)> {
    render_picked(ui, menus, search, Some(anchor), None).and_then(static_pick)
}

/// Draw a context menu for a widget. The opening click never activates a row.
pub fn context(
    ui: &mut Ui,
    response: &egui::Response,
    entries: &[Entry],
) -> Option<Cow<'static, str>> {
    let opening = response
        .secondary_clicked()
        .then(|| response.interact_pointer_pos())
        .flatten();
    context_over(ui, response.id, opening, entries)
}

/// The same menu, with a tooltip on the rows named by command id. Use it to
/// say why a row is disabled.
pub fn context_with_tooltips(
    ui: &mut Ui,
    response: &egui::Response,
    entries: &[Entry],
    tooltips: &[(&'static str, String)],
) -> Option<Cow<'static, str>> {
    with_tooltips(ui, tooltips, |ui| context(ui, response, entries))
}

/// Attach the same disabled-row hints to a standalone menu.
pub fn with_tooltips<T>(
    ui: &mut Ui,
    tooltips: &[(&'static str, String)],
    draw: impl FnOnce(&mut Ui) -> T,
) -> T {
    let ctx = ui.ctx().clone();
    let key = crate::window_id(ctx.viewport_id(), "toolkit.anchored-tooltips");
    ctx.data_mut(|d| d.insert_temp(key, tooltips.to_vec()));
    let picked = draw(ui);
    ctx.data_mut(|d| d.remove::<Vec<(&'static str, String)>>(key));
    picked
}

/// Draw a context menu for a named surface or region. Pass the local pointer
/// position on the opening frame and call again while the owner is present.
pub fn context_over(
    ui: &mut Ui,
    id: Id,
    opening: Option<Pos2>,
    entries: &[Entry],
) -> Option<Cow<'static, str>> {
    let ctx = ui.ctx().clone();
    let state_key = state_id(&ctx);
    let frame = ctx.cumulative_frame_nr();
    let anchor = if let Some(point) = opening.filter(|_| !entries.is_empty()) {
        point
    } else {
        let (owner, point, seen) = ctx.data(|d| d.get_temp::<State>(state_key)?.context)?;
        if owner != id || frame.saturating_sub(seen) > 1 {
            return None;
        }
        point
    };
    let menu = Menu {
        title: String::new(),
        entries: entries.to_vec(),
    };
    let picked = context_at(ui, &menu, anchor, opening.is_some());
    ctx.data_mut(|d| {
        if let Some(mut state) = d.get_temp::<State>(state_key) {
            state.context = state.nav.open.is_some().then_some((id, anchor, frame));
            d.insert_temp(state_key, state);
        }
    });
    picked
}

/// Visible command geometry for drive and hit inspection.
pub fn context_rows(ctx: &Context, owner: Id) -> Vec<(Cow<'static, str>, Rect)> {
    let key = state_id(ctx);
    ctx.data(|d| d.get_temp::<State>(key))
        .filter(|state| state.context.is_some_and(|(id, _, _)| id == owner))
        .map_or_else(Vec::new, |state| state.context_rows)
}

pub fn context_is_open(ctx: &Context, owner: Id) -> bool {
    let key = state_id(ctx);
    let frame = ctx.cumulative_frame_nr();
    ctx.data(|d| d.get_temp::<State>(key))
        .and_then(|state| state.context)
        .is_some_and(|(id, _, seen)| id == owner && frame.saturating_sub(seen) <= 1)
}

/// Draw an externally triggered context menu in viewport coordinates.
pub fn context_at(
    ui: &mut Ui,
    menu: &Menu,
    anchor: Pos2,
    opening: bool,
) -> Option<Cow<'static, str>> {
    draw_context(ui, menu, anchor, opening, false)
}

/// Panel menus have no adjacent titles. Escape backs out one level.
pub fn panel_context_at(
    ui: &mut Ui,
    menu: &Menu,
    anchor: Pos2,
    opening: bool,
) -> Option<Cow<'static, str>> {
    draw_context(ui, menu, anchor, opening, true)
}

fn draw_context(
    ui: &mut Ui,
    menu: &Menu,
    anchor: Pos2,
    opening: bool,
    panel_context: bool,
) -> Option<Cow<'static, str>> {
    let ctx = ui.ctx().clone();
    let state_key = state_id(&ctx);
    if opening {
        take_keyboard(&ctx);
        let mut state = State {
            layer: Some(ui.layer_id()),
            panel_context,
            ..Default::default()
        };
        state.nav.open(0);
        ctx.data_mut(|data| {
            data.remove::<Option<Pos2>>(state_key);
            data.insert_temp(state_key, state);
        });
    } else {
        let events = ctx.data_mut(|data| {
            let state = data.get_temp_mut_or_default::<State>(state_key);
            std::mem::take(&mut state.deferred)
        });
        ctx.input_mut(|input| input.events.splice(..0, events).for_each(drop));
    }
    render_picked(ui, std::slice::from_ref(menu), None, None, Some(anchor)).map(|(id, _)| id)
}

/// Keep context-menu navigation ahead of an editor or field drawn before it.
pub(crate) fn context_keyboard(ctx: &Context) {
    let key = state_id(ctx);
    let frame = ctx.cumulative_frame_nr();
    let Some(mut state) = ctx.data(|data| data.get_temp::<State>(key)) else {
        return;
    };
    if state
        .context
        .is_none_or(|(_, _, seen)| frame.saturating_sub(seen) > 1)
    {
        return;
    }
    ctx.input_mut(|input| {
        input.events.retain(|event| {
            let owned = match event {
                egui::Event::Text(_) => true,
                egui::Event::Key { key, modifiers, .. } => {
                    modifiers.matches_logically(Modifiers::NONE)
                        && KEYS.iter().any(|(k, _)| k == key)
                }
                _ => false,
            };
            if owned {
                state.deferred.push(event.clone());
            }
            !owned
        })
    });
    ctx.data_mut(|data| data.insert_temp(key, state));
}

// Adapted from craft-libs crates/ui-contract/src/contract/overlay/placement.rs @60f7753d93f0093503759d4dd3900073106fa601
// Copyright (c) 2026 ArtCraft Team and the craft-libs contributors (MIT OR Apache-2.0)
fn context_origin(point: Pos2, size: Vec2, bounds: Rect) -> Pos2 {
    fn axis(point: f32, size: f32, min: f32, max: f32) -> f32 {
        let opposite = point - size;
        let start = if point + size <= max || opposite < min {
            point
        } else {
            opposite
        };
        start.clamp(min, (max - size).max(min))
    }
    pos2(
        axis(point.x, size.x, bounds.left(), bounds.right()),
        axis(point.y, size.y, bounds.top(), bounds.bottom()),
    )
}

#[test]
fn pointer_menu_starts_at_click_or_flips_across_it() {
    let screen = Rect::from_min_size(pos2(10.0, 20.0), vec2(300.0, 240.0));
    let size = vec2(120.0, 80.0);
    assert_eq!(
        context_origin(pos2(50.0, 40.0), size, screen),
        pos2(50.0, 40.0)
    );
    assert_eq!(
        context_origin(pos2(300.0, 250.0), size, screen),
        pos2(180.0, 170.0)
    );
    assert_eq!(
        context_origin(pos2(150.0, 130.0), screen.size(), screen),
        screen.min
    );
}

pub(crate) fn window_commands(
    ui: &Ui,
    labels: Vec<String>,
    selected: &mut usize,
) -> (Rect, Option<usize>) {
    let ctx = ui.ctx();
    let chrome = Chrome::of(ctx);
    let menus = [Menu {
        title: String::new(),
        entries: labels
            .into_iter()
            .map(|label| Entry::Row(Row::command("window", label, None, true)))
            .collect(),
    }];
    let mut nav = Nav::default();
    nav.open(0);
    nav.state[0].just_opened = false;
    nav.highlight[0] = Some(*selected);
    let layout = Layout::new(
        ui,
        &chrome,
        &menus[0].entries,
        chrome.metrics.menu_min_width,
    );
    let origin = ctx.content_rect().left_top()
        + vec2(
            chrome.metrics.menu_title_padding.x,
            chrome.metrics.title_bar_height,
        );
    let rect = anchored_content_rect(ui, Rect::from_min_size(origin, Vec2::ZERO), layout.size);
    let content = (rect.size() - Frame::menu(ui.style()).total_margin().sum()).max(Vec2::ZERO);
    let shown = show_level(
        ctx,
        &chrome,
        0,
        &menus[0].entries,
        &layout,
        rect,
        &mut nav,
        &menus,
        View {
            scroll_strips: true,
            max_height: content.y,
            max_width: Some(content.x),
            hover: hover_origin(ctx, state_id(ctx).with("window-commands"), false),
            keyed: true,
            deeper: None,
        },
        None,
    );
    if !nav.state[0].preview {
        *selected = nav.highlight[0].unwrap_or(*selected);
    }
    let picked = shown.activated.or_else(|| {
        shown
            .under
            .filter(|_| ctx.input(|i| i.pointer.primary_clicked()))
    });
    (shown.frame, picked)
}

/// Number of menu levels painted in the last pass.
pub fn painted_levels(ctx: &Context) -> usize {
    let key = state_id(ctx);
    ctx.data(|data| data.get_temp::<State>(key))
        .map_or(0, |state| state.frames.len())
}

fn render_picked(
    ui: &mut Ui,
    menus: &[Menu],
    search: Option<&Search>,
    anchor: Option<Rect>,
    standalone: Option<Pos2>,
) -> Option<(Cow<'static, str>, bool)> {
    let ctx = ui.ctx().clone();
    let state_key = state_id(&ctx);
    let chrome = Chrome::of(&ctx);
    let model = menus.to_vec();
    let mut st: State = ctx.data(|d| d.get_temp(state_key)).unwrap_or_default();
    let frame_nr = ctx.cumulative_frame_nr();
    let (focused, held_alt, over) =
        ui.input(|i| (i.focused, i.modifiers.alt, st.alt_gate.follow(frame_nr, i)));
    if over {
        st.alt_down = false;
        st.alt_used = false;
    }
    // A covered bar still draws, but cannot replace the menu/drive state
    // belonging to the dialog above it.
    // It looks exactly like an idle bar (same colour, rounding and
    // accessibility labels), so covering it changes no pixel.
    let context_active = standalone.is_none()
        && st
            .context
            .is_some_and(|(_, _, seen)| ctx.cumulative_frame_nr().saturating_sub(seen) <= 1);
    if context_active || !ui.is_enabled() || !ctx.memory(|m| m.allows_interaction(ui.layer_id())) {
        if !context_active && st.layer == Some(ui.layer_id()) && st.nav.open.is_some() {
            st = State {
                layer: st.layer,
                menus: st.menus,
                alt_gate: st.alt_gate,
                ..Default::default()
            };
        }
        ctx.data_mut(|d| d.insert_temp(state_key, st));
        let ppp = ctx.pixels_per_point();
        for menu in menus
            .iter()
            .filter(|_| anchor.is_none() && standalone.is_none())
        {
            let galley = ui.painter().layout_no_wrap(
                menu.title.clone(),
                Chrome::menu_font(ui.style()),
                Color32::PLACEHOLDER,
            );
            let size = vec2(
                galley.size().x + 2.0 * chrome.metrics.menu_title_padding.x,
                chrome.metrics.menu_title_height,
            );
            let (rect, response) =
                ui.allocate_exact_size(size, crate::titlebar::sense(ui, Sense::click()));
            response.widget_info(|| WidgetInfo::labeled(Role::Button, true, &menu.title));
            let at = (rect.center() - galley.size() / 2.0).round_to_pixels(ppp);
            ui.painter().galley(at, galley, chrome.palette.text_dim);
        }
        return None;
    }
    if st.layer.is_some_and(|layer| layer != ui.layer_id())
        || (standalone.is_none() && st.context.is_some())
    {
        st = State {
            alt_gate: st.alt_gate,
            ..State::default()
        };
    }
    st.layer = Some(ui.layer_id());
    st.compact = anchor.is_some();
    let vertical = anchor.is_some() || st.popup_anchor.is_some();
    if st.vertical != vertical {
        st.nav.close();
        st.query.clear();
    }
    st.vertical = vertical;
    if vertical && anchor.is_none() {
        for (index, menu) in menus.iter().enumerate() {
            let galley = ui.painter().layout_no_wrap(
                menu.title.clone(),
                Chrome::menu_font(ui.style()),
                chrome.palette.text_dim,
            );
            let size = vec2(
                galley.size().x + 2.0 * chrome.metrics.menu_title_padding.x,
                chrome.metrics.menu_title_height,
            );
            let (rect, response) =
                ui.allocate_exact_size(size, crate::titlebar::sense(ui, Sense::click()));
            response.widget_info(|| WidgetInfo::labeled(Role::Button, true, &menu.title));
            if response.hovered() {
                ui.painter()
                    .rect_filled(rect, chrome.metrics.radius_sm, chrome.palette.hover);
            }
            ui.painter().galley(
                rect.center() - galley.size() / 2.0,
                galley,
                chrome.palette.text_dim,
            );
            if (response.hovered() && ui.input(|i| i.pointer.primary_pressed()))
                || (response.clicked() && !response.clicked_by(PointerButton::Primary))
            {
                st.popup_anchor = None;
                st.vertical = false;
                st.nav.open(index);
                st.title_press = true;
                st.current = current_of(&st.nav, menus);
                st.menus = model;
                ctx.data_mut(|d| d.insert_temp(state_key, st));
                ctx.request_repaint();
                return None;
            }
        }
    }
    let compact;
    let menus = if vertical {
        compact = compact_model(menus);
        compact.as_slice()
    } else {
        menus
    };
    let search_level = usize::from(vertical);
    st.nav.vertical_root = vertical;
    let before = st.nav.clone();
    if focused && !held_alt && st.alt_gate.block == AltBlock::UntilRelease {
        st.alt_gate.block = AltBlock::None;
    }
    let alt = focused && st.alt_gate.block == AltBlock::None && held_alt;
    if alt && !st.alt_down {
        st.alt_used = false;
    }
    st.alt_used |= (alt || st.alt_down)
        && ui.input(|i| {
            i.modifiers.ctrl
                || i.modifiers.command
                || i.modifiers.shift
                || i.pointer.any_down()
                || i.pointer.any_pressed()
                // Super is a key and, on Linux, in no modifier.
                || i.keys_down
                    .iter()
                    .any(|key| !matches!(key, Key::AltLeft | Key::AltRight))
                || i.events.iter().any(|e| {
                    // Alt's own key event is the tap, not a use of Alt.
                    if let egui::Event::Key { key, pressed, .. } = e {
                        return *pressed && !matches!(key, Key::AltLeft | Key::AltRight);
                    }
                    matches!(
                        e,
                        egui::Event::Text(_)
                            | egui::Event::PointerButton { pressed: true, .. }
                            | egui::Event::MouseWheel { .. }
                    )
                })
        });
    let open_key = standalone.is_none() && st.alt_down && !alt && !st.alt_used;
    st.alt_down = alt;
    if open_key && !menus.is_empty() {
        if st.nav.open_menu().is_some() {
            st.nav.close();
        } else {
            st.nav.open(0);
            take_keyboard(&ctx);
        }
    }
    // While a query is typed, the search menu lists its results instead of
    // its rows; navigation and drawing work on that view of the model.
    let searching = |st: &State| {
        search.filter(|s| {
            if vertical {
                st.nav.open == Some(0)
                    && st.nav.highlight.first() == Some(&Some(s.menu))
                    && st.nav.levels() > 1
            } else {
                st.nav.open == Some(s.menu)
            }
        })
    };
    // Keys held back last frame come first, now that the text typed before
    // them is in the query; but only into the menu and field they were
    // typed in. If the menu closed or the field lost the keyboard since,
    // they are dropped, never replayed into the application.
    let field_focused = ctx.memory(|m| m.has_focus(state_key.with("search")));
    let deferred = std::mem::take(&mut st.deferred);
    if !deferred.is_empty()
        && st.nav.open == st.deferred_menu
        && searching(&st).is_some()
        && field_focused
    {
        ui.input_mut(|i| {
            i.events.splice(0..0, deferred);
        });
    }
    st.deferred_menu = None;
    if searching(&st).is_some() && field_focused {
        st.deferred = defer_after_typing(ui);
        if !st.deferred.is_empty() {
            st.deferred_menu = st.nav.open;
            ctx.request_repaint();
        }
    }
    // Whether a pick is one of Help search's results: the search menu is
    // still the open one (navigation may move within the frame) and a
    // query was showing results when the frame began.
    let results = !st.query.trim().is_empty();
    let in_results = |st: &State| results && searching(st).is_some();
    let view: Vec<Menu>;
    let menus = match searching(&st) {
        Some(s) if !st.query.trim().is_empty() => {
            let mut changed = menus.to_vec();
            let results = matching(&model, &st.query)
                .into_iter()
                .map(Entry::Row)
                .collect();
            if vertical {
                if let Entry::Row(row) = &mut changed[0].entries[s.menu] {
                    row.children = results;
                }
            } else {
                changed[s.menu].entries = results;
            }
            view = changed;
            view.as_slice()
        }
        _ => menus,
    };
    st.nav.validate(menus);
    let mut fired = None;
    let typing = searching(&st).is_some() && ctx.memory(|m| m.has_focus(state_key.with("search")));
    if typing {
        st.nav.depth = search_level;
    }

    // The open menu's keys come first: before focused widgets, which are
    // drawn later in the frame, and before global shortcuts (see `is_open`).
    // Keys apply in arrival order, each repeat its own step; once the menus
    // close, later keys are left for the application. The search field
    // keeps Space, Left and Right for its text.
    let narrow = vertical
        && chrome.narrow_form != NarrowForm::Cascade
        && narrow::active(ui, &chrome, &st.nav, menus);
    let mut keyed = false;
    let mut menus_arrow = false;
    if st.nav.open.is_some() {
        ui.input_mut(|i| {
            i.events.retain(|event| {
                note_focus_key(event, st.nav.open.is_some(), &mut menus_arrow);
                if !typing
                    && st.nav.open_menu().is_some()
                    && let egui::Event::Text(text) = event
                {
                    if let Some(letter) = text.chars().next().filter(|c| c.is_alphabetic()) {
                        st.nav.jump(letter, menus);
                        keyed = true;
                    }
                    return false;
                }
                let egui::Event::Key {
                    key,
                    pressed: true,
                    modifiers,
                    ..
                } = event
                else {
                    return true;
                };
                if typing
                    && matches!(
                        key,
                        Key::Space | Key::ArrowLeft | Key::ArrowRight | Key::Home | Key::End
                    )
                {
                    return true;
                }
                let nav = if narrow && *key == Key::Backspace && !typing {
                    Some(NavKey::Left)
                } else {
                    KEYS.iter().find(|(k, _)| k == key).map(|&(_, nav)| nav)
                };
                let Some(nav) = nav.filter(|_| {
                    st.nav.open.is_some() && modifiers.matches_logically(Modifiers::NONE)
                }) else {
                    return true;
                };
                keyed = true;
                if typing
                    && nav == NavKey::Enter
                    && st
                        .nav
                        .highlight()
                        .get(search_level)
                        .copied()
                        .flatten()
                        .is_none()
                {
                    // Enter with nothing highlighted runs the first enabled
                    // result (none while the query is empty).
                    let first = (!st.query.trim().is_empty())
                        .then(|| st.nav.level(menus, search_level))
                        .flatten()
                        .and_then(|entries| {
                            entries
                                .iter()
                                .filter_map(Entry::row)
                                .find(|r| r.enabled && r.id.is_some())
                                .and_then(|r| r.id.clone())
                        });
                    if let Some(id) = first {
                        fired = Some((id, in_results(&st)));
                        st.nav.close();
                    }
                } else {
                    let from_results = in_results(&st);
                    let outcome = if narrow {
                        narrow::key(
                            &mut st.nav,
                            nav,
                            menus,
                            chrome.narrow_form == NarrowForm::Accordion,
                        )
                    } else if st.panel_context && standalone.is_some() {
                        // A context menu has no neighbouring titles. Back out
                        // of the deepest visible level, including a hovered one.
                        if matches!(nav, NavKey::Escape | NavKey::Left) && st.nav.levels() > 1 {
                            st.nav.depth = st.nav.levels() - 1;
                            st.nav.key(NavKey::Left, menus)
                        } else {
                            st.nav.key_vertical(nav, menus)
                        }
                    } else if vertical {
                        st.nav.key_vertical(nav, menus)
                    } else {
                        st.nav.key(nav, menus)
                    };
                    if let Outcome::Run(id) = outcome {
                        fired = Some((id, from_results));
                    }
                }
                false
            });
        });
    }
    if menus_arrow {
        keep_content_focus(&ctx);
    }

    let hover = hover_origin(&ctx, state_key, standalone.is_some());
    let (pressed, released, pointer) = ui.input(|i| {
        (
            i.pointer.primary_pressed(),
            i.pointer.primary_released(),
            i.pointer.interact_pos(),
        )
    });

    // Titles: open on press, hover-switch while open.
    let (palette, metrics) = (chrome.palette, chrome.metrics);
    let font = Chrome::menu_font(ui.style());
    let mut titles: Vec<(Rect, Arc<Galley>, bool)> = Vec::with_capacity(menus.len());
    let mut on_title = false;
    for (index, menu) in menus
        .iter()
        .enumerate()
        .filter(|_| !vertical && standalone.is_none())
    {
        let galley =
            ui.painter()
                .layout_no_wrap(menu.title.clone(), font.clone(), Color32::PLACEHOLDER);
        let size = vec2(
            galley.size().x + 2.0 * metrics.menu_title_padding.x,
            metrics.menu_title_height,
        );
        let (rect, response) =
            ui.allocate_exact_size(size, crate::titlebar::sense(ui, Sense::click()));
        response.widget_info(|| WidgetInfo::labeled(Role::Button, true, &menu.title));
        let open = st.nav.open == Some(index);
        if pressed && response.hovered() {
            on_title = true;
            st.title_press = true;
            if open {
                st.nav.close();
            } else {
                st.nav.open(index);
            }
        } else if response.clicked() && !response.clicked_by(PointerButton::Primary) {
            // Keyboard or accessibility activation toggles.
            if open {
                st.nav.close()
            } else {
                st.nav.open(index)
            }
        } else if !open && st.nav.open.is_some() && hover.is_some() && response.contains_pointer() {
            // Only while moving, and only when the title is top-most, so a
            // resting pointer or an overlapping submenu never switches.
            st.nav.open(index);
        }
        titles.push((rect, galley, response.hovered()));
    }
    if let Some(point) = standalone {
        let rect = Rect::from_min_size(point, Vec2::ZERO);
        let galley = ui
            .painter()
            .layout_no_wrap(String::new(), font, Color32::PLACEHOLDER);
        titles.push((rect, galley, false));
    } else if vertical {
        let anchor = st
            .popup_anchor
            .or(anchor)
            .unwrap_or_else(|| Rect::from_min_size(ctx.content_rect().min, Vec2::ZERO));
        let galley = ui
            .painter()
            .layout_no_wrap(String::new(), font, Color32::PLACEHOLDER);
        titles.push((anchor, galley, false));
        on_title = st.title_press;
    }
    // Bar titles and keys open the search menu before its field is drawn.
    if !vertical
        && let Some(s) = search
        && st.nav.open == Some(s.menu)
        && before.open_menu() != Some(s.menu)
    {
        st.query.clear();
        // Arrow navigation stays on the menu titles. A pointer opening Help
        // gives its search field the keyboard after the pointer settles.
        st.focus_search = !keyed;
    }
    let search_id = state_key.with("search");
    if st.nav.open.is_some() && !st.opened {
        st.opened = true;
        // Reopened before the last close was settled: keep what it recorded.
        let focused = ctx.memory(|m| m.focused());
        st.opener = focused.filter(|id| *id != search_id).or(st.opener);
    }
    // Focus waits for the pointer to settle: egui hands focus back from a
    // field on the frame of any press or click that lands elsewhere, which
    // the press on the title would be.
    if st.focus_search
        && !ui
            .input(|i| i.pointer.any_pressed() || i.pointer.any_released() || i.pointer.any_down())
    {
        st.focus_search = false;
        if searching(&st).is_some() {
            ctx.memory_mut(|m| m.request_focus(state_key.with("search")));
            st.nav.depth = search_level;
        }
    }
    let ppp = ctx.pixels_per_point();
    for (index, (rect, galley, hovered)) in titles
        .iter()
        .enumerate()
        .filter(|_| !vertical && standalone.is_none())
    {
        if *hovered || st.nav.open == Some(index) {
            ui.painter().rect_filled(*rect, 0, palette.hover);
        }
        let at = (rect.center() - galley.size() / 2.0).round_to_pixels(ppp);
        ui.painter().galley(at, galley.clone(), palette.text_dim);
    }

    // The open levels, outermost first: each level's pointer hover is
    // applied before the next level is placed, so a hover that closes a
    // submenu takes effect this frame.
    let mut frames: Vec<Rect> = Vec::new();
    let mut context_rows = Vec::new();
    let mut bars: Vec<Rect> = Vec::new();
    let mut under: Option<(usize, usize)> = None;
    let previous_header = st.search_header.take();
    let narrow = vertical
        && chrome.narrow_form != NarrowForm::Cascade
        && narrow::active(ui, &chrome, &st.nav, menus);
    if narrow && st.nav.open.is_some() {
        let anchor = titles[0].0;
        let header = searching(&st).map(|s| (s, &mut st.query));
        let (rect, pick) = narrow::show(ui, &chrome, anchor, &mut st.nav, menus, keyed, header);
        frames.push(rect);
        if let Some(id) = pick {
            fired = Some((id, in_results(&st)));
        }
    }
    if let Some(open) = st.nav.open.filter(|_| !narrow) {
        let frame = frame(ui).fill(chrome.palette.card);
        let margin = frame.total_margin();
        let anchor = titles[open].0;
        let screen = ctx.content_rect();
        let bar_bottom = if standalone.is_some() {
            screen.top()
        } else {
            anchor.bottom()
        };
        // The frame hangs from the title's bottom edge (measured: its border
        // starts where the title's hover fill ends).
        let mut origin = pos2(anchor.left(), anchor.bottom());
        let bottom = if standalone.is_some() {
            screen.bottom()
        } else {
            screen.bottom() - metrics.edge_gap
        };
        // A level taller than the window below the bar scrolls.
        let tallest = (bottom - bar_bottom).max(metrics.menu_row_height + margin.sum().y);
        // Reserve adjacent columns for the opt-in narrow cascade so a child
        // cannot cover its parent row between pointer press and release.
        let compact_cascade =
            vertical && chrome.narrow_form == NarrowForm::Cascade && screen.width() < 640.0;
        let compact_width = Some(if standalone.is_some() {
            screen.width()
        } else if compact_cascade {
            ((screen.width() - 2.0 * metrics.edge_gap - metrics.submenu_gap) * 0.5).max(0.0)
        } else {
            (screen.width() - 2.0 * metrics.edge_gap).max(0.0)
        });
        let max_width = compact_width.map(|width| (width - margin.sum().x).max(0.0));
        // A compact submenu is placed before its own turn in the loop.
        // Include the same search field in both measurements.
        let measure = |st: &State, level: usize, entries: &[Entry]| {
            let has_search = level == search_level && searching(st).is_some();
            let min_width = if has_search {
                metrics
                    .menu_min_width
                    .max(chrome.style.menu_search_width as f32)
            } else if level == 0 {
                metrics.menu_min_width
            } else {
                0.0
            };
            let min_width = min_width.min(max_width.unwrap_or(f32::INFINITY));
            let layout = Layout::new(ui, &chrome, entries, min_width);
            let height = if has_search {
                let header = previous_header.unwrap_or_else(|| SearchHeader::estimate(&ctx));
                if entries.is_empty() && !st.query.trim().is_empty() {
                    header.height + metrics.menu_row_height + header.gap
                } else {
                    header.height
                }
            } else {
                0.0
            };
            (layout, height)
        };
        // A level taller than its room scrolls, and its bar takes width too.
        let bar_width = ui.spacing().scroll.allocated_width();
        let gutter_for = |height: f32, room: f32| if height > room { bar_width } else { 0.0 };
        let mut level = 0;
        // The bottom edge the current level may grow to: the window's, or
        // its opener row's top when a submenu with no room beside its parent
        // opens above that row.
        let mut level_bottom = bottom;
        while level < st.nav.levels() {
            let Some(entries) = st.nav.level(menus, level) else {
                break;
            };
            let (layout, header_height) = measure(&st, level, entries);
            let scroll_strips = !vertical && max_width.is_some_and(|width| layout.size.x <= width);
            let room = if level == 0 && standalone.is_some() {
                screen.height()
            } else {
                level_bottom - origin.y
            };
            let header = searching(&st).filter(|_| level == search_level);
            let gutter = gutter_for(layout.size.y + header_height + margin.sum().y, room);
            let max_width = max_width.map(|width| width.min(layout.size.x + gutter));
            let mut outer = layout.size + margin.sum() + vec2(gutter, header_height);
            if let Some(width) = compact_width {
                outer.x = outer.x.min(width);
            }
            if let Some(point) = standalone.filter(|_| level == 0) {
                origin = context_origin(point, outer.min(screen.size()), screen);
            } else if level == 0 {
                let right = match st.popup_anchor {
                    Some(_) => st.popup_right,
                    None => chrome.menu_side == design::MenuSide::Right,
                };
                if compact_cascade || (vertical && screen.width() < outer.x) {
                    // The icon is inset further than the popup edge. Use the
                    // window edge so both bounded columns actually fit.
                    origin.x = if right {
                        screen.right() - metrics.edge_gap - outer.x
                    } else {
                        screen.left() + metrics.edge_gap
                    };
                } else if vertical && right {
                    origin.x = anchor.right() - outer.x;
                }
                origin.x = origin
                    .x
                    .min(screen.right() - metrics.edge_gap - outer.x)
                    .max(screen.left());
            }
            let rect = Rect::from_min_size(origin, outer);
            let max_height = (level_bottom - origin.y)
                .max(metrics.menu_row_height + margin.sum().y)
                - margin.sum().y;
            let deeper = st
                .frames
                .get(level + 1)
                .copied()
                .filter(|_| st.nav.submenu_open(level));
            // A key reveals the highlight of every level it acts through, so
            // a submenu entered by keyboard brings its parent row into view.
            let view = View {
                scroll_strips,
                max_height,
                max_width,
                hover,
                keyed: keyed && level <= st.nav.depth(),
                deeper,
            };
            let header = header.map(|s| (s, &mut st.query));
            let shown = show_level(
                &ctx,
                &chrome,
                level,
                entries,
                &layout,
                rect,
                &mut st.nav,
                menus,
                view,
                header,
            );
            if level == search_level {
                st.search_header = shown.search_header;
                if st
                    .search_header
                    .is_some_and(|drawn| !drawn.is(previous_header))
                {
                    // Placed from an estimate or from an older style: lay it
                    // out again, in this frame if egui has a pass left.
                    ctx.request_discard("menu search header");
                    ctx.request_repaint();
                }
            }
            frames.push(shown.frame);
            if standalone.is_some() {
                context_rows.extend(entries.iter().zip(&shown.rows).filter_map(|(entry, rect)| {
                    let id = entry.row()?.id.clone()?;
                    let visible = rect.intersect(shown.view);
                    visible.is_positive().then_some((id, visible))
                }));
            }
            bars.extend(shown.bar);
            if let Some(index) = shown.under {
                under = Some((level, index));
            }
            if let Some(index) = shown.activated
                && let Some(Row {
                    id: Some(id),
                    enabled: true,
                    ..
                }) = entries[index].row()
            {
                fired = Some((id.clone(), in_results(&st)));
                st.nav.close();
                break;
            }
            // Place the next level beside this level's highlighted row: its
            // first row level with that row, else opening upward, else
            // pressed against the window bottom, never over the bar.
            let Some(row) = st
                .nav
                .highlight()
                .get(level)
                .copied()
                .flatten()
                .and_then(|i| shown.rows.get(i).copied())
            else {
                break;
            };
            if !st.nav.submenu_open(level) {
                break;
            }
            // A parent row scrolled out of view takes its submenu with it,
            // unless a key just opened it: the row comes into view next frame.
            if !keyed && !shown.view.contains(row.center()) {
                st.nav.close_below(level);
                break;
            }
            let child = st.nav.level(menus, level + 1).map(|e| {
                let (layout, header_height) = measure(&st, level + 1, e);
                layout.size + margin.sum() + vec2(0.0, header_height)
            });
            let content = child.unwrap_or(Vec2::ZERO);
            // The width it will take in its own turn, given that much room.
            let width_in = |room: f32| {
                (content.x + gutter_for(content.y, room))
                    .min(compact_width.unwrap_or(f32::INFINITY))
            };
            let child = vec2(width_in(bottom - bar_bottom), content.y.min(tallest));
            let beside = shown.frame.right() + metrics.submenu_gap;
            let flipped = shown.frame.left() - metrics.submenu_gap - child.x;
            level_bottom = bottom;
            if beside + child.x <= screen.right() - metrics.edge_gap || flipped >= screen.left() {
                let x = if beside + child.x <= screen.right() - metrics.edge_gap {
                    beside
                } else {
                    flipped
                };
                let mut y = row.top() - margin.top;
                if y + child.y > bottom {
                    let upward = row.bottom() + margin.bottom - child.y;
                    y = if upward >= bar_bottom {
                        upward
                    } else {
                        (bottom - child.y).max(bar_bottom)
                    };
                }
                origin = pos2(x, y.max(bar_bottom));
            } else {
                // Neither side holds the submenu (craft-libs da83c80a3): a
                // clamp would slide it over the parent and cover the row
                // that opened it. Open below that row, or above it when
                // that side has more room; a tall one scrolls in its room.
                let below = bottom - row.bottom();
                let above = row.top() - bar_bottom;
                let (y, room) = if below >= child.y || below >= above {
                    (row.bottom(), below)
                } else {
                    level_bottom = row.top();
                    ((row.top() - child.y).max(bar_bottom), above)
                };
                let x = row
                    .left()
                    .min(screen.right() - metrics.edge_gap - width_in(room))
                    .max(screen.left());
                origin = pos2(x, y);
            }
            level += 1;
        }
    }

    let inside = |pos: Pos2| frames.iter().any(|f| f.contains(pos));
    if standalone.is_some()
        && ui.input(|i| {
            i.events.contains(&egui::Event::WindowFocused(false))
                || (i.pointer.any_pressed()
                    && !i.pointer.secondary_clicked()
                    && !i.pointer.interact_pos().is_some_and(inside))
        })
    {
        st.nav.close();
    }
    if pressed {
        st.inside_press = pointer.is_some_and(inside);
        st.scroll_press = pointer.is_some_and(|p| bars.iter().any(|b| b.contains(p)));
        if !on_title && outside_press(&ctx, inside) && st.nav.open.is_some() {
            st.nav.close();
        }
    }
    if released && !narrow {
        let row = under
            .filter(|_| !st.scroll_press)
            .and_then(|(level, index)| {
                st.nav
                    .level(menus, level)
                    .and_then(|e| e.get(index))
                    .and_then(Entry::row)
                    .map(|r| (level, index, r))
            });
        match row {
            // A scroll bar gesture only scrolls.
            _ if st.scroll_press => {}
            Some((
                _,
                _,
                Row {
                    id: Some(id),
                    enabled: true,
                    ..
                },
            )) if st.nav.open.is_some() && (standalone.is_none() || st.inside_press) => {
                fired = Some((id.clone(), in_results(&st)));
                st.nav.close();
            }
            Some((level, index, row)) if row.enabled && st.nav.submenu(row, level) => {
                if st.inside_press {
                    let origin = pointer_origin(&ctx);
                    let preview = st.nav.preview(level, index, origin);
                    st.nav.hover(level, index, menus);
                    st.nav.state[level].preview = preview;
                    st.nav.key(NavKey::Right, menus);
                    st.nav.state[st.nav.depth].preview = origin != PointerOrigin::Personal;
                }
            }
            // A click inside the search menu (on its field, say) keeps it
            // open: only a click outside closes it (§3.5).
            _ if st.inside_press && pointer.is_some_and(inside) && searching(&st).is_none() => {
                st.nav.close()
            }
            _ => {}
        }
        st.title_press = false;
        st.inside_press = false;
        st.scroll_press = false;
    }

    let search_active = searching(&st).is_some();
    // Vertical hover can open the search level while its parent is drawn.
    if vertical && search_active && !st.search_active {
        st.query.clear();
        st.focus_search = true;
    }
    st.search_active = search_active;
    st.current = current_in_form(&st.nav, menus, vertical);
    st.menus = model;
    st.frames = frames;
    st.context_rows = context_rows;
    if st.nav.open.is_none() {
        st.context = None;
        st.query.clear();
        st.popup_anchor = None;
        st.opened = false;
        // The caller acts on a fired row first: it may open a dialog or take
        // the opener away.
        if fired.is_none() {
            return_keyboard(&ctx, &mut st, search_id);
        }
    }
    if st.nav != before || st.focus_search {
        ctx.request_repaint();
    }
    ctx.data_mut(|d| d.insert_temp(state_key, st));
    fired
}

/// Hand the keyboard back once the menus have closed. The search field takes it
/// while its menu is open, and egui drops it on Escape. This waits for a click
/// to finish: a field gives up the keyboard on a click elsewhere, and the
/// control clicked may want it. An opener that has gone or is disabled does not
/// keep the keyboard: egui takes it back within a frame.
fn return_keyboard(ctx: &Context, st: &mut State, search: Id) {
    if st.opener.is_none() {
        return;
    }
    // A held button wakes egui itself when it is released.
    if ctx.input(|i| i.pointer.any_down()) {
        return;
    }
    // A press and its release can both fall between two frames.
    if ctx.input(|i| i.pointer.any_pressed() || i.pointer.any_released()) {
        ctx.request_repaint();
        return;
    }
    if let Some(opener) = st.opener.take()
        && ctx.memory(|m| m.focused().is_none_or(|id| id == search))
    {
        ctx.memory_mut(|m| m.request_focus(opener));
    }
}

/// A row's laid-out label and shortcut.
type Line = (Arc<Galley>, Option<Arc<Galley>>);

/// One level's text and size, before placement.
struct Layout {
    /// Per entry; `None` for a separator.
    lines: Vec<Option<Line>>,
    heights: Vec<f32>,
    /// The content size (inside the frame's margin).
    size: Vec2,
    /// The tick's gutter before every label, when the level has choices.
    gutter: f32,
    tick: Option<Arc<Galley>>,
    arrow_side: f32,
}

impl Layout {
    /// `min_width` applies to the top level only: a submenu is as wide as
    /// its rows (measured, §3.5).
    fn new(ui: &Ui, chrome: &Chrome, entries: &[Entry], min_width: f32) -> Self {
        let m = &chrome.metrics;
        let font = Chrome::menu_font(ui.style());
        let arrow_side = font.size;
        let painter = ui.painter();
        let galley = |text: &str| {
            painter.layout_no_wrap(text.to_owned(), font.clone(), Color32::PLACEHOLDER)
        };
        // A level with any choice gives every label the tick's gutter, so
        // ticked and unticked labels line up (§3.5).
        let choices = entries
            .iter()
            .filter_map(Entry::row)
            .any(|r| r.checked.is_some());
        let (gutter, tick) = if choices {
            (galley(TICK_GUTTER).size().x, Some(galley(TICK)))
        } else {
            (0.0, None)
        };
        let mut width: f32 = min_width;
        let mut lines = Vec::with_capacity(entries.len());
        let mut heights = Vec::with_capacity(entries.len());
        for entry in entries {
            match entry {
                Entry::Separator => {
                    lines.push(None);
                    heights.push(m.menu_separator_height);
                }
                Entry::Row(row) => {
                    let label = galley(&row.label);
                    let right = if row.is_submenu() {
                        None
                    } else {
                        row.shortcut.as_deref().map(galley)
                    };
                    // Labels never wrap: the menu widens instead (§3.4).
                    let right_width = if row.is_submenu() {
                        m.shortcut_gap + arrow_side
                    } else {
                        right.as_ref().map_or(0.0, |g| m.shortcut_gap + g.size().x)
                    };
                    width = width
                        .max(2.0 * m.menu_row_padding.x + gutter + label.size().x + right_width);
                    let text_height = label
                        .size()
                        .y
                        .max(right.as_ref().map_or(0.0, |g| g.size().y));
                    lines.push(Some((label, right)));
                    heights.push(
                        m.menu_row_height
                            .max(text_height + 2.0 * m.menu_row_padding.y),
                    );
                }
            }
        }
        let size = vec2(width, heights.iter().sum());
        Self {
            lines,
            heights,
            size,
            gutter,
            tick,
            arrow_side,
        }
    }
}

struct Shown {
    frame: Rect,
    search_header: Option<SearchHeader>,
    /// Each entry's rect (rows touch: zero spacing, §3.5).
    rows: Vec<Rect>,
    /// The entry under the pointer.
    under: Option<usize>,
    /// An enabled entry activated without the pointer (accessibility).
    activated: Option<usize>,
    /// Where the rows show (the scroll area's viewport).
    view: Rect,
    /// The scroll bar's strip, while the level scrolls.
    bar: Option<Rect>,
}

/// How one level is viewed this frame.
#[derive(Default)]
struct View {
    /// A horizontal app menu uses scroll arrows when its rows fit across.
    scroll_strips: bool,
    /// The tallest the level's content may be; taller content scrolls.
    max_height: f32,
    /// Anchored menus constrain oversized content to the native window.
    max_width: Option<f32>,
    hover: Option<PointerOrigin>,
    /// A key moved this level's highlight this frame: scroll it into view.
    keyed: bool,
    /// The open submenu's frame, last frame.
    deeper: Option<Rect>,
}

#[expect(
    clippy::too_many_arguments,
    reason = "one level's inputs, called from one place"
)]
fn show_level(
    ctx: &Context,
    chrome: &Chrome,
    level: usize,
    entries: &[Entry],
    layout: &Layout,
    rect: Rect,
    nav: &mut Nav,
    menus: &[Menu],
    view: View,
    header: Option<(&Search, &mut String)>,
) -> Shown {
    let max_width = view.max_width;
    let id = state_id(ctx).with(level);
    let area = Area::new(id)
        .kind(UiKind::Menu)
        .order(Order::Foreground)
        .fixed_pos(rect.min)
        .constrain(false)
        .fade_in(false);
    let area = if max_width.is_some() {
        area.default_size(rect.size())
    } else {
        area
    };
    let mut measured_header = None;
    let area = area.show(ctx, |ui| {
        if nav.state.get(level).is_some_and(|s| s.just_opened) {
            ui.ctx().request_discard("initial menu layout");
            nav.state[level].just_opened = false;
        }
        crate::scene_motion::menu_surface(ui);
        frame(ui)
            .fill(chrome.palette.card)
            .show(ui, |ui| {
                if let Some(width) = max_width {
                    // Area size is cached between openings. Grow to this
                    // menu's measured, bounded frame even after a shorter
                    // catalogue, without forcing scrollbars past its edge.
                    ui.set_min_width(width);
                }
                let scroll_width = layout.size.x.min(max_width.unwrap_or(f32::INFINITY));
                if let Some((search, query)) = header {
                    measured_header = Some(search_header(
                        ui,
                        chrome,
                        search,
                        query,
                        scroll_width,
                        entries.is_empty(),
                    ));
                }
                // The search field, as drawn, takes its height out of the
                // level, not out of rows that have room below it.
                let header = ui.cursor().top() - ui.min_rect().top();
                let max_height = (view.max_height - header).max(0.0);
                if max_width.is_some() {
                    ui.set_min_height(max_height.min(layout.size.y));
                }
                // At least the rows, up to the window: an egui area
                // starts at the style's default area size (400 pt high),
                // and a scroll area alone never grows past its area, so
                // a long level would scroll in a 400 pt box however tall
                // the window. Asking for the rows makes the area grow.
                configure_scroll(ui, chrome);
                let strip_height = if view.scroll_strips && layout.size.y > max_height {
                    design::geometry::MENU_SCROLL_STRIP.min(max_height.max(0.0) / 3.0)
                } else {
                    0.0
                };
                let strips = strip_height > 0.0;
                let rows_height = max_height - strip_height * 2.0;
                let mut back = Rect::NOTHING;
                if strips {
                    ui.spacing_mut().item_spacing.y = 0.0;
                    back = ui
                        .allocate_exact_size(vec2(scroll_width, strip_height), Sense::hover())
                        .0;
                }
                let forward = back.translate(vec2(0.0, strip_height + rows_height));
                let direction = if !strips || view.keyed {
                    0.0
                } else if ui.rect_contains_pointer(back) {
                    1.0
                } else if ui.rect_contains_pointer(forward) {
                    -1.0
                } else {
                    0.0
                };
                let scroll = if let Some(width) = max_width {
                    let gutter = if layout.size.y > rows_height {
                        ui.spacing().scroll.allocated_width()
                    } else {
                        0.0
                    };
                    let scroll = if layout.size.x + gutter > width {
                        ScrollArea::both()
                    } else {
                        ScrollArea::vertical()
                    };
                    scroll.max_width(width).min_scrolled_width(0.0)
                } else {
                    ScrollArea::vertical()
                };
                let out = scroll
                    .id_salt(id.with("scroll"))
                    .max_height(rows_height)
                    .min_scrolled_height(if max_width.is_some() {
                        0.0
                    } else {
                        rows_height.min(layout.size.y)
                    })
                    .auto_shrink([true, true])
                    .show(ui, |ui| {
                        if direction != 0.0 {
                            let speed = chrome.style.menu_scroll_speed as f32;
                            let dt = ui.input(|i| i.stable_dt);
                            ui.scroll_with_delta_animation(
                                vec2(0.0, direction * speed * dt),
                                egui::style::ScrollAnimation::none(),
                            );
                        }
                        level_rows(ui, chrome, level, entries, layout, nav, menus, &view, id)
                    });
                let view = out.inner_rect;
                let bar = (out.content_size.y > view.height() + 0.5).then(|| {
                    // egui's bar ends at the allocated strip's outer
                    // margin; a floating bar is wider than its strip and
                    // reaches back over the rows' right edge.
                    let s = &ui.spacing().scroll;
                    let allocated = if s.floating {
                        s.floating_allocated_width
                    } else {
                        s.bar_inner_margin + s.bar_width + s.bar_outer_margin
                    };
                    let right = view.right() + allocated;
                    let left = view.right().min(right - s.bar_outer_margin - s.bar_width);
                    Rect::from_x_y_ranges(left..=right, view.y_range())
                });
                if strips {
                    let forward = ui
                        .allocate_exact_size(vec2(scroll_width, strip_height), Sense::hover())
                        .0;
                    let offset = out.state.clamped_offset().y;
                    let can_scroll_up = offset > 0.5;
                    let can_scroll_down = offset + view.height() < out.content_size.y - 0.5;
                    paint_scroll_arrow(ui, chrome, back, true, can_scroll_up);
                    paint_scroll_arrow(ui, chrome, forward, false, can_scroll_down);
                    if (direction > 0.0 && can_scroll_up) || (direction < 0.0 && can_scroll_down) {
                        ui.ctx().request_repaint();
                    }
                }
                (out.inner, view, bar)
            })
            .inner
    });
    let ((rows, under, activated), view, bar) = area.inner;
    Shown {
        frame: area.response.rect,
        search_header: measured_header,
        rows,
        under,
        activated,
        view,
        bar,
    }
}

fn paint_scroll_arrow(ui: &Ui, chrome: &Chrome, strip: Rect, up: bool, enabled: bool) {
    let (width, height) = design::geometry::MENU_SCROLL_ARROW;
    let center = strip.center();
    let half_width = strip.height() * width / 2.0;
    let half_height = strip.height() * height / 2.0 * if up { -1.0 } else { 1.0 };
    let ink = chrome.palette.text;
    let ink = if enabled {
        ink
    } else {
        ink.gamma_multiply(chrome.style.disabled_alpha as f32)
    };
    ui.painter().add(egui::Shape::convex_polygon(
        vec![
            center + vec2(-half_width, -half_height),
            center + vec2(half_width, -half_height),
            center + vec2(0.0, half_height),
        ],
        ink,
        Stroke::NONE,
    ));
}

#[derive(Clone, Copy)]
struct SearchHeader {
    height: f32,
    gap: f32,
}

impl SearchHeader {
    /// The same header, give or take rounding: the height is the difference of
    /// two screen positions, so it can move by a last bit with the menu.
    fn is(self, other: Option<Self>) -> bool {
        other.is_some_and(|other| {
            (self.height - other.height).abs() < 0.001 && (self.gap - other.gap).abs() < 0.001
        })
    }
    fn estimate(ctx: &Context) -> Self {
        let style = ctx.global_style();
        let gap = style.spacing.item_spacing.y;
        let body = egui::TextStyle::Body.resolve(&style);
        let field = field::text_height(body.size, 1).max(style.spacing.interact_size.y);
        Self {
            height: field + gap + 6.0 + gap, // egui's 6 pt separator
            gap,
        }
    }
}

/// Measure the fixed part of the header separately so a change in results
/// adds or removes the "no matches" line on the same frame.
fn search_header(
    ui: &mut Ui,
    chrome: &Chrome,
    search: &Search,
    query: &mut String,
    width: f32,
    empty: bool,
) -> SearchHeader {
    let m = &chrome.metrics;
    // A cached Area can be wider than this menu. Bound the separator too.
    ui.set_max_width(width);
    let id = state_id(ui.ctx()).with("search");
    let field = field::text_edit(query, &search.hint, width).id(id);
    if ui.add(field).changed() {
        ui.ctx().request_repaint();
    }
    ui.separator();
    let measured = SearchHeader {
        height: ui.cursor().top() - ui.min_rect().top(),
        gap: ui.spacing().item_spacing.y,
    };
    if empty && !query.trim().is_empty() {
        let (row, response) =
            ui.allocate_exact_size(vec2(width, m.menu_row_height), Sense::hover());
        response.widget_info(|| WidgetInfo::labeled(Role::Label, true, &search.empty));
        let ink = chrome
            .palette
            .text
            .gamma_multiply(chrome.style.weak_alpha as f32);
        let galley =
            ui.painter()
                .layout_no_wrap(search.empty.clone(), Chrome::menu_font(ui.style()), ink);
        let at = pos2(
            row.left() + m.menu_row_padding.x,
            row.center().y - galley.size().y / 2.0,
        );
        ui.painter().galley(at, galley, ink);
    }
    measured
}

/// The rows of one level, inside its scroll area.
#[expect(
    clippy::too_many_arguments,
    reason = "one level's inputs, called from one place"
)]
fn level_rows(
    ui: &mut Ui,
    chrome: &Chrome,
    level: usize,
    entries: &[Entry],
    layout: &Layout,
    nav: &mut Nav,
    menus: &[Menu],
    view: &View,
    id: Id,
) -> (Vec<Rect>, Option<usize>, Option<usize>) {
    let viewport = ui.ctx().viewport_id();
    let (content, _) = ui.allocate_exact_size(layout.size, Sense::hover());
    let mut rows = Vec::with_capacity(entries.len());
    let mut y = content.top();
    for height in &layout.heights {
        rows.push(Rect::from_x_y_ranges(content.x_range(), y..=y + height));
        y += height;
    }
    let mut under = None;
    let mut activated = None;
    for (index, (entry, row_rect)) in entries.iter().zip(&rows).enumerate() {
        let response = ui.interact(
            *row_rect,
            id.with(index),
            crate::titlebar::sense(ui, Sense::click()),
        );
        if let Entry::Row(row) = entry {
            response.widget_info(|| WidgetInfo::labeled(Role::Button, row.enabled, &row.label));
            if let Some(checked) = row.checked {
                // A choice is one of a group, ticked or not: a radio menu
                // item to assistive technology and the drive layer.
                ui.ctx().accesskit_node_builder(response.id, |node| {
                    node.set_role(egui::accesskit::Role::MenuItemRadio);
                    node.set_toggled(if checked {
                        egui::accesskit::Toggled::True
                    } else {
                        egui::accesskit::Toggled::False
                    });
                });
            }
            if row.enabled && response.clicked() && !response.clicked_by(PointerButton::Primary) {
                activated = Some(index);
            }
            if let Some(tip) = ui
                .ctx()
                .data(|d| {
                    d.get_temp::<Vec<(&'static str, String)>>(crate::window_id(
                        viewport,
                        "toolkit.anchored-tooltips",
                    ))
                })
                .and_then(|tips| {
                    tips.into_iter()
                        .find(|(id, _)| Some(*id) == row.id.as_deref())
                        .map(|(_, tip)| tip)
                })
            {
                crate::tooltip::attach(&response, &tip, false, Some(ui.clip_rect()));
            }
        }
        if response.contains_pointer() {
            under = Some(index);
        }
    }
    // A moving pointer highlights the row under it, unless it is heading
    // for the open submenu.
    let heading = view
        .deeper
        .is_some_and(|r| ui.input(|i| i.pointer.is_moving_towards_rect(&r)));
    if let (Some(index), Some(origin)) = (under, view.hover)
        && !heading
    {
        let preview = nav.preview(level, index, origin);
        if nav.vertical_root
            && chrome.narrow_form != NarrowForm::Cascade
            && narrow::needed(ui, chrome, entries, index, level == 0)
        {
            nav.close_below(level);
            nav.highlight[level] = Some(index);
            nav.depth = level;
        } else {
            nav.hover(level, index, menus);
        }
        nav.state[level].preview = preview;
    }
    if view.keyed
        && let Some(row) = nav
            .highlight()
            .get(level)
            .copied()
            .flatten()
            .and_then(|i| rows.get(i))
    {
        // At once, as a native menu does: an animated scroll would leave a
        // keyboard-opened submenu's row out of view for several frames.
        ui.scroll_to_rect_animation(*row, None, egui::style::ScrollAnimation::none());
    }
    paint(ui, chrome, level, entries, layout, &rows, nav);
    (rows, under, activated)
}

fn paint(
    ui: &Ui,
    chrome: &Chrome,
    level: usize,
    entries: &[Entry],
    layout: &Layout,
    rows: &[Rect],
    nav: &Nav,
) {
    let (p, m) = (&chrome.palette, &chrome.metrics);
    let painter = ui.painter();
    let ppp = ui.ctx().pixels_per_point();
    let highlighted = nav.highlight().get(level).copied().flatten();
    for (index, ((entry, rect), line)) in entries.iter().zip(rows).zip(&layout.lines).enumerate() {
        match (entry, line) {
            // The band's own height is the gap between two groups.
            (Entry::Separator, _) => {}
            (Entry::Row(row), Some((label, right))) => {
                let lit = highlighted == Some(index) && row.enabled;
                let parent = lit && nav.submenu_open(level);
                // A row whose submenu is open shows the neutral hover fill;
                // the highlighted row the menu highlight (§3.5).
                let (fill, ink) = if parent {
                    (Some(p.hover), p.text)
                } else if lit {
                    (Some(p.menu_highlight), p.menu_highlight_text)
                } else {
                    (None, p.text)
                };
                if let Some(fill) = fill {
                    painter.rect_filled(*rect, m.menu_highlight_radius, fill);
                }
                let ink = if row.enabled {
                    ink
                } else {
                    ink.gamma_multiply(chrome.style.disabled_alpha as f32)
                };
                let x = rect.left() + m.menu_row_padding.x;
                if row.checked == Some(true)
                    && let Some(tick) = &layout.tick
                {
                    let at = pos2(x, rect.center().y - tick.size().y / 2.0).round_to_pixels(ppp);
                    painter.galley(at, tick.clone(), ink);
                }
                let x = x + layout.gutter;
                let at = pos2(x, rect.center().y - label.size().y / 2.0).round_to_pixels(ppp);
                painter.galley(at, label.clone(), ink);
                if row.is_submenu() {
                    let (width, height) = design::geometry::MENU_ARROW;
                    let half = vec2(width, height) * (layout.arrow_side / 2.0);
                    let center = pos2(
                        rect.right() - m.menu_row_padding.x - layout.arrow_side / 2.0,
                        rect.center().y,
                    );
                    let base = (center.x - half.x).round_to_pixels(ppp);
                    painter.add(egui::Shape::convex_polygon(
                        vec![
                            pos2(base, center.y - half.y),
                            center + vec2(half.x, 0.0),
                            pos2(base, center.y + half.y),
                        ],
                        ink,
                        Stroke::NONE,
                    ));
                } else if let Some(right) = right {
                    let tint = ink.gamma_multiply(chrome.style.weak_alpha as f32);
                    let x = rect.right() - m.menu_row_padding.x - right.size().x;
                    let at = pos2(x, rect.center().y - right.size().y / 2.0).round_to_pixels(ppp);
                    painter.galley(at, right.clone(), tint);
                }
            }
            (Entry::Row(_), None) => {}
        }
    }
}

// The frame's child UI belongs only to this menu level. Its scroll area
// and rows inherit this animation; other scroll areas keep egui's default.
fn configure_scroll(ui: &mut Ui, chrome: &Chrome) {
    ui.style_mut().scroll_animation.points_per_second = chrome.style.menu_scroll_speed as f32;
}

#[cfg(test)]
mod tests {
    use super::*;

    fn draw_help(ctx: &Context, compact: bool, size: Vec2) -> Option<Rect> {
        let input = egui::RawInput {
            screen_rect: Some(Rect::from_min_size(Pos2::ZERO, size)),
            ..Default::default()
        };
        ctx.run_ui(input, |ui| {
            let menus = [Menu {
                title: "Help".into(),
                entries: ["One", "Two", "Three", "Four", "About"]
                    .map(|id| Entry::Row(Row::command(id, id, None, true)))
                    .into(),
            }];
            let search = Search::new(0);
            if compact {
                let anchor = Rect::from_min_size(Pos2::ZERO, vec2(60.0, 24.0));
                compact_picked(ui, &menus, Some(&search), anchor);
            } else {
                ui.horizontal(|ui| {
                    ui.add_space(size.x - 90.0);
                    bar_picked(ui, &menus, Some(&search));
                });
            }
        })
        .drop_without_applying_deltas();
        let key = state_id(ctx);
        let state = ctx.data(|d| d.get_temp::<State>(key)).unwrap();
        state.frames.last().copied()
    }

    fn open_help(ctx: &Context, compact: bool) -> Rect {
        let size = vec2(800.0, 600.0);
        draw_help(ctx, compact, size);
        open_path(ctx, &["Help".into()]).unwrap();
        draw_help(ctx, compact, size);
        draw_help(ctx, compact, size).unwrap()
    }

    /// A tall submenu takes a scroll bar's width as well. Sweep the window's
    /// width so that every edge falls within that width at some step, and its
    /// height across the point where a shorter submenu starts to scroll. Rows
    /// before the one that opens it put that row low in the window.
    #[test]
    fn a_scrolling_submenu_stays_in_the_window_and_off_its_parent_row() {
        let ctx = Context::default();
        crate::install(&ctx, &crate::Theme::embedded());
        let edge = Chrome::of(&ctx).metrics.edge_gap;
        let plain = |n: usize| Entry::Row(Row::command("row", format!("Row {n}"), None, true));
        let menus = |before: usize, rows: usize| {
            let more = Entry::Row(Row::submenu("More", (0..rows).map(plain).collect()));
            [Menu {
                title: "File".into(),
                entries: (0..before).map(plain).chain([more]).collect(),
            }]
        };
        let tall = (200..700).step_by(3).map(|width| (0, 40, width, 300));
        let near = (150..330).step_by(7).flat_map(|height| {
            (200..700)
                .step_by(23)
                .map(move |width| (0, 8, width, height))
        });
        let low = (200..700).step_by(5).map(|width| (6, 8, width, 300));
        let cases: Vec<(usize, usize, i32, i32)> = tall.chain(near).chain(low).collect();
        let mut placed = [0; 4];
        // From the parent's bottom edge to the middle of its last row.
        let mut last_row = 0.0;
        let mut scrolled = [0; 2];
        for at_right in [false, true] {
            for &(before, rows, width, height) in &cases {
                let menus = menus(before, rows);
                let size = vec2(width as f32, height as f32);
                let draw = || {
                    let input = egui::RawInput {
                        screen_rect: Some(Rect::from_min_size(Pos2::ZERO, size)),
                        ..Default::default()
                    };
                    ctx.run_ui(input, |ui| {
                        ui.horizontal(|ui| {
                            if at_right {
                                ui.add_space(size.x - 60.0);
                            }
                            bar_picked(ui, &menus, None);
                        });
                    })
                    .drop_without_applying_deltas();
                };
                draw();
                open_path(&ctx, &["File".into(), "More".into()]).unwrap();
                draw();
                draw();
                let key = state_id(&ctx);
                let frames = ctx.data(|d| d.get_temp::<State>(key)).unwrap().frames;
                let [parent, child] = frames[..] else {
                    panic!("both levels show at {size:?}: {frames:?}");
                };
                let case = format!(
                    "{before}+{rows} rows, {size:?}, right {at_right}: {parent:?} {child:?}"
                );
                if before == 0 {
                    last_row = parent.height() * 0.5;
                }
                let opener = parent.bottom() - last_row;
                if before == 0 && rows == 8 {
                    let content = 8.0 * Chrome::of(&ctx).metrics.menu_row_height;
                    scrolled[usize::from(child.height() < content)] += 1;
                }
                assert!(
                    child.right() <= size.x - edge + 0.5,
                    "past the edge, {case}"
                );
                // Beside its parent on either side, or below or above its opener row.
                if child.left() >= parent.right() {
                    placed[0] += 1;
                } else if child.right() <= parent.left() {
                    placed[1] += 1;
                } else {
                    placed[if child.top() > opener { 2 } else { 3 }] += 1;
                    assert!(
                        !child.y_range().contains(opener),
                        "over the row that opened it, {case}"
                    );
                }
            }
        }
        assert!(
            placed.iter().all(|n| *n > 0),
            "all four places tried: {placed:?}"
        );
        assert!(
            scrolled.iter().all(|n| *n > 0),
            "the short submenu both fits and scrolls: {scrolled:?}"
        );
    }

    #[test]
    fn search_header_leaves_no_gutter_when_the_drawn_rows_fit() {
        let ctx = Context::default();
        crate::install(&ctx, &crate::Theme::embedded());
        ctx.global_style_mut(|style| {
            // egui rounds the widget rect to its UI grid. Even a fraction
            // of a point too much in the estimate adds a whole scrollbar.
            style.spacing.interact_size.y = 32.01;
            style.spacing.item_spacing.y = 4.0;
            style.spacing.scroll = egui::style::ScrollStyle::solid();
        });
        let full = open_help(&ctx, false);
        let field = ctx.read_response(search_field_id()).unwrap().rect;
        let height = full.bottom() + Chrome::of(&ctx).metrics.edge_gap;
        let fit = draw_help(&ctx, false, vec2(800.0, height)).unwrap();
        assert_eq!(fit, full, "{field:?}");
    }

    #[test]
    fn a_changed_search_header_is_laid_out_again_in_the_same_frame() {
        let field_height = |ctx: &Context, height: f32| {
            ctx.global_style_mut(|style| {
                style.spacing.interact_size.y = height;
                style.spacing.item_spacing.y = 4.0;
                style.spacing.scroll = egui::style::ScrollStyle::solid();
            });
        };
        // egui snaps places to 1/32 pt, so two layouts of the same menu can
        // differ by that. A wrong header costs a whole scrollbar, about 10 pt.
        let same = |a: Rect, b: Rect| {
            let off = (a.min - b.min).length().max((a.max - b.max).length());
            assert!(off < 0.1, "{off} {a:?} {b:?}");
        };
        // The style changes while the menu is open.
        let ctx = Context::default();
        crate::install(&ctx, &crate::Theme::embedded());
        field_height(&ctx, 32.0);
        let full = open_help(&ctx, false);
        let fit = vec2(800.0, full.bottom() + Chrome::of(&ctx).metrics.edge_gap);
        field_height(&ctx, 60.0);
        draw_help(&ctx, false, fit);
        let tall = draw_help(&ctx, false, fit).unwrap();
        assert!(tall.width() > full.width(), "it scrolls: {tall:?} {full:?}");
        field_height(&ctx, 32.0);
        same(draw_help(&ctx, false, fit).unwrap(), full);

        // The window leaves the drill-in form, which keeps no drawn header.
        let ctx = Context::default();
        crate::install(&ctx, &crate::Theme::embedded());
        let mut chrome = Chrome::of(&ctx);
        chrome.narrow_form = NarrowForm::DrillIn;
        crate::chrome::install(&ctx, &chrome);
        field_height(&ctx, 32.01);
        let full = open_help(&ctx, true);
        let height = full.bottom() + chrome.metrics.edge_gap;
        for _ in 0..2 {
            draw_help(&ctx, true, vec2(180.0, height));
        }
        same(draw_help(&ctx, true, vec2(800.0, height)).unwrap(), full);
    }

    #[test]
    fn a_search_header_moved_by_rounding_is_the_same_header() {
        let at = |height| SearchHeader { height, gap: 4.0 };
        assert!(at(46.0).is(Some(at(46.0 - 1.0 / 65536.0))));
        assert!(!at(46.0).is(Some(at(46.01))));
        assert!(!at(46.0).is(None));
    }

    #[test]
    fn compact_search_fits_after_the_window_narrows() {
        for (form, width) in [(NarrowForm::DrillIn, 180.0), (NarrowForm::Cascade, 380.0)] {
            let ctx = Context::default();
            crate::install(&ctx, &crate::Theme::embedded());
            let mut chrome = Chrome::of(&ctx);
            chrome.narrow_form = form;
            crate::chrome::install(&ctx, &chrome);
            open_help(&ctx, true);
            let size = vec2(width, 600.0);
            draw_help(&ctx, true, size);
            let menu = draw_help(&ctx, true, size).unwrap();
            let field = ctx.read_response(search_field_id()).unwrap().rect;
            assert!(menu.contains_rect(field), "{form:?} {menu:?} {field:?}");
            assert!(menu.right() <= width, "{form:?} {menu:?}");
        }
    }

    #[test]
    fn bar_search_reserves_the_field_width_at_the_right_edge() {
        for cached in [false, true] {
            let ctx = Context::default();
            crate::install(&ctx, &crate::Theme::embedded());
            if cached {
                open_help(&ctx, false);
            }
            let mut chrome = Chrome::of(&ctx);
            chrome.metrics.menu_min_width = 160.0;
            chrome.style.menu_search_width = 220.0;
            crate::chrome::install(&ctx, &chrome);
            let menu = if cached {
                draw_help(&ctx, false, vec2(800.0, 600.0)).unwrap()
            } else {
                open_help(&ctx, false)
            };
            let field = ctx.read_response(search_field_id()).unwrap().rect;
            assert_eq!(field.width(), 220.0, "{menu:?} {field:?}");
            assert!(menu.right() <= 800.0 - chrome.metrics.edge_gap, "{menu:?}");
        }
    }

    #[test]
    fn command_menu_corners_are_independent_of_other_surfaces() {
        let ctx = Context::default();
        crate::install(&ctx, &crate::Theme::embedded());
        ctx.run_ui(Default::default(), |ui| {
            let chrome = Chrome::of(ui.ctx());
            let point = egui::CornerRadius::same;
            assert_eq!(frame(ui).corner_radius, point(4));
            assert_eq!(frame(ui).corner_radius, point(chrome.style.menu_radius));
            assert_eq!(chrome.metrics.menu_highlight_radius, 0);
            assert_ne!(chrome.metrics.radius, chrome.style.menu_radius);
            assert_eq!(
                Frame::popup(ui.style()).corner_radius,
                point(chrome.metrics.radius)
            );
            assert_eq!(
                Frame::window(ui.style()).corner_radius,
                point(chrome.metrics.radius_lg)
            );
        })
        .drop_without_applying_deltas();
    }

    #[test]
    fn sizing_discard_follows_open_transitions_not_frame_gaps() {
        for max_passes in [1, 3] {
            let ctx = Context::default();
            crate::install(&ctx, &crate::Theme::embedded());
            ctx.options_mut(|o| o.max_passes = std::num::NonZeroUsize::new(max_passes).unwrap());
            let passes = std::cell::Cell::new(0);
            let draw = |ui: &mut Ui| {
                passes.set(passes.get() + 1);
                anchored(
                    ui,
                    Id::unique("lifecycle"),
                    Rect::NOTHING,
                    &mut true,
                    Menu {
                        title: "Test".into(),
                        entries: vec![Entry::Row(Row::command("test", "Test", None, true))],
                    },
                    &[],
                );
            };
            ctx.run_ui(Default::default(), draw)
                .drop_without_applying_deltas();
            assert_eq!(
                passes.replace(0),
                max_passes.min(2),
                "one discard on opening"
            );
            // No menu is drawn for several frames, but it remains open.
            for _ in 0..3 {
                ctx.run_ui(Default::default(), |_| {})
                    .drop_without_applying_deltas();
            }
            let other = egui::ViewportId::from_hash_of("other");
            let mut input = egui::RawInput {
                viewport_id: other,
                ..Default::default()
            };
            input.viewports.insert(other, Default::default());
            ctx.run_ui(input, |_| {}).drop_without_applying_deltas();
            ctx.run_ui(Default::default(), draw)
                .drop_without_applying_deltas();
            assert_eq!(
                passes.replace(0),
                1,
                "skips and other viewports do not reopen a menu"
            );
            ctx.run_ui(Default::default(), |ui| {
                anchored(
                    ui,
                    Id::unique("lifecycle"),
                    Rect::NOTHING,
                    &mut false,
                    Menu {
                        title: "Test".into(),
                        entries: vec![],
                    },
                    &[],
                );
            })
            .drop_without_applying_deltas();
            ctx.options_mut(|o| o.max_passes = std::num::NonZeroUsize::new(3).unwrap());
            ctx.run_ui(Default::default(), draw)
                .drop_without_applying_deltas();
            assert_eq!(
                passes.get(),
                2,
                "consecutive close/reopen gets one new discard"
            );
        }
    }

    #[test]
    fn a_width_bounded_short_menu_keeps_its_measured_height() {
        let ctx = Context::default();
        crate::install(&ctx, &crate::Theme::embedded());
        for pass in 0..5 {
            let mut out = ctx.run_ui(
                egui::RawInput {
                    screen_rect: Some(Rect::from_min_size(Pos2::ZERO, vec2(420.0, 260.0))),
                    time: Some(pass as f64),
                    ..Default::default()
                },
                |ui| {
                    let chrome = Chrome::of(&ctx);
                    let menus = [Menu {
                        title: "File".into(),
                        entries: vec![Entry::Row(Row::command("quit", "Quit", None, true))],
                    }];
                    let layout = Layout::new(ui, &chrome, &menus[0].entries, 180.0);
                    let margin = Frame::menu(ui.style()).total_margin().sum();
                    let mut nav = Nav::default();
                    nav.open(0);
                    let shown = show_level(
                        &ctx,
                        &chrome,
                        0,
                        &menus[0].entries,
                        &layout,
                        Rect::from_min_size(pos2(4.0, 38.0), layout.size + margin),
                        &mut nav,
                        &menus,
                        View {
                            max_height: 210.0,
                            max_width: Some(180.0),
                            ..Default::default()
                        },
                        None,
                    );
                    if pass > 2 {
                        assert!(
                            shown.frame.height() <= layout.size.y + margin.y + 1.0,
                            "a short menu must not fill the available window height"
                        );
                        assert!(shown.bar.is_none());
                    }
                },
            );
            out.textures_delta.clear();
        }
    }

    #[test]
    fn a_covered_bar_closes_only_its_own_state_and_keeps_the_layer() {
        for own_layer in [true, false] {
            let ctx = Context::default();
            let state_key = state_id(&ctx);
            crate::install(&ctx, &crate::Theme::embedded());
            let mut out = ctx.run_ui(egui::RawInput::default(), |ui| {
                let layer = if own_layer {
                    ui.layer_id()
                } else {
                    egui::LayerId::new(egui::Order::Foreground, Id::unique("dialog-menu"))
                };
                let mut st = State {
                    layer: Some(layer),
                    ..Default::default()
                };
                st.nav.open(0);
                ctx.data_mut(|d| d.insert_temp(state_key, st));
                ui.disable();
                let _ = bar(ui, &[]);
                let st = ctx.data(|d| d.get_temp::<State>(state_key)).unwrap();
                assert_eq!(st.layer, Some(layer));
                assert_eq!(st.nav.open, if own_layer { None } else { Some(0) });
            });
            out.textures_delta.clear();
        }
    }

    #[test]
    fn a_short_window_keeps_the_menu_below_its_icon_and_only_scrolls_vertically() {
        let ctx = Context::default();
        crate::install(&ctx, &crate::Theme::embedded());
        ctx.global_style_mut(|style| style.spacing.scroll.floating = false);
        let anchor = Rect::from_min_size(pos2(350.0, 10.0), vec2(24.0, 24.0));
        let mut open = true;
        let mut frame = Rect::NOTHING;
        for pass in 0..40 {
            let mut out = ctx.run_ui(
                egui::RawInput {
                    screen_rect: Some(Rect::from_min_size(Pos2::ZERO, vec2(400.0, 160.0))),
                    time: Some(pass as f64),
                    ..Default::default()
                },
                |ui| {
                    let menu = Menu {
                        title: "Macros".into(),
                        entries: (0..20)
                            .map(|n| {
                                Entry::Row(Row::command("macro", format!("Macro {n}"), None, true))
                            })
                            .collect(),
                    };
                    let _ = anchored(
                        ui,
                        Id::unique("short-menu"),
                        anchor,
                        &mut open,
                        menu.clone(),
                        &[],
                    );
                    let cache_id = crate::window_id(ctx.viewport_id(), "toolkit.anchored-input");
                    let cache = ctx.data(|d| d.get_temp::<AnchoredInput>(cache_id)).unwrap();
                    frame = cache.frame;
                    // Render this same bounded level directly to inspect its rows
                    // and scroll viewport, rather than relying on scrollbar paint.
                    let chrome = Chrome::of(&ctx);
                    let layout =
                        Layout::new(ui, &chrome, &menu.entries, chrome.metrics.menu_min_width);
                    let margin = Frame::menu(ui.style()).total_margin().sum();
                    let mut nav = Nav::default();
                    nav.open(0);
                    let menus = [menu];
                    let shown = show_level(
                        &ctx,
                        &chrome,
                        1,
                        &menus[0].entries,
                        &layout,
                        frame,
                        &mut nav,
                        &menus,
                        View {
                            max_height: (frame.height() - margin.y).max(0.0),
                            max_width: Some((frame.width() - margin.x).max(0.0)),
                            ..Default::default()
                        },
                        None,
                    );
                    if pass > 2 {
                        assert!(shown.bar.is_some(), "vertical overflow must scroll");
                        assert!(
                            shown.rows[0].width() <= shown.view.width() + 1.0,
                            "rows must fit without horizontal scrolling"
                        );
                        assert!(
                            (shown.frame.height() - margin.y - shown.view.height()).abs() < 1.0,
                            "no horizontal scrollbar gutter"
                        );
                    }
                },
            );
            out.textures_delta.clear();
        }
        assert!(open);
        assert_eq!(frame.top(), anchor.bottom());
        let bounds = ctx.content_rect().shrink(Chrome::of(&ctx).metrics.edge_gap);
        assert!(frame.bottom() <= bounds.bottom() + 1.0);
        assert!(frame.right() <= bounds.right() + 1.0);
    }

    #[test]
    fn menu_speed_moves_its_area_without_changing_other_scroll_areas() {
        let sample = |speed: f64, menu: bool| {
            let mut overlay = crate::theme::Overlay::default();
            overlay.style.insert(
                "menu_scroll_speed".into(),
                design::StyleValueSource::Number(speed),
            );
            let ctx = egui::Context::default();
            crate::install(
                &ctx,
                &crate::Theme::embedded().with_overlay(overlay).unwrap(),
            );
            let mut offset = 0.0;
            for (frame, time) in [0.0, 0.025, 0.05].into_iter().enumerate() {
                let mut output = ctx.run_ui(
                    egui::RawInput {
                        time: Some(time),
                        screen_rect: Some(Rect::from_min_size(
                            Pos2::ZERO,
                            egui::vec2(300.0, 200.0),
                        )),
                        ..Default::default()
                    },
                    |ui| {
                        egui::CentralPanel::default().show(ui, |ui| {
                            ui.scope(|ui| {
                                if menu {
                                    configure_scroll(ui, &Chrome::of(&ctx));
                                }
                                let out = ScrollArea::vertical().max_height(100.0).show(ui, |ui| {
                                    let (_, rect) = ui.allocate_space(egui::vec2(200.0, 400.0));
                                    if frame == 0 {
                                        ui.scroll_to_rect(
                                            Rect::from_min_size(
                                                rect.min + egui::vec2(0.0, 200.0),
                                                egui::vec2(10.0, 10.0),
                                            ),
                                            None,
                                        );
                                    }
                                });
                                offset = out.state.clamped_offset().y;
                            });
                        });
                    },
                );
                output.textures_delta.clear();
            }
            assert_eq!(
                ctx.global_style().scroll_animation,
                egui::style::ScrollAnimation::default()
            );
            offset
        };
        let slow = sample(100.0, true);
        let fast = sample(3000.0, true);
        assert!(fast > slow + 1.0, "menu offsets: slow={slow}, fast={fast}");
        assert_eq!(sample(100.0, false), sample(3000.0, false));
    }

    fn cmd(id: &'static str, enabled: bool) -> Entry {
        Entry::Row(Row::command(id, id, None, enabled))
    }

    /// File: new, (disabled), open, [recent ⏵ clear], —, close.
    /// Edit: undo. Help: about.
    fn menus() -> Vec<Menu> {
        vec![
            Menu {
                title: "File".into(),
                entries: vec![
                    cmd("new", true),
                    cmd("paste", false),
                    cmd("open", true),
                    Entry::Row(Row::submenu(
                        "recent",
                        vec![cmd("clear", true), cmd("none", false)],
                    )),
                    Entry::Separator,
                    cmd("close", true),
                ],
            },
            Menu {
                title: "Edit".into(),
                entries: vec![cmd("undo", true)],
            },
            Menu {
                title: "Help".into(),
                entries: vec![cmd("about", true)],
            },
        ]
    }

    fn opened() -> Nav {
        let mut nav = Nav::default();
        nav.open(0);
        nav
    }

    #[test]
    fn row_return_app_context_keeps_main_escape_and_left_on_hover() {
        check_hovered_submenu(false);
    }

    #[test]
    fn row_return_panel_submenu_stays_closed_until_the_pointer_moves() {
        check_hovered_submenu(true);
    }

    fn check_hovered_submenu(panel: bool) {
        for key in [Key::Escape, Key::ArrowLeft] {
            let ctx = Context::default();
            let menu = &menus()[0];
            let draw = |opening, events| {
                ctx.run_ui(
                    egui::RawInput {
                        events,
                        ..Default::default()
                    },
                    |ui| {
                        if panel {
                            panel_context_at(ui, menu, Pos2::ZERO, opening);
                        } else {
                            context_at(ui, menu, Pos2::ZERO, opening);
                        }
                    },
                )
                .drop_without_applying_deltas();
                current(&ctx)
            };
            draw(true, vec![]);
            let id = state_id(&ctx);
            let point = ctx.data(|d| {
                let rows = d.get_temp::<State>(id).unwrap().context_rows;
                let open = rows.iter().find(|(id, _)| id == "open").unwrap().1;
                open.center() + vec2(0.0, open.height())
            });
            let hovered = draw(false, vec![egui::Event::PointerMoved(point)]).unwrap();
            assert_eq!(hovered.path, [Some("recent".into()), None]);
            draw(
                false,
                vec![egui::Event::Key {
                    key,
                    pressed: true,
                    physical_key: None,
                    repeat: false,
                    modifiers: Modifiers::NONE,
                }],
            );
            let after = draw(false, vec![]);
            if panel {
                assert_eq!(after.unwrap().path, [Some("recent".into())]);
                let moved = draw(false, vec![egui::Event::PointerMoved(point + Vec2::X)]);
                assert_eq!(moved.unwrap().path, [Some("recent".into()), None]);
            } else if key == Key::Escape {
                assert!(after.is_none());
            } else {
                assert_eq!(after.unwrap().path, [None]);
            }
        }
    }

    #[test]
    fn row_menu_endpoints_and_escape_work_one_level_at_a_time() {
        let ctx = Context::default();
        let menu = &menus()[0];
        let draw = |opening, keys: &[Key]| {
            let events = keys
                .iter()
                .map(|&key| egui::Event::Key {
                    key,
                    physical_key: None,
                    pressed: true,
                    repeat: false,
                    modifiers: Modifiers::NONE,
                })
                .collect();
            ctx.run_ui(
                egui::RawInput {
                    events,
                    ..Default::default()
                },
                |ui| {
                    panel_context_at(ui, menu, Pos2::ZERO, opening);
                },
            )
            .drop_without_applying_deltas();
            current(&ctx)
        };
        assert_eq!(draw(true, &[]).unwrap().path, [None]);
        assert_eq!(
            draw(false, &[Key::End]).unwrap().path,
            [Some("close".into())]
        );
        assert_eq!(
            draw(false, &[Key::Home]).unwrap().path,
            [Some("new".into())]
        );
        assert_eq!(
            draw(false, &[Key::End, Key::ArrowUp, Key::ArrowRight])
                .unwrap()
                .depth,
            1
        );
        assert_eq!(
            draw(false, &[Key::Escape]).unwrap().path,
            [Some("recent".into())]
        );
        assert!(draw(false, &[Key::Escape]).is_none());
    }

    #[test]
    fn down_and_up_skip_disabled_rows_and_separators_and_wrap() {
        let m = menus();
        let mut nav = opened();
        let downs: Vec<_> = (0..5)
            .map(|_| {
                nav.key(NavKey::Down, &m);
                nav.highlight()[0]
            })
            .collect();
        assert_eq!(downs, [Some(0), Some(2), Some(3), Some(5), Some(0)]);
        let mut nav = opened();
        nav.key(NavKey::Up, &m);
        assert_eq!(
            nav.highlight()[0],
            Some(5),
            "Up from nothing goes to the last enabled row"
        );
        nav.key(NavKey::Up, &m);
        assert_eq!(nav.highlight()[0], Some(3));
    }

    #[test]
    fn seat_choice_enter_keeps_a_hovered_submenu_sized() {
        let mut nav = opened();
        let menus = menus();
        nav.hover(0, 3, &menus);
        assert!(nav.state[1].just_opened);
        nav.state[1].just_opened = false;
        nav.key(NavKey::Right, &menus);
        assert_eq!(nav.depth(), 1);
        assert!(!nav.state[1].just_opened);
    }

    #[test]
    fn right_enters_a_submenu_or_opens_the_next_menu() {
        let m = menus();
        let mut nav = opened();
        nav.key(NavKey::Right, &m);
        assert_eq!(nav.open_menu(), Some(1), "nothing highlighted: next menu");
        nav.key(NavKey::Down, &m);
        nav.key(NavKey::Right, &m);
        assert_eq!(nav.open_menu(), Some(2), "command row: next menu");
        nav.key(NavKey::Right, &m);
        assert_eq!(
            nav.open_menu(),
            Some(0),
            "wraps from the last menu to the first"
        );
        assert_eq!(nav.highlight(), [None], "the highlight resets per menu");
        for _ in 0..3 {
            nav.key(NavKey::Down, &m);
        }
        nav.key(NavKey::Right, &m);
        assert_eq!(
            (nav.highlight(), nav.depth()),
            (&[Some(3), Some(0)][..], 1),
            "into the submenu, first enabled row"
        );
        nav.key(NavKey::Down, &m);
        assert_eq!(nav.highlight()[1], Some(0), "the only enabled row stays");
    }

    #[test]
    fn left_leaves_a_submenu_or_opens_the_previous_menu() {
        let m = menus();
        let mut nav = opened();
        for _ in 0..3 {
            nav.key(NavKey::Down, &m);
        }
        nav.key(NavKey::Right, &m);
        nav.key(NavKey::Left, &m);
        assert_eq!(
            (nav.highlight(), nav.depth()),
            (&[Some(3)][..], 0),
            "parent row stays highlighted"
        );
        nav.key(NavKey::Left, &m);
        assert_eq!(nav.open_menu(), Some(2), "wraps to the last menu");
    }

    #[test]
    fn enter_runs_enabled_commands_only_and_escape_closes() {
        let m = menus();
        let mut nav = opened();
        assert_eq!(
            nav.key(NavKey::Enter, &m),
            Outcome::Stay,
            "nothing highlighted"
        );
        nav.key(NavKey::Down, &m);
        nav.key(NavKey::Down, &m);
        assert_eq!(nav.key(NavKey::Enter, &m), Outcome::Run("open".into()));
        assert_eq!(nav.open_menu(), None, "running closes every menu");
        let mut nav = opened();
        nav.hover(0, 1, &m);
        assert_eq!(
            nav.highlight()[0],
            None,
            "a disabled row is never highlighted"
        );
        assert_eq!(nav.key(NavKey::Enter, &m), Outcome::Stay);
        nav.hover(0, 3, &m);
        assert!(
            nav.submenu_open(0),
            "hovering a submenu row shows its submenu"
        );
        assert_eq!(nav.depth(), 0, "the keyboard stays on the parent level");
        nav.key(NavKey::Enter, &m);
        assert_eq!(
            (nav.depth(), nav.highlight()[1]),
            (1, Some(0)),
            "Enter moves into it like Right"
        );
        assert_eq!(nav.key(NavKey::Escape, &m), Outcome::Closed);
        assert_eq!(nav, Nav::default());
    }

    #[test]
    fn hover_and_keys_share_one_highlight() {
        let m = menus();
        let mut nav = opened();
        nav.hover(0, 2, &m);
        nav.key(NavKey::Down, &m);
        assert_eq!(
            nav.highlight()[0],
            Some(3),
            "keys move on from the hovered row"
        );
    }

    #[test]
    fn anchored_navigation_jumps_wraps_and_distinguishes_edit_activation() {
        let menus = [Menu {
            title: "Macros".into(),
            entries: vec![
                cmd("alpha", true),
                cmd("absent", false),
                Entry::Separator,
                cmd("another", true),
                cmd("beta", true),
            ],
        }];
        let mut nav = Nav::default();
        nav.open(0);
        nav.jump('A', &menus);
        assert_eq!(nav.highlight(), [Some(0)]);
        nav.jump('a', &menus);
        assert_eq!(nav.highlight(), [Some(3)]);
        nav.jump('a', &menus);
        assert_eq!(nav.highlight(), [Some(0)]);
        assert_eq!(
            nav.activate(&menus, true),
            Some(Pick {
                id: "alpha",
                edit: true
            })
        );
        assert_eq!(nav.open_menu(), None);
        nav.open(0);
        nav.key(NavKey::Up, &menus);
        assert_eq!(
            nav.activate(&menus, false),
            Some(Pick {
                id: "beta",
                edit: false
            })
        );
        nav.open(0);
        assert_eq!(nav.key(NavKey::Escape, &menus), Outcome::Closed);
    }

    #[test]
    fn anchored_input_is_taken_before_the_application_draws() {
        let ctx = Context::default();
        let viewport = ctx.viewport_id();
        let id = Id::unique("anchored-test");
        let scoped = id.with(ctx.viewport_id());
        let menus = vec![Menu {
            title: "Macros".into(),
            entries: vec![cmd("alpha", true), cmd("hello", true)],
        }];
        let mut nav = Nav::default();
        nav.open(0);
        ctx.data_mut(|d| {
            d.insert_temp(scoped, nav);
            d.insert_temp(
                crate::window_id(viewport, "toolkit.anchored-input"),
                AnchoredInput {
                    id: scoped,
                    menus: menus.clone(),
                    result: None,
                    handled: false,
                    keyed: false,
                    frame: Rect::NOTHING,
                    anchor: Rect::NOTHING,
                },
            );
        });
        let mut open = true;
        let mut out = ctx.run_ui(
            egui::RawInput {
                events: vec![
                    egui::Event::Text("h".into()),
                    egui::Event::Key {
                        key: Key::Enter,
                        physical_key: None,
                        pressed: true,
                        repeat: false,
                        modifiers: Modifiers::SHIFT,
                    },
                ],
                ..Default::default()
            },
            |ui| {
                anchored_keyboard(&ctx);
                assert!(
                    ctx.input(|i| i.events.is_empty()),
                    "app content sees neither the letter nor Enter"
                );
                let pick = anchored(ui, id, Rect::NOTHING, &mut open, menus[0].clone(), &[]);
                assert_eq!(
                    pick,
                    Some(Pick {
                        id: "hello",
                        edit: true
                    })
                );
            },
        );
        out.textures_delta.clear();
        assert!(!open);
        assert!(!is_open(&ctx));
    }

    #[test]
    fn validate_drops_what_the_model_lost() {
        let mut m = menus();
        let mut nav = opened();
        nav.hover(0, 3, &m);
        nav.key(NavKey::Right, &m);
        assert_eq!((nav.highlight(), nav.depth()), (&[Some(3), Some(0)][..], 1));
        m[0].entries[3] = cmd("recent", true);
        nav.validate(&m);
        assert_eq!(
            (nav.highlight(), nav.depth()),
            (&[Some(3)][..], 0),
            "no longer a submenu: its level closes"
        );
        m[0].entries.truncate(2);
        nav.validate(&m);
        assert_eq!(nav.highlight(), [None], "the row is gone");
        m.clear();
        nav.validate(&m);
        assert_eq!(nav, Nav::default(), "the menu is gone");
    }

    #[test]
    fn a_level_with_choices_gives_every_label_the_tick_gutter() {
        let ctx = Context::default();
        let mut output = ctx.run_ui(egui::RawInput::default(), |ui| {
            let chrome = Chrome::of(ui.ctx());
            let plain = Layout::new(ui, &chrome, &[cmd("alpha", true), cmd("beta", true)], 0.0);
            assert_eq!(
                (plain.gutter, plain.tick.is_some()),
                (0.0, false),
                "no choices, no gutter"
            );
            let mixed = [
                Entry::Row(Row::choice("alpha", "alpha", None, true, false)),
                cmd("beta", true),
            ];
            let choices = Layout::new(ui, &chrome, &mixed, 0.0);
            let tick = ui.painter().layout_no_wrap(
                TICK_GUTTER.to_owned(),
                Chrome::menu_font(ui.style()),
                Color32::PLACEHOLDER,
            );
            assert_eq!(
                choices.gutter,
                tick.size().x,
                "\"✔ \" wide, for every row of the level"
            );
            assert!(choices.tick.is_some());
            assert_eq!(
                choices.size.x,
                plain.size.x + choices.gutter,
                "the level widens by the gutter"
            );
        });
        output.textures_delta.clear();
        assert_eq!(Row::choice("a", "A", None, true, true).checked, Some(true));
        assert_eq!(Row::command("a", "A", None, true).checked, None);
    }

    #[test]
    fn separators_never_lead_trail_or_double() {
        let s = || Entry::Separator;
        let tidied = tidy(vec![s(), cmd("a", true), s(), s(), cmd("b", true), s()]);
        assert_eq!(tidied, vec![cmd("a", true), s(), cmd("b", true)]);
        assert!(
            !Row::submenu("x", vec![cmd("a", false)]).enabled,
            "no enabled child, no enabled submenu"
        );
    }
}
#[test]
fn anchored_placement_aligns_to_the_icon_and_clamps_the_full_frame() {
    let bounds = Rect::from_min_max(pos2(0.0, 0.0), pos2(1275.0, 800.0));
    let anchor = Rect::from_min_size(pos2(1200.0, 20.0), vec2(24.0, 24.0));
    let rect = anchored_rect(anchor, vec2(220.0, 100.0), bounds);
    assert_eq!(rect.right(), anchor.right());
    assert_eq!(rect.top(), anchor.bottom());
    assert!(bounds.contains_rect(rect));
    let oversized = anchored_rect(anchor, vec2(2000.0, 1000.0), bounds);
    assert_eq!(
        oversized,
        Rect::from_min_max(pos2(bounds.left(), anchor.bottom()), bounds.max)
    );
    let bottom = anchored_rect(
        anchor.translate(vec2(0.0, 740.0)),
        vec2(220.0, 100.0),
        bounds,
    );
    assert!(bounds.contains_rect(bottom));
    assert_eq!(bottom.top(), 784.0);
    assert_eq!(bottom.bottom(), bounds.bottom());
}
