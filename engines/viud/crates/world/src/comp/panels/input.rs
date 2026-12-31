// SPDX-License-Identifier: MIT OR Apache-2.0
//! One physical input's provenance, shared by its synchronous routing and emulation.
//! Nested pointer/key emulation cannot promote a tablet or gesture into authority.
use smithay::backend::input::{InputBackend, InputEvent};
use smithay::utils::{SERIAL_COUNTER, Serial};
use std::cell::RefCell;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    Repair,
    Motion,
    Deliberate,
    TouchUp,
    Revoke,
    Operator,
}
type PreviousInput = Option<(
    Option<smithay::reexports::wayland_server::backend::ObjectId>,
    Serial,
)>;
#[derive(Clone)]
struct Context {
    serial: Serial,
    kind: Kind,
    preceding: PreviousInput,
    deliberate: bool,
}
thread_local! { static ACTIVE: RefCell<Option<Context>> = const { RefCell::new(None) }; }

pub struct Scope(Option<Context>, std::marker::PhantomData<std::rc::Rc<()>>);
impl Scope {
    /// Cleanup can emulate a release, but is never a new user input event.
    pub fn repair() -> Self {
        let serial = serial();
        let previous = ACTIVE.replace(Some(Context {
            serial,
            kind: Kind::Repair,
            preceding: None,
            deliberate: false,
        }));
        Self(previous, std::marker::PhantomData)
    }
    pub fn begin(comp: &mut super::super::CompState, kind: Kind) -> Self {
        Self::with_deliberation(
            comp,
            kind,
            matches!(kind, Kind::Deliberate | Kind::TouchUp | Kind::Operator),
        )
    }
    /// Classify corner input independently of the event's hover authority.
    pub fn with_deliberation(
        comp: &mut super::super::CompState,
        kind: Kind,
        deliberate: bool,
    ) -> Self {
        let previous = ACTIVE.with_borrow(Clone::clone);
        let event = previous.clone().unwrap_or_else(|| Context {
            serial: SERIAL_COUNTER.next_serial(),
            kind,
            preceding: comp.panels.latest_input.clone(),
            deliberate,
        });
        let serial = event.serial;
        if previous.is_none() && event.deliberate {
            comp.panels.corner_input.begin(serial);
        }
        ACTIVE.replace(Some(event));
        super::note_routed_input(comp, serial);
        Self(previous, std::marker::PhantomData)
    }
    pub fn device<I: InputBackend>(
        comp: &mut super::super::CompState,
        event: &InputEvent<I>,
    ) -> Option<Self> {
        let kind = match event {
            InputEvent::DeviceAdded { .. }
            | InputEvent::DeviceRemoved { .. }
            | InputEvent::TouchFrame { .. }
            // The backend owns classification of its specialised events.
            | InputEvent::Special(_) => return None,
            InputEvent::Keyboard { .. }
            | InputEvent::PointerButton { .. }
            | InputEvent::TouchDown { .. } => Kind::Deliberate,
            InputEvent::TouchUp { .. } => Kind::TouchUp,
            // Pointer jitter and scrolling may occur while the panel report is
            // in flight. Neither updates corner history, so neither cancels a
            // click nor clears an earlier barrier. Tracked touch drags do.
            InputEvent::PointerMotion { .. } | InputEvent::PointerMotionAbsolute { .. } => {
                Kind::Motion
            }
            InputEvent::PointerAxis { .. } => Kind::Revoke,
            InputEvent::TabletToolTip { .. } | InputEvent::TabletToolButton { .. } => {
                return Some(Self::with_deliberation(comp, Kind::Revoke, true));
            }
            _ => Kind::Revoke,
        };
        Some(Self::begin(comp, kind))
    }
}

/// Mark a real interaction discovered during routing, keeping the event's
/// revoke-only hover classification and its original serial.
pub fn mark_deliberate(comp: &mut super::super::CompState) {
    ACTIVE.with_borrow_mut(|active| {
        if let Some(event) = active
            .as_mut()
            .filter(|event| event.kind == Kind::Revoke && !event.deliberate)
        {
            event.deliberate = true;
            comp.panels.corner_input.begin(event.serial);
        }
    });
}

impl Drop for Scope {
    fn drop(&mut self) {
        ACTIVE.replace(self.0.take());
    }
}
pub fn serial() -> Serial {
    ACTIVE.with_borrow(|v| {
        v.as_ref()
            .map_or_else(|| SERIAL_COUNTER.next_serial(), |e| e.serial)
    })
}
pub fn kind() -> Option<Kind> {
    ACTIVE.with_borrow(|v| v.as_ref().map(|e| e.kind))
}
pub fn preceding() -> PreviousInput {
    ACTIVE.with_borrow(|v| v.as_ref().and_then(|e| e.preceding.clone()))
}

pub(super) fn deliberate(serial: Serial) -> bool {
    ACTIVE.with_borrow(|v| {
        v.as_ref()
            .is_some_and(|e| e.deliberate && e.serial == serial)
    })
}

#[test]
fn nested_emulation_reuses_serial_and_cannot_promote_authority() {
    let mut comp = super::super::CompState::default();
    let outer = Scope::begin(&mut comp, Kind::Revoke);
    let first = serial();
    {
        let _nested = Scope::begin(&mut comp, Kind::Deliberate);
        assert_eq!(serial(), first);
        assert_eq!(kind(), Some(Kind::Revoke));
    }
    assert_eq!(serial(), first);
    drop(outer);
    assert_eq!(kind(), None);
}

#[test]
fn cleanup_does_not_record_or_promote_emulated_releases() {
    let mut comp = super::super::CompState::default();
    {
        let _physical = Scope::begin(&mut comp, Kind::Motion);
    }
    let recorded = comp.panels.latest_input.clone();
    {
        let _cleanup = Scope::repair();
        let _release = Scope::begin(&mut comp, Kind::Deliberate);
        super::note_routed_input(&mut comp, serial());
        assert_eq!(kind(), Some(Kind::Repair));
        assert_eq!(
            comp.panels.latest_input, recorded,
            "cleanup created input authority"
        );
    }
    assert_eq!(kind(), None);
}
