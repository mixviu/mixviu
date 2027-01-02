// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright 2026 Mark Constable <mc@mixviu.ai>
//! Quoin's panel holders: the engine half.
//!
//! policy `panel` decides per edge; this feeds it what the engine sees
//! (which layer a token names and whose client it is, where the pointer and
//! the keyboard are, the hot corner the pointer is in, layer acks, presses),
//! carries out what it decides (`panel.command`s, liveness probes as re-sent
//! configures, the conceal marker on enforced layers, focus restoration) and
//! reports the next deadline. The host arms ONE timer at that deadline; with
//! no deadline there is none. Nothing polls.
//!
//! Engine plumbing: an owner's disconnect is seen at the next pass (its
//! client is gone from the display) rather than by a callback, and a panel's
//! layer is re-resolved on every pass rather than only after surface edges.

use std::collections::{BTreeMap, BTreeSet};
use std::time::Instant;

use serde_json::{Value, json};
use smithay::desktop::layer_map_for_output;
use smithay::reexports::wayland_server::Resource;
use smithay::reexports::wayland_server::backend::ClientId;
use smithay::reexports::wayland_server::protocol::wl_surface::WlSurface;
use smithay::utils::Serial;

use comp_model::observation::PanelRequest;
use comp_model::reply::ControlReply;
use comp_model::snapshot::EdgeCounts;
use dispatcher::state::RedrawReason;
use dispatcher::wire::trait_::surface_event::SurfaceHandle;
use dispatcher::wire::trait_::wire_trait::WireTrait;
use policy::panel::{
    Claim, ENFORCE_GRACE, Membership, PROBE_TIMEOUT, PanelOp, PointerHold, PopupRestore, Probe,
    apply_panel_request, panel_claim, resolve_panel_surface,
};
use surfaces::{SeatKind, SurfaceId, SurfaceRole};
use world::comp::panels::{Holders, Panels, set_concealed};
use world::state::Loop;

/// A live layer's mapped state and its Wayland client.
type LayerFacts = (bool, Option<ClientId>);
/// One edge's freshly resolved layer and what that layer may do to it.
type Resolved = ((String, String), Option<SurfaceId>, Option<Claim<ClientId>>);
/// A `panel.command` owed: `(output, edge, surface, reveal)`.
pub type PanelCommand = (String, String, String, bool);

/// `comp.panel.hold` / `comp.panel.mode`:
/// resolve the exact namespace on the named output, fence the incarnation by
/// Wayland client, apply the request, owe the verdict.
pub fn request(lp: &mut Loop, request: &PanelRequest) -> ControlReply {
    if request.launch {
        let refused = |reason, hint| ControlReply::refused(reason, json!({"hint": hint}));
        if world::comp::session_lock::active(lp) {
            return refused("locked", "Unlock the session before launching with focus.");
        }
        let key = (request.output.clone(), request.edge.clone());
        let Some(panel) = lp.inner.comp.panels.holders.get(&key) else {
            return refused(
                "unknown_panel",
                "Report the panel mode before asking for a token.",
            );
        };
        if !keyboard_reporter_matches(panel, request) {
            return refused(
                "panel_reporter_mismatch",
                "Use the current panel reporter connection and generation.",
            );
        }
        let id = resolve_panel_surface(candidates(lp, &request.surface, &request.output))
            .ok()
            .flatten()
            .filter(|id| panel.id == Some(*id));
        let Some((true, Some(owner))) = id.and_then(|id| layer_facts(lp, id)) else {
            return refused(
                "unknown_panel_surface",
                "Map the reported panel layer before asking for a token.",
            );
        };
        if panel.owner.as_ref() != Some(&owner) {
            return refused(
                "panel_owner_mismatch",
                "Use the layer bound to the current panel reporter.",
            );
        }
        return match lp.state.mint_launch_token(owner) {
            Some(token) => {
                // In one step with the mint, and only for the press that asked:
                // a newer one may have opened a page that needs the keyboard.
                if let Some(serial) = request.release_serial
                    && lp.state.hover.newest_press(serial.into())
                    && let Some(id) = id
                {
                    give_keyboard_back(lp, &key, id);
                }
                ControlReply::Body(json!({"token": token}))
            }
            None => refused(
                "no_launch_press",
                "Ask once within three seconds of a Human press on this panel.",
            ),
        };
    }
    // session_lock::enter clears pending panel grants on lock entry.
    if world::comp::session_lock::active(lp)
        && !(request.keyboard && request.acquire == Some(false))
    {
        return ControlReply::Locked;
    }
    if !live_outputs(lp).contains(&request.output) {
        return ControlReply::refused("unknown_output", json!({"output": request.output}));
    }
    let id = match resolve_panel_surface(candidates(lp, &request.surface, &request.output)) {
        Ok(id) => id,
        Err(code) => return ControlReply::refused(code, json!({"surface": request.surface})),
    };
    if request.keyboard {
        return keyboard_request(lp, request, id);
    }
    // A concealed panel has no layer; its mode still exists. A release also
    // stays valid after the popup's destruction overtakes its RPC.
    if id.is_none() && request.acquire == Some(true) {
        return ControlReply::refused("unknown_panel_surface", json!({"surface": request.surface}));
    }
    let key = (request.output.clone(), request.edge.clone());
    let (owner, reporter, current_generation) =
        lp.inner
            .comp
            .panels
            .holders
            .get(&key)
            .map_or((None, None, None), |panel| {
                (
                    panel.owner.clone(),
                    panel.reporter.clone(),
                    panel.generation,
                )
            });
    // The holder service is the first registered service to report the edge;
    // only it reports it after that.
    let from_reporter = !request.sender.is_empty()
        && reporter
            .as_deref()
            .is_none_or(|reporter| reporter == request.sender);
    let reporting = request.mode.is_some() && from_reporter;
    let foreign_report = request.mode.is_some() && !reporting && reporter.is_some();
    // A reporter can restart before the names-only registry shows its
    // departure. Its self-reported generation is scoped to its connection.
    let connection_changed = reporting
        && reporter.is_some()
        && lp.inner.comp.panels.holders[&key].reporter_connection != request.sender_connection;
    if reporting
        && !connection_changed
        && let (Some(generation), Some(current)) = (request.generation, current_generation)
        && generation < current
    {
        return ControlReply::refused(
            "stale_generation",
            json!({"generation": generation, "current": current}),
        );
    }
    let may_adopt = reporting || (from_reporter && reporter.is_some());
    let claim = id.map(|id| claim_for(lp, owner.as_ref(), id, may_adopt));
    match &claim {
        Some(Claim::Refuse) => {
            return ControlReply::refused(
                "panel_owner_mismatch",
                json!({"surface": request.surface}),
            );
        }
        Some(Claim::Unowned) if request.acquire == Some(true) => {
            return ControlReply::refused(
                "unknown_panel_surface",
                json!({"surface": request.surface}),
            );
        }
        _ => {}
    }
    let _ = prepare_focus_arbitration(lp);
    let bound = !foreign_report && claim.as_ref().is_some_and(Claim::binds);
    let id = id.filter(|_| bound);
    let focus_guarded = keyboard_guarded(lp);
    let panels = &mut lp.inner.comp.panels;
    let recorded = panels
        .holders
        .get(&key)
        .map(|panel| (panel.surface.clone(), panel.id));
    if let Some(panel) = panels.holders.get_mut(&key) {
        // A replacement drops the dead incarnation before this request lands.
        if let Some(replace @ Claim::Replace(_)) = claim.clone()
            && bound
        {
            replace.apply(panel);
        }
        if connection_changed
            || (reporting
                && matches!((request.generation, panel.generation),
                    (Some(generation), Some(current)) if generation > current))
        {
            panel.drop_holds();
        }
        if connection_changed {
            panel.generation = None;
        }
    }
    if request.holder.as_deref() == Some("popup")
        && request.acquire == Some(true)
        && let Some(popup) = id
    {
        record_popup_focus(lp, popup);
    }
    let target = id
        .and_then(|id| surface_of(lp, id))
        .map(|surface| surface.id());
    let panels = &mut lp.inner.comp.panels;
    // Resynchronisation: a report lifts the exclusion; a conceal still owed
    // is owed again with a fresh grace.
    let owed = request.mode.is_some() && panels.holders.get(&key).is_some_and(|panel| panel.owed());
    let previous = panels.holders.get(&key).and_then(|panel| panel.verdict);
    let focus = world::comp::corners::panel_input_enabled()
        && reporting
        && request.mode.as_deref() == Some("pinned")
        && (connection_changed
            || !panels
                .holders
                .get(&key)
                .is_some_and(|p| p.mode == "pinned" && p.generation == request.generation));
    let op = PanelOp {
        output: &request.output,
        edge: &request.edge,
        surface: &request.surface,
        holder: request.holder.as_deref(),
        acquire: request.acquire,
        mode: request.mode.as_deref(),
    };
    let verdict = apply_panel_request(&mut panels.holders, op, id);
    if let Some(panel) = panels.holders.get_mut(&key) {
        if foreign_report && let Some((surface, id)) = recorded {
            panel.surface = surface;
            panel.id = id;
        }
        if let Some(adopt @ Claim::Adopt(_)) = claim
            && bound
        {
            adopt.apply(panel);
        }
        if reporting {
            panel.reporter = Some(request.sender.clone());
            panel
                .reporter_connection
                .clone_from(&request.sender_connection);
            panel.reported_surface = Some(request.surface.clone());
            panel.generation = request.generation.or(panel.generation);
        }
        // The holder answered on the Bus: it is not stopped.
        if bound || reporting {
            panel.stalled = false;
        }
        if request.holder.as_deref() == Some("popup")
            && request.acquire == Some(true)
            && let Some(popup) = id
        {
            panel.popups.insert(popup);
        }
        if let Some(reveal) = verdict {
            panel.note_verdict(reveal, previous);
        }
        if owed && panel.hidden() && panel.verdict == Some(false) {
            panel.arm_pending = true;
        }
    }
    if let Some(reveal) = verdict {
        // Commands name the panel's own token when there is one.
        let surface = panels
            .holders
            .get(&key)
            .map_or_else(|| request.surface.clone(), |panel| panel.surface.clone());
        panels.commands.push((
            request.output.clone(),
            request.edge.clone(),
            surface,
            reveal,
        ));
    }
    panels.corner_focus.retain(|(output, edge, _), click| {
        output != &key.0
            || edge != &key.1
            || panels
                .holders
                .get(&key)
                .is_some_and(|panel| click.matches(panel))
    });
    if focus {
        let human = (key.0.clone(), key.1.clone(), SeatKind::Human);
        let agent = (key.0.clone(), key.1.clone(), SeatKind::Agent);
        let human_clicked = !focus_guarded
            && panels.corner_focus.get(&human).is_some_and(|click| {
                panels.corner_is_current(
                    click,
                    human.2,
                    lp.state.keyboard_focus_serial,
                    target.as_ref(),
                )
            });
        let agent_clicked = panels.corner_focus.get(&agent).is_some_and(|click| {
            panels.corner_is_current(click, agent.2, lp.state.agent_keyboard_focus_serial, None)
        });
        let seat_key =
            if agent_clicked && (!human_clicked || request.seat.as_deref() == Some("agent")) {
                agent
            } else {
                human
            };
        if seat_key.2 == SeatKind::Agent || !focus_guarded {
            if (seat_key.2 == SeatKind::Agent || human_clicked)
                && let Some(click) = panels.corner_focus.get_mut(&seat_key)
            {
                click.claimed = true;
            }
            panels.focus_owed.insert(
                key.clone(),
                (request.sender.clone(), request.generation, seat_key.2),
            );
        }
    } else if reporting && request.mode.as_deref() != Some("pinned") {
        panels.focus_owed.remove(&key);
        panels
            .corner_focus
            .retain(|(output, edge, _), _| output != &key.0 || edge != &key.1);
    }
    ControlReply::Body(json!({"accepted": true, "surface": request.surface}))
}

