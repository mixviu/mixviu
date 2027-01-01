// SPDX-License-Identifier: MIT OR Apache-2.0
//! Window menu lifetime is tied to the window that supplied the open event.
use super::CompState;
use crate::state::Loop;
use dispatcher::{state::Dispatch, wire::trait_::wire_trait::WireTrait};
use serde_json::{Value, json};
use smithay::{
    backend::input::KeyState,
    desktop::{Window, WindowSurfaceType, layer_map_for_output},
    input::keyboard::{GrabStartData, KeyboardGrab, KeyboardInnerHandle, Keycode, ModifiersState},
    reexports::calloop::timer::{TimeoutAction, Timer},
    reexports::wayland_server::protocol::wl_surface::WlSurface,
    utils::{IsAlive, Logical, Point, Rectangle, SERIAL_COUNTER, Serial, Size},
    wayland::input_method::InputMethodSeat as _,
};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};
use surfaces::SurfaceId;

const MAP_TIMEOUT: Duration = Duration::from_secs(2);

#[derive(Debug, PartialEq)]
struct WindowState {
    generation: u64,
    position: Point<i32, Logical>,
    geometry: Rectangle<i32, Logical>,
    size: Option<Size<i32, Logical>>,
    placement: super::Placement,
    workspace: Option<u32>,
    all_workspaces: bool,
    keep_above: bool,
    fullscreen: bool,
}

#[derive(Debug)]
pub(super) struct Target {
    popup_serial: u64,
    app: Option<(String, String)>,
    id: SurfaceId,
    window: Window,
    state: WindowState,
    focus: Option<WlSurface>,
    output: String,
    workspace: u32,
    armed: bool,
    map_deadline: Instant,
    keyboard_serial: Option<Serial>,
    dismiss_requested: bool,
}

struct MenuGrab(GrabStartData<Dispatch>);

impl KeyboardGrab<Dispatch> for MenuGrab {
    fn input(
        &mut self,
        _: &mut Dispatch,
        _: &mut KeyboardInnerHandle<'_, Dispatch>,
        _: Keycode,
        _: KeyState,
        _: Option<ModifiersState>,
        _: Serial,
        _: u32,
    ) {
    }

    fn set_focus(
        &mut self,
        data: &mut Dispatch,
        handle: &mut KeyboardInnerHandle<'_, Dispatch>,
        focus: Option<WlSurface>,
        serial: Serial,
    ) {
        // An explicit transfer wins. The menu's service pass sees that its grab ended.
        handle.unset_grab(self, data, serial, false);
        handle.set_focus(data, focus, serial);
    }

    fn start_data(&self) -> &GrabStartData<Dispatch> {
        &self.0
    }

    fn unset(&mut self, _: &mut Dispatch) {}
}

/// Revalidate on the compositor thread, where window and popup replacement
/// are ordered with action admission.
pub fn pick_app(
    lp: &mut Loop,
    id: SurfaceId,
    generation: u64,
    popup_serial: u64,
    command: &str,
    caller: Option<&str>,
) -> bool {
    service(lp);
    let comp = &lp.inner.comp;
    let Some(menu) = comp.window_menu.as_ref() else {
        return false;
    };
    let Some((service, viewport)) = &menu.app else {
        return false;
    };
    if menu.id != id || menu.state.generation != generation || menu.popup_serial != popup_serial {
        return false;
    }
    let Ok(record) = comp.registry.resolve_window_target(id.0, Some(generation)) else {
        return false;
    };
    let Some(window) = super::window_for_handle(comp, lp.inner.all_world_spaces(), record.handle())
    else {
        return false;
    };
    if !window.alive()
        || window != menu.window
        || state(lp, id, &window).as_ref() != Some(&menu.state)
        || decor::window::app_menu_target(&window) != menu.app
    {
        return false;
    }
    let queued = decor::window::emit_action(
        service,
        (!viewport.is_empty()).then_some(viewport.as_str()),
        command,
        caller,
    );
    if queued {
        close(lp);
    }
    queued
}

