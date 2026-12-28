// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright 2026 Mark Constable <mc@mixviu.ai>
//! Compositor key bindings, with independent key ownership on each seat.
//!
//! The filter ([`policy::bindings`]) runs in seat's keyboard path,
//! after xkb has processed the key and before the engine's own shortcut routing and
//! the client: [`key`] decides, and a key it takes (the press and, by the
//! release rule, its release) never reaches a client. Physical and
//! Bus-injected keys on both seats share that path.
//!
//! The table exists once the Bus pass has named the profile ([`Bindings::
//! ensure`], `nested` or `kms-live`); before that every key is forwarded.
//! Actions that touch only this state or the session run here (the toggle,
//! the VT switch, the nested exit); window and workspace actions are queued
//! and run by the same Bus pass through the comp commands' code
//! (`policy_host::control::apply_bindings`), so a chord and its command share
//! one primitive.
//!
//! The user keys come first ([`policy::user_keys`], §6.0): bare F1–F12 and
//! Right Ctrl/Alt/Shift + arrows, matched side-exact on the evdev code. A
//! user key fires the user's binding, goes on when the user bound it
//! passthrough, and is otherwise swallowed; it never reaches the table
//! below or a client. A `comp` command runs in the Bus pass through the comp
//! commands' own parser and code; any other command is sent over the comp port's
//! Bus client, fire-and-forget. The keymap is the session user's keymap.v1
//! file ([`user_keymap_path`]), followed live by an inotify watch.

use std::collections::{HashSet, VecDeque};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use policy::bindings::{
    BindingAction, BindingProfile, BindingState, KeyDisposition, Modifiers, ScreenshotLaunch,
};
use policy::user_keys::{UserFire, UserKeys, parse_keymap};
use smithay::input::keyboard::ModifiersState;

use crate::state::Loop;

/// Overrides the user keymap's path (tests, a second session).
pub const USER_KEYMAP_ENV: &str = "MIX_VIUD_USER_KEYMAP";

/// The user keys' auto-repeat, which viud runs itself for a row with
/// `repeat: allow` (the client never sees the key to repeat it). The same
/// delay and rate the seat advertises (`dispatcher` seat factory: 600 ms,
/// 25 per second).
const REPEAT_DELAY: Duration = Duration::from_millis(600);
const REPEAT_INTERVAL: Duration = Duration::from_millis(40);

/// Bus fires waiting for the comp port. With no port nothing drains them,
/// so the queue is bounded and the oldest goes first.
const MAX_BUS_FIRES: usize = 32;
/// A Bus fire older than this when the port drains it is dropped.
const BUS_FIRE_TTL: Duration = Duration::from_secs(2);

#[derive(Debug, Default)]
pub struct Bindings {
    agent: Option<Box<Bindings>>,
    pub stop_agent: bool,
    /// The user-key layer, ahead of the table.
    pub user: UserKeys,
    /// User-key commands fired since start, and the last one.
    pub user_fired: u64,
    pub user_last: Option<&'static str>,
    user_keymap: Option<UserKeymap>,
    /// `comp` commands waiting for the Bus pass.
    comp_fires: Vec<UserFire>,
    /// Other services' commands waiting for the comp port.
    bus_fires: VecDeque<(Instant, UserFire)>,
    state: Option<BindingState>,
    menu_keys: HashSet<u32>,
    /// Window/workspace actions waiting for the Bus pass.
    pending: Vec<BindingAction>,
    /// Print Screen presses waiting for the launcher (viud's executor).
    launches: Vec<ScreenshotLaunch>,
    /// Actions fired since start, and the last one (`viud.truth`).
    pub fired: u64,
    pub last: Option<&'static str>,
    /// The last key edge on this seat [`key`] saw (the `key_handled` inputs for
    /// an injected key). Cleared by the injector before each edge.
    pub last_edge: Option<KeyEdge>,
}

/// One key edge as the filter saw it.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct KeyEdge {
    /// A binding took it (its press acted, or its release was swallowed).
    pub took: bool,
    /// Its symbol is a modifier: a prefix for a later chord, handled even
    /// with no focused client.
    pub modifier: bool,
}