/// Apply the shared input/focus fence before inspecting authority or returns.
fn prepare_focus_arbitration(lp: &mut Loop) -> Vec<(Option<u64>, Option<u64>, bool)> {
    // Every arbitration (RPC grant/release or owed grant) first applies all
    // surface events, then processes focus changes in arrival order, then decides.
    lp.flush_surface_events();
    if all_keyboards_guarded(lp) {
        lp.inner.comp.panels.focus_owed.clear();
        lp.inner.comp.panels.corner_focus.clear();
    } else if keyboard_guarded(lp) {
        lp.inner
            .comp
            .panels
            .focus_owed
            .retain(|_, claim| claim.2 != SeatKind::Human);
        lp.inner
            .comp
            .panels
            .corner_focus
            .retain(|(_, _, seat), _| *seat != SeatKind::Human);
    }
    let changes = std::mem::take(&mut lp.inner.comp.panels.focus_changes);
    let current = lp
        .state
        .seat
        .seat
        .get_keyboard()
        .and_then(|keyboard| keyboard.current_focus())
        .and_then(|surface| lp.inner.comp.id_for_surface(&surface))
        .map(|id| id.0);
    for (to, from, guarded) in changes.iter().copied() {
        let prior = to.and_then(|_| keyboard_prior(lp, from.map(SurfaceId)));
        // A deliberate departure (for example click-away) owns its new
        // target. Never restore over that target when the panel later closes.
        lp.inner.comp.panels.note_departure(from, guarded);
        // OnDemand clicks also displace a window, without an explicit grant.
        // Ignore old enters overtaken by a release or another focus move.
        if let Some(to) = to.filter(|to| Some(*to) == current).map(SurfaceId)
            && lp
                .inner
                .comp
                .panels
                .holders
                .values()
                .any(|panel| panel.id == Some(to))
            && let Some(record) = lp.inner.comp.registry.get(to)
        {
            let generation = record.generation();
            remember_click(
                &mut lp.inner.comp.panels.keyboard_returns,
                to,
                generation,
                prior,
            );
        }
        note_popup_focus(lp, to, from);
    }
    changes
}

/// Service holders and deferred restoration at a stable dispatch boundary.
pub fn service(lp: &mut Loop, now: Instant) -> Option<Instant> {
    let changes = prepare_focus_arbitration(lp);
    let current = lp
        .state
        .seat
        .seat
        .get_keyboard()
        .and_then(|k| k.current_focus())
        .and_then(|s| lp.inner.comp.id_for_surface(&s))
        .map(|id| id.0);
    // Teardown has already revoked the incarnation's authority and return.
    // Only the focused incarnation leaves one pending displaced target.
    let pending = if !keyboard_guarded(lp) {
        lp.inner.comp.panels.ended_return.take()
    } else {
        None
    };
    if let Some((ended, prior)) = pending {
        // A recreated role can only keep this handoff after fresh input in
        // its new generation; it never inherits the ended role's authority.
        let successor = current.map(SurfaceId).filter(|id| {
            layer_facts(lp, *id).is_some_and(|(mapped, _)| mapped)
                && (*id != ended || lp.inner.comp.panels.input_authority.contains_key(id))
                && lp
                    .inner
                    .comp
                    .panels
                    .holders
                    .values()
                    .any(|panel| panel.id == Some(*id))
        });
        if let Some(successor) = successor
            && let Some(record) = lp.inner.comp.registry.get(successor)
        {
            let generation = record.generation();
            // A new click from a live window supersedes the ended layer's
            // baseline. A click directly from that ended layer keeps its chain.
            let chosen = changes
                .iter()
                .rev()
                .find(|(to, _, _)| *to == Some(successor.0))
                .and_then(|(_, from, _)| from.map(SurfaceId))
                .filter(|from| {
                    *from != ended
                        && lp
                            .inner
                            .comp
                            .registry
                            .get(*from)
                            .is_some_and(|r| r.mapped())
                })
                .map(|from| keyboard_prior(lp, Some(from)));
            let prior = chosen.unwrap_or(prior);
            handoff_return(
                &mut lp.inner.comp.panels.keyboard_returns,
                ended,
                prior,
                successor,
                generation,
            );
        } else if current == Some(ended.0)
            || current.is_none_or(|id| {
                !lp.inner
                    .comp
                    .registry
                    .get(SurfaceId(id))
                    .is_some_and(|r| r.mapped())
            })
        {
            restore_target(lp, prior);
        }
    }

    // Layer acks and keyboard focus changes since the last pass.
    let acks = std::mem::take(&mut lp.inner.comp.panels.layer_acks);
    for (id, serial) in acks {
        let client = layer_facts(lp, id).and_then(|(_, client)| client);
        note_layer_ack(lp, id, client, serial, now);
    }
    // An output that went away takes its edges' modes and holds with it.
    let live = live_outputs(lp);
    lp.inner
        .comp
        .panels
        .holders
        .retain(|(output, _), _| live.contains(output));
    // The owning Wayland client disconnected: its incarnation ends.
    let gone: Vec<(String, String)> = lp
        .inner
        .comp
        .panels
        .holders
        .iter()
        .filter(|(_, panel)| {
            panel
                .owner
                .as_ref()
                .is_some_and(|owner| !client_alive(lp, owner))
        })
        .map(|(key, _)| key.clone())
        .collect();
    for key in gone {
        if let Some(panel) = lp.inner.comp.panels.holders.get_mut(&key) {
            panel.drop_incarnation();
        }
    }
    // The token only finds the layer: it binds under the edge's incarnation
    // fencing, and an unowned edge is adopted only for the token a registered
    // holder service reported.
    let resolved: Vec<Resolved> = lp
        .inner
        .comp
        .panels
        .holders
        .iter()
        .map(|(key, panel)| {
            let id = resolve_panel_surface(candidates(lp, &panel.surface, &key.0))
                .ok()
                .flatten();
            let may_adopt = panel
                .reporter
                .as_deref()
                .is_some_and(|reporter| !reporter.is_empty())
                && panel.reported_surface.as_deref() == Some(panel.surface.as_str());
            let claim = id.map(|id| claim_for(lp, panel.owner.as_ref(), id, may_adopt));
            (key.clone(), id, claim)
        })
        .collect();
    for (key, id, claim) in resolved {
        if let Some(panel) = lp.inner.comp.panels.holders.get_mut(&key) {
            panel.id = match claim {
                Some(claim) if claim.binds() => {
                    claim.apply(panel);
                    id
                }
                _ => None,
            };
        }
    }
    drain_released_returns(lp, current.map(SurfaceId));
    if lp.inner.comp.panels.holders.is_empty() {
        lp.inner.comp.panels.focus_owed.clear();
        lp.inner.comp.panels.corner_focus.clear();
        apply_enforcement(lp);
        service_popup_restores(lp);
        return None;
    }
    let deadline = track(lp, now);
    apply_enforcement(lp);
    service_panel_focus(lp);
    service_popup_restores(lp);
    deadline
}