fn state(lp: &Loop, id: SurfaceId, window: &Window) -> Option<WindowState> {
    use crate::window::interface::record::window::LoopWindow;
    let comp = &lp.inner.comp;
    let record = comp.registry.get(id)?;
    if !record.mapped() || record.minimized() || !comp.visually_visible(id) {
        return None;
    }
    let space = &super::live_window_space(comp, lp.inner.all_world_spaces(), window)?.state;
    Some(WindowState {
        generation: record.generation(),
        position: space.element_location(window)?,
        geometry: window.geometry(),
        size: crate::camera::transform::translate::slot::expected_size(window),
        placement: comp.placement(id),
        workspace: record.workspace(),
        all_workspaces: record.all_workspaces(),
        keep_above: record.keep_above(),
        fullscreen: window.is_fullscreen(),
    })
}

fn focus(lp: &Loop) -> Option<WlSurface> {
    lp.state.seat.seat.get_keyboard()?.current_focus()
}

pub fn is_menu_surface(lp: &Loop, surface: &WlSurface) -> bool {
    lp.inner.space_state().state.outputs().any(|output| {
        layer_map_for_output(output)
            .layer_for_surface(surface, WindowSurfaceType::TOPLEVEL)
            .is_some_and(|layer| layer.namespace() == comp_model::observation::WINDOW_MENU_LAYER)
    })
}

fn mapped(lp: &Loop, output: &str) -> bool {
    use smithay::backend::renderer::utils::RendererSurfaceStateUserData;
    use smithay::wayland::compositor::with_states;
    lp.inner.space_state().state.outputs().any(|candidate| {
        comp_model::snapshot::output_key(&candidate.name()) == output
            && layer_map_for_output(candidate).layers().any(|layer| {
                layer.namespace() == comp_model::observation::WINDOW_MENU_LAYER
                    && with_states(layer.wl_surface(), |states| {
                        states
                            .data_map
                            .get::<RendererSurfaceStateUserData>()
                            .is_some_and(|data| data.lock().unwrap().view().is_some())
                    })
            })
    })
}

fn take_menu(comp: &mut CompState) -> Option<Target> {
    comp.window_menu_escape = false;
    let menu = comp.window_menu.take()?;
    comp.queue_placement_menu(json!({"open":false,"id":menu.id.0,"serial":menu.popup_serial}));
    Some(menu)
}

pub(super) fn close(lp: &mut Loop) {
    let Some(menu) = take_menu(&mut lp.inner.comp) else {
        return;
    };
    let Some(keyboard_serial) = menu.keyboard_serial else {
        return;
    };
    let Some(keyboard) = lp
        .state
        .seat
        .seat
        .get_keyboard()
        .filter(|k| k.has_grab(keyboard_serial))
    else {
        return;
    };
    keyboard.unset_grab(&mut lp.state);
    if super::session_lock::active(lp) || super::latch::blocks_window_focus(lp) {
        return;
    }
    let target = menu
        .focus
        .filter(|surface| {
            super::focus_return::can_restore(lp, surface)
                && lp
                    .inner
                    .comp
                    .registry
                    .get(menu.id)
                    .is_some_and(|record| record.generation() == menu.state.generation)
        })
        .or_else(|| super::latch::fallback(lp));
    lp.state
        .focus_keyboard_guarded(&keyboard, target, SERIAL_COUNTER.next_serial());
}

fn dismiss(comp: &mut CompState) {
    if let Some(menu) = comp
        .window_menu
        .as_mut()
        .filter(|menu| menu.keyboard_serial.is_some())
    {
        // A pointer press or window teardown may choose a new focus before the next service pass.
        menu.dismiss_requested = true;
    } else {
        take_menu(comp);
    }
}

pub fn dismiss_target(comp: &mut CompState, id: SurfaceId) {
    if comp.window_menu.as_ref().is_some_and(|menu| menu.id == id) {
        dismiss(comp);
    }
}