impl Bindings {
    fn sync_interception(&mut self, enabled: bool) {
        if let Some(state) = self.state.as_mut()
            && state.enabled() != enabled
        {
            state.toggle_interception();
        }
        if let Some(agent) = self.agent.as_mut() {
            agent.sync_interception(enabled);
        }
    }
    pub fn for_seat_mut(&mut self, seat: surfaces::SeatKind) -> &mut Self {
        if seat == surfaces::SeatKind::Human {
            return self;
        }
        let rows = self.user.rows().to_vec();
        let profile = self
            .state
            .as_ref()
            .map(|state| (state.profile(), state.enabled()));
        self.agent.get_or_insert_with(|| {
            Box::new(Self {
                user: UserKeys::new(rows),
                state: profile
                    .map(|(profile, enabled)| BindingState::for_profile(profile, enabled)),
                ..Self::default()
            })
        })
    }

    pub fn take_seated_pending(&mut self) -> Vec<(surfaces::SeatKind, BindingAction)> {
        use surfaces::SeatKind;
        let mut pending: Vec<_> = self
            .take_pending()
            .into_iter()
            .map(|action| (SeatKind::Human, action))
            .collect();
        if let Some(agent) = self.agent.as_mut() {
            pending.extend(
                agent
                    .take_pending()
                    .into_iter()
                    .map(|action| (SeatKind::Agent, action)),
            );
        }
        pending
    }

    pub fn take_seated_comp_fires(&mut self) -> Vec<(surfaces::SeatKind, UserFire)> {
        use surfaces::SeatKind;
        let mut fires: Vec<_> = self
            .take_comp_fires()
            .into_iter()
            .map(|fire| (SeatKind::Human, fire))
            .collect();
        if let Some(agent) = self.agent.as_mut() {
            fires.extend(
                agent
                    .take_comp_fires()
                    .into_iter()
                    .map(|fire| (SeatKind::Agent, fire)),
            );
        }
        fires
    }

    pub fn take_stop_agent(&mut self) -> bool {
        let human = std::mem::take(&mut self.stop_agent);
        let agent = self
            .agent
            .as_mut()
            .is_some_and(|agent| std::mem::take(&mut agent.stop_agent));
        human || agent
    }

    pub fn clear_agent(&mut self) {
        if let Some(agent) = self.agent.as_mut() {
            agent.reset_holds();
            agent.pending.clear();
            agent.comp_fires.clear();
            agent.bus_fires.clear();
            agent.launches.clear();
        }
    }
    /// Synthetic human-seat releases ended every held binding and repeat.
    pub fn reset_holds(&mut self) {
        self.user.reset();
        self.menu_keys.clear();
        if let Some(state) = self.state.as_mut() {
            state.reset_holds();
        }
        self.last_edge = None;
    }

    /// Build the table for `profile` once (`bindings.profile`).
    pub fn ensure(&mut self, profile: &str) {
        if self.state.is_none() {
            self.state = Some(BindingState::for_profile(
                BindingProfile::from_name(profile),
                true,
            ));
        }
        if let Some(agent) = self.agent.as_mut() {
            agent.ensure(profile);
        }
    }

    pub fn state(&self) -> Option<&BindingState> {
        self.state.as_ref()
    }

    /// The session went to another VT. The releases of the keys that a window
    /// menu took may go there, so they are not waited for: the next press of
    /// one is a new press.
    pub fn forget_menu_keys(&mut self) {
        self.menu_keys.clear();
    }

    pub fn menu_took(&self, keycode: u32) -> bool {
        self.menu_keys.contains(&keycode)
            || self.state().is_some_and(|state| state.menu_took(keycode))
    }

    /// Match the native table after the user-key layer. The renderer-free
    /// fixture injects real xkb modifier state through this same matcher.
    pub fn table_key(
        &mut self,
        keycode: u32,
        pressed: bool,
        keysym: Option<u32>,
        modifiers: &Modifiers,
        locked: bool,
    ) -> KeyDisposition {
        let Some(state) = self.state.as_mut() else {
            return KeyDisposition::Forward;
        };
        if locked {
            state.dispatch_session_locked(keycode, pressed, keysym, modifiers)
        } else {
            state.dispatch(keycode, pressed, keysym, modifiers)
        }
    }

    pub fn queue_action(&mut self, action: BindingAction) {
        self.pending.push(action);
    }

    /// The queued window/workspace actions, oldest first.
    pub fn take_pending(&mut self) -> Vec<BindingAction> {
        std::mem::take(&mut self.pending)
    }

    /// Queue a Print Screen launch.
    pub fn launch(&mut self, launch: ScreenshotLaunch) {
        self.launches.push(launch);
    }