/// Pinning asks viud for focus once, after the claimed layer maps. Repeated
/// reports never steal focus back from an application. Lock/grabs win.
fn service_panel_focus(lp: &mut Loop) {
    use smithay::wayland::input_method::InputMethodSeat as _;
    let _ = prepare_focus_arbitration(lp);
    let panels = &mut lp.inner.comp.panels;
    panels.corner_focus.retain(|(output, edge, _), click| {
        panels
            .holders
            .get(&(output.clone(), edge.clone()))
            .is_some_and(|panel| click.matches(panel))
    });
    let requests = std::mem::take(&mut panels.focus_owed);
    for (key, claim) in requests {
        let corner_key = (key.0.clone(), key.1.clone(), claim.2);
        let click = lp.inner.comp.panels.corner_focus.remove(&corner_key);
        let Some(panel) = lp.inner.comp.panels.holders.get(&key) else {
            continue;
        };
        if panel.mode != "pinned"
            || panel.stalled
            || panel.reporter.as_ref() != Some(&claim.0)
            || panel.generation != claim.1
        {
            continue;
        }
        let human = claim.2 == SeatKind::Human;
        if !human && lp.inner.comp.injection.agent_pointer.is_none() {
            continue;
        }
        let Some(seat) = world::comp::injection::seat(lp, claim.2) else {
            continue;
        };
        let Some(keyboard) = seat.get_keyboard() else {
            continue;
        };
        if keyboard.is_grabbed() || seat.input_method().keyboard_grabbed() {
            continue;
        }
        let last_focus = if human {
            lp.state.keyboard_focus_serial
        } else {
            lp.state.agent_keyboard_focus_serial
        };
        let record = panel.id.and_then(|id| lp.inner.comp.registry.get(id));
        let layer = record.map(|r| (r.id(), r.generation()));
        let target = record.and_then(|r| match r.handle() {
            SurfaceHandle::Wl(object) => Some(object),
            _ => None,
        });
        let click = click.filter(|click| {
            click.claimed
                && click.layer.is_none_or(|expected| Some(expected) == layer)
                && lp
                    .inner
                    .comp
                    .panels
                    .corner_is_current(click, claim.2, last_focus, target)
        });
        let mapped = record
            .filter(|r| r.mapped())
            .and_then(|r| surface_of(lp, r.id()).map(|surface| (r.id(), surface)));
        let Some((id, surface)) = mapped else {
            lp.inner.comp.panels.focus_owed.insert(key, claim);
            if let Some(click) = click {
                lp.inner.comp.panels.corner_focus.insert(corner_key, click);
            }
            continue;
        };
        if world::comp::panels::concealed(&surface)
            || !(click.is_some()
                || (human
                    && world::comp::panels::input_is_current(&surface, &lp.inner.comp, last_focus)))
        {
            continue;
        }
        if human {
            remember_keyboard(lp, id);
            world::comp::panels::consume_grant(&mut lp.inner.comp, id);
        }
        lp.state.focus_keyboard(
            &keyboard,
            Some(surface),
            smithay::utils::SERIAL_COUNTER.next_serial(),
        );
    }
}

/// End the edge layer of a panel as keyboard holder. The caller has checked
/// that the request came from its reporter.
fn give_keyboard_back(lp: &mut Loop, key: &(String, String), id: SurfaceId) {
    let Some(surface) = surface_of(lp, id) else {
        return;
    };
    let Some(generation) = lp.inner.comp.registry.get(id).map(|r| r.generation()) else {
        return;
    };
    let live = prepare_keyboard_request(lp, id, generation);
    lp.inner.comp.panels.focus_owed.remove(key);
    lp.inner
        .comp
        .panels
        .corner_focus
        .retain(|(output, edge, _), _| output != &key.0 || edge != &key.1);
    if live && surface.is_alive() {
        world::comp::panels::consume_input(&mut lp.inner.comp, id);
        if keyboard_guarded(lp) {
            lp.inner.comp.panels.defer_release(id);
        } else {
            release_keyboard(lp, id);
        }
        forget_popup_prior(&mut lp.inner.comp.panels, id);
    }
}

// A menu can take focus before or after the release, even while it is deferred.
fn forget_popup_prior(panels: &mut Panels, id: SurfaceId) {
    for popup in panels.popup_restores.values_mut() {
        if popup.prior == Some(id.0) {
            popup.prior = None;
        }
    }
    // A late hold reads the last focus change. Preserve a sibling closing press.
    if let Some((to, from)) = &mut panels.last_focus_change
        && *from == Some(id.0)
        && to.is_none_or(|to| panels.sibling_grants.get(&id) != Some(&SurfaceId(to)))
    {
        *from = None;
    }
}

/// Only the existing reporter may move its own resolved, mapped layer's
/// keyboard. This operation cannot adopt an identity or change panel modes.
fn keyboard_request(lp: &mut Loop, request: &PanelRequest, id: Option<SurfaceId>) -> ControlReply {
    if world::comp::session_lock::active(lp) && request.acquire != Some(false) {
        return ControlReply::Locked;
    }
    if let Some(refusal) = keyboard_seat_refusal(request) {
        return refusal;
    }
    let key = (request.output.clone(), request.edge.clone());
    let Some(panel) = lp.inner.comp.panels.holders.get(&key) else {
        return ControlReply::refused("unknown_panel", json!({}));
    };
    if !keyboard_reporter_matches(panel, request) {
        return ControlReply::refused("panel_reporter_mismatch", json!({}));
    }
    let Some(id) = id.filter(|id| panel.id == Some(*id)) else {
        return ControlReply::refused("unknown_panel_surface", json!({}));
    };
    if !layer_facts(lp, id)
        .is_some_and(|(mapped, owner)| mapped && owner.is_some() && owner == panel.owner)
    {
        return ControlReply::refused("panel_owner_mismatch", json!({}));
    }
    let Some(surface) = surface_of(lp, id) else {
        return ControlReply::refused("unknown_panel_surface", json!({}));
    };
    let generation = lp.inner.comp.registry.get(id).unwrap().generation();
    if request.acquire == Some(false) {
        // An autofocus page may also return via its opener. Neither release
        // may spend a newer click there, even on a retry after a busy reply.
        if let Some(serial) = request.release_serial {
            let comp = &lp.inner.comp;
            if comp.panels.pressed_after(id, serial)
                || world::comp::panels::sibling_close_source(comp, id)
                    .is_some_and(|source| comp.panels.pressed_after(source, serial))
            {
                return ControlReply::refused("panel_input_superseded", json!({}));
            }
        }
        give_keyboard_back(lp, &key, id);
        return ControlReply::Body(json!({"accepted":true,"surface":request.surface}));
    }
    let Some(keyboard) = lp.state.seat.seat.get_keyboard() else {
        return ControlReply::refused("no_keyboard", json!({}));
    };
    if world::comp::panels::concealed(&surface) || keyboard_guarded(lp) {
        return ControlReply::refused("keyboard_unavailable", json!({}));
    }
    if request.acquire == Some(true) {
        if keyboard_grant_source(lp, &key, id, &surface).is_none() {
            return ControlReply::refused("panel_input_superseded", json!({}));
        }
        if !prepare_keyboard_request(lp, id, generation) || !surface.is_alive() {
            return ControlReply::refused("unknown_panel_surface", json!({}));
        }
        if keyboard_guarded(lp) {
            return ControlReply::refused("keyboard_unavailable", json!({}));
        }
        let Some(source) = keyboard_grant_source(lp, &key, id, &surface) else {
            return ControlReply::refused("panel_input_superseded", json!({}));
        };
        remember_keyboard(lp, id);
        if source != id {
            world::comp::panels::consume_input(&mut lp.inner.comp, source);
            lp.inner.comp.panels.sibling_grants.insert(id, source);
        }
        world::comp::panels::consume_grant(&mut lp.inner.comp, id);
        lp.state.focus_keyboard(
            &keyboard,
            Some(surface),
            smithay::utils::SERIAL_COUNTER.next_serial(),
        );
    }
    ControlReply::Body(json!({"accepted":true,"surface":request.surface}))
}

fn keyboard_grant_source(
    lp: &Loop,
    key: &(String, String),
    id: SurfaceId,
    surface: &WlSurface,
) -> Option<SurfaceId> {
    let comp = &lp.inner.comp;
    let focus_serial = lp.state.keyboard_focus_serial;
    if world::comp::panels::input_is_current(surface, comp, focus_serial) {
        return Some(id);
    }
    let current = lp.state.seat.seat.get_keyboard()?.current_focus();
    let target = comp
        .panels
        .holders
        .get(key)
        .filter(|holder| holder.id == Some(id))?;
    let target_pid = panel_peer_pid(lp, target, surface);
    let (Some(recipient), _) = comp.panels.latest_input.as_ref()? else {
        return None;
    };
    let source = comp
        .registry
        .id_for_handle(&SurfaceHandle::Wl(recipient.clone()))?;
    if source == id {
        return None;
    }
    let peer = surface_of(lp, source)?;
    let focused = current.as_ref() == Some(&peer);
    if !world::comp::panels::sibling_press_is_current(&peer, comp, focus_serial, focused) {
        return None;
    }
    comp.panels
        .holders
        .values()
        .any(|holder| {
            holder.id == Some(source)
                && target.sibling_reporter(holder, target_pid, panel_peer_pid(lp, holder, &peer))
        })
        .then_some(source)
}