pub fn outside_press(lp: &mut Loop) {
    if lp.inner.comp.window_menu.is_none() {
        return;
    }
    let Some(pointer) = lp.state.seat.seat.get_pointer() else {
        return;
    };
    let hit = crate::surface::interface::hit::surface_under_filtered(
        lp,
        pointer.current_location(),
        &crate::surface::interface::hit::pass_all,
    );
    if hit
        .as_ref()
        .and_then(|hit| hit.surface())
        .is_none_or(|surface| !is_menu_surface(lp, surface))
    {
        dismiss(&mut lp.inner.comp);
    }
}

pub fn escape(lp: &mut Loop, pressed: bool) -> bool {
    if !pressed {
        return std::mem::take(&mut lp.inner.comp.window_menu_escape);
    }
    service(lp);
    // A new press must never inherit the consumed release of an older press.
    let visible = lp
        .inner
        .comp
        .window_menu
        .as_ref()
        .is_some_and(|menu| menu.armed || menu.keyboard_serial.is_some());
    close(lp);
    lp.inner.comp.window_menu_escape = visible;
    visible
}

pub(super) fn keyboard_held(lp: &mut Loop) -> bool {
    if lp
        .inner
        .comp
        .window_menu
        .as_ref()
        .is_some_and(|menu| menu.keyboard_serial.is_some())
    {
        service(lp);
    }
    lp.inner
        .comp
        .window_menu
        .as_ref()
        .is_some_and(|menu| menu.keyboard_serial.is_some())
}

pub(super) fn toggle_from_key(lp: &mut Loop) -> bool {
    service(lp);
    // Any open menu, also one the mouse or the Bus opened.
    if lp.inner.comp.window_menu.is_some() {
        close(lp);
        return true;
    }
    let Some(keyboard) = lp.state.seat.seat.get_keyboard() else {
        return false;
    };
    if keyboard.is_grabbed()
        || lp.state.seat.seat.input_method().keyboard_grabbed()
        || super::session_lock::active(lp)
        || super::latch::blocks_window_focus(lp)
        || lp
            .inner
            .surface()
            .registry
            .as_ref()
            .is_some_and(|r| r.keyboard_focus().is_some())
    {
        return false;
    }
    let Some((id, _)) = super::bindings::focused_window(lp) else {
        return false;
    };
    let id = SurfaceId(id);
    let Some(window) = lp.inner.comp.registry.get(id).and_then(|r| {
        super::window_for_handle(&lp.inner.comp, lp.inner.all_world_spaces(), r.handle())
    }) else {
        return false;
    };
    use crate::window::interface::record::window::LoopWindow;
    if window.is_fullscreen() || request_for(lp, id, &window, None).is_none() {
        return false;
    }
    let keyboard_serial = SERIAL_COUNTER.next_serial();
    lp.state
        .focus_keyboard_guarded(&keyboard, None, keyboard_serial);
    let menu = lp.inner.comp.window_menu.as_mut().unwrap();
    menu.keyboard_serial = Some(keyboard_serial);
    // The grab names the window that lent it the keyboard: a session lock that
    // is accepted now has no other focus to remember (dispatcher `lock`).
    let focus = menu.focus.clone();
    keyboard.set_grab(
        &mut lp.state,
        MenuGrab(GrabStartData { focus }),
        keyboard_serial,
    );
    true
}

