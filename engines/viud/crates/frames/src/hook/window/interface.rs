// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright 2026 Mark Constable <mc@mixviu.ai>
use dispatcher::state::RedrawReason;
use dispatcher::wire::trait_::surface_event::SurfaceHandle;
use dispatcher::wire::trait_::wire_trait::{ActivationOrigin, WireTrait};
use policy::window::LaunchFocus;
use protocols::window::find;
use protocols::window::ident;
use protocols::window::shell;
use smithay::desktop::Window;
use smithay::reexports::wayland_server::Resource;
use smithay::utils::{Logical, Point, Size};
use uuid::Uuid;
use world::camera::transform::translate::slot;
use world::state::Loop;
use world::window::interface::record::window::LoopWindow;
use world::window::lifecycle::event::WindowLifecycleEvent;
/// Activate `window` on behalf of an external request (e.g. a dock via wlr foreign-toplevel
/// `activate`): raise + activate + give it keyboard focus.
///
/// Returns whether the keyboard followed activation, including clearing it
/// until Xwayland associates a surface.
fn activate_window(_loop: &mut Loop, window: Window) -> bool {
    if window
        .uuid()
        .and_then(|uuid| _loop.inner.comp.registry.id_for_uuid(uuid))
        .is_some_and(|id| !_loop.inner.comp.visual(id).visible)
    {
        return false;
    }
    // An override-redirect X11 window is never activated or focused (a dock or
    // xdg-activation cannot reach one through the registry; this is the
    // engine-side backstop).
    if window
        .x11_surface()
        .is_some_and(|x11| x11.is_override_redirect())
    {
        return false;
    }
    // Placement may run before this pass's lock/latch arbitration. Consult
    // live policy, including a layer mapped in the same protocol batch, so
    // activation cannot switch worlds or deliver a keyboard enter while held.
    if world::comp::session_lock::active(_loop) || world::comp::latch::blocks_window_focus(_loop) {
        return false;
    }
    // Cross-world activation: if the window lives on another world, switch to it FIRST.
    let hosted = _loop.inner.worlds.spawn_target();
    let cross_world = matches!(_loop.inner.world_of_window(&window), Some(w) if w != hosted);
    if cross_world && let Some(w) = _loop.inner.world_of_window(&window) {
        _loop.inner.switch_to_world(w);
    }

    _loop
        .inner
        .space_state_mut()
        .state
        .raise_element(&window, true);
    // Activate the target and DEACTIVATE every other window across all worlds (not just
    // the hosted one). A cross-world activate otherwise leaves the previously-focused
    // window still `activated` in another world; the foreign mirror advertises all worlds
    // (when `all_worlds`), so that stale flag makes the target's re-activation a no-op
    // diff and sfwbar never sees it become focused.
    _loop.inner.set_activated_exclusive(Some(&window));
    // The `Option` is passed STRAIGHT THROUGH, and `None` clearing the keyboard focus
    // is the point rather than an oversight — do not "fix" this into an `if let`.
    //
    // `set_activated_exclusive` above has just deactivated every other window across
    // every world. Skipping the focus call when there is no surface would leave the
    // PREVIOUS window holding the keyboard while the UI paints this one as active:
    // keystrokes would go to a window the user has just been shown as inactive, which
    // is the one outcome worth ruling out. Clearing keeps the two in step — nobody is
    // shown active without the keyboard, and nobody receives it while shown inactive.
    //
    // Reachable now, where it was not before: every Space element used to be an xdg
    // toplevel, whose surface is always present. An X11 window has none until Xwayland
    // associates one, which can still be pending when a dock activates a window that
    // has only just mapped (and, by timing, at map itself). Such a window is focused
    // when Xwayland associates its surface instead: the latch below is taken in
    // dispatcher `surface_associated` (viud, nested_smoke 14q).
    _loop.state.hover.clear_dialog();
    let surface = ident::surface(&window);
    // No surface yet (an X11 window Xwayland has not associated): the focus
    // lands at `surface_associated` instead (dispatcher), if this window is
    // still the activated one then.
    if surface.is_none()
        && let Some(x11) = window.x11_surface()
    {
        protocols::window::shell::defer_focus_until_associated(x11);
    }
    if let Some(keyboard) = _loop.state.seat.seat.get_keyboard() {
        let serial = smithay::utils::SERIAL_COUNTER.next_serial();
        _loop
            .state
            .focus_keyboard(&keyboard, surface.clone(), serial);
        return keyboard.current_focus() == surface;
    }
    false
}