fn panel_peer_pid(lp: &Loop, holder: &Holders, surface: &WlSurface) -> Option<i32> {
    let client = surface.client()?;
    let owner = holder.owner.as_ref()?;
    if *owner != client.id()
        || !client_alive(lp, owner)
        || !surface.is_alive()
        || world::comp::panels::concealed(surface)
    {
        return None;
    }
    client
        .get_credentials(&lp.state.output.display_handle)
        .ok()
        .map(|cred| cred.pid)
}

/// Flush queued events only after preflight, then check the same layer is live.
fn prepare_keyboard_request(lp: &mut Loop, id: SurfaceId, generation: u64) -> bool {
    let _ = prepare_focus_arbitration(lp);
    lp.inner.comp.registry.get(id).is_some_and(|record| {
        record.role() == SurfaceRole::Layer && record.mapped() && record.generation() == generation
    })
}

fn keyboard_reporter_matches(panel: &Holders, request: &PanelRequest) -> bool {
    // Unstamped routes may report modes, but cannot explicitly change focus.
    !panel.stalled
        && !request.sender.is_empty()
        && panel.reporter.as_ref() == Some(&request.sender)
        && panel.reporter_connection.is_some()
        && panel.reporter_connection == request.sender_connection
        && panel.generation == request.generation
        && panel.reported_surface.as_ref() == Some(&request.surface)
}

#[test]
fn panel_keyboard_request_requires_the_bound_broker_connection() {
    let mut request = PanelRequest::parse(
        "comp.panel.focus",
        &json!({"output": "headless-0", "edge": "top", "surface": "panel", "acquire": true}),
    )
    .unwrap();
    request.sender = "shell".into();
    let mut panel = Holders {
        reporter: Some(request.sender.clone()),
        reported_surface: Some(request.surface.clone()),
        ..Holders::new(request.surface.clone(), None)
    };
    assert!(!keyboard_reporter_matches(&panel, &request));
    panel.reporter_connection = Some("connection-a".into());
    assert!(!keyboard_reporter_matches(&panel, &request));
    request.sender_connection = Some("connection-b".into());
    assert!(!keyboard_reporter_matches(&panel, &request));
    request.sender_connection = panel.reporter_connection.clone();
    assert!(keyboard_reporter_matches(&panel, &request));
}

fn keyboard_seat_refusal(request: &PanelRequest) -> Option<ControlReply> {
    request
        .seat
        .as_deref()
        .filter(|seat| *seat != "human")
        .map(|seat| {
            ControlReply::refused(
                "seat_unavailable",
                json!({"seat": seat, "hint": {"seat": "human"}}),
            )
        })
}

#[test]
fn panel_keyboard_request_refuses_agent_seat() {
    let mut request = PanelRequest::parse(
        "comp.panel.focus",
        &json!({"output": "headless-0", "edge": "top", "surface": "panel", "seat": "agent", "acquire": true}),
    )
    .unwrap();
    let reply = keyboard_seat_refusal(&request).unwrap();
    assert_eq!(reply.clone().into_wire().0, 10);
    let body = reply.wire_json();
    assert_eq!(body["error_code"], "seat_unavailable");
    assert_eq!(body["seat"], "agent");
    assert_eq!(body["hint"]["seat"], "human");

    request.seat = Some("human".into());
    assert!(keyboard_seat_refusal(&request).is_none());
    request.seat = None;
    assert!(keyboard_seat_refusal(&request).is_none());
}

fn all_keyboards_guarded(lp: &Loop) -> bool {
    world::comp::session_lock::active(lp) || world::comp::latch::active(lp)
}

fn keyboard_guarded(lp: &Loop) -> bool {
    use smithay::wayland::input_method::InputMethodSeat as _;
    all_keyboards_guarded(lp)
        || lp.inner.comp.region.suspended()
        || lp
            .state
            .seat
            .seat
            .get_keyboard()
            .is_none_or(|k| k.is_grabbed())
        || lp.state.seat.seat.input_method().keyboard_grabbed()
}

fn drain_released_returns(lp: &mut Loop, current: Option<SurfaceId>) {
    let guarded = keyboard_guarded(lp);
    let panels = &mut lp.inner.comp.panels;
    if panels.released_returns.is_empty() {
        return;
    }
    let held: BTreeSet<_> = panels
        .holders
        .values()
        .filter_map(|panel| panel.id)
        .collect();
    let panel_focused = current.is_some_and(|id| held.contains(&id));
    // Surface teardown prunes its own returns. Reconciliation can also retire
    // a holder while the layer is still alive (for example on output removal).
    let mut releases = std::mem::take(&mut panels.released_returns);
    releases.retain(|id, opening| {
        if panels.keyboard_openings.get(id) != Some(opening) {
            panels.protected_returns.remove(id);
            return false;
        }
        if held.contains(id) && (guarded || panel_focused) {
            return true;
        }
        panels.keyboard_returns.remove(id);
        panels.protected_returns.remove(id);
        panels.sibling_grants.remove(id);
        forget_popup_prior(panels, *id);
        false
    });
    if !guarded && panel_focused {
        for id in releases.into_keys() {
            release_keyboard(lp, id);
            forget_popup_prior(&mut lp.inner.comp.panels, id);
        }
    } else {
        panels.released_returns = releases;
    }
}

fn release_keyboard(lp: &mut Loop, id: SurfaceId) {
    lp.inner.comp.panels.released_returns.remove(&id);
    let Some(keyboard) = lp.state.seat.seat.get_keyboard() else {
        return;
    };
    let Some(surface) = surface_of(lp, id) else {
        return;
    };
    let focus = keyboard.current_focus();
    let sibling = world::comp::panels::sibling_close_source(&lp.inner.comp, id);
    lp.inner.comp.panels.sibling_grants.remove(&id);
    if let Some(source) = sibling {
        world::comp::panels::consume_input(&mut lp.inner.comp, source);
        restore_keyboard(lp, source);
    } else if focus.as_ref() == Some(&surface) {
        restore_keyboard(lp, id);
    } else {
        let current = focus.as_ref().and_then(|surface| {
            let current = lp.inner.comp.id_for_surface(surface)?;
            let record = lp.inner.comp.registry.get(current)?;
            Some((current, record.generation()))
        });
        release_keyboard_return(&mut lp.inner.comp.panels, id, current);
    }
}

fn release_keyboard_return(panels: &mut Panels, id: SurfaceId, current: Option<(SurfaceId, u64)>) {
    panels.protected_returns.remove(&id);
    if let Some((current, generation)) = current
        && panels
            .holders
            .values()
            .any(|panel| panel.id == Some(current))
    {
        panels.released_returns.remove(&id);
        if let Some((_, prior)) = panels.keyboard_returns.remove(&id) {
            handoff_return(&mut panels.keyboard_returns, id, prior, current, generation);
        }
    } else {
        panels.keyboard_returns.remove(&id);
    }
}

#[test]
fn an_old_release_cannot_protect_a_new_opening() {
    let (mut lp, _event_loop) = panel_test_loop();
    let panel = SurfaceId(1);
    let panels = &mut lp.inner.comp.panels;
    panels.holders.insert(
        ("one".into(), "left".into()),
        Holders::new("launcher".into(), Some(panel)),
    );
    panels.defer_release(panel);
    panels.protected_returns.insert(panel);
    panels.keyboard_openings.insert(panel, 1);
    panels
        .keyboard_returns
        .insert(panel, (1, Some(SurfaceId(2))));
    drain_released_returns(&mut lp, Some(panel));
    let panels = &lp.inner.comp.panels;
    assert!(panels.released_returns.is_empty());
    assert!(panels.protected_returns.is_empty());
    assert_eq!(panels.keyboard_returns[&panel].1, Some(SurfaceId(2)));
}

#[test]
fn a_guard_ending_away_from_panels_retires_the_released_opening() {
    let (bar, panel, window) = (SurfaceId(1), SurfaceId(2), SurfaceId(3));
    for current in [Some(window), None] {
        let (mut lp, _event_loop) = panel_test_loop();
        let panels = &mut lp.inner.comp.panels;
        panels.holders.insert(
            ("one".into(), "left".into()),
            Holders::new("launcher".into(), Some(panel)),
        );
        panels.keyboard_returns.insert(panel, (1, Some(window)));
        panels.sibling_grants.insert(panel, bar);
        panels.protected_returns.insert(panel);
        panels.defer_release(panel);
        drain_released_returns(&mut lp, current);
        let panels = &lp.inner.comp.panels;
        assert!(panels.released_returns.is_empty());
        assert!(panels.keyboard_returns.is_empty());
        assert!(panels.protected_returns.is_empty());
        assert!(panels.sibling_grants.is_empty());
    }
}

