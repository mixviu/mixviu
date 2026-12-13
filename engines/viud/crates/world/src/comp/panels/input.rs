// SPDX-License-Identifier: MIT OR Apache-2.0
//! One physical input's provenance, shared by its synchronous routing and emulation.
//! Nested pointer/key emulation cannot promote a tablet or gesture into authority.
use smithay::backend::input::{InputBackend, InputEvent};
use smithay::utils::{SERIAL_COUNTER, Serial};
use std::cell::RefCell;
pub use surfaces::SeatKind;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    Repair,
    Motion,
    Deliberate,
    Revoke,
    Operator,
}
type PreviousInput = Option<(
    Option<smithay::reexports::wayland_server::backend::ObjectId>,
    Serial,
)>;
#[derive(Clone)]
struct Context {
    seat: surfaces::SeatKind,
    serial: Serial,
    kind: Kind,
    preceding: PreviousInput,
}
thread_local! { static ACTIVE: RefCell<Option<Context>> = const { RefCell::new(None) }; }

pub struct Scope(Option<Context>, std::marker::PhantomData<std::rc::Rc<()>>);
impl Scope {
    /// Cleanup can emulate a release, but is never a new user input event.
    pub fn repair() -> Self {
        let serial = serial();
        let previous = ACTIVE.replace(Some(Context {
            seat: seat(),
            serial,
            kind: Kind::Repair,
            preceding: None,
        }));
        Self(previous, std::marker::PhantomData)
    }
    pub fn begin(comp: &mut super::super::CompState, kind: Kind, seat: surfaces::SeatKind) -> Self {
        let previous = ACTIVE.with_borrow(Clone::clone);
        // Agent routing cannot inherit Human authority, even when emulated
        // synchronously inside a Human event. Human nesting cannot promote it.
        let event = previous
            .clone()
            .filter(|event| seat == surfaces::SeatKind::Human || event.seat == seat)
            .unwrap_or_else(|| Context {
                seat,
                serial: SERIAL_COUNTER.next_serial(),
                kind,
                preceding: if seat == surfaces::SeatKind::Human {
                    comp.panels.latest_input.clone()
                } else {
                    None
                },
            });
        let serial = event.serial;
        ACTIVE.replace(Some(event));
        super::note_routed_input(comp, serial);
        Self(previous, std::marker::PhantomData)
    }
    pub fn device<I: InputBackend>(
        comp: &mut super::super::CompState,
        event: &InputEvent<I>,
        seat: surfaces::SeatKind,
    ) -> Option<Self> {
        let kind = match event {
            InputEvent::DeviceAdded { .. }
            | InputEvent::DeviceRemoved { .. }
            | InputEvent::TouchFrame { .. } => return None,
            InputEvent::Keyboard { .. }
            | InputEvent::PointerButton { .. }
            | InputEvent::TouchDown { .. }
            | InputEvent::TouchUp { .. } => Kind::Deliberate,
            InputEvent::PointerMotion { .. } | InputEvent::PointerMotionAbsolute { .. } => {
                Kind::Motion
            }
            _ => Kind::Revoke,
        };
        Some(Self::begin(comp, kind, seat))
    }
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
pub fn seat() -> surfaces::SeatKind {
    ACTIVE.with_borrow(|v| v.as_ref().map_or(surfaces::SeatKind::Human, |e| e.seat))
}
pub fn preceding() -> PreviousInput {
    ACTIVE.with_borrow(|v| v.as_ref().and_then(|e| e.preceding.clone()))
}

#[test]
fn nested_emulation_reuses_serial_and_cannot_promote_authority() {
    let mut comp = super::super::CompState::default();
    let outer = Scope::begin(&mut comp, Kind::Revoke, surfaces::SeatKind::Human);
    let first = serial();
    {
        let _nested = Scope::begin(&mut comp, Kind::Deliberate, surfaces::SeatKind::Human);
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
        let _physical = Scope::begin(&mut comp, Kind::Motion, surfaces::SeatKind::Human);
    }
    let recorded = comp.panels.latest_input.clone();
    {
        let _cleanup = Scope::repair();
        let _release = Scope::begin(&mut comp, Kind::Deliberate, surfaces::SeatKind::Human);
        super::note_routed_input(&mut comp, serial());
        assert_eq!(kind(), Some(Kind::Repair));
        assert_eq!(
            comp.panels.latest_input, recorded,
            "cleanup created input authority"
        );
    }
    assert_eq!(kind(), None);
}

#[test]
fn agent_scope_is_inert_even_inside_human_input() {
    use surfaces::{
        SeatKind::{Agent, Human},
        SurfaceId,
    };
    let mut comp = super::super::CompState::default();
    let _human = Scope::begin(&mut comp, Kind::Operator, Human);
    let human_serial = serial();
    comp.panels
        .input_authority
        .insert(SurfaceId(1), (1, human_serial));
    comp.panels
        .keyboard_returns
        .insert(SurfaceId(1), (1, Some(SurfaceId(2))));
    let before = format!("{:?}", comp.panels);
    for kind in [Kind::Motion, Kind::Deliberate, Kind::Operator, Kind::Revoke] {
        let _agent = Scope::begin(&mut comp, kind, Agent);
        assert_eq!(seat(), Agent, "Agent scope carried Human provenance");
        assert_eq!(preceding(), None);
        super::note_routed_input(&mut comp, serial());
        super::note_protocol_input(&mut comp, serial());
        {
            let _nested = Scope::begin(&mut comp, Kind::Operator, Human);
            assert_eq!(seat(), Agent, "Human nesting promoted Agent provenance");
        }
        assert_eq!(
            format!("{:?}", comp.panels),
            before,
            "Agent scope changed Human panel state"
        );
    }
    assert_eq!(seat(), Human);
    assert_eq!(serial(), human_serial);
}