/// Generally all hooks are temporary - they indicate something immediate is being deferred(due to complex ownership.)
/// This hook is temporary because it wires the WireTrait impl and WireObject state.
pub fn hook(_loop: &mut Loop) {
    _apply_toplevel_drag_moves(_loop);
    drain_lifecycle(_loop);
}

/// Ordered model/protocol lifecycle work, shared by frames and parked passes.
/// Drag motion stays in the frame wrapper above.
pub fn drain_lifecycle(_loop: &mut Loop) {
    if _loop.inner.window_lifecycle_mut().incoming.is_empty() {
        return;
    }
    // Losing presentation authority keeps output metadata. Losing the output
    // or viewport does not: defer the WHOLE queue, rather than reorder maps
    // against activation, fullscreen or teardown. Output recovery retries it.
    if _loop.inner.space_state().state.outputs().next().is_none()
        || _loop.inner.output_views().map.is_empty()
        || _loop.inner.active_output().current_mode().is_none()
        || _loop
            .inner
            .space_state()
            .state
            .output_geometry(_loop.inner.active_output())
            .is_none()
    {
        return;
    }

    let queue_world = _loop.inner.worlds.spawn_target();
    let process = std::mem::take(&mut _loop.inner.window_lifecycle_of_mut(queue_world).incoming);
    // generally no-op. _state.inner.window.incoming becomes Vec::default().
    // _loop.inner.window.incoming.clear();

    if process.is_empty() {
        return;
    }

    let mut waiting = Vec::new();
    let mut processed = false;
    for item in process {
        if item.defer_for_placement(
            &_loop.inner.comp,
            _loop.inner.all_world_spaces(),
            _loop.inner.space_state(),
            &waiting,
        ) {
            // A missing buffer or a switch away from the owning world cannot
            // consume its only candidate: WindowPlacedMarker still prevents a
            // second one. Keep its per-window tail; unrelated work proceeds.
            waiting.push(item);
            continue;
        }
        if let WindowLifecycleEvent::Activate(window, ActivationOrigin::Map) = &item {
            if decor::window::focus_policy().follows
                && world::comp::initial_map_is_live(
                    &_loop.inner.comp,
                    &_loop.inner.space_state().state,
                    window,
                )
                && grant_map_focus(_loop, window)
            {
                processed = true;
            }
            continue;
        }
        if let WindowLifecycleEvent::Activate(window, ActivationOrigin::LaunchMap) = &item {
            processed |= retry_launch_focus(_loop, window);
            continue;
        }
        processed = true;
        match item {
            world::window::lifecycle::event::WindowLifecycleEvent::InitialMap(window) => {
                _initial_mapped(_loop, window);
            }
            WindowLifecycleEvent::Fullscreen(window, fullscreen) => {
                if world::comp::live_window_space(
                    &_loop.inner.comp,
                    _loop.inner.all_world_spaces(),
                    &window,
                )
                .is_some()
                {
                    world::window::interface::draw::fullscreen::fullscreen_set(
                        _loop, window, fullscreen,
                    );
                }
            }
            WindowLifecycleEvent::Activate(window, origin) => {
                if let Some(surface) = ident::surface(&window) {
                    ident::allow_fullscreen_cover(&surface, origin == ActivationOrigin::Operator);
                }
                if world::comp::live_window_space(
                    &_loop.inner.comp,
                    _loop.inner.all_world_spaces(),
                    &window,
                )
                .is_some()
                {
                    activate_window(_loop, window);
                }
            }
            // A settled toplevel drag needs nothing: the window is already where
            // the drag moves put it.
            WindowLifecycleEvent::DragSettled(_surface) => {}
            WindowLifecycleEvent::Destroyed(uuid, activation, discard_placeholder) => {
                _destroy(_loop, uuid, discard_placeholder);
                _loop.inner.output_scales.forget(uuid);

                // CHECK: Token is cleared on surface deletion. if a splash screen uses this token, it will be removed and no longer valid.
                //
                // Every token the surface was named by, not just one: a window that
                // presented several (a launch token, then a later self-activation) would
                // otherwise leave the rest behind, and no placeholder holds them so the
                // reachability sweep in `placeholder.interface::handler` cannot either.
                for activation in &activation {
                    _loop
                        .state
                        .xdg_activation
                        .xdg_activation
                        .remove_token(&activation.token);
                }
            }
        }
    }

    // Retry retained work on its actual owner, including a window moved since
    // enqueue. Activation may have changed the hosted world during this pass.
    let mut retained = std::collections::BTreeMap::<Uuid, Vec<WindowLifecycleEvent>>::new();
    for item in waiting {
        let owner = item
            .owning_space(_loop.inner.all_world_spaces())
            .and_then(|space| space.state.elements().find(|window| item.targets(window)))
            .and_then(|window| _loop.inner.world_of_window(window))
            .unwrap_or(queue_world);
        retained.entry(owner).or_default().push(item);
    }
    for (owner, mut events) in retained {
        let incoming = &mut _loop.inner.window_lifecycle_of_mut(owner).incoming;
        events.append(incoming);
        *incoming = events;
    }

    if processed {
        lifecycle_changed(_loop);
    }
}