#[test]
fn a_second_output_inherits_the_window_before_the_first_panel_releases() {
    let (mut lp, _event_loop) = panel_test_loop();
    let comp = &mut lp.inner.comp;
    let (first, generation) = comp
        .registry
        .take_role(SurfaceHandle::X11(1), SurfaceRole::Layer, None)
        .unwrap();
    let (second, next) = comp
        .registry
        .take_role(SurfaceHandle::X11(2), SurfaceRole::Layer, None)
        .unwrap();
    for (output, id) in [("one", first), ("two", second)] {
        comp.panels.holders.insert(
            (output.into(), "bottom".into()),
            Holders::new(output.into(), Some(id)),
        );
    }
    let window = Some(SurfaceId(100));
    comp.panels
        .keyboard_returns
        .insert(first, (generation, window));
    let prior = keyboard_prior(&lp, Some(first));
    let panels = &mut lp.inner.comp.panels;
    panels.note_departure(Some(first.0), false);
    remember_click(&mut panels.keyboard_returns, second, next, prior);
    release_keyboard_return(panels, first, Some((second, next)));
    assert_eq!(panels.keyboard_returns[&second], (next, window));
    assert!(panels.released_returns.is_empty());
    panels.defer_release(first);
    drain_released_returns(&mut lp, window);
    let panels = &lp.inner.comp.panels;
    assert_eq!(panels.keyboard_returns[&second], (next, window));
    assert!(panels.released_returns.is_empty());
}

#[test]
fn release_just_after_a_guard_only_hands_off_to_a_panel() {
    let (panel, other, window) = (SurfaceId(1), SurfaceId(2), SurfaceId(3));
    let mut panels = Panels::default();
    for current in [None, Some((other, 2))] {
        panels.keyboard_returns.insert(panel, (1, Some(window)));
        release_keyboard_return(&mut panels, panel, current);
        assert!(panels.keyboard_returns.is_empty());
        assert!(panels.released_returns.is_empty());
    }

    panels.keyboard_returns.insert(panel, (1, Some(window)));
    panels.holders.insert(
        ("headless-0".into(), "top".into()),
        policy::panel::PanelHolders::new("other".into(), Some(other)),
    );
    release_keyboard_return(&mut panels, panel, Some((other, 2)));
    assert!(!panels.keyboard_returns.contains_key(&panel));
    assert!(panels.released_returns.is_empty());
    assert_eq!(panels.keyboard_returns[&other], (2, Some(window)));
}

fn remember_keyboard(lp: &mut Loop, id: SurfaceId) {
    let prior = lp
        .state
        .seat
        .seat
        .get_keyboard()
        .and_then(|keyboard| keyboard.current_focus())
        .and_then(|surface| lp.inner.comp.id_for_surface(&surface));
    let pending = lp.inner.comp.panels.ended_return;
    let inherits_pending =
        pending.is_some_and(|(ended, _)| prior.is_none_or(|prior| prior == ended));
    if prior != Some(id) || inherits_pending {
        let prior = keyboard_prior(lp, prior);
        let Some(record) = lp.inner.comp.registry.get(id) else {
            return;
        };
        let generation = record.generation();
        lp.inner
            .comp
            .panels
            .keyboard_returns
            .insert(id, (generation, prior));
        if inherits_pending || pending.is_some_and(|(ended, _)| ended == id) {
            lp.inner.comp.panels.ended_return = None;
        }
    }
}

fn handoff_return(
    returns: &mut BTreeMap<SurfaceId, (u64, Option<SurfaceId>)>,
    ended: SurfaceId,
    prior: Option<SurfaceId>,
    current: SurfaceId,
    generation: u64,
) {
    let saved = returns.entry(current).or_insert((generation, prior));
    if saved.0 != generation || saved.1 == Some(ended) {
        *saved = (generation, prior);
    }
}

#[test]
fn ended_panel_handoff_preserves_a_successors_newer_window() {
    let (a, b, first, second) = (SurfaceId(1), SurfaceId(2), SurfaceId(101), SurfaceId(102));
    let mut returns = BTreeMap::new();
    handoff_return(&mut returns, a, Some(first), b, 2);
    assert_eq!(returns[&b], (2, Some(first)));
    returns.insert(b, (2, Some(a)));
    handoff_return(&mut returns, a, Some(first), b, 2);
    assert_eq!(returns[&b], (2, Some(first)));
    returns.insert(b, (2, Some(second)));
    handoff_return(&mut returns, a, Some(first), b, 2);
    assert_eq!(returns[&b], (2, Some(second)));
}

fn remember_click(
    returns: &mut BTreeMap<SurfaceId, (u64, Option<SurfaceId>)>,
    to: SurfaceId,
    generation: u64,
    prior: Option<SurfaceId>,
) {
    returns.entry(to).or_insert((generation, prior));
}

#[test]
fn delayed_panel_enter_keeps_original_window() {
    let (window, a, b) = (SurfaceId(1), SurfaceId(2), SurfaceId(3));
    let mut returns = BTreeMap::from([(b, (1, Some(window)))]);
    // A's out-of-order release has removed its entry before B's enter
    // observation arrives. That enter still names A as its previous focus.
    remember_click(&mut returns, b, 1, Some(a));
    assert_eq!(
        returns[&b].1,
        Some(window),
        "delayed enter overwrote original window"
    );
}

/// A transfer between panels retains the original target, regardless of reporter.
fn keyboard_prior(lp: &Loop, prior: Option<SurfaceId>) -> Option<SurfaceId> {
    let panels = &lp.inner.comp.panels;
    if let Some((ended, original)) = panels.ended_return
        && prior.is_none_or(|prior| prior == ended)
    {
        return original;
    }
    if let Some(previous) = prior
        && let Some((generation, original)) = panels.keyboard_returns.get(&previous)
        && lp
            .inner
            .comp
            .registry
            .get(previous)
            .is_some_and(|r| r.generation() == *generation)
    {
        *original
    } else {
        prior
    }
}

fn restore_keyboard(lp: &mut Loop, id: SurfaceId) {
    if keyboard_guarded(lp) {
        return;
    }
    let Some((_, prior)) = lp.inner.comp.panels.keyboard_returns.remove(&id) else {
        return;
    };
    world::comp::panels::consume_input(&mut lp.inner.comp, id);
    restore_target(lp, prior);
}

fn restore_target(lp: &mut Loop, prior: Option<SurfaceId>) {
    let target = prior
        .filter(|prior| {
            lp.inner.comp.registry.get(*prior).is_some_and(|r| {
                r.mapped()
                    && !r.minimized()
                    && r.workspace() == Some(lp.inner.comp.current_workspace())
                    && r.uuid()
                        .is_some_and(|uuid| lp.inner.drawable_order().contains(&uuid))
            }) && crate::control::window_of(lp, *prior).is_some_and(|window| {
                crate::control::drawn(lp, &window)
                    && !lp
                        .inner
                        .host_space()
                        .state
                        .outputs_for_element(&window)
                        .is_empty()
            })
        })
        .and_then(|prior| surface_of(lp, prior))
        .or_else(|| world::comp::latch::fallback(lp));
    if let Some(keyboard) = lp.state.seat.seat.get_keyboard() {
        if keyboard.is_grabbed() {
            return;
        }
        lp.state.focus_keyboard(
            &keyboard,
            target,
            smithay::utils::SERIAL_COUNTER.next_serial(),
        );
    }
}