    /// The queued Print Screen launches, oldest first.
    pub fn take_launches(&mut self) -> Vec<ScreenshotLaunch> {
        let mut launches = std::mem::take(&mut self.launches);
        if let Some(agent) = self.agent.as_mut() {
            launches.extend(agent.take_launches());
        }
        launches
    }

    /// Queue a user key's command: a `comp` command for the Bus pass, any other
    /// for the comp port.
    pub fn queue_user_fire(&mut self, fire: UserFire) {
        self.user_fired = self.user_fired.saturating_add(1);
        self.user_last = Some(fire.command);
        if fire.is_comp() {
            if fire.command == "comp.agent.stop" {
                self.stop_agent = true;
                return;
            }
            self.comp_fires.push(fire);
            return;
        }
        if self.bus_fires.len() >= MAX_BUS_FIRES {
            self.bus_fires.pop_front();
        }
        self.bus_fires.push_back((Instant::now(), fire));
    }

    /// The queued `comp` commands, oldest first.
    pub fn take_comp_fires(&mut self) -> Vec<UserFire> {
        std::mem::take(&mut self.comp_fires)
    }

    /// The queued commands for other services, oldest first; any queued
    /// longer than [`BUS_FIRE_TTL`] is dropped.
    pub fn take_bus_fires(&mut self) -> Vec<UserFire> {
        let now = Instant::now();
        let mut fires: Vec<_> = self
            .bus_fires
            .drain(..)
            .filter(|(queued, _)| now.duration_since(*queued) <= BUS_FIRE_TTL)
            .map(|(_, fire)| fire)
            .collect();
        if let Some(agent) = self.agent.as_mut() {
            fires.extend(agent.take_bus_fires());
        }
        fires
    }

    /// Read the user keymap at `path` into the layer. A missing file means
    /// no bindings (every user key swallowed); an unreadable or invalid one
    /// keeps the keymap in force. Returns whether the rows changed.
    pub fn reload_user_keymap(&mut self, path: &Path) -> bool {
        let rows = match std::fs::read_to_string(path) {
            Ok(text) => match parse_keymap(&text) {
                Ok(loaded) => {
                    for dropped in &loaded.dropped {
                        warn!("user keymap {}: {dropped}", path.display());
                    }
                    loaded.rows
                }
                Err(reason) => {
                    warn!(
                        "user keymap {}: {reason}; keeping the keymap in force",
                        path.display()
                    );
                    return false;
                }
            },
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Vec::new(),
            Err(error) => {
                warn!(
                    "user keymap {}: {error}; keeping the keymap in force",
                    path.display()
                );
                return false;
            }
        };
        let count = rows.len();
        let agent_changed = self
            .agent
            .as_mut()
            .is_some_and(|agent| agent.user.replace(rows.clone()));
        let changed = self.user.replace(rows) || agent_changed;
        if changed {
            info!("user keymap {}: {count} user-key bindings", path.display());
        }
        changed
    }
}

/// The keymap file and the watch on its directory (kept alive here).
struct UserKeymap {
    path: PathBuf,
    _watcher: Option<notify::RecommendedWatcher>,
}

impl std::fmt::Debug for UserKeymap {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("UserKeymap")
            .field("path", &self.path)
            .field("watched", &self._watcher.is_some())
            .finish()
    }
}