pub fn service(lp: &mut Loop) {
    let Some(menu) = lp.inner.comp.window_menu.as_ref() else {
        return;
    };
    let visible = mapped(lp, &menu.output);
    let focus_changed = match menu.keyboard_serial {
        Some(keyboard_serial) => lp
            .state
            .seat
            .seat
            .get_keyboard()
            .is_none_or(|k| !k.has_grab(keyboard_serial)),
        None => focus(lp) != menu.focus,
    };
    let reason = if menu.dismiss_requested {
        Some("dismissed")
    } else if menu.armed && !visible {
        Some("popup unmapped")
    } else if !menu.armed && !visible && Instant::now() >= menu.map_deadline {
        Some("popup did not map")
    } else if super::session_lock::active(lp) {
        Some("session locked")
    } else if super::latch::active(lp) {
        Some("keyboard modal open")
    } else if focus_changed {
        Some("keyboard focus changed")
    } else if lp.inner.comp.workspaces.current_for(Some(&menu.output)) != menu.workspace {
        Some("workspace changed")
    } else if state(lp, menu.id, &menu.window).as_ref() != Some(&menu.state) {
        Some("target window changed")
    } else {
        None
    };
    if let Some(reason) = reason {
        logging::info!(id = menu.id.0, output = %menu.output, reason, "window menu dismissed");
        close(lp);
    } else if visible {
        lp.inner.comp.window_menu.as_mut().unwrap().armed = true;
    }
}

pub fn request(lp: &mut Loop, id: SurfaceId) -> Option<Value> {
    let comp = &lp.inner.comp;
    let Ok(record) = comp.registry.resolve_window_target(id.0, None) else {
        return refused(id, "window target unavailable");
    };
    let Some(window) = super::window_for_handle(comp, lp.inner.all_world_spaces(), record.handle())
    else {
        return refused(id, "window missing from the compositor");
    };
    request_for(lp, id, &window, None)
}

fn refused(id: SurfaceId, reason: &str) -> Option<Value> {
    logging::info!(id = id.0, reason, "window menu refused");
    None
}

pub fn request_for(
    lp: &mut Loop,
    id: SurfaceId,
    window: &smithay::desktop::Window,
    location: Option<(i32, i32)>,
) -> Option<Value> {
    request_anchored(lp, id, window, location, None)
}

pub fn at_pointer(
    lp: &mut Loop,
    id: SurfaceId,
    window: &Window,
    position: Point<f64, Logical>,
) -> Option<Value> {
    request_anchored(lp, id, window, None, Some(position))
}