/// Observe every panel's membership, emit the
/// verdicts that changed, run the stalled-owner checks and return the
/// earliest deadline.
fn track(lp: &mut Loop, now: Instant) -> Option<Instant> {
    let agent = lp.state.seat.agent.as_ref();
    let agent_pointer = agent
        .and_then(|seat| seat.get_pointer())
        .and_then(|pointer| pointer.current_focus())
        .and_then(|surface| lp.inner.comp.id_for_surface(&surface));
    let agent_keyboard = agent
        .and_then(|seat| seat.get_keyboard())
        .and_then(|keyboard| keyboard.current_focus())
        .and_then(|surface| lp.inner.comp.id_for_surface(&surface));
    let pointer = lp
        .state
        .seat
        .seat
        .get_pointer()
        .and_then(|pointer| pointer.current_focus())
        .and_then(|surface| lp.inner.comp.id_for_surface(&surface));
    let keyboard = lp
        .state
        .seat
        .seat
        .get_keyboard()
        .and_then(|keyboard| keyboard.current_focus())
        .and_then(|surface| lp.inner.comp.id_for_surface(&surface));
    // The hotspot the pointer is in, by output name; dwelling engages it.
    let corners = &lp.inner.comp.corners;
    let corner = corners
        .output()
        .zip(corners.contact())
        .map(|(output, corner)| {
            (
                output.to_string(),
                corner,
                corners.engaged() == Some(corner),
            )
        });
    let agent = lp
        .inner
        .comp
        .corners
        .for_seat_mut(surfaces::SeatKind::Agent);
    let agent_corner = agent
        .output()
        .zip(agent.contact())
        .map(|(output, corner)| (output.to_string(), corner, agent.engaged() == Some(corner)));
    let corners: Vec<_> = corner.into_iter().chain(agent_corner).collect();
    // Every layer the holder state names, looked up once: `None` once gone.
    let ids: BTreeSet<SurfaceId> = lp
        .inner
        .comp
        .panels
        .holders
        .values()
        .flat_map(|panel| {
            panel
                .id
                .into_iter()
                .chain(panel.held.values().map(|(_, id)| *id))
                .chain(panel.popups.iter().copied())
                .chain(panel.pending.iter().copied())
                .chain(panel.enforced.iter().copied())
        })
        .collect();
    let layers: BTreeMap<SurfaceId, Option<LayerFacts>> = ids
        .into_iter()
        .map(|id| (id, layer_facts(lp, id)))
        .collect();
    let alive = |id: &SurfaceId| layers.get(id).is_some_and(Option::is_some);
    let mapped = |id: &SurfaceId| {
        layers
            .get(id)
            .is_some_and(|facts| facts.as_ref().is_some_and(|(mapped, _)| *mapped))
    };
    let panels = &mut lp.inner.comp.panels;
    let user_input = std::mem::take(&mut panels.user_input);
    let mut commands = Vec::new();
    let mut probes = Vec::new();
    // At most one press-triggered probe per owner in flight.
    let mut probing: Vec<ClientId> = panels
        .holders
        .values()
        .filter(|panel| panel.probe.is_some())
        .filter_map(|panel| panel.owner.clone())
        .collect();
    let mut deadline: Option<Instant> = None;
    for (key, panel) in &mut panels.holders {
        let (output, edge) = key;
        // A popup's closing is its release, whatever Quoin has said yet.
        panel
            .held
            .retain(|kind, (_, id)| kind != "popup" || alive(&*id));
        panel.popups.retain(alive);
        // A layer its client unmapped or destroyed is hidden by the client.
        panel.enforced.retain(mapped);
        // A recorded layer unmapped: Quoin applied the conceal.
        if panel.pending.iter().any(|id| !mapped(id)) {
            panel.settle_owed();
        }
        // A probe went unanswered: the owner is stopped.
        if panel
            .probe
            .as_ref()
            .is_some_and(|probe| probe.deadline <= now)
        {
            panel.probe = None;
            panel.stall();
        }
        let on_hotspot: Vec<_> = corners
            .iter()
            .filter(|(corner_output, corner, _)| {
                corner.summoned_edge() == edge.as_str() && corner_output == output
            })
            .collect();
        let over = |target: Option<SurfaceId>| {
            target.is_some_and(|target| {
                panel.id == Some(target) || panel.held.values().any(|(_, id)| *id == target)
            })
        };
        let seen = Membership {
            dwelled: on_hotspot.iter().any(|(_, _, engaged)| *engaged),
            hotspot: !on_hotspot.is_empty(),
            surface: over(pointer) || over(agent_pointer),
            // A stopped owner's keyboard focus is about to be taken away.
            focused: !panel.stalled && (over(keyboard) || over(agent_keyboard)),
        };
        panel.observe(seen, now);
        panel.expire(now);
        let previous = panel.verdict;
        if let Some(reveal) = panel.settle(false) {
            panel.note_verdict(reveal, previous);
            commands.push((output.clone(), edge.clone(), panel.surface.clone(), reveal));
        }
        // The owner's layers this edge shows: resolved identities only.
        let owner = panel.owner.clone();
        let showing: BTreeSet<SurfaceId> = panel
            .id
            .into_iter()
            .chain(panel.popups.iter().copied())
            .filter(|id| {
                owner.is_some()
                    && layers.get(id).is_some_and(|facts| {
                        facts
                            .as_ref()
                            .is_some_and(|(mapped, client)| *mapped && *client == owner)
                    })
            })
            .collect();
        let owes = panel.hidden() && panel.verdict == Some(false);
        if std::mem::take(&mut panel.arm_pending) && owes && !showing.is_empty() {
            panel.pending.clone_from(&showing);
            panel.enforce_at = Some(now + ENFORCE_GRACE);
        }
        if showing.is_empty() {
            panel.quiet = false;
        }
        if !owes {
            panel.pending.clear();
            panel.enforce_at = None;
        } else if panel.stalled && panel.enforced.is_empty() && !showing.is_empty() {
            // A stopped owner's conceal is enforced without another grace.
            panel.settle_owed();
            panel.enforced = showing.clone();
        } else if panel.pending.is_empty()
            && panel.enforce_at.is_none()
            && panel.probe.is_none()
            && panel.enforced.is_empty()
            && !panel.quiet
            && !showing.is_empty()
        {
            // Shown while the verdict says conceal: the same grace, then a probe.
            panel.enforce_at = Some(now + ENFORCE_GRACE);
        }
        if owes && panel.enforce_at.is_some_and(|at| at <= now) {
            panel.enforce_at = None;
            let candidates: Vec<SurfaceId> = if panel.pending.is_empty() {
                showing.iter().copied().collect()
            } else {
                panel
                    .pending
                    .iter()
                    .copied()
                    .filter(|id| showing.contains(id))
                    .collect()
            };
            if !candidates.is_empty() && panel.probe.is_none() {
                probes.push((key.clone(), candidates));
            }
        }
        // Only a popup or focus hold keeps the edge revealed, and the user
        // pressed somewhere the owner does not own: is the owner still there?
        let only_popup_or_focus = panel.verdict == Some(true)
            && panel.pointer == PointerHold::Out
            && !panel.held.contains_key("pointer")
            && (panel.focused
                || panel.held.contains_key("popup")
                || panel.held.contains_key("focus"));
        if only_popup_or_focus
            && panel.probe.is_none()
            && !panel.stalled
            && !showing.is_empty()
            && panel.probe_rest_until.is_none_or(|at| now >= at)
            && user_input.iter().any(|client| *client != owner)
            && let Some(client) = owner.clone()
            && !probing.contains(&client)
        {
            probing.push(client);
            probes.push((key.clone(), showing.iter().copied().collect()));
        }
        let probe_at = panel.probe.as_ref().map(|probe| probe.deadline);
        for at in [panel.conceal_deadline(), panel.enforce_at, probe_at]
            .into_iter()
            .flatten()
        {
            deadline = Some(deadline.map_or(at, |current| current.min(at)));
        }
    }
    panels.commands.extend(commands);
    for (key, candidates) in probes {
        let serials: Vec<(SurfaceId, Serial)> = candidates
            .into_iter()
            .filter_map(|id| send_probe_configure(lp, id).map(|serial| (id, serial)))
            .collect();
        if serials.is_empty() {
            continue;
        }
        let at = now + PROBE_TIMEOUT;
        if let Some(panel) = lp.inner.comp.panels.holders.get_mut(&key) {
            panel.probe = Some(Probe {
                deadline: at,
                serials,
            });
            deadline = Some(deadline.map_or(at, |current| current.min(at)));
        }
    }
    deadline
}

/// Publish the union of every edge's
/// enforced layers to the conceal marker. A stopped owner keeps no keyboard
/// focus on a concealed layer.
fn apply_enforcement(lp: &mut Loop) {
    let panels = &mut lp.inner.comp.panels;
    panels.stalled_owners = panels
        .holders
        .values()
        .filter(|panel| panel.stalled)
        .filter_map(|panel| panel.owner.clone())
        .collect();
    let enforced: BTreeSet<SurfaceId> = panels
        .holders
        .values()
        .flat_map(|panel| panel.enforced.iter().copied())
        .collect();
    if enforced == panels.enforced {
        return;
    }
    let previous = std::mem::replace(&mut panels.enforced, enforced.clone());
    for id in previous.difference(&enforced) {
        if let Some(surface) = surface_of(lp, *id) {
            set_concealed(&surface, false);
        }
    }
    for id in &enforced {
        if let Some(surface) = surface_of(lp, *id) {
            set_concealed(&surface, true);
        }
    }
    if let Some(keyboard) = lp.state.seat.seat.get_keyboard()
        && keyboard
            .current_focus()
            .and_then(|surface| lp.inner.comp.id_for_surface(&surface))
            .is_some_and(|id| enforced.contains(&id))
    {
        // Eviction intentionally clears the stalled panel's return: this
        // unguarded departure must not later restore over the settled focus.
        lp.state.focus_keyboard(
            &keyboard,
            None,
            smithay::utils::SERIAL_COUNTER.next_serial(),
        );
    }
    lp.state.schedule_redraw(RedrawReason::Layer);
}

/// An ack at or after a probe's serial answers it;
/// any ack clears a stalled mark on its owner; an owner that answered rests.
fn note_layer_ack(
    lp: &mut Loop,
    id: SurfaceId,
    client: Option<ClientId>,
    serial: Serial,
    now: Instant,
) {
    let panels = &mut lp.inner.comp.panels;
    let mut answered = false;
    for panel in panels.holders.values_mut() {
        if panel.probe.as_ref().is_some_and(|probe| {
            probe
                .serials
                .iter()
                .any(|(probed, sent)| *probed == id && serial >= *sent)
        }) {
            panel.settle_owed();
            panel.quiet = true;
            answered = true;
        }
        if client.is_some() && panel.owner == client {
            panel.stalled = false;
        }
    }
    if answered && client.is_some() {
        let rest = now + PROBE_TIMEOUT;
        for panel in panels.holders.values_mut() {
            if panel.owner == client {
                panel.probe_rest_until = Some(rest);
            }
        }
    }
}

/// A button or key press reached `client`: a
/// trigger for the press-time liveness check.
pub fn note_user_input(lp: &mut Loop, client: Option<ClientId>) {
    if !lp.inner.comp.panels.is_empty() {
        lp.inner.comp.panels.user_input.push(client);
    }
}

/// Popup bookkeeping for one keyboard focus change.
fn note_popup_focus(lp: &mut Loop, to: Option<u64>, from: Option<u64>) {
    if lp.inner.comp.panels.popup_restores.is_empty() {
        return;
    }
    let from_alive = from.is_some_and(|id| layer_alive(lp, SurfaceId(id)));
    let restores = &mut lp.inner.comp.panels.popup_restores;
    let to_held_popup = to.is_some_and(|to| restores.contains_key(&to));
    if let Some(to) = to
        && let Some(entry) = restores.get_mut(&to)
    {
        // Focus came back: whatever departure was recorded is undone.
        entry.departed_to = None;
        if entry.prior.is_none() {
            entry.prior = from;
        }
    }
    if let Some(from) = from
        && let Some(entry) = restores.get_mut(&from)
    {
        if !from_alive {
            entry.fallback = Some(to);
        } else if !to_held_popup {
            entry.departed_to = Some(to);
        }
    }
}