/// The session user's keymap.v1 file: `$MIX_VIUD_USER_KEYMAP`, else
/// `inputd/keymap.json` in the MixViu etc dir (for a user,
/// `$XDG_CONFIG_HOME/mix/inputd/keymap.json`).
pub fn user_keymap_path() -> PathBuf {
    std::env::var_os(USER_KEYMAP_ENV)
        .filter(|value| !value.is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(|| {
            config::path(config::Dir::Etc)
                .join("inputd")
                .join("keymap.json")
        })
}

/// Load the user keymap and watch it. Called once, before the first key.
pub fn start_user_keys(lp: &mut Loop) {
    let path = user_keymap_path();
    lp.inner.comp.bindings.reload_user_keymap(&path);
    info!(
        "user keys: keymap {} ({} bindings)",
        path.display(),
        lp.inner.comp.bindings.user.rows().len()
    );
    let watcher = watch_user_keymap(lp, &path);
    lp.inner.comp.bindings.user_keymap = Some(UserKeymap {
        path,
        _watcher: watcher,
    });
}

/// An inotify watch on the keymap's directory (an editor's save replaces
/// the file), delivered to the loop through a channel: each create, write,
/// rename or removal of the file reloads it. Our own reads are access
/// events and are ignored, so a reload never triggers another.
fn watch_user_keymap(lp: &mut Loop, path: &Path) -> Option<notify::RecommendedWatcher> {
    use notify::{EventKind, RecursiveMode, Watcher};
    use smithay::reexports::calloop::channel::{Event, channel};
    let (Some(dir), Some(name)) = (path.parent(), path.file_name()) else {
        warn!("user keymap {}: no directory to watch", path.display());
        return None;
    };
    // The directory may not exist yet on a fresh account: make it, so a
    // keymap written later is seen.
    if let Err(error) = std::fs::create_dir_all(dir) {
        warn!("user keymap {}: {error}; not followed live", dir.display());
        return None;
    }
    let (sender, source) = channel::<()>();
    let reload = path.to_path_buf();
    let inserted = lp
        .loop_handle
        .insert_source(source, move |event, _, lp: &mut Loop| {
            if let Event::Msg(()) = event
                && lp.inner.comp.bindings.reload_user_keymap(&reload)
            {
                lp.inner.comp.settings_changed("bindings", "bindings.user");
            }
        });
    if let Err(error) = inserted {
        warn!("user keymap watch source: {error}");
        return None;
    }
    let name = name.to_os_string();
    let watcher = notify::recommended_watcher(move |result: notify::Result<notify::Event>| {
        let Ok(event) = result else { return };
        if matches!(event.kind, EventKind::Access(_)) {
            return;
        }
        if event
            .paths
            .iter()
            .any(|changed| changed.file_name() == Some(name.as_os_str()))
        {
            let _ = sender.send(());
        }
    });
    let mut watcher = match watcher {
        Ok(watcher) => watcher,
        Err(error) => {
            warn!("user keymap watch: {error}; not followed live");
            return None;
        }
    };
    if let Err(error) = watcher.watch(dir, RecursiveMode::NonRecursive) {
        warn!("user keymap {}: {error}; not followed live", dir.display());
        return None;
    }
    Some(watcher)
}

/// Repeat a user key whose row allows it, while it stays held: one timer,
/// armed at the press, re-armed each tick, dropped when the layer says the
/// repeat is over (the key went up, another was pressed, a pause) or a
/// session lock began.
fn arm_repeat(lp: &mut Loop, seat: surfaces::SeatKind, token: u64) {
    use smithay::reexports::calloop::timer::{TimeoutAction, Timer};
    let armed = lp.loop_handle.insert_source(
        Timer::from_duration(REPEAT_DELAY),
        move |_, _, lp: &mut Loop| {
            if super::session_lock::active(lp) || lp.inner.comp.blank.blanked {
                return TimeoutAction::Drop;
            }
            if seat == surfaces::SeatKind::Agent
                && super::injection::seat(lp, seat)
                    .and_then(|s| s.get_keyboard())
                    .and_then(|k| k.current_focus())
                    .is_some_and(|surface| lp.state.seat.agent_yielded(&surface))
            {
                return TimeoutAction::ToDuration(REPEAT_INTERVAL);
            }
            let bindings = lp.inner.comp.bindings.for_seat_mut(seat);
            match bindings.user.repeat(token) {
                Some(fire) => {
                    bindings.queue_user_fire(fire);
                    TimeoutAction::ToDuration(REPEAT_INTERVAL)
                }
                None => TimeoutAction::Drop,
            }
        },
    );
    if let Err(error) = armed {
        warn!("user-key repeat timer: {error}");
    }
}

/// One key edge, after xkb. `keysym` is the layout-agnostic symbol
/// (`raw_latin_sym_or_raw_current_sym`); `modifiers` the shortcut view
/// (nested: Right Ctrl stands in for Super). Returns whether viud took the
/// key (the client must not see it).
pub fn key(
    lp: &mut Loop,
    keycode: u32,
    pressed: bool,
    keysym: Option<u32>,
    modifiers: &ModifiersState,
) -> bool {
    key_on(
        lp,
        surfaces::SeatKind::Human,
        keycode,
        pressed,
        keysym,
        modifiers,
    )
}

pub fn key_on(
    lp: &mut Loop,
    seat: surfaces::SeatKind,
    keycode: u32,
    pressed: bool,
    keysym: Option<u32>,
    modifiers: &ModifiersState,
) -> bool {
    let modifiers = policy_modifiers(modifiers);
    let modifier =
        keysym.is_some_and(|sym| smithay::input::keyboard::Keysym::new(sym).is_modifier_key());
    // Under a session lock only the VT switch stays a binding, and a key no
    // lock surface holds the
    // keyboard for goes nowhere: not to the engine's shortcuts, the compositor's UI
    // or a client.
    let locked = super::session_lock::active(lp);
    let unheld = locked
        && !super::injection::seat(lp, seat)
            .and_then(|seat| seat.get_keyboard())
            .and_then(|keyboard| keyboard.current_focus())
            .is_some_and(|surface| super::session_lock::is_lock_surface(lp, &surface));
    // The user keys first: the user's binding, the user's passthrough, or
    // swallowed. Under a lock every user key is swallowed and nothing fires.
    let user = user_key(
        lp.inner.comp.bindings.for_seat_mut(seat),
        keycode,
        pressed,
        locked,
        modifier,
    );
    if user.took {
        if let Some(token) = user.repeat {
            arm_repeat(lp, seat, token);
        }
        return true;
    }
    let bindings = lp.inner.comp.bindings.for_seat_mut(seat);
    bindings.last_edge = Some(KeyEdge {
        took: false,
        modifier,
    });
    let disposition = bindings.table_key(keycode, pressed, keysym, &modifiers, locked);
    let action = match disposition {
        KeyDisposition::Forward => return unheld,
        KeyDisposition::SwallowRelease => {
            bindings.last_edge = Some(KeyEdge {
                took: true,
                modifier,
            });
            return true;
        }
        KeyDisposition::Act(action) => action,
    };
    if action == BindingAction::ToggleWindowMenu
        && (seat != surfaces::SeatKind::Human || !super::placement_menu::toggle_from_key(lp))
    {
        lp.inner
            .comp
            .bindings
            .for_seat_mut(seat)
            .state
            .as_mut()
            .expect("matched table")
            .decline_menu_press(keycode);
        return unheld;
    }
    let bindings = lp.inner.comp.bindings.for_seat_mut(seat);
    bindings.last_edge = Some(KeyEdge {
        took: true,
        modifier,
    });
    bindings.fired = bindings.fired.saturating_add(1);
    bindings.last = Some(action.name());
    match action {
        BindingAction::StopAgent => bindings.stop_agent = true,
        BindingAction::ToggleInterception => {
            let enabled = bindings
                .state
                .as_mut()
                .expect("matched table")
                .toggle_interception();
            lp.inner.comp.bindings.sync_interception(enabled);
            info!("compositor key interception toggled: enabled={enabled}");
            // `bindings.enabled` moved.
            lp.inner.comp.settings_changed("bindings", "binding.toggle");
        }
        BindingAction::SwitchVt(vt) => switch_vt(lp, vt),
        BindingAction::ExitNestedCompositor => {
            info!("exit-nested-compositor binding: stopping the loop");
            lp.inner.loader.loop_signal.stop();
        }
        BindingAction::ToggleWindowMenu => {}
        // The F9 Bus key is opt-in by configuration; viud's table never
        // carries it, and bare F9 is a user key the layer above takes first.
        BindingAction::SendBusKey => {}
        // Print Screen: the window holding the keyboard is read here, at the
        // key press, before any later input or queued action can move focus.
        BindingAction::Screenshot(mode) => {
            let focused = focused_window_on(lp, seat);
            lp.inner
                .comp
                .bindings
                .for_seat_mut(seat)
                .launch(ScreenshotLaunch::new(mode, focused));
        }
        action => bindings.pending.push(action),
    }
    true
}

fn policy_modifiers(modifiers: &ModifiersState) -> Modifiers {
    Modifiers {
        ctrl: modifiers.ctrl,
        alt: modifiers.alt,
        shift: modifiers.shift,
        logo: modifiers.logo,
        iso_level3_shift: modifiers.iso_level3_shift,
        iso_level5_shift: modifiers.iso_level5_shift,
        caps_lock: modifiers.caps_lock,
        num_lock: modifiers.num_lock,
    }
}

/// The key-opened menu runs before any other compositor shortcut, but for the
/// stop of the agent and the VT switch: those close it and run. Keep the
/// releases of menu input suppressed after the menu has dismissed.
pub fn menu_key(
    lp: &mut Loop,
    keycode: u32,
    pressed: bool,
    keysym: Option<u32>,
    modifiers: &ModifiersState,
) -> bool {
    let was_swallowed = lp.inner.comp.bindings.menu_keys.contains(&keycode);
    if !was_swallowed && !super::placement_menu::keyboard_held(lp) {
        return false;
    }
    let chord = pressed
        && !was_swallowed
        && lp
            .inner
            .comp
            .bindings
            .state()
            .is_some_and(|state| state.is_window_menu(keysym, &policy_modifiers(modifiers)));
    if chord && key(lp, keycode, pressed, keysym, modifiers) {
        return true;
    }
    let passes =
        pressed
            && !was_swallowed
            && lp.inner.comp.bindings.state().is_some_and(|state| {
                state.passes_window_menu(keysym, &policy_modifiers(modifiers))
            });
    if passes {
        // Marked first: the close gives the window its keyboard back, and the
        // key that is down now is not one that client may hear of.
        lp.inner.comp.bindings.menu_keys.insert(keycode);
        super::placement_menu::close(lp);
        key(lp, keycode, pressed, keysym, modifiers);
        return true;
    }
    let modifier =
        keysym.is_some_and(|sym| smithay::input::keyboard::Keysym::new(sym).is_modifier_key());
    let bindings = &mut lp.inner.comp.bindings;
    // Keep the side-specific modifier and release latches current without firing user rows.
    bindings.user.edge(keycode, pressed, true);
    bindings.last_edge = Some(KeyEdge {
        took: true,
        modifier,
    });
    if !pressed {
        bindings.menu_keys.remove(&keycode);
        // A shortcut held since before the menu opened ends here, or its next
        // plain press would reach the client without a release.
        if let Some(state) = bindings.state.as_mut() {
            state.release(keycode);
        }
    } else if !was_swallowed {
        bindings.menu_keys.insert(keycode);
        if keysym == Some(policy::bindings::keysym::ESCAPE) {
            super::placement_menu::close(lp);
        }
    }
    true
}

/// The user-key half of [`key`], on the comp state alone (the headless
/// harness drives it as the seat does): the layer's decision for one edge,
/// with its command queued and the edge recorded for the injector. When it
/// took the edge, the caller arms `repeat` and stops: no later layer and no
/// client sees the key.
pub fn user_key(
    bindings: &mut Bindings,
    keycode: u32,
    pressed: bool,
    locked: bool,
    modifier: bool,
) -> policy::user_keys::UserKeyEdge {
    let mut edge = bindings.user.edge(keycode, pressed, locked);
    if edge.took {
        bindings.last_edge = Some(KeyEdge {
            took: true,
            modifier,
        });
        if let Some(fire) = edge.fire.take() {
            bindings.queue_user_fire(fire);
        }
    }
    edge
}

/// The window holding the human keyboard (its root, for a popup), as
/// `(id, generation)`, if it is a managed toplevel.
pub fn focused_window(lp: &Loop) -> Option<(u64, u64)> {
    focused_window_on(lp, surfaces::SeatKind::Human)
}

pub fn focused_window_on(lp: &Loop, seat: surfaces::SeatKind) -> Option<(u64, u64)> {
    use dispatcher::wire::trait_::surface_event::SurfaceHandle;
    let surface = super::injection::seat(lp, seat)?
        .get_keyboard()?
        .current_focus()?;
    let registry = &lp.inner.comp.registry;
    let mut id = registry.id_for_handle(&SurfaceHandle::resolve(&surface))?;
    for _ in 0..64 {
        match registry.get(id).and_then(|record| record.parent()) {
            Some(parent) => id = parent,
            None => break,
        }
    }
    let record = registry.get(id)?;
    record
        .role()
        .managed_toplevel()
        .then(|| (record.id().0, record.generation()))
}

/// Ctrl+Alt+Fn on kms-live: the libseat VT switch, deferred to idle as the
/// engine's own VT handler does, and skipped while the session is already paused.
fn switch_vt(lp: &mut Loop, vt: u8) {
    lp.loop_handle.insert_idle(move |lp| {
        if let crate::state::StatusSession::Paused = lp.inner.status_session {
            return;
        }
        if let Some(session) = &mut lp.state.seat.libseat {
            use smithay::backend::session::Session;
            if let Err(err) = session.change_vt(i32::from(vt)) {
                warn!("VT switch to {vt} failed: {err:?}");
            }
        }
    });
}
