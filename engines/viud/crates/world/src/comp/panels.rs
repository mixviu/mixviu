// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright 2026 Mark Constable <mc@mixviu.ai>
//! Quoin's panel holders on the viud host.
//!
//! policy `panel` is the per-edge state machine; this is what the host
//! keeps around it between passes, plus the CONCEAL marker the engine reads.
//! policy-host `panel` runs the passes.
//!
//! The marker: a layer surface with a conceal enforced on it (its owner left a
//! liveness probe unanswered, or a conceal went unapplied past its grace) is
//! marked on its own surface data, so the three engine points that must
//! honour it read the surface alone, with no `Loop`:
//! - the layer draw loop (frames `scene::layershell`) skips it;
//! - layer hit-testing (world `surface::interface::core::hit`) skips it;
//! - layer frame callbacks (frames `draw::present::callbacks`) skip it.
//!
//! seat's exclusive-keyboard lookup skips it too (a stopped owner keeps no
//! keyboard grab).

pub mod input;

use std::cell::Cell;
use std::collections::{BTreeMap, BTreeSet};

use policy::panel::{PanelHolders, PopupRestore};
use smithay::reexports::wayland_server::backend::{ClientId, ObjectId};
use smithay::reexports::wayland_server::protocol::wl_surface::WlSurface;
use smithay::utils::Serial;
use smithay::wayland::compositor::with_states;
use surfaces::{SeatKind, SurfaceId};

/// One edge's holders, keyed `(output name, edge)`.
pub type Holders = PanelHolders<ClientId, Serial>;

pub type CornerFocus = BTreeMap<(String, String, SeatKind), CornerFocusClick>;

#[derive(Debug)]
pub struct CornerFocusClick {
    pub serial: Serial,
    pub reporter: String,
    pub reporter_connection: Option<String>,
    pub generation: Option<u64>,
    pub surface: String,
    pub owner: Option<ClientId>,
    /// The layer present at release, if the panel had one.
    pub layer: Option<(SurfaceId, u64)>,
    pub claimed: bool,
}

impl CornerFocusClick {
    pub fn matches(&self, holder: &Holders) -> bool {
        holder.reporter.as_ref() == Some(&self.reporter)
            && holder.reporter_connection == self.reporter_connection
            && holder.generation == self.generation
            && holder.reported_surface.as_ref() == Some(&self.surface)
            && (self.owner.is_none() || holder.owner == self.owner)
            && !holder.stalled
    }
}

#[derive(Debug, Default)]
pub struct Panels {
    /// Native furniture's one-shot pinned focus request, fenced by its reporter.
    pub focus_owed: BTreeMap<(String, String), (String, Option<u64>, surfaces::SeatKind)>,
    /// One-shot panel pin authority witnessed by the compositor at release.
    pub corner_focus: CornerFocus,
    /// Focus displaced by an on-demand panel grant, keyed by live layer id.
    pub keyboard_returns: BTreeMap<SurfaceId, (u64, Option<SurfaceId>)>,
    /// Saved returns temporarily displaced by lock/latch/grab policy.
    pub protected_returns: BTreeSet<SurfaceId>,
    /// One mapped layer can open repeatedly without changing role generation.
    pub keyboard_openings: BTreeMap<SurfaceId, u64>,
    /// Opening number at the time the release was accepted.
    pub released_returns: BTreeMap<SurfaceId, u64>,
    /// Independent of one-shot grant authority. Typing and pointer motion
    /// cannot supersede a close, even if they consume that authority.
    /// The sole caller of `note_press` in `native_press/press.rs` fixes
    /// `SeatKind::Human`, so agent presses never enter this map.
    pub(super) button_presses: BTreeMap<SurfaceId, Serial>,
    pub ended_return: Option<(SurfaceId, Option<SurfaceId>)>,
    pub input_authority: BTreeMap<SurfaceId, InputAuthority>,
    /// An opened layer and the layer that supplied its press.
    pub sibling_grants: BTreeMap<SurfaceId, SurfaceId>,
    /// Latest delivered input, including ordinary typing without a focus change.
    pub latest_input: Option<(Option<ObjectId>, Serial)>,
    /// Entry is tentative until the first delivery; nested entries cannot reset it.
    /// Only one physical input is in flight at a time, routed synchronously.
    latest_input_pending: bool,
    corner_input: CornerInput,
    pub holders: BTreeMap<(String, String), Holders>,
    /// The union of every edge's enforced layers, as last applied.
    pub enforced: BTreeSet<SurfaceId>,
    /// Owners that left a probe unanswered.
    pub stalled_owners: Vec<ClientId>,
    /// Focus restoration per held popup layer (by surface id).
    pub popup_restores: BTreeMap<u64, PopupRestore>,
    /// Button and key presses since the last pass, by the client they
    /// reached.
    pub user_input: Vec<Option<ClientId>>,
    /// Layer `ack_configure`s since the last pass: the layer and the serial.
    pub layer_acks: Vec<(SurfaceId, Serial)>,
    /// Keyboard focus changes: `(to, from, guarded departure)` by surface id.
    pub focus_changes: Vec<(Option<u64>, Option<u64>, bool)>,
    /// The last keyboard focus change, `(to, from)`.
    pub last_focus_change: Option<(Option<u64>, Option<u64>)>,
    /// `panel.command`s owed: `(output, edge, surface, reveal)`.
    pub commands: Vec<(String, String, String, bool)>,
}

