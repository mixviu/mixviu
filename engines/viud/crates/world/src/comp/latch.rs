// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright 2026 Mark Constable <mc@mixviu.ai>
//! The exclusive-keyboard latch.
//!
//! While a mapped layer surface asks for `KeyboardInteractivity::Exclusive`,
//! it holds the keyboard from the moment it maps, not from the first key:
//! `focus.exclusive_latch` names it, nothing else takes the keyboard (the
//! focus and switch commands see `exclusive_layer`, a toplevel's popup keyboard
//! grab is denied), and when it goes the usual window return rule applies.
//!
//! Decided 2026-10-03: only the Top and Overlay strata can latch, as the
//! wlr-layer-shell spec guarantees exclusive keyboard only there. Latching
//! any stratum would let a Bottom or Background client asking for Exclusive
//! hold the keyboard forever; viud refuses to seize the keyboard for it. A
//! concealed layer (Quoin's holder enforcement) never latches. A session
//! lock takes precedence: no latch while it is in force.

use dispatcher::wire::trait_::wire_trait::WireTrait;
use smithay::desktop::layer_map_for_output;
use smithay::reexports::wayland_server::protocol::wl_surface::WlSurface;
use smithay::utils::SERIAL_COUNTER;
use smithay::wayland::shell::wlr_layer::{KeyboardInteractivity, Layer};
use surfaces::SurfaceId;

use crate::state::Loop;

/// The latched layer, as the last [`service`] pass left it.
#[derive(Debug, Default)]
pub struct Latch {
    pub layer: Option<SurfaceId>,
}

/// A layer holds the keyboard latch.
pub fn active(lp: &Loop) -> bool {
    lp.inner.comp.latch.layer.is_some()
}

/// The topmost mapped, unconcealed Top/Overlay layer surface asking for an
/// exclusive keyboard (Overlay before Top; within a stratum, the layer map's
/// topmost first).
fn candidate(lp: &Loop) -> Option<WlSurface> {
    let space = &lp.inner.host_space().state;
    for band in [Layer::Overlay, Layer::Top] {
        for output in space.outputs() {
            let map = layer_map_for_output(output);
            for layer in map.layers_on(band).rev() {
                if band == Layer::Top
                    && !protocols::layershell::osd::marked(layer.wl_surface())
                    && super::fullscreen::covers_top(space, output)
                {
                    continue;
                }
                if layer.cached_state().keyboard_interactivity == KeyboardInteractivity::Exclusive
                    && !protocols::layershell::osd::marked(layer.wl_surface())
                    && !super::panels::concealed(layer.wl_surface())
                {
                    return Some(layer.wl_surface().clone());
                }
            }
        }
    }
    None
}

/// Live exclusive ownership, including a layer mapped before `service` runs.
pub fn blocks_window_focus(lp: &Loop) -> bool {
    candidate(lp).is_some()
}

/// The releasing panel sets focus. Only activate the confirmed receiver.
pub fn fallback(lp: &mut Loop) -> Option<WlSurface> {
    super::focus_return::panel_return(lp)
}

/// One loop pass (beside `session_lock::service`): latch, hold or release.
pub fn service(lp: &mut Loop) {
    let target = if super::session_lock::active(lp) {
        None
    } else {
        candidate(lp)
    };
    let id = target
        .as_ref()
        .and_then(|surface| lp.inner.comp.id_for_surface(surface));
    let was = lp.inner.comp.latch.layer;
    lp.state.exclusive_latch = target.clone();
    let Some(keyboard) = lp.state.seat.seat.get_keyboard() else {
        return;
    };
    if let Some(previous) = was
        && id != was
        && !super::session_lock::active(lp)
    {
        super::focus_return::release_latch(lp, previous);
    }
    match target {
        Some(surface) => {
            if keyboard.current_focus().as_ref() != Some(&surface) {
                lp.state.focus_keyboard_guarded(
                    &keyboard,
                    Some(surface),
                    SERIAL_COUNTER.next_serial(),
                );
            }
        }
        None if was.is_some() && !super::session_lock::active(lp) => {
            super::focus_return::give_back(lp, None);
        }
        None => {}
    }
    if id != was {
        set_layer(&mut lp.inner.comp, id);
    }
    super::focus_return::service(lp);
}

fn set_layer(comp: &mut super::CompState, id: Option<SurfaceId>) {
    if id.is_some() {
        comp.panels.focus_owed.clear();
        comp.panels.corner_focus.clear();
    }
    comp.latch.layer = id;
    // `focus.exclusive_latch` moved.
    comp.settings_changed("focus", "wayland.focus");
}

#[test]
fn latch_activation_discards_pending_panel_grants() {
    use super::panels::CornerFocusClick;
    use surfaces::SeatKind;

    let mut comp = super::CompState::default();
    let output = "example-output".to_owned();
    let edge = "bottom".to_owned();
    comp.panels.focus_owed.insert(
        (output.clone(), edge.clone()),
        ("shell".into(), None, SeatKind::Agent),
    );
    comp.panels.corner_focus.insert(
        (output, edge, SeatKind::Agent),
        CornerFocusClick {
            reporter_connection: None,
            serial: smithay::utils::Serial::from(1),
            reporter: "shell".into(),
            generation: None,
            surface: "panel".into(),
            owner: None,
            layer: None,
            claimed: true,
        },
    );
    set_layer(&mut comp, Some(SurfaceId(1)));
    assert!(comp.panels.focus_owed.is_empty());
    assert!(comp.panels.corner_focus.is_empty());
}