fn request_anchored(
    lp: &mut Loop,
    id: SurfaceId,
    window: &Window,
    location: Option<(i32, i32)>,
    pointer: Option<Point<f64, Logical>>,
) -> Option<Value> {
    if super::session_lock::active(lp) {
        return refused(id, "session locked");
    }
    // An exclusive-keyboard Top/Overlay layer is a modal: the menu would map
    // above it on Overlay and take its pointer input (#704 r1 review).
    if super::latch::active(lp) {
        return refused(id, "keyboard modal open");
    }
    let comp = &lp.inner.comp;
    let Some(state) = state(lp, id, window) else {
        return refused(id, "window has no visible geometry");
    };
    let Some(space) = super::live_window_space(comp, lp.inner.all_world_spaces(), window) else {
        return refused(id, "no live window space");
    };
    let space = &space.state;
    let loc = state.position;
    let client_anchor = pointer.or_else(|| {
        location.and_then(|(x, y)| {
            let surface = protocols::window::ident::surface(window)?;
            let map = crate::camera::transform::translate::map::surface_map(space, &surface)?;
            Some(map.to_world((f64::from(x), f64::from(y)).into()))
        })
    });
    if location.is_some() && client_anchor.is_none() {
        logging::info!(
            id = id.0,
            "window menu using the window anchor: no surface map"
        );
    }
    let Some(output) = client_anchor
        .and_then(|point| {
            space
                .outputs()
                .find(|output| {
                    space
                        .output_geometry(output)
                        .is_some_and(|g| g.to_f64().contains(point))
                })
                .cloned()
        })
        .or_else(|| super::fullscreen::output_in_space(space, window, None))
    else {
        return refused(id, "no output for the anchor or window");
    };
    let Some(geometry) = space.output_geometry(&output) else {
        return refused(id, "output has no geometry");
    };
    let origin = geometry.loc;
    let ext = decor::window::extents(window).unwrap_or_default();
    let size = crate::camera::transform::translate::slot::expected_size(window)
        .unwrap_or_else(|| window.geometry().size);
    let icon = decor::window::decorated(window)
        .then(|| decor::window::layout(window, decor::layout::vec2(size.w as f32, size.h as f32)))
        .flatten()
        .and_then(|layout| layout.app_icon);
    let (x, y) = icon.map_or((loc.x as f32, loc.y as f32), |rect| {
        (
            loc.x as f32 - ext.left + rect.x,
            loc.y as f32 - ext.top + rect.y + rect.h,
        )
    });
    let (x, y) = client_anchor.map_or((f64::from(x), f64::from(y)), |p| (p.x, p.y));
    let output_key = comp_model::snapshot::output_key(&output.name());
    let workspace = comp.workspaces.current_for(Some(&output_key));
    if !comp
        .registry
        .get(id)
        .is_some_and(|record| policy::workspaces::on_workspace(&comp.registry, record, workspace))
    {
        return refused(id, "window is absent from the output workspace");
    }
    let Ok(requested_at) = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH)
    else {
        return refused(id, "system time precedes the Unix epoch");
    };
    let requested_ms = requested_at.as_secs_f64() * 1000.0;
    let app = decor::title_bar::app(window);
    let refusal = decor::title_bar::refusal(window);
    let title_bar_reason = refusal.map(|(reason, _)| reason);
    let app_hidden = app.as_deref().is_some_and(decor::title_bar::app_hidden);
    let title_bar_app_reason = title_bar_reason.or_else(|| {
        decor::title_bar::remember_refusal(app.as_deref(), !app_hidden).map(|(reason, _)| reason)
    });
    static POPUP_SERIAL: AtomicU64 = AtomicU64::new(0);
    let popup_serial = POPUP_SERIAL.fetch_add(1, Ordering::Relaxed) + 1;
    let mut payload = json!({"open":true,"id":id.0,"generation":state.generation,"serial":popup_serial,
        "keep_above":state.keep_above,"all_workspaces":state.all_workspaces,
        "title_bar":decor::title_bar::state(window),"title_bar_reason":title_bar_reason,
        "title_bar_hint":refusal.map(|(_, hint)| hint),
        "title_bar_app_hidden":app_hidden,
        "title_bar_app_reason":title_bar_app_reason,
        "maximized":state.placement.maximized(),"requested_ms":requested_ms,
        "workspaces":comp.workspaces.names_list(),
        "current_workspace":workspace,"window_workspace":state.workspace,
        "anchor":{"x":x-f64::from(origin.x),"y":y-f64::from(origin.y),
            "output":output_key}});
    let map_deadline = Instant::now() + MAP_TIMEOUT;
    // Wake even if neither the shell nor the user sends another event.
    if lp
        .loop_handle
        .insert_source(Timer::from_deadline(map_deadline), |_, _, lp| {
            service(lp);
            TimeoutAction::Drop
        })
        .is_err()
    {
        return refused(id, "could not schedule popup map deadline");
    }
    if lp
        .inner
        .comp
        .window_menu
        .as_ref()
        .is_some_and(|menu| menu.keyboard_serial.is_some())
    {
        close(lp);
    }
    lp.inner.comp.window_menu_escape = false;
    // Resolve locally. Only expanding App Menu in the popup asks the app.
    let app = decor::window::app_menu_target(window);
    if let Some((service, viewport)) = &app {
        payload["app"] = json!({"service": service, "viewport": viewport});
    }
    lp.inner.comp.window_menu = Some(Target {
        popup_serial,
        app,
        id,
        window: window.clone(),
        state,
        focus: focus(lp),
        output: output_key,
        workspace,
        armed: false,
        map_deadline,
        keyboard_serial: None,
        dismiss_requested: false,
    });
    lp.inner.comp.queue_placement_menu(payload.clone());
    Some(payload)
}