type RoutedInput = (Option<ObjectId>, Serial);

#[derive(Clone, Debug)]
pub struct InputAuthority {
    generation: u64,
    serial: Serial,
    press: Option<Serial>,
}

impl InputAuthority {
    fn new(generation: u64, serial: Serial) -> Self {
        Self {
            generation,
            serial,
            press: None,
        }
    }
}

#[derive(Debug, Default)]
struct CornerInput {
    // An unconfirmed deliberate event never expires. The next deliberate
    // event moves it into history as delivery to an unknown recipient.
    pending: Option<Serial>,
    latest: Option<RoutedInput>,
    // Keep the latest different recipient so input to a panel cannot erase
    // an intervening deliberate event elsewhere.
    previous: Option<RoutedInput>,
    protocol: Option<Serial>,
}

impl CornerInput {
    fn begin(&mut self, serial: Serial) {
        if let Some(unconfirmed) = self.pending.replace(serial) {
            self.record(None, unconfirmed);
        }
    }

    fn record(&mut self, recipient: Option<ObjectId>, serial: Serial) {
        if self
            .latest
            .as_ref()
            .is_some_and(|(last, _)| *last != recipient)
        {
            self.previous = self.latest.take();
        }
        self.latest = Some((recipient, serial));
    }

    fn deliver(&mut self, recipient: ObjectId, serial: Serial) {
        if self.pending == Some(serial) {
            self.pending = None;
            self.record(Some(recipient), serial);
        } else if let Some((last, current)) = &mut self.latest
            && *current == serial
            && last.as_ref() != Some(&recipient)
        {
            // Multiple recipients make this event elsewhere for every panel.
            *last = None;
        }
    }

    fn permits(&self, click: Serial, target: Option<&ObjectId>) -> bool {
        newer(click, self.pending)
            && newer(click, self.protocol)
            && [&self.latest, &self.previous]
                .into_iter()
                .flatten()
                .all(|(recipient, serial)| {
                    (target.is_some() && recipient.as_ref() == target) || click > *serial
                })
    }
}

#[test]
fn deliberate_input_to_two_surfaces_revokes_the_corner_click() {
    use smithay::reexports::wayland_server::{
        Client, DataInit, Dispatch, Display, DisplayHandle, Resource,
    };
    use std::os::unix::net::UnixStream;
    use std::sync::Arc;

    struct State;
    impl Dispatch<WlSurface, ()> for State {
        fn request(
            _: &mut Self,
            _: &Client,
            _: &WlSurface,
            _: <WlSurface as Resource>::Request,
            _: &(),
            _: &DisplayHandle,
            _: &mut DataInit<'_, Self>,
        ) {
        }
    }

    let display = Display::<State>::new().unwrap();
    let mut handle = display.handle();
    let (server, _peer) = UnixStream::pair().unwrap();
    let client = handle.insert_client(server, Arc::new(())).unwrap();
    let window = client
        .create_resource::<WlSurface, (), State>(&handle, 1, ())
        .unwrap()
        .id();
    let panel = client
        .create_resource::<WlSurface, (), State>(&handle, 1, ())
        .unwrap()
        .id();
    let click = Serial::from(1);
    let event = Serial::from(2);
    let mut input = CornerInput::default();
    assert!(input.permits(click, Some(&panel)));
    input.begin(event);
    input.deliver(window.clone(), event);
    assert!(input.permits(click, Some(&window)));
    input.deliver(panel.clone(), event);
    assert!(!input.permits(click, Some(&panel)));
    assert!(!input.permits(click, Some(&window)));
}