fn lifecycle_changed(_loop: &mut Loop) {
    _loop.schedule_redraw(RedrawReason::WindowState);
}

/// A protocol dispatch can clear a launch guard without owing a frame. Only
/// retry the queued launch events here; placement and other effects keep their
/// normal lifecycle order. A grant that still waits requests no wake.
pub fn retry_launch_maps(state: &mut Loop) {
    let mut windows = Vec::new();
    state.inner.window_lifecycle_mut().incoming.retain(|event| {
        if let WindowLifecycleEvent::Activate(window, ActivationOrigin::LaunchMap) = event {
            windows.push(window.clone());
            false
        } else {
            true
        }
    });
    let mut granted = false;
    for window in windows {
        granted |= retry_launch_focus(state, &window);
    }
    if granted {
        lifecycle_changed(state);
    }
}

fn retry_launch_focus(state: &mut Loop, window: &Window) -> bool {
    decor::window::focus_policy().follows
        && world::comp::initial_map_is_live(
            &state.inner.comp,
            &state.inner.space_state().state,
            window,
        )
        && grant_launch_focus(state, window) == LaunchFocus::Grant
}

/// Apply the positions an `xdg_toplevel_drag_v1` grab queued for the window it
/// is carrying.
///
/// Once per frame, not once per motion. The grab cannot place the window itself
/// (`Dispatch` owns no `Space`) so it queues a world position on every motion,
/// but that position is only ever OBSERVED at render — applying it more often
/// just overwrites values nothing has read, so a higher input rate than the
/// frame rate buys no smoothness. Running here also gives it one defined place
/// in the frame: ahead of the lifecycle queue below, so a drop settling this
/// frame reads the position this frame put down.
///
/// The value is already a world coordinate — `map_element` stores camera-independent
/// coordinates and the camera is applied at render time — so it goes in
/// unprojected.
fn _apply_toplevel_drag_moves(state: &mut Loop) {
    for (_, surface, location) in std::mem::take(&mut state.state.toplevel_drag.moves) {
        // Resolved across ALL worlds, and mapped into the one that actually holds
        // it. A drag can outlive the world it started in, and every `space_state`
        // accessor is bound to `spawn_target` — so after a switch the carried
        // window is simply not found, and the move is dropped without a trace:
        // the window freezes where it was and the drop lands at a stale position.
        let Some((world, window)) = state.inner.window_of_surface(&surface) else {
            continue;
        };
        if world::comp::live_window_space(
            &state.inner.comp,
            state.inner.all_world_spaces(),
            &window,
        )
        .is_none()
        {
            continue;
        }
        state
            .inner
            .space_of_mut(world)
            .state
            .map_element(window, location.to_i32_round(), false);
    }
}

fn same_client(child: &Window, parent: &Window) -> bool {
    if let (Some(a), Some(b)) = (child.toplevel(), parent.toplevel()) {
        return a
            .wl_surface()
            .client()
            .zip(b.wl_surface().client())
            .is_some_and(|(a, b)| a.id() == b.id());
    }
    // All X clients share Xwayland's Wayland connection.
    child
        .x11_surface()
        .zip(parent.x11_surface())
        .is_some_and(|(a, b)| same_x_client_base(a.x_client_base(), b.x_client_base()))
}

fn dialog_parent(window: &Window) -> Option<SurfaceHandle> {
    if let Some(top) = window.toplevel() {
        return top.parent().as_ref().map(SurfaceHandle::wl);
    }
    window
        .x11_surface()?
        .is_transient_for()
        .map(SurfaceHandle::X11)
}