/// A closed popup hands keyboard focus back to
/// what it displaced, only when its destruction moved focus and focus is
/// still where the fallback put it.
fn service_popup_restores(lp: &mut Loop) {
    if lp.inner.comp.panels.popup_restores.is_empty() {
        return;
    }
    let closed: Vec<(u64, PopupRestore)> = lp
        .inner
        .comp
        .panels
        .popup_restores
        .iter()
        .filter(|(popup, _)| !layer_alive(lp, SurfaceId(**popup)))
        .map(|(popup, restore)| (*popup, *restore))
        .collect();
    for (popup, restore) in closed {
        if restore.fallback.is_some() && restore.departed_to.is_none() && keyboard_guarded(lp) {
            continue;
        }
        lp.inner.comp.panels.popup_restores.remove(&popup);
        let (Some(fallback), None) = (restore.fallback, restore.departed_to) else {
            continue;
        };
        let Some(keyboard) = lp.state.seat.seat.get_keyboard() else {
            continue;
        };
        let current = keyboard
            .current_focus()
            .and_then(|surface| lp.inner.comp.id_for_surface(&surface))
            .map(|id| id.0);
        if current != fallback {
            continue;
        }
        let prior = restore
            .prior
            .map(SurfaceId)
            .filter(|id| lp.inner.comp.registry.get(*id).is_some_and(|r| r.mapped()));
        let Some(surface) = prior.and_then(|id| surface_of(lp, id)) else {
            if current.is_none() {
                restore_target(lp, None);
            }
            continue;
        };
        lp.state.focus_keyboard(
            &keyboard,
            Some(surface),
            smithay::utils::SERIAL_COUNTER.next_serial(),
        );
    }
}

/// Start tracking the focus a popup displaces.
fn record_popup_focus(lp: &mut Loop, popup: SurfaceId) {
    let current = lp
        .state
        .seat
        .seat
        .get_keyboard()
        .and_then(|keyboard| keyboard.current_focus())
        .and_then(|surface| lp.inner.comp.id_for_surface(&surface))
        .map(|id| id.0);
    let panels = &mut lp.inner.comp.panels;
    let prior = (current == Some(popup.0))
        .then(|| {
            panels
                .last_focus_change
                .filter(|(to, _)| *to == Some(popup.0))
                .and_then(|(_, from)| from)
        })
        .flatten()
        .filter(|prior| *prior != popup.0);
    // A popup that focus left for this one was not left deliberately: it is
    // the parent of a nested menu, restored when this one closes.
    for entry in panels.popup_restores.values_mut() {
        if entry.departed_to == Some(Some(popup.0)) {
            entry.departed_to = None;
        }
    }
    panels
        .popup_restores
        .entry(popup.0)
        .or_insert(PopupRestore {
            prior,
            fallback: None,
            departed_to: None,
        });
}

/// A holder service that left the Bus takes its
/// explicit holds with it; the Wayland-side state stays with the client.
pub fn services_live(lp: &mut Loop, live: &BTreeSet<String>) {
    retire_panel_reporters(&mut lp.inner.comp.panels, live);
}

fn retire_panel_reporters(panels: &mut Panels, live: &BTreeSet<String>) {
    // A broker departure can be followed by a report with identical fields
    // before the next focus pass. Retire even clicks that have no layer yet.
    panels
        .corner_focus
        .retain(|_, click| live.contains(&click.reporter));
    panels
        .focus_owed
        .retain(|_, (reporter, _, _)| live.contains(reporter));
    for panel in panels.holders.values_mut() {
        if panel
            .reporter
            .as_ref()
            .is_some_and(|reporter| !live.contains(reporter))
        {
            panel.drop_holds();
            panel.reporter = None;
            panel.reporter_connection = None;
            panel.reported_surface = None;
            panel.generation = None;
        }
    }
}

#[cfg(test)]
pub(crate) fn panel_test_loop() -> (Loop, smithay::reexports::calloop::EventLoop<'static, Loop>) {
    use smithay::output::{Mode, Output, PhysicalProperties, Subpixel};
    use smithay::reexports::{calloop::EventLoop, wayland_server::Display};
    use world::state::{Loader, Orchestrator};
    use world::world::manager::{KERNEL, MAIN_WORLD, WorldManager};

    use model::environment::config::base::{default_settings, init_with};
    init_with(default_settings());
    let display = Display::<dispatcher::state::Dispatch>::new().unwrap();
    let dh = display.handle();
    let event_loop: EventLoop<'static, Loop> = EventLoop::try_new().unwrap();
    let kernel = Default::default();
    let worlds = WorldManager::new(
        world::kind::build::base::spatial(MAIN_WORLD, "main", vec![], &kernel),
        world::kind::build::base::overlay(KERNEL, "kernel", vec![], &kernel),
        &kernel,
    );
    let inner = Orchestrator::new(
        world::environment::type_::base::Environment {
            gpu: String::new(),
            desktop_name: "test".into(),
        },
        false,
        Loader {
            socket_name: "test-panel-report".into(),
            display_handle: dh.clone(),
            loop_signal: event_loop.get_signal(),
        },
        kernel,
        worlds,
    );
    let mut lp = Loop::new(inner, &dh, None, event_loop.handle());
    let output = Output::new(
        "example-output".into(),
        PhysicalProperties {
            size: (0, 0).into(),
            subpixel: Subpixel::Unknown,
            make: "Example".into(),
            model: "Panel".into(),
            serial_number: "test".into(),
        },
    );
    output.change_current_state(
        Some(Mode {
            size: (800, 600).into(),
            refresh: 60_000,
        }),
        None,
        None,
        Some((0, 0).into()),
    );
    lp.inner.host_space_mut().state.map_output(&output, (0, 0));
    (lp, event_loop)
}

#[test]
fn refused_panel_requests_leave_focus_arbitration_pending() {
    let (mut lp, _event_loop) = panel_test_loop();
    let panel = SurfaceId(1);
    let changes = vec![(None, Some(panel.0), false)];
    lp.inner.comp.panels.focus_changes.clone_from(&changes);
    lp.inner
        .comp
        .panels
        .keyboard_returns
        .insert(panel, (1, None));

    for (action, body, code) in [
        (
            "comp.panel.mode",
            json!({"output":"missing","edge":"bottom","surface":"panel","mode":"docked"}),
            "unknown_output",
        ),
        (
            "comp.panel.focus",
            json!({"output":"example-output","edge":"bottom","surface":"panel","acquire":true}),
            "unknown_panel",
        ),
    ] {
        let request_body = PanelRequest::parse(action, &body).unwrap();
        assert_eq!(
            request(&mut lp, &request_body).wire_json()["error_code"],
            code
        );
        assert_eq!(lp.inner.comp.panels.focus_changes, changes);
        assert_eq!(lp.inner.comp.panels.keyboard_returns[&panel], (1, None));
    }
}

#[test]
fn keyboard_request_preparation_rejects_a_queued_destroy() {
    use dispatcher::wire::trait_::surface_event::SurfaceEvent;

    let (mut lp, _event_loop) = panel_test_loop();
    let handle = SurfaceHandle::X11(1);
    let registry = &mut lp.inner.comp.registry;
    let (id, _) = registry
        .take_role(handle.clone(), SurfaceRole::Layer, None)
        .unwrap();
    registry.set_mapped(id, true).unwrap();
    let generation = registry.get(id).unwrap().generation();
    assert!(prepare_keyboard_request(&mut lp, id, generation));

    lp.state.push_surface_event(SurfaceEvent::Destroyed(handle));
    assert!(lp.inner.comp.registry.get(id).is_some());
    assert!(!prepare_keyboard_request(&mut lp, id, generation));
    assert!(lp.inner.comp.registry.get(id).is_none());
}

#[test]
fn destroyed_panel_leaves_no_deferred_release_to_drain() {
    use dispatcher::wire::trait_::surface_event::SurfaceEvent;

    let (mut lp, _event_loop) = panel_test_loop();
    let handle = SurfaceHandle::X11(1);
    let (id, generation) = lp
        .inner
        .comp
        .registry
        .take_role(handle.clone(), SurfaceRole::Layer, None)
        .unwrap();
    let panels = &mut lp.inner.comp.panels;
    panels.keyboard_returns.insert(id, (generation, None));
    panels.defer_release(id);
    assert!(panels.released_returns.contains_key(&id));

    lp.state.push_surface_event(SurfaceEvent::Destroyed(handle));
    prepare_focus_arbitration(&mut lp);
    assert!(lp.inner.comp.panels.released_returns.is_empty());
    assert!(lp.inner.comp.panels.keyboard_returns.is_empty());

    let successor = SurfaceId(2);
    lp.inner.comp.panels.holders.insert(
        ("example-output".into(), "top".into()),
        Holders::new("successor".into(), Some(successor)),
    );
    drain_released_returns(&mut lp, Some(successor));
    assert!(lp.inner.comp.panels.released_returns.is_empty());
    assert!(lp.inner.comp.panels.keyboard_returns.is_empty());
}