#[test]
fn same_target_delivery_cannot_revive_a_corner_click_after_input_elsewhere() {
    let mut comp = super::CompState::default();
    let target = ObjectId::null();
    let click = smithay::utils::SERIAL_COUNTER.next_serial();
    assert!(comp.panels.corner_input.permits(click, Some(&target)));
    comp.panels
        .corner_input
        .record(None, smithay::utils::SERIAL_COUNTER.next_serial());
    {
        let _motion = input::Scope::begin(&mut comp, input::Kind::Motion);
        note_latest(&mut comp.panels, Some(target.clone()), input::serial());
    }
    assert!(!comp.panels.corner_input.permits(click, Some(&target)));

    // Even if later deliberate input reaches the panel, the earlier key to
    // another recipient still applies through CornerInput::previous.
    let _event = input::Scope::begin(&mut comp, input::Kind::Deliberate);
    comp.panels
        .corner_input
        .deliver(target.clone(), input::serial());
    assert!(!comp.panels.corner_input.permits(click, Some(&target)));
}

/// Authority and returns are bound to the registry's current layer generation.
pub fn note_input(comp: &mut super::CompState, surface: &WlSurface, serial: Serial) {
    note_panel_input(comp, surface, serial, false);
}

/// Keys can authorise a sibling grant, but never reopen a released layer.
pub fn note_key_press(comp: &mut super::CompState, surface: &WlSurface, serial: Serial) {
    note_panel_input(comp, surface, serial, true);
}

/// Confirm an ungrabbed button press delivered to a layer.
pub fn note_press(comp: &mut super::CompState, surface: &WlSurface, serial: Serial) {
    if let Some(id) = note_contact(comp, surface, serial) {
        comp.panels.button_presses.insert(id, serial);
    }
}

/// A touch still supersedes a parked release, but is not a pointer button.
pub fn note_touch_down(comp: &mut super::CompState, surface: &WlSurface, serial: Serial) {
    note_contact(comp, surface, serial);
}

fn note_contact(
    comp: &mut super::CompState,
    surface: &WlSurface,
    serial: Serial,
) -> Option<SurfaceId> {
    note_panel_input(comp, surface, serial, true);
    let id = comp.id_for_surface(surface)?;
    if comp.panels.input_authority.get(&id)?.press != Some(serial) {
        return None;
    }
    comp.panels.note_click(id, comp.focused() == Some(id));
    Some(id)
}

fn note_panel_input(comp: &mut super::CompState, surface: &WlSurface, serial: Serial, press: bool) {
    note_delivery(comp, surface, serial);
    let kind = input::kind();
    if matches!(kind, None | Some(input::Kind::Revoke | input::Kind::Repair)) {
        return;
    }
    if let Some(id) = comp.id_for_surface(surface)
        && let Some(record) = comp.registry.get(id)
        && record.mapped()
        && record.role() == surfaces::SurfaceRole::Layer
    {
        let saved = comp
            .panels
            .input_authority
            .entry(id)
            .or_insert_with(|| InputAuthority::new(record.generation(), serial));
        if saved.generation != record.generation() {
            *saved = InputAuthority::new(record.generation(), serial);
        } else if serial > saved.serial {
            saved.serial = serial;
        }
        if press
            && matches!(kind, Some(input::Kind::Deliberate | input::Kind::Operator))
            && newer(serial, saved.press)
        {
            saved.press = Some(serial);
        }
    }
    // Delivery can collapse before this call inserts its grant at the same serial.
    purge_collapsed_authority(&mut comp.panels, serial);
}