fn map_target(state: &Loop, window: &Window) -> bool {
    let comp = &state.inner.comp;
    !window
        .x11_surface()
        .is_some_and(|x| x.is_override_redirect())
        && window
            .uuid()
            .and_then(|uuid| comp.registry.id_for_uuid(uuid))
            .and_then(|id| comp.registry.get(id))
            .is_some_and(|r| r.mapped() && !comp.hidden_id(r.id()))
        && world::comp::initial_map_is_live(comp, &state.inner.space_state().state, window)
}

/// Draw order decides between siblings. Every link must belong to the app:
/// an xdg-foreign import or WM_TRANSIENT_FOR alone grants no focus.
fn topmost_dialog(state: &Loop, root: &Window) -> Option<Window> {
    let space = &state.inner.space_state().state;
    let windows: std::collections::HashMap<_, _> = space
        .elements()
        .filter_map(|w| Some((SurfaceHandle::of_window(w)?, w)))
        .collect();
    let registry = &state.inner.comp.registry;
    state.inner.drawable_order().into_iter().find_map(|uuid| {
        let record = registry.get(registry.id_for_uuid(uuid)?)?;
        let &candidate = windows.get(record.handle())?;
        if candidate == root {
            return None;
        }
        let mut child = candidate;
        // A malformed parent cycle cannot outlast the number of windows.
        for _ in 0..windows.len() {
            let &parent = windows.get(&dialog_parent(child)?)?;
            if !same_client(child, parent) {
                return None;
            }
            if parent == root {
                return map_target(state, candidate).then(|| candidate.clone());
            }
            child = parent;
        }
        None
    })
}

fn activate_map(state: &mut Loop, window: &Window) {
    // Redirecting now spends the handoff too. Only a grant that actually
    // landed on the original window can pass on to a later dialog.
    if let Some(dialog) = topmost_dialog(state, window) {
        activate_window(state, dialog);
    } else if activate_window(state, window.clone())
        && let Some(keyboard) = state.state.seat.seat.get_keyboard()
    {
        let enter = keyboard.current_focus().and_then(|_| keyboard.last_enter());
        state
            .state
            .hover
            .grant_dialog(window, enter, state.inner.comp.clock.now());
    }
}

/// A recent press can still open a peer, or a requester of another client.
/// Without one, only the app's own direct dialog may inherit a launch or
/// first-map enter.
fn related_map(state: &mut Loop, window: &Window) -> bool {
    if !map_target(state, window)
        || state.state.in_popup_grab()
        || seat::pointer::input::hover::focus_guarded(state)
        || world::comp::latch::blocks_window_focus(state)
    {
        return false;
    }
    let Some(keyboard) = state.state.seat.seat.get_keyboard() else {
        return false;
    };
    let (Some(focus), Some(enter)) = (keyboard.current_focus(), keyboard.last_enter()) else {
        return false;
    };
    let Some(owner) = find::in_space(&state.inner.space_state().state, &focus) else {
        return false;
    };
    let x11 = owner.x11_surface().map(|x| x.window_id());
    let direct = dialog_parent(window) == SurfaceHandle::of_window(&owner);
    let same = same_client(window, &owner);
    // A press on the focused window also covers a Wayland dialog of another
    // client that names it as its parent: the file requester an app asks for.
    // WM_TRANSIENT_FOR can name any X client's window, so X11 needs both.
    let related = if x11.is_some() {
        direct && same
    } else {
        direct || same
    };
    let hover = &state.state.hover;
    (direct && same && hover.permits_dialog(enter, state.inner.comp.clock.now()))
        || (related && hover.permits_map(&focus, x11, enter))
}

fn same_x_client_base(child: Option<u32>, parent: Option<u32>) -> bool {
    child
        .zip(parent)
        .is_some_and(|(child, parent)| child == parent)
}

#[test]
fn x11_map_requires_two_known_matching_resource_bases() {
    assert!(!same_x_client_base(Some(0x400000), None));
    assert!(!same_x_client_base(None, Some(0x400000)));
    assert!(!same_x_client_base(None, None));
    assert!(same_x_client_base(Some(0x400000), Some(0x400000)));
    assert!(!same_x_client_base(Some(0x400000), Some(0x600000)));
}

fn grant_map_focus(state: &mut Loop, window: &Window) -> bool {
    if !related_map(state, window) {
        return false;
    }
    // Xwayland can map a transient before it has a surface. Keep the
    // parent's keyboard until surface_associated indexes the X11 target
    // for focus_changed. Its redraw retries all guards, including expiry.
    // No spin: the drain took the queue, this retry requests no redraw
    // and the press expires.
    if ident::surface(window).is_none() {
        state
            .inner
            .request_activation(window.clone(), ActivationOrigin::Map);
        return false;
    }
    activate_window(state, window.clone())
}