#[test]
fn panel_rereport_on_a_new_connection_drops_holds_and_clicks() {
    use world::comp::panels::CornerFocusClick;

    let (mut lp, _event_loop) = panel_test_loop();
    let mut report = PanelRequest::parse(
        "comp.panel.mode",
        &json!({"output":"example-output","edge":"bottom","surface":"panel","mode":"hidden","generation":1}),
    )
    .unwrap();
    report.sender = "shell".into();
    report.sender_connection = Some("connection-a".into());
    let key = (report.output.clone(), report.edge.clone());
    let corner = (key.0.clone(), key.1.clone(), SeatKind::Human);
    let accepted = |lp: &mut Loop, report: &PanelRequest| {
        let result = request(lp, report);
        assert!(
            matches!(result, ControlReply::Body(ref body) if body["accepted"] == true),
            "{result:?}"
        );
    };
    // Only hidden mode keeps explicit holds across an ordinary report.
    accepted(&mut lp, &report);
    lp.inner
        .comp
        .panels
        .holders
        .get_mut(&key)
        .unwrap()
        .held
        .insert("pointer".into(), (report.surface.clone(), SurfaceId(1)));
    accepted(&mut lp, &report);
    assert!(
        lp.inner.comp.panels.holders[&key]
            .held
            .contains_key("pointer")
    );
    report.sender_connection = Some("connection-b".into());
    accepted(&mut lp, &report);
    assert!(lp.inner.comp.panels.holders[&key].held.is_empty());

    // Pinned mode can retain an unbound click pending the layer's arrival.
    report.mode = Some("pinned".into());
    accepted(&mut lp, &report);
    lp.inner.comp.panels.corner_focus.insert(
        corner.clone(),
        CornerFocusClick {
            serial: Serial::from(1),
            reporter: report.sender.clone(),
            reporter_connection: report.sender_connection.clone(),
            generation: report.generation,
            surface: report.surface.clone(),
            owner: None,
            layer: None,
            claimed: true,
        },
    );
    accepted(&mut lp, &report);
    assert!(lp.inner.comp.panels.corner_focus.contains_key(&corner));
    report.sender_connection = Some("connection-c".into());
    accepted(&mut lp, &report);
    assert!(!lp.inner.comp.panels.corner_focus.contains_key(&corner));
    assert_eq!(
        lp.inner.comp.panels.holders[&key].reporter_connection,
        report.sender_connection
    );
}

#[test]
fn unbound_corner_click_cannot_outlive_the_reporter() {
    use world::comp::panels::{CornerFocusClick, Holders};

    let key = ("example-output".to_owned(), "bottom".to_owned());
    let corner = (key.0.clone(), key.1.clone(), SeatKind::Human);
    let namespace = "viu-panel-bottom";
    let reporter = "panel".to_owned();
    let mut holder = Holders::new(namespace.into(), None);
    holder.reporter = Some(reporter.clone());
    holder.reporter_connection = Some("connection-a".into());
    holder.reported_surface = Some(namespace.into());
    let click = CornerFocusClick {
        serial: Serial::from(1),
        reporter: reporter.clone(),
        reporter_connection: holder.reporter_connection.clone(),
        generation: None,
        surface: namespace.into(),
        owner: None,
        layer: None,
        claimed: true,
    };
    assert!(click.matches(&holder));
    holder.reporter = Some("replacement".into());
    assert!(!click.matches(&holder));
    holder.reporter = Some(reporter.clone());
    holder.generation = Some(2);
    assert!(!click.matches(&holder));
    holder.generation = None;
    holder.reporter_connection = Some("connection-b".into());
    assert!(!click.matches(&holder));
    holder
        .reporter_connection
        .clone_from(&click.reporter_connection);
    let mut panels = Panels::default();
    panels.holders.insert(key.clone(), holder);
    panels.corner_focus.insert(corner.clone(), click);
    panels
        .focus_owed
        .insert(key.clone(), (reporter.clone(), None, SeatKind::Human));

    retire_panel_reporters(&mut panels, &BTreeSet::from([reporter.clone()]));
    assert!(panels.corner_focus.contains_key(&corner));
    retire_panel_reporters(&mut panels, &BTreeSet::new());
    // Same service and namespace with no reported generation on either side.
    let holder = panels.holders.get_mut(&key).unwrap();
    assert!(holder.reporter.is_none());
    assert!(holder.reporter_connection.is_none());
    holder.reporter = Some(reporter);
    holder.reported_surface = Some(namespace.into());
    assert!(!panels.corner_focus.contains_key(&corner));
    assert!(!panels.focus_owed.contains_key(&key));
}

/// Per edge, the enforced layers and the explicit
/// holds, summed over outputs (`input.corners.{enforced,held}.*`).
pub fn edge_counts(lp: &Loop) -> (EdgeCounts, EdgeCounts) {
    let mut enforced = EdgeCounts::default();
    let mut held = EdgeCounts::default();
    for ((_, edge), panel) in &lp.inner.comp.panels.holders {
        if let (Some(enforced), Some(held)) = (enforced.edge_mut(edge), held.edge_mut(edge)) {
            *enforced += panel.enforced.len() as u64;
            *held += panel.held.len() as u64;
        }
    }
    (enforced, held)
}

/// `viud.truth`'s `panels`: each edge's holder state.
pub fn truth(lp: &Loop) -> Value {
    lp.inner
        .comp
        .panels
        .holders
        .iter()
        .map(|((output, edge), panel)| {
            json!({
                "output": output,
                "edge": edge,
                "surface": panel.surface,
                "id": panel.id.map(|id| id.0),
                "mode": panel.mode,
                "verdict": panel.verdict,
                "held": panel.held.keys().collect::<Vec<_>>(),
                "pointer": match panel.pointer {
                    PointerHold::Out => "out",
                    PointerHold::Inside => "inside",
                    PointerHold::Lingering(_) => "lingering",
                },
                "focused": panel.focused,
                "owned": panel.owner.is_some(),
                "stalled": panel.stalled,
                "probing": panel.probe.is_some(),
                "enforced": panel.enforced.iter().map(|id| id.0).collect::<Vec<_>>(),
                // The panel layer's buffer commits: the frame-callback oracle.
                "commits": panel.id.map(|id| lp.inner.comp.commits(id)),
            })
        })
        .collect()
}

/// The `panel.command`s owed since the last call: `(output, edge, surface,
/// reveal)`.
pub fn take_commands(lp: &mut Loop) -> Vec<PanelCommand> {
    std::mem::take(&mut lp.inner.comp.panels.commands)
}

// ── lookups ──────────────────────────────────────────────────────────────────

/// The live outputs, by name.
fn live_outputs(lp: &Loop) -> BTreeSet<String> {
    lp.inner
        .space_state()
        .state
        .outputs()
        .map(|output| output.name())
        .collect()
}

/// Every layer whose namespace is `token`, flagged by whether it is on
/// `output`.
fn candidates(lp: &Loop, token: &str, output: &str) -> Vec<(SurfaceId, bool)> {
    let mut found = Vec::new();
    for candidate in lp.inner.space_state().state.outputs() {
        let map = layer_map_for_output(candidate);
        for layer in map.layers().filter(|layer| layer.namespace() == token) {
            if let Some(id) = lp.inner.comp.id_for_surface(layer.wl_surface()) {
                found.push((id, candidate.name() == output));
            }
        }
    }
    found
}

/// The live `wl_surface` behind a record.
fn surface_of(lp: &Loop, id: SurfaceId) -> Option<WlSurface> {
    let SurfaceHandle::Wl(object) = lp.inner.comp.registry.get(id)?.handle().clone() else {
        return None;
    };
    WlSurface::from_id(&lp.state.output.display_handle, object).ok()
}

/// The record is still a known layer (a destroyed layer is a closed
/// popup).
fn layer_alive(lp: &Loop, id: SurfaceId) -> bool {
    lp.inner
        .comp
        .registry
        .get(id)
        .is_some_and(|record| record.role() == SurfaceRole::Layer)
}

/// A live layer's mapped state and its Wayland client; `None` once gone.
fn layer_facts(lp: &Loop, id: SurfaceId) -> Option<LayerFacts> {
    let record = lp
        .inner
        .comp
        .registry
        .get(id)
        .filter(|record| record.role() == SurfaceRole::Layer)?;
    let client = surface_of(lp, id)
        .and_then(|surface| surface.client())
        .map(|client| client.id());
    Some((record.mapped(), client))
}

fn client_alive(lp: &Loop, client: &ClientId) -> bool {
    lp.state
        .output
        .display_handle
        .backend_handle()
        .get_client_data(client.clone())
        .is_ok()
}

/// Incarnation fencing by the layer's Wayland client.
fn claim_for(
    lp: &Loop,
    owner: Option<&ClientId>,
    id: SurfaceId,
    may_adopt: bool,
) -> Claim<ClientId> {
    let client = layer_facts(lp, id).and_then(|(_, client)| client);
    let owner_alive = owner.is_some_and(|owner| client_alive(lp, owner));
    panel_claim(owner, owner_alive, client, may_adopt)
}

/// Re-send a layer's current configure, unchanged: a live client answers
/// with `ack_configure`.
fn send_probe_configure(lp: &Loop, id: SurfaceId) -> Option<Serial> {
    let surface = surface_of(lp, id)?;
    lp.inner.space_state().state.outputs().find_map(|output| {
        let map = layer_map_for_output(output);
        map.layers()
            .find(|layer| layer.wl_surface() == &surface)
            .map(|layer| layer.layer_surface().send_configure())
    })
}