/// Confirm delivery without creating keyboard authority.
pub fn note_delivery(comp: &mut super::CompState, surface: &WlSurface, serial: Serial) {
    use smithay::reexports::wayland_server::Resource;
    if input::kind() == Some(input::Kind::Repair) {
        return;
    }
    // Non-granting delivery must not hide an earlier elsewhere barrier and
    // resurrect old enter authority. The scope retains the pre-entry barrier.
    if let Some((recipient, barrier)) = input::preceding()
        && recipient.as_ref() != Some(&surface.id())
        && let Some(id) = comp.id_for_surface(surface)
        && let Some(authority) = comp.panels.input_authority.get_mut(&id)
    {
        if barrier > authority.serial {
            comp.panels.input_authority.remove(&id);
        } else if authority.press.is_some_and(|press| barrier > press) {
            authority.press = None;
        }
    }
    note_corner_delivery(comp, surface, serial);
    note_latest(&mut comp.panels, Some(surface.id()), serial);
}

/// Confirm a deliberate delivery in corner history only.
pub fn note_corner_delivery(comp: &mut super::CompState, surface: &WlSurface, serial: Serial) {
    use smithay::reexports::wayland_server::Resource;
    if input::deliberate(serial) {
        comp.panels.corner_input.deliver(surface.id(), serial);
    }
}

/// A fresh grant supersedes an older deferred release, never a later release.
pub fn consume_grant(comp: &mut super::CompState, id: SurfaceId) {
    comp.panels.begin_opening(id);
    comp.panels.released_returns.remove(&id);
    consume_input(comp, id);
}

#[test]
fn grant_supersedes_only_an_earlier_release() {
    let mut comp = super::CompState::default();
    let (a, b) = (SurfaceId(1), SurfaceId(2));
    comp.panels.defer_release(a);
    comp.panels.defer_release(b);
    consume_grant(&mut comp, a);
    assert!(
        !comp.panels.released_returns.contains_key(&a),
        "grant retained older release"
    );
    assert!(comp.panels.released_returns.contains_key(&b));
    comp.panels.defer_release(a);
    assert!(
        comp.panels.released_returns.contains_key(&a),
        "grant cancelled later release"
    );
}

#[test]
fn a_release_compares_only_its_layer_across_serial_wrap() {
    let mut panels = Panels::default();
    let (top, bottom) = (SurfaceId(1), SurfaceId(2));
    panels.button_presses.insert(top, u32::MAX.into());
    panels.button_presses.insert(bottom, 1.into());
    assert!(!panels.pressed_after(top, u32::MAX));
    assert!(!panels.pressed_after(top, 1));
    assert!(panels.pressed_after(bottom, u32::MAX));
}

#[test]
fn another_button_before_drain_cannot_end_the_same_opening_twice() {
    let mut panels = Panels::default();
    let id = SurfaceId(1);
    panels.defer_release(id);
    let old = panels.released_returns[&id];
    panels.note_click(id, false);
    assert!(!panels.released_returns.contains_key(&id));
    panels.note_click(id, true);
    assert_eq!(panels.keyboard_openings[&id], old + 1);
}

pub fn consume_input(comp: &mut super::CompState, id: SurfaceId) {
    comp.panels.input_authority.remove(&id);
}

/// Protocol injection is revoke-only even if drained inside synthetic cleanup.
pub fn note_protocol_input(comp: &mut super::CompState, serial: Serial) {
    // Protocol delivery can be drained after a newer motion confirmation.
    // That non-granting confirmation must not hide this earlier revocation;
    // genuine newer deliberate input still wins, including across wrap.
    comp.panels.input_authority.retain(|_, authority| {
        authority.press = authority.press.filter(|press| *press > serial);
        authority.serial > serial
    });
    let protocol = &mut comp.panels.corner_input.protocol;
    if newer(serial, *protocol) {
        *protocol = Some(serial);
    }
    note_latest(&mut comp.panels, None, serial);
}

#[test]
fn protocol_revocation_survives_a_cleanup_scope() {
    let mut comp = super::CompState::default();
    let authority = smithay::utils::SERIAL_COUNTER.next_serial();
    comp.panels
        .input_authority
        .insert(SurfaceId(1), InputAuthority::new(1, authority));
    let _cleanup = input::Scope::repair();
    let injected = smithay::utils::SERIAL_COUNTER.next_serial();
    note_protocol_input(&mut comp, injected);
    assert_eq!(comp.panels.latest_input, Some((None, injected)));
    assert!(
        !newer(authority, Some(injected)),
        "protocol input failed to revoke"
    );
    assert!(
        comp.panels.input_authority.is_empty(),
        "protocol injection preserved old authority"
    );
}