fn grant_launch_focus(state: &mut Loop, window: &Window) -> LaunchFocus {
    use protocols::xdg::activation::request::{ActivationGrant, first_map_activations};
    use world::window::interface::draw::visible::DrawWindow;

    let Some(top) = window.toplevel() else {
        return LaunchFocus::Reject;
    };
    let entries = first_map_activations(top.wl_surface());
    if entries.is_empty() {
        return LaunchFocus::Reject;
    }
    let layer_focused = state
        .state
        .seat
        .seat
        .get_keyboard()
        .and_then(|keyboard| keyboard.current_focus())
        .is_some_and(|surface| {
            smithay::wayland::compositor::get_role(&surface)
                == Some(smithay::wayland::shell::wlr_layer::LAYER_SURFACE_ROLE)
        });
    let guarded = layer_focused
        || state.state.in_popup_grab()
        || seat::pointer::input::hover::focus_guarded(state)
        || world::comp::latch::blocks_window_focus(state);
    let comp = &state.inner.comp;
    let visible = window.visible(state)
        && window
            .uuid()
            .and_then(|uuid| comp.registry.id_for_uuid(uuid))
            .is_some_and(|id| comp.visual(id).visible);
    for entry in entries {
        let Some(grant) = entry.token_data.user_data.get::<ActivationGrant>() else {
            continue;
        };
        let Some(launch) = &grant.launch else {
            continue;
        };
        match policy::window::launch_focus(
            entry.token_data.timestamp.elapsed(),
            grant.spent(),
            visible,
            state.state.hover.launch_press(launch.serial, &launch.owner),
            launch.lock_generation == state.state.session_lock.generation(),
            guarded,
        ) {
            LaunchFocus::Reject => continue,
            LaunchFocus::Defer => {
                state
                    .inner
                    .request_activation(window.clone(), ActivationOrigin::LaunchMap);
                return LaunchFocus::Defer;
            }
            LaunchFocus::Grant => {
                grant.spend();
                activate_map(state, window);
                return LaunchFocus::Grant;
            }
        }
    }
    LaunchFocus::Reject
}