#[test]
fn late_protocol_revocation_cannot_be_hidden_by_motion() {
    let mut comp = super::CompState::default();
    comp.panels
        .input_authority
        .insert(SurfaceId(1), InputAuthority::new(1, Serial::from(u32::MAX)));
    comp.panels
        .input_authority
        .insert(SurfaceId(2), InputAuthority::new(1, Serial::from(2)));
    note_routed_input(&mut comp, Serial::from(3));
    note_protocol_input(&mut comp, Serial::from(1));
    assert!(
        !comp.panels.input_authority.contains_key(&SurfaceId(1)),
        "late injection left stale authority"
    );
    assert!(
        !comp
            .panels
            .corner_input
            .permits(Serial::from(u32::MAX), None)
    );
    assert!(comp.panels.corner_input.permits(Serial::from(2), None));
    assert!(
        comp.panels.input_authority.contains_key(&SurfaceId(2)),
        "late injection revoked fresh authority"
    );
    assert_eq!(comp.panels.latest_input.unwrap().1, Serial::from(3));
}

/// UI or grabs may consume an event before client forwarding. Treat it as
/// elsewhere until confirmed delivery replaces this marker with the recipient.
pub fn note_routed_input(comp: &mut super::CompState, serial: Serial) {
    if input::kind() == Some(input::Kind::Repair) {
        return;
    }
    if comp
        .panels
        .latest_input
        .as_ref()
        .is_none_or(|(_, old)| serial > *old)
    {
        comp.panels.latest_input = Some((None, serial));
        comp.panels.latest_input_pending = true;
    }
}

fn purge_collapsed_authority(panels: &mut Panels, serial: Serial) {
    if !panels.latest_input_pending
        && panels
            .latest_input
            .as_ref()
            .is_some_and(|(recipient, latest)| recipient.is_none() && *latest == serial)
    {
        panels.input_authority.retain(|_, authority| {
            authority.press = authority.press.filter(|press| *press != serial);
            authority.serial != serial
        });
    }
}

fn note_latest(
    panels: &mut Panels,
    surface: Option<smithay::reexports::wayland_server::backend::ObjectId>,
    serial: Serial,
) {
    // The first delivery confirms tentative routing. Further deliveries at the
    // same serial can only strengthen the barrier: conflicting recipients mean
    // input elsewhere for every panel. A confirmed None is likewise permanent.
    if panels
        .latest_input
        .as_ref()
        .is_none_or(|(_, old)| serial > *old)
    {
        panels.latest_input = Some((surface, serial));
        panels.latest_input_pending = false;
    } else if let Some((recipient, old)) = &mut panels.latest_input
        && serial == *old
    {
        if panels.latest_input_pending {
            *recipient = surface;
        } else if *recipient != surface {
            *recipient = None;
        }
        panels.latest_input_pending = false;
        // Equality blocks this grant now; remove it so later motion cannot revive it.
        purge_collapsed_authority(panels, serial);
    }
}

#[test]
fn routed_input_never_rewinds_across_wrap() {
    let mut comp = super::CompState::default();
    note_routed_input(&mut comp, Serial::from(u32::MAX));
    note_routed_input(&mut comp, Serial::from(1));
    note_routed_input(&mut comp, Serial::from(u32::MAX));
    assert_eq!(comp.panels.latest_input.unwrap().1, Serial::from(1));
}

pub fn input_is_current(
    surface: &WlSurface,
    comp: &super::CompState,
    focus: Option<Serial>,
) -> bool {
    current_input(surface, comp).is_some_and(|input| newer(input.serial, focus))
}

pub fn sibling_press_is_current(
    surface: &WlSurface,
    comp: &super::CompState,
    focus: Option<Serial>,
    focused: bool,
) -> bool {
    current_input(surface, comp)
        .and_then(|input| input.press)
        .is_some_and(|press| newer(press, focus) || (focused && focus == Some(press)))
}

fn current_input<'a>(
    surface: &WlSurface,
    comp: &'a super::CompState,
) -> Option<&'a InputAuthority> {
    use smithay::reexports::wayland_server::Resource;
    let elsewhere = comp
        .panels
        .latest_input
        .as_ref()
        .filter(|(id, _)| id.as_ref() != Some(&surface.id()))
        .map(|(_, serial)| *serial);
    comp.id_for_surface(surface)
        .and_then(|id| {
            let record = comp.registry.get(id)?;
            let input = comp.panels.input_authority.get(&id)?;
            (record.mapped() && record.generation() == input.generation).then_some(input)
        })
        .filter(|input| newer(input.serial, elsewhere))
}

/// A second press on the opening layer can move focus there before the close.
/// Return through that layer only while it still holds that press and focus.
pub fn sibling_close_source(comp: &super::CompState, opened: SurfaceId) -> Option<SurfaceId> {
    use dispatcher::wire::trait_::surface_event::SurfaceHandle;
    let source = *comp.panels.sibling_grants.get(&opened)?;
    let record = comp.registry.get(source)?;
    let SurfaceHandle::Wl(object) = record.handle() else {
        return None;
    };
    let input = comp.panels.input_authority.get(&source)?;
    let (recipient, _) = comp.panels.latest_input.as_ref()?;
    (comp.focused() == Some(source)
        && comp.panels.last_focus_change == Some((Some(source.0), Some(opened.0)))
        && record.mapped()
        && record.generation() == input.generation
        && input.press.is_some()
        && recipient.as_ref() == Some(object))
    .then_some(source)
}

fn newer(input: Serial, barrier: Option<Serial>) -> bool {
    // Smithay Serial compares across u32 wrap; equality cannot rearm authority.
    barrier.is_none_or(|barrier| input > barrier)
}

#[test]
fn input_serial_wraps_without_accepting_equal_or_old_authority() {
    assert!(newer(Serial::from(1), Some(Serial::from(u32::MAX))));
    assert!(!newer(Serial::from(u32::MAX), Some(Serial::from(1))));
    assert!(!newer(Serial::from(1), Some(Serial::from(1))));
}

#[test]
fn motion_preserves_a_corner_pin_and_typing_elsewhere_invalidates_it() {
    let mut comp = super::CompState::default();
    let click = CornerFocusClick {
        serial: smithay::utils::SERIAL_COUNTER.next_serial(),
        reporter: "shell".into(),
        reporter_connection: None,
        generation: None,
        surface: "viu-panel-bottom".into(),
        owner: None,
        layer: None,
        claimed: true,
    };
    for kind in [input::Kind::Motion, input::Kind::Revoke] {
        let _event = input::Scope::begin(&mut comp, kind);
        assert!(
            comp.panels
                .corner_is_current(&click, SeatKind::Human, None, None)
        );
        assert_eq!(
            comp.panels.latest_input.as_ref().unwrap().1,
            input::serial()
        );
    }
    let target = ObjectId::null();
    {
        let _key = input::Scope::begin(&mut comp, input::Kind::Deliberate);
        comp.panels
            .corner_input
            .deliver(target.clone(), input::serial());
        assert!(
            comp.panels
                .corner_is_current(&click, SeatKind::Human, None, Some(&target))
        );
        assert!(
            !comp
                .panels
                .corner_is_current(&click, SeatKind::Human, None, None)
        );
    }
    {
        let _key_elsewhere = input::Scope::begin(&mut comp, input::Kind::Deliberate);
        assert!(
            !comp
                .panels
                .corner_is_current(&click, SeatKind::Human, None, Some(&target))
        );
    }
    {
        let _motion = input::Scope::begin(&mut comp, input::Kind::Motion);
        note_latest(&mut comp.panels, Some(target.clone()), input::serial());
        assert!(
            !comp
                .panels
                .corner_is_current(&click, SeatKind::Human, None, Some(&target))
        );
    }
    let _button = input::Scope::begin(&mut comp, input::Kind::Deliberate);
    comp.panels
        .corner_input
        .deliver(target.clone(), input::serial());
    assert!(
        !comp
            .panels
            .corner_is_current(&click, SeatKind::Human, None, Some(&target))
    );
}

impl Panels {
    pub fn pressed_after(&self, id: SurfaceId, serial: u32) -> bool {
        self.button_presses
            .get(&id)
            .is_some_and(|press| *press > Serial::from(serial))
    }

    fn begin_opening(&mut self, id: SurfaceId) {
        let opening = self.keyboard_openings.entry(id).or_default();
        *opening = opening.wrapping_add(1);
    }