fn _initial_mapped(state: &mut Loop, window: Window) {
    // The window may already be GONE, and mapping it now would RESURRECT it.
    //
    // `InitialMap` is queued when the window is placed and applied later, so a destroy
    // can land in between — routine for X11, where a client maps at one size, unmaps and
    // re-maps at another within milliseconds. The drain removes the element from the
    // Space immediately; this event's tail would put it straight back, and nothing would
    // remove it again, since the matching `Destroyed` only tears down the placeholder.
    //
    // Space GC may not have run yet. The role, resource and committed buffer
    // must still be live too; membership alone cannot establish that.
    let Some(owner) =
        world::comp::live_window_space(&state.inner.comp, state.inner.all_world_spaces(), &window)
    else {
        warn!("initial map for a window no longer live; dropping it");
        return;
    };
    if !world::comp::initial_map_is_live(&state.inner.comp, &owner.state, &window) {
        warn!("initial map for a window no longer live or buffered; dropping it");
        return;
    }
    let owner_world = state
        .inner
        .world_of_window(&window)
        .expect("a live window has an owning world");
    // The shared deferral check retains off-world candidates. Camera, usable
    // area and draw-order policy below require this owner to be current.
    debug_assert_eq!(owner_world, state.inner.worlds.spawn_target());
    let (comp, space) = state.inner.comp_space_of_mut(owner_world);
    world::comp::expected::prepare_map(comp, space, &window);
    // Clients ask for tearing through wp_tearing_control_v1; nothing is
    // inferred from the window's process.
    // A toplevel that maps while an `xdg_toplevel_drag_v1` is ALREADY carrying it
    // is a torn-off tab, not a new window: the user is holding it, so it belongs
    // under the cursor at its attach offset. Centring it and letting the next
    // pointer motion correct it is exactly the visible flick to mid-screen and
    // back that a tab tear shows.
    //
    // Same arithmetic as the grab (`state.grab/grab.drag.state`): the pointer's
    // location is already a world coordinate, so the surface-local offset subtracts
    // straight off it with no projection.
    //
    // Resolved BEFORE the restore below, because it decides whether the restore's
    // verdict may be honoured at all.
    let carried = [
        world::comp::injection::SeatKind::Human,
        world::comp::injection::SeatKind::Agent,
    ]
    .into_iter()
    .find_map(|kind| {
        let (surface, offset) = state.state.toplevel_drag.carried_with_offset(kind)?;
        if !find::is_surface(&window, &surface) {
            return None;
        }
        let seat = match kind {
            world::comp::injection::SeatKind::Human => Some(&state.state.seat.seat),
            world::comp::injection::SeatKind::Agent => state.state.seat.agent.as_ref(),
        }?;
        let at = seat.get_pointer()?.current_location() - offset.to_f64();
        Some((at.x, at.y))
    });

    // The slot we lock the window to. For X11 this is its CONFIGURE size, not its
    // `geometry`: smithay subtracts `_GTK_FRAME_EXTENTS` from the latter, so locking
    // that would hand a CSD client a configure one shadow smaller than it asked for.
    let mut geometry = window.geometry();
    geometry.size = shell::configured_size(&window);

    // Centre a Wayland transient on its parent. An X11 child keeps its
    // client-selected offset from its parent.
    //
    // A menu, tooltip or dialog is positioned by its client in X space — a space the
    // compositor knows nothing about and must not read as a canvas location. What carries across is the
    // DIFFERENCE from its parent (`child::parent_offset`), so the child lands beside the
    // window it belongs to wherever that window is on the canvas. Both sides are storage
    // coordinates, so nothing here converts between spaces.
    //
    // `carried` wins: a window being dragged tracks the cursor, which is a stronger
    // statement about where it goes than its parentage.
    //
    // The fallback parent — the last hovered or focused X11 window — is offered ONLY to
    // an ephemeral window. An X11 top-level that declares no `WM_TRANSIENT_FOR` is not a
    // child of anything, and anchoring one to whatever the pointer last touched opens a
    // freshly launched app beside it instead of on the camera. A menu that
    // `is_popup_x11` declines still needs the anchor, and X11 does not require it to name
    // a parent either.
    let fallback = ident::is_ephemeral_x11(&window)
        .then(|| {
            state
                .state
                .xwayland
                .map_position_parent_hover
                .or(state.state.xwayland.map_position_parent_focus)
        })
        .flatten();
    let parented = carried
        .is_none()
        .then(|| {
            let space = &state.inner.space_state().state;
            if let Some(surface) = window.toplevel().and_then(|top| top.parent()) {
                let parent = space.elements().find(|w| find::is_surface(w, &surface))?;
                let bounds = space.element_geometry(parent)?;
                let at = bounds.loc
                    + Point::from((
                        (bounds.size.w - geometry.size.w) / 2,
                        (bounds.size.h - geometry.size.h) / 2,
                    ));
                return world::comp::usable::inside_parent_output(
                    &state.inner.comp,
                    space,
                    parent,
                    at,
                    geometry.size,
                );
            }
            let (parent, offset) =
                protocols::window::child::parent_offset(space.elements(), &window, fallback)?;
            space.element_location(&parent).map(|at| at + offset)
        })
        .flatten();

    // Resolve one storage position for placement, rounded without a render context.
    //
    // The unparented case centres on the ACTIVE monitor's camera (the output under the
    // cursor), NOT `camera_mut()`. This hook drains the InitialMap queue from inside the
    // per-output render loop, so `render_output` is pinned to whichever output is being
    // drawn — `camera_mut()`/`current_output_key()` would resolve THAT output's camera and
    // spawn the window on the wrong monitor.
    let (x, y) = carried
        .or_else(|| parented.map(|p| (p.x as f64, p.y as f64)))
        .unwrap_or_else(|| {
            let cam = state.inner.active_camera().transform.position();
            (
                cam.x - geometry.size.w as f64 / 2.0,
                cam.y - geometry.size.h as f64 / 2.0,
            )
        });

    // A managed, unparented X11 toplevel takes the X11 placement (stated origin
    // inside the usable area, else cascade; chrome pushes it in; size clamped
    // by WM_NORMAL_HINTS and the room left). Everything else keeps the clamp
    // into the usable area, clear of the panels' exclusive zones.
    let x11_placed = (carried.is_none() && parented.is_none())
        .then(|| world::comp::x11_place::initial(state, &window))
        .flatten();
    if let Some((_, size)) = x11_placed {
        geometry.size = size;
    }
    let (x, y) = if let Some((origin, _)) = x11_placed {
        (origin.x as f64, origin.y as f64)
    } else if carried.is_none() && parented.is_none() {
        world::comp::usable::inside_usable(state, (x, y), geometry.size)
    } else {
        (x, y)
    };
    let at = if let Some(area) = window
        .user_data()
        .get::<world::comp::expected::InitialArea>()
        .and_then(|m| m.0.lock().unwrap().take())
    {
        geometry.size = area.size;
        area.loc
    } else {
        let base = Point::<f64, Logical>::from((x, y)).to_i32_round();
        if carried.is_none()
            && parented.is_none()
            && x11_placed.is_none()
            && window.toplevel().is_some()
            && !shell::has_parent(&window)
        {
            world::comp::usable::step_aside(state, &window, base, geometry.size)
        } else {
            base
        }
    };

    state
        .inner
        .space_of_mut(owner_world)
        .state
        .map_element(window.clone(), at, false);
    // The comp registry's map edge: placement has completed, with or without a frame.
    if let Some(handle) = dispatcher::wire::trait_::surface_event::SurfaceHandle::of_window(&window)
    {
        dispatcher::wire::trait_::wire_trait::WireTrait::surface_event(
            &mut state.inner,
            dispatcher::wire::trait_::surface_event::SurfaceEvent::Placed(handle),
        );
    }

    // Dialog/child windows (a set xdg `parent` / X11 `WM_TRANSIENT_FOR`, e.g.
    // nautilus's merge-conflict window) size themselves — leave them `Auto`; lock+grace
    // the rest to the mapped size.
    if shell::has_parent(&window) {
        slot::set_expected_auto(&window);
    } else {
        slot::set_expected_size(&window, geometry.size);
        let (comp, space) = state.inner.comp_space_of_mut(owner_world);
        if !world::comp::geometry::apply_floating_minimum(comp, space, &window) {
            shell::stage(&window, geometry.size, false);
            shell::send_initial_placement(&window);
            dispatcher::wayland::compositor::place::arm_size_propagation(&window, geometry.size);
        }
    }

    // Register the window in the spatial world's draw-order authority
    // (non-destructive; spawn = top of stack).
    if let Some(uuid) = window.uuid() {
        state
            .inner
            .register_drawable(uuid, world::order::track::base::DrawLayer::CONTENT);
        let target = state.inner.worlds.spawn_target();
        let z = state
            .inner
            .comp
            .registry
            .id_for_uuid(uuid)
            .map(|id| state.inner.comp.visual(id).z)
            .unwrap_or(0);
        state
            .inner
            .worlds
            .get_mut(target)
            .storage_mut()
            .get_mut(&world::order::track::base::DRAW_ORDER_MUT)
            .set_z(world::order::track::base::ComponentId(uuid), z);
    }

    // Focus-on-map: a managed window takes the keyboard (and the top of the
    // stack) when it first maps, without waiting for a click. An override-redirect X11
    // window is not a focus candidate.
    if !window
        .x11_surface()
        .is_some_and(|x11| x11.is_override_redirect())
    {
        if let Some(surface) = ident::surface(&window) {
            // Initial-map policy grants focus again on remap too, after a
            // previous foreign activation may have denied cover authority.
            ident::allow_fullscreen_cover(&surface, true);
        }
        let current = state.inner.comp.current_workspace();
        let visible = window
            .uuid()
            .and_then(|uuid| state.inner.comp.registry.id_for_uuid(uuid))
            .and_then(|id| state.inner.comp.registry.get(id))
            .is_none_or(|r| r.workspace() == Some(current));
        // Preserve first focus and click-to-focus policy. Otherwise a new
        // drawable still maps on top even when it cannot take the keyboard.
        let follows = decor::window::focus_policy().follows;
        let launch = if follows {
            grant_launch_focus(state, &window)
        } else {
            LaunchFocus::Reject
        };
        let pointer_focus = follows
            && state.state.seat.seat.get_pointer().is_some()
            && state
                .state
                .seat
                .seat
                .get_keyboard()
                .and_then(|k| k.current_focus())
                .is_some();
        if launch == LaunchFocus::Defer {
            world::state::raise_window(state, &window, false);
        } else if launch == LaunchFocus::Reject && visible && !pointer_focus {
            activate_map(state, &window);
        } else if launch == LaunchFocus::Reject && visible && !grant_map_focus(state, &window) {
            world::state::raise_window(state, &window, false);
        }
    }

    // A window may map ALREADY fullscreen, and nothing else notices.
    //
    // `fullscreen_request` is a REQUEST — an xdg `set_fullscreen`, or an X11
    // `_NET_WM_STATE` client message — sent about a window that already exists. A client
    // that wants to START fullscreen sets the state BEFORE mapping, which smithay reads
    // into `net_state` while handling the MapRequest, so no request ever arrives.
    //
    // Last, after placement and the slot: `fullscreen_set` reads `element_location` and
    // `slot::expected_size` to record what to restore to. Idempotent for the request path.
    if ident::states(&window).fullscreen {
        world::window::interface::draw::fullscreen::fullscreen_set(state, window, true);
    }
}

fn _destroy(state: &mut Loop, uuid: Uuid, _discard_placeholder: bool) {
    // DrawOrder GC: drop the window from the draw-order authority.
    state.inner.remove_drawable(uuid);
}

pub struct TransformUpdate {
    pub position: Option<Point<i32, Logical>>,
    pub size: Option<Size<i32, Logical>>,
}

// There are a few places where size is set or modified:
// Initial placement:
//  this is the part of wayland configuration
//  where the client requests a specific size ( or any size )
//  the wayland server decides the size ( at dispatcher's code currently )
//  the wayland server sets the size locally and submits it to the client(which must behave with the decided size)
//
//
// Canvas events
// Grab events - not handled for now. they should be part of WireTrait
// Similarly for movements. location is simplified- the client has no idea. (not sure whether it can request it at all)
// and it is mapped in the place_window call. which should probably call refresh_geometry.
// better yet - to have the initial mapping use place_window and avoid the "WindowPlaced" marker. it is more likely the Window size marker.(eg. post configure size)
//
// This function is used to request a new size/position for a window
pub fn reform(state: &mut Loop, window: Window, transform_update: TransformUpdate) {
    _reform(state, window, transform_update, false);
}

pub fn reform_force(state: &mut Loop, window: Window, transform_update: TransformUpdate) {
    _reform(state, window, transform_update, true);
}