    fn note_click(&mut self, id: SurfaceId, focused: bool) {
        if let Some(opening) = self.released_returns.remove(&id)
            && self.keyboard_openings.get(&id) == Some(&opening)
        {
            self.begin_opening(id);
            self.protected_returns.remove(&id);
            if !focused {
                self.keyboard_returns.remove(&id);
            }
            self.sibling_grants.remove(&id);
        }
        // Let drain hand off the sibling's window without spending this press.
        self.sibling_grants
            .retain(|opened, source| *source != id || !self.released_returns.contains_key(opened));
    }

    pub fn defer_release(&mut self, id: SurfaceId) {
        let opening = *self.keyboard_openings.entry(id).or_default();
        self.released_returns.insert(id, opening);
    }

    pub fn corner_is_current(
        &self,
        click: &CornerFocusClick,
        seat: SeatKind,
        focus: Option<Serial>,
        target: Option<&ObjectId>,
    ) -> bool {
        // Deliberate input tracks the primary seat only.
        newer(click.serial, focus)
            && (seat != SeatKind::Human || self.corner_input.permits(click.serial, target))
    }

    pub(super) fn revoke_corner_focus(&mut self, id: SurfaceId) {
        self.corner_focus.retain(|(output, edge, seat), click| {
            let ended = click.layer.is_some_and(|(layer, _)| layer == id);
            if ended && click.claimed {
                let key = (output.clone(), edge.clone());
                if self
                    .focus_owed
                    .get(&key)
                    .is_some_and(|claim| claim.2 == *seat)
                {
                    self.focus_owed.remove(&key);
                }
            }
            !ended
        });
    }

    /// Recover a departure's saved return before teardown erases its destination.
    pub(super) fn queued_panel_return(&self, id: SurfaceId) -> Option<(u64, Option<SurfaceId>)> {
        let (index, (_, from, guarded)) = self
            .focus_changes
            .iter()
            .enumerate()
            .rfind(|(_, (to, _, _))| *to == Some(id.0))?;
        let from = (*from)?;
        // Arbitration would already have cleared a return after an earlier
        // deliberate departure from this source.
        if *guarded
            || self.focus_changes[..index]
                .iter()
                .any(|(_, earlier, guarded)| *earlier == Some(from) && !guarded)
        {
            return None;
        }
        self.keyboard_returns.get(&SurfaceId(from)).copied()
    }

    /// End only this incarnation's side; preserve the other endpoint and FIFO order.
    pub fn forget_focus_endpoint(&mut self, id: SurfaceId) {
        for (to, from, _) in &mut self.focus_changes {
            if *to == Some(id.0) {
                *to = None;
            }
            if *from == Some(id.0) {
                *from = None;
            }
        }
        self.focus_changes
            .retain(|(to, from, _)| to.is_some() || from.is_some());
        if let Some((to, from)) = &mut self.last_focus_change {
            if *to == Some(id.0) {
                *to = None;
            }
            if *from == Some(id.0) {
                *from = None;
            }
            if to.is_none() && from.is_none() {
                self.last_focus_change = None;
            }
        }
    }

    /// Shared with arbitration: only an unguarded departure cancels its return.
    pub fn note_departure(&mut self, from: Option<u64>, guarded: bool) {
        if !guarded && let Some(from) = from.map(SurfaceId) {
            self.keyboard_returns.remove(&from);
            self.protected_returns.remove(&from);
        }
    }

    pub fn is_empty(&self) -> bool {
        self.holders.is_empty()
    }
}

/// The conceal marker on a surface's data.
struct Concealed(Cell<bool>);

/// Whether enforcement is hiding this layer surface and excluding it from input.
pub fn concealed(surface: &WlSurface) -> bool {
    with_states(surface, |states| {
        states
            .data_map
            .get::<Concealed>()
            .is_some_and(|concealed| concealed.0.get())
    })
}

/// Mark (or unmark) a layer surface concealed.
pub fn set_concealed(surface: &WlSurface, on: bool) {
    with_states(surface, |states| {
        states
            .data_map
            .insert_if_missing(|| Concealed(Cell::new(false)));
        if let Some(concealed) = states.data_map.get::<Concealed>() {
            concealed.0.set(on);
        }
    });
}