// `finish_resize` moved to `world::canvas::system` (the release input
// system that uses it) — it is Loop-free (smithay + `slot`), so it lives with its
// only caller rather than in this Loop-coupled crate (which a system can't depend
// on without a cycle via the orchestration focus accessors).

fn _reform(state: &mut Loop, window: Window, transform_update: TransformUpdate, force: bool) {
    if world::comp::live_window_space(&state.inner.comp, state.inner.all_world_spaces(), &window)
        .is_none()
    {
        return;
    }
    let Some(owner) = state.inner.world_of_window(&window) else {
        return;
    };
    if let Some(position) = transform_update.position {
        state
            .inner
            .space_of_mut(owner)
            .state
            .map_element(window.clone(), position, false);
    }

    if let Some(size) = transform_update.size {
        // The compositor's new decided size — the window is enforced at this until the next
        // reform. This is the authority the render/input fit uses.
        slot::set_expected_size(&window, size);

        if force {
            // Interactive resize drag (`reform_force`, from canvas motion): throttle the configure
            // — one client commit per pointer motion is what stutters — and arm the stretch so the
            // window follows the cursor between commits. The final size + settle happen on release
            // (`finish_resize`). `note_resize` returns whether a configure is due now.
            //
            //
            // `stage_drag` keeps the two shells apart: the xdg pending state is written on
            // EVERY motion (a focus change mid-drag emits it, and must not emit a stale
            // size), while for X11 staging IS the emit — the per-frame flush sends whatever
            // is staged — so its stage is gated with the send.
            let due = slot::note_resize(&window, size);
            shell::stage_drag(&window, size, due);
            if due {
                shell::send(&window);
            }
        } else {
            shell::stage(&window, size, true);
            // One-off resize (navigator maximize, tiling, etc.): send immediately, no throttle and
            // no stretch — there's no drag/release to settle it, so arming the stretch would leave
            // the window stuck stretching and re-sending configures forever.
            shell::send(&window);
        }
    }

    if force {
        // let opt = (transform_update.position, transform_update.size);

        // force_window_geometry(&window, opt);
    }
}

// fn force_window_geometry(window: &Window, new_geom: Rectangle<i32, Logical>) {
//     let surface = window.wl_surface().unwrap();
//     if let Some(surface) = window.wl_surface() {
//         // It's the set geometry clamped to the bounding box with the full bounding box as the fallback.
//         let details = with_states(&surface, |states| {
//             states
//                 .cached_state
//                 .get::<SurfaceCachedState>()
//                 .current()
//                 .geometry
//                 .and_then(|geo| geo.intersection(bbox))
//         }).unwrap();
//     }
// }
