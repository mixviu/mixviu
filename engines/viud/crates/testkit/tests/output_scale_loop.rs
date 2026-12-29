// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright 2026 Mark Constable <mc@mixviu.ai>
//! A live scale change through the loop-level `output_scale::apply`: what
//! happens to windows, neighbouring outputs, popups, corners, refusals and
//! pointers. Real clients, no renderer and no backend.
use std::collections::BTreeMap;

use dispatcher::state::Dispatch;
use dispatcher::wayland::grab::paired::PopupPointerGrab;
use dispatcher::wire::trait_::surface_event::{
    InteractiveOp, InteractiveSource, SurfaceEvent, SurfaceHandle,
};
use dispatcher::wire::trait_::wire_trait::WireTrait;
use smithay::desktop::{PopupKeyboardGrab, PopupManager, Window};
use smithay::input::pointer::{ClickGrab, MotionEvent};
use smithay::output::{Mode, Output, PhysicalProperties, Scale, Subpixel};
use smithay::reexports::calloop::EventLoop;
use smithay::utils::{Logical, Point, Rectangle, SERIAL_COUNTER, Transform};
use smithay::wayland::seat::WaylandFocus;
use testkit::Harness;
use world::comp::{output_scale, usable::Reserved};
use world::state::{Loader, Loop, Orchestrator, StatusSession};
use world::window::interface::data::WindowFullscreen;
use world::window::interface::record::window::LoopWindow;

const DOCK: i32 = 30;

struct Desk {
    h: Harness,
    lp: Loop,
    output: Output,
    _event_loop: EventLoop<'static, Loop>,
}

fn output(name: &str, percent: u32, transform: Transform) -> Output {
    let output = Output::new(
        name.into(),
        PhysicalProperties {
            size: (0, 0).into(),
            subpixel: Subpixel::Unknown,
            make: "Example".into(),
            model: "Panel".into(),
            serial_number: name.into(),
        },
    );
    output.change_current_state(
        Some(Mode {
            size: (3840, 2160).into(),
            refresh: 60_000,
        }),
        Some(transform),
        Some(Scale::Fractional(f64::from(percent) / 100.0)),
        Some((0, 0).into()),
    );
    output
}

impl Desk {
    /// One 3840x2160 output, `left`, started at `percent`.
    fn new(percent: u32, transform: Transform) -> Self {
        let h = Harness::new();
        let event_loop: EventLoop<'static, Loop> = EventLoop::try_new().unwrap();
        let kernel = Default::default();
        let worlds = world::world::manager::WorldManager::new(
            world::kind::build::base::spatial(
                world::world::manager::MAIN_WORLD,
                "main",
                vec![
                    Box::new(world::camera::system::base::CameraSystem),
                    Box::new(world::window::system::base::WindowSystem),
                    Box::new(world::surface::system::base::SurfaceSystem),
                    Box::new(world::canvas::system::base::CanvasSystem),
                    Box::new(world::seat::system::pointer::base::PointerSystem),
                ],
                &kernel,
            ),
            world::kind::build::base::overlay(
                world::world::manager::KERNEL,
                "kernel",
                vec![],
                &kernel,
            ),
            &kernel,
        );
        let dh = h.wire.state.output.display_handle.clone();
        let inner = Orchestrator::new(
            world::environment::type_::base::Environment {
                gpu: String::new(),
                desktop_name: "testkit".into(),
            },
            false,
            Loader {
                socket_name: "testkit-scale".into(),
                display_handle: dh.clone(),
                loop_signal: event_loop.get_signal(),
            },
            kernel,
            worlds,
        );
        let mut lp = Loop::new(inner, &dh, None, event_loop.handle());
        let output = output("left", percent, transform);
        lp.inner.map_output_everywhere(&output, (0, 0).into());
        lp.inner.cursor_output = Some(world::state::output_key(&output));
        lp.inner.comp.reserved.insert(
            "left".into(),
            Reserved {
                bottom: DOCK,
                ..Reserved::default()
            },
        );
        world::camera::pin::pin(&mut lp.inner);
        Self {
            h,
            lp,
            output,
            _event_loop: event_loop,
        }
    }

    /// A client window of this size at `at`, in the loop's Space.
    fn window(&mut self, at: (i32, i32), size: (i32, i32)) -> Window {
        let (surface, _, _) = self.h.mapped_toplevel(size.0, size.1);
        let handle = self.h.handle_of(&surface);
        let window = self
            .h
            .wire
            .inner
            .space
            .state
            .elements()
            .find(|window| SurfaceHandle::of_window(window).as_ref() == Some(&handle))
            .unwrap()
            .clone();
        assert_eq!(window.geometry().size, size.into());
        self.lp
            .inner
            .host_space_mut()
            .state
            .map_element(window.clone(), at, false);
        window
    }

    fn scale(&mut self, scales: &[(&str, u32)]) -> (bool, Vec<(String, u32)>) {
        let scales: BTreeMap<_, _> = scales.iter().map(|(n, p)| (n.to_string(), *p)).collect();
        // The registry the clients' windows live in.
        std::mem::swap(
            &mut self.lp.inner.comp.registry,
            &mut self.h.wire.inner.comp.registry,
        );
        let result = output_scale::apply(&mut self.lp, scales);
        std::mem::swap(
            &mut self.lp.inner.comp.registry,
            &mut self.h.wire.inner.comp.registry,
        );
        result
    }

    fn at(&self, window: &Window) -> (i32, i32) {
        let at = self
            .lp
            .inner
            .host_space()
            .state
            .element_location(window)
            .unwrap();
        (at.x, at.y)
    }

    fn geometry(&self, output: &Output) -> Rectangle<i32, Logical> {
        self.lp
            .inner
            .host_space()
            .state
            .output_geometry(output)
            .unwrap()
    }

    fn put(&mut self, window: &Window, at: (i32, i32)) {
        self.lp
            .inner
            .host_space_mut()
            .state
            .relocate_element(window, at);
    }

    fn pointer(&self) -> Point<f64, Logical> {
        let pointer = self.lp.state.seat.seat.get_pointer().unwrap();
        pointer.current_location()
    }

    /// A 340x200 client window whose xdg window geometry starts at `x` in its
    /// surface tree (a subsurface carries the tree out that far), placed at
    /// `at` in the loop's Space.
    fn window_with_geometry_at(&mut self, x: i32, at: (i32, i32)) -> Window {
        let surface = self.h.client.create_surface();
        let (xdg, _toplevel) = self.h.client.toplevel(&surface);
        self.h.client.commit(&surface);
        self.h.roundtrip();
        let child = self.h.client.create_surface();
        let subsurface = self.h.client.subsurface(&child, &surface);
        subsurface.set_position(x, 0);
        self.h.client.attach(&child, 340, 200);
        xdg.set_window_geometry(x, 0, 340, 200);
        self.h.client.attach(&surface, 340, 200);
        self.h.roundtrip();
        self.h.tick_frame();
        let window = self.harness_window(&self.h.handle_of(&surface));
        assert_eq!(
            window.geometry(),
            Rectangle::new((x, 0).into(), (340, 200).into())
        );
        self.lp
            .inner
            .host_space_mut()
            .state
            .map_element(window.clone(), at, false);
        window
    }

    /// The harness's window for a client surface.
    fn harness_window(&self, handle: &SurfaceHandle) -> Window {
        self.h
            .wire
            .inner
            .space
            .state
            .elements()
            .find(|window| SurfaceHandle::of_window(window).as_ref() == Some(handle))
            .unwrap()
            .clone()
    }
}

impl Desk {
    fn add_right(&mut self) -> Output {
        let x = self.geometry(&self.output).size.w;
        self.add_at("right", x)
    }

    fn add_at(&mut self, name: &str, x: i32) -> Output {
        let panel = output(name, 100, Transform::Normal);
        self.lp.inner.map_output_everywhere(&panel, (x, 0).into());
        policy_host::control::refresh_usable(&mut self.lp);
        panel
    }

    fn unplug(&mut self, output: &Output) {
        self.lp.inner.unmap_output_everywhere(output);
        policy_host::control::refresh_usable(&mut self.lp);
    }

    fn display_off(&mut self, off: bool) {
        use drivers::lid::base::DISPLAY_OFF_MUT;
        *self.lp.inner.kernel.get_mut(&DISPLAY_OFF_MUT) = off;
    }

    fn pinned(&mut self) {
        std::mem::swap(
            &mut self.lp.inner.comp.registry,
            &mut self.h.wire.inner.comp.registry,
        );
        self.reserve("top", 0);
    }

    fn reserve(&mut self, edge: &str, px: i32) -> bool {
        let mut reserved = Reserved::default();
        reserved.add(edge, px as f32);
        self.lp.inner.comp.reserved.insert("left".into(), reserved);
        policy_host::control::refresh_usable(&mut self.lp).windows
    }
}

fn dock_twice(percent: u32) {
    use world::camera::transform::translate::slot;

    let mut desk = Desk::new(percent, Transform::Normal);
    let window = desk.window((300, 4), (420, 560));
    desk.pinned();
    for (top, moved) in [(40, true), (0, false), (40, false)] {
        let changed = desk.reserve("top", top);
        assert_eq!(
            slot::rect(&desk.lp.inner.host_space().state, &window),
            Some(Rectangle::new((300, 40).into(), (420, 560).into()))
        );
        assert_eq!(changed, moved);
    }
}

#[test]
fn docked_bar_moves_a_float_once() {
    dock_twice(100);
}

#[test]
fn docked_bar_moves_a_float_once_at_fractional_scale() {
    dock_twice(150);
}

#[test]
fn docked_bar_keeps_the_stacking_order() {
    let mut desk = Desk::new(100, Transform::Normal);
    let below = desk.window((300, 4), (420, 560));
    let above = desk.window((400, 200), (420, 560));
    desk.pinned();
    assert!(desk.reserve("top", 40));
    assert_eq!(desk.at(&below), (300, 40));
    let space = &desk.lp.inner.host_space().state;
    let order: Vec<_> = space.elements().cloned().collect();
    assert!(order == [below, above]);
}

#[test]
fn docked_bar_only_moves_a_newly_covered_title_axis() {
    let mut desk = Desk::new(100, Transform::Normal);
    let low = desk.window((44, 2100), (340, 200));
    let left = desk.window((-80, 4), (340, 200));
    let high = desk.window((100, -8), (340, 200));
    desk.pinned();
    assert!(!desk.reserve("bottom", 40));
    assert!(!desk.reserve("left", 40));
    assert_eq!(desk.at(&low), (44, 2100));
    assert_eq!(desk.at(&left), (-80, 4));
    desk.reserve("top", 40);
    assert_eq!(desk.at(&high), (100, -8));
    assert_eq!(desk.at(&left), (-80, 40));
    desk.reserve("left", 50);
    assert_eq!(desk.at(&low), (50, 2100));
    assert_eq!(desk.at(&left), (-80, 40));
}

#[test]
fn docked_bar_spares_other_outputs_fullscreen_and_pointer_grabs() {
    for edges in [0, 10] {
        let mut desk = Desk::new(100, Transform::Normal);
        desk.add_right();
        let other = desk.window((4000, 4), (340, 200));
        let full = desk.window((0, 0), (3840, 2160));
        full.set_fullscreen(Some(WindowFullscreen {
            restore_loc: (100, 100).into(),
            restore_size: (340, 200).into(),
            usable: None,
        }));
        let grabbed = desk.window((100, 4), (340, 200));
        let free = desk.window((600, 4), (340, 200));
        desk.pinned();
        desk.lp.inner.comp.apply(SurfaceEvent::Interactive {
            handle: SurfaceHandle::of_window(&grabbed).unwrap(),
            op: InteractiveOp::Begin {
                edges,
                pointer: (110.0, 10.0).into(),
                source: InteractiveSource::Client,
            },
        });
        assert_eq!(desk.lp.inner.comp.interactive.unwrap().edges, edges);
        desk.reserve("top", 40);
        assert_eq!(desk.at(&other), (4000, 4));
        assert_eq!(desk.at(&full), (0, 0));
        assert_eq!(desk.at(&grabbed), (100, 4));
        assert_eq!(desk.at(&free), (600, 40));
        desk.lp.inner.comp.apply(SurfaceEvent::Interactive {
            handle: SurfaceHandle::of_window(&grabbed).unwrap(),
            op: InteractiveOp::End,
        });
        policy_host::control::apply_interactive(&mut desk.lp);
        policy_host::control::refresh_usable(&mut desk.lp);
        assert_eq!(desk.at(&grabbed), (100, 40));
    }
}

#[test]
fn docked_bar_leaves_minimised_floats_in_place_until_they_return() {
    let mut desk = Desk::new(100, Transform::Normal);
    let mini = desk.window((-80, 4), (340, 200));
    let away = desk.window((500, 4), (340, 200));
    desk.pinned();
    let registry = &mut desk.lp.inner.comp.registry;
    let id = |w| {
        registry
            .id_for_handle(&SurfaceHandle::of_window(w).unwrap())
            .unwrap()
    };
    let (a, b) = (id(&mini), id(&away));
    registry.set_minimized(a, true).unwrap();
    registry.set_workspace(b, 2).unwrap();
    desk.reserve("top", 40);
    assert_eq!(desk.at(&mini), (-80, 4));
    let registry = &mut desk.lp.inner.comp.registry;
    registry.set_minimized(a, false).unwrap();
    registry.set_workspace(b, 1).unwrap();
    policy_host::control::refresh_usable(&mut desk.lp);
    assert_eq!(desk.at(&mini), (-80, 40));
    assert_eq!(desk.at(&away), (500, 40));
}

#[test]
fn docked_bar_still_waits_for_a_float_that_was_fullscreen_while_minimised() {
    for returns_fullscreen in [false, true] {
        fullscreen_while_minimised(returns_fullscreen);
    }
}

fn fullscreen_while_minimised(returns_fullscreen: bool) {
    let mut desk = Desk::new(100, Transform::Normal);
    let window = desk.window((500, 4), (340, 200));
    desk.pinned();
    let registry = &mut desk.lp.inner.comp.registry;
    let handle = SurfaceHandle::of_window(&window).unwrap();
    let id = registry.id_for_handle(&handle).unwrap();
    registry.set_minimized(id, true).unwrap();
    desk.reserve("top", 40);
    window.set_fullscreen(Some(WindowFullscreen {
        restore_loc: (500, 4).into(),
        restore_size: (340, 200).into(),
        usable: None,
    }));
    desk.reserve("top", 44);
    if !returns_fullscreen {
        window.set_fullscreen(None);
    }
    let registry = &mut desk.lp.inner.comp.registry;
    registry.set_minimized(id, false).unwrap();
    policy_host::control::refresh_usable(&mut desk.lp);
    if returns_fullscreen {
        assert_eq!(desk.at(&window), (500, 4));
        window.set_fullscreen(None);
        policy_host::control::refresh_usable(&mut desk.lp);
    }
    assert_eq!(desk.at(&window), (500, 44));
}

/// Full screen through the compositor's own path, on the output the window is
/// on: the restore record is the one `fullscreen_set` writes, never a
/// hand-made one.
fn fullscreen(desk: &mut Desk, window: &Window, on: bool) -> bool {
    use world::window::interface::draw::fullscreen::fullscreen_set_in_space;

    let space = &desk.lp.inner.host_space().state;
    let output = world::comp::geometry::window_output(space, window).unwrap();
    let target = space.output_geometry(&output).unwrap();
    let (comp, space) = desk.lp.inner.comp_space_mut();
    fullscreen_set_in_space(
        comp,
        space,
        window,
        on,
        on.then_some((target.loc, target.size)),
        false,
    )
}

fn rect(desk: &Desk, window: &Window) -> Option<Rectangle<i32, Logical>> {
    use world::camera::transform::translate::slot;

    slot::rect(&desk.lp.inner.host_space().state, window)
}

/// The place a window is expected at: content `at`, of `size`.
fn place(at: (i32, i32), size: (i32, i32)) -> Option<Rectangle<i32, Logical>> {
    Some(Rectangle::new(at.into(), size.into()))
}

fn set_minimized(desk: &mut Desk, window: &Window, minimized: bool) {
    let registry = &mut desk.lp.inner.comp.registry;
    let handle = SurfaceHandle::of_window(window).unwrap();
    let id = registry.id_for_handle(&handle).unwrap();
    registry.set_minimized(id, minimized).unwrap();
}

/// A float at y=4 goes full screen, the top bar docks, and the window floats
/// again: its title bar is clear of the bar and its size is its own.
fn leaves_full_screen_after_the_bar_docked(minimised: bool) {
    let mut desk = Desk::new(100, Transform::Normal);
    let window = desk.window((500, 4), (340, 200));
    desk.pinned();
    assert!(fullscreen(&mut desk, &window, true));
    assert_eq!(desk.at(&window), (0, 0));
    if minimised {
        set_minimized(&mut desk, &window, true);
    }
    // The dock itself touches nothing: a full-screen window owns its slot.
    assert!(!desk.reserve("top", 40));
    assert_eq!(desk.at(&window), (0, 0));
    if minimised {
        set_minimized(&mut desk, &window, false);
    }
    assert!(fullscreen(&mut desk, &window, false));
    assert_eq!(
        rect(&desk, &window),
        place((500, 40), (340, 200)),
        "minimised = {minimised}"
    );
}

#[test]
fn a_window_that_leaves_full_screen_after_the_bar_docked_comes_back_clear() {
    leaves_full_screen_after_the_bar_docked(false);
}

#[test]
fn a_minimised_window_that_leaves_full_screen_after_the_bar_docked_comes_back_clear() {
    leaves_full_screen_after_the_bar_docked(true);
}

#[test]
fn a_maximised_or_tiled_window_that_floats_again_after_the_bar_docked_comes_back_clear() {
    use world::comp::{Placement, TileSlot, geometry};

    for tiled in [false, true] {
        let mut desk = Desk::new(100, Transform::Normal);
        let window = desk.window((500, 4), (340, 200));
        desk.pinned();
        let (comp, space) = desk.lp.inner.comp_space_mut();
        let handle = SurfaceHandle::of_window(&window).unwrap();
        let id = comp.registry.id_for_handle(&handle).unwrap();
        if tiled {
            geometry::set_placement(
                comp,
                space,
                id,
                &window,
                Placement::Tiled {
                    output: "left".into(),
                    slot: TileSlot::Left,
                },
            );
        } else {
            geometry::set_maximized(comp, space, id, &window, true);
        }
        assert!(desk.reserve("top", 40));
        let (comp, space) = desk.lp.inner.comp_space_mut();
        geometry::set_placement(comp, space, id, &window, Placement::Floating);
        // A saved float follows the area as if the output had changed: its
        // centre keeps its place in it and it is clamped whole inside. 104 of
        // 2160 is 42 of 2120 under a 40 bar: clear of the bar, not at its
        // edge as a float is when the bar docks under it.
        assert_eq!(
            rect(&desk, &window),
            place((500, 42), (340, 200)),
            "tiled = {tiled}"
        );
    }
}

/// Maximised while full screen: the float record takes its place from the full
/// screen one, so it needs the area that place was measured in too.
#[test]
fn a_window_maximised_in_full_screen_after_the_bar_docked_floats_again_clear() {
    use world::comp::{Placement, geometry};

    let mut desk = Desk::new(100, Transform::Normal);
    let window = desk.window((500, 4), (340, 200));
    desk.pinned();
    assert!(fullscreen(&mut desk, &window, true));
    desk.reserve("top", 40);
    let handle = SurfaceHandle::of_window(&window).unwrap();
    let (comp, space) = desk.lp.inner.comp_space_mut();
    let id = comp.registry.id_for_handle(&handle).unwrap();
    geometry::set_maximized(comp, space, id, &window, true);
    assert!(fullscreen(&mut desk, &window, false));
    let (comp, space) = desk.lp.inner.comp_space_mut();
    geometry::set_placement(comp, space, id, &window, Placement::Floating);
    assert_eq!(rect(&desk, &window), place((500, 40), (340, 200)));
}

#[test]
fn a_window_that_hung_over_the_left_edge_before_full_screen_still_does_afterwards() {
    let mut desk = Desk::new(100, Transform::Normal);
    let window = desk.window((-80, 4), (340, 200));
    desk.pinned();
    assert!(fullscreen(&mut desk, &window, true));
    desk.reserve("top", 40);
    assert!(fullscreen(&mut desk, &window, false));
    // Only the covered axis moves.
    assert_eq!(rect(&desk, &window), place((-80, 40), (340, 200)));
}

#[test]
fn a_window_that_leaves_full_screen_after_the_bar_docked_and_undocked_is_where_it_was() {
    let mut desk = Desk::new(100, Transform::Normal);
    let window = desk.window((500, 4), (340, 200));
    desk.pinned();
    assert!(fullscreen(&mut desk, &window, true));
    desk.reserve("top", 40);
    desk.reserve("top", 0);
    assert!(fullscreen(&mut desk, &window, false));
    assert_eq!(rect(&desk, &window), place((500, 4), (340, 200)));
}

/// `scale` for a desk whose registry `pinned` already moved into the loop.
fn scale_pinned(desk: &mut Desk, scales: &[(&str, u32)]) -> bool {
    let scales: BTreeMap<_, _> = scales.iter().map(|(n, p)| (n.to_string(), *p)).collect();
    output_scale::apply(&mut desk.lp, scales).0
}

/// A client window whose title bar viud draws, at `at`, with the height of
/// that title bar. Make it before `pinned`: the client's own registry serves
/// the round trips.
fn titled(desk: &mut Desk, at: (i32, i32)) -> (Window, i32) {
    use smithay::reexports::wayland_protocols::xdg::decoration::zv1::server::zxdg_toplevel_decoration_v1::Mode as DecorationMode;

    decor::window::install(decor::ChromeTheme::from_source(
        decor::ChromeStyle::Win11,
        None,
    ));
    let (surface, _, _) = desk.h.mapped_toplevel(340, 200);
    let window = desk.harness_window(&desk.h.handle_of(&surface));
    desk.lp
        .inner
        .host_space_mut()
        .state
        .map_element(window.clone(), at, false);
    let toplevel = window.toplevel().unwrap();
    toplevel.with_pending_state(|state| state.decoration_mode = Some(DecorationMode::ServerSide));
    toplevel.send_configure();
    desk.h.roundtrip();
    desk.h.client.commit(&surface);
    desk.h.roundtrip();
    let extents = decor::window::placement_extents(&window).unwrap();
    (window, extents.top.ceil() as i32)
}

#[test]
fn a_window_whose_title_bar_the_bar_hides_entirely_moves_until_it_shows_again() {
    let mut desk = Desk::new(100, Transform::Normal);
    // The frame hangs 8 over the top edge: of the title bar, `top - 8` show.
    let (over, top) = titled(&mut desk, (500, 100));
    assert!(top > 8, "the title bar is {top}");
    desk.put(&over, (500, top - 8));
    // Over the left edge on purpose, its title bar below any bar here.
    let (left, _) = titled(&mut desk, (-80, 300));
    desk.pinned();
    let (small, big) = (top - 10, top + 10);
    // A bar that leaves 2 of the overhang's title bar showing: both stay.
    assert!(!desk.reserve("top", small));
    assert_eq!(desk.at(&over), (500, top - 8));
    assert_eq!(desk.at(&left), (-80, 300));
    // One that hides the last of it: the window moves until all of it shows.
    assert!(desk.reserve("top", big));
    assert_eq!(desk.at(&over), (500, big + top));
    assert_eq!(desk.at(&left), (-80, 300));

    // The same from full screen: the frame hung over the edge before it went.
    let mut desk = Desk::new(100, Transform::Normal);
    let (over, top) = titled(&mut desk, (500, 100));
    desk.put(&over, (500, top - 8));
    desk.pinned();
    assert!(fullscreen(&mut desk, &over, true));
    desk.reserve("top", top + 10);
    assert!(fullscreen(&mut desk, &over, false));
    assert_eq!(desk.at(&over), (500, 2 * top + 10));
}

#[test]
fn a_window_leaving_full_screen_after_its_output_changed_or_went_away_lands_clear() {
    // Zoomed meanwhile: as on `main`, the place is carried into the new size.
    let mut desk = Desk::new(100, Transform::Normal);
    let window = desk.window((3400, 4), (340, 200));
    desk.pinned();
    assert!(fullscreen(&mut desk, &window, true));
    desk.reserve("top", 40);
    assert!(scale_pinned(&mut desk, &[("left", 250)]));
    let record = window.fullscreen().unwrap();
    assert_eq!(record.restore_loc, (1536 - 340, 4).into());
    assert!(fullscreen(&mut desk, &window, false));
    assert_eq!(rect(&desk, &window), place((1536 - 340, 40), (340, 200)));

    // Gone meanwhile: as on `main`, the place follows the window to the
    // output that is left.
    let mut desk = Desk::new(100, Transform::Normal);
    let right = desk.add_right();
    let window = desk.window((4040, 4), (340, 200));
    desk.pinned();
    assert!(fullscreen(&mut desk, &window, true));
    assert_eq!(desk.at(&window), (3840, 0));
    desk.reserve("top", 40);
    desk.unplug(&right);
    let record = window.fullscreen().unwrap();
    assert_eq!(record.restore_loc, (200, 4).into());
    assert!(fullscreen(&mut desk, &window, false));
    assert_eq!(rect(&desk, &window), place((200, 40), (340, 200)));
}

#[test]
fn monitor_loss_carries_floats_and_clamps_only_unreachable_axes() {
    let mut desk = Desk::new(200, Transform::Normal);
    let right = desk.add_right();
    let fits = desk.window((2120, 120), (340, 200));
    let far = desk.window((5320, 150), (340, 200));
    desk.unplug(&right);
    assert_eq!(desk.at(&fits), (200, 120));
    assert_eq!(desk.at(&far), (1920 - 340, 150));
}

#[test]
fn monitor_loss_returns_only_untouched_windows() {
    let mut desk = Desk::new(100, Transform::Normal);
    let right = desk.add_right();
    let still = desk.window((4040, 120), (340, 200));
    let moved = desk.window((4140, 240), (340, 200));
    desk.unplug(&right);
    assert_eq!(desk.at(&still), (200, 120));
    assert_eq!(desk.at(&moved), (300, 240));
    desk.put(&moved, (500, 400));
    desk.add_right();
    assert_eq!(desk.at(&still), (4040, 120));
    assert_eq!(desk.at(&moved), (500, 400));
    assert!(!desk.lp.inner.output_scales.remembers(moved.uuid().unwrap()));
}

#[test]
fn monitor_loss_keeps_the_original_place_through_zoom() {
    let mut desk = Desk::new(100, Transform::Normal);
    let right = desk.add_right();
    let window = desk.window((7240, 120), (340, 200));
    desk.unplug(&right);
    desk.scale(&[("left", 200)]);
    assert_eq!(desk.at(&window), (1580, 120));
    desk.add_right();
    assert_eq!(desk.at(&window), (1920 + 3400, 120));
}

#[test]
fn monitor_loss_under_lock_moves_hidden_windows_without_revealing_them() {
    let mut desk = Desk::new(100, Transform::Normal);
    let right = desk.add_right();
    let hidden = desk.window((4040, 120), (340, 200));
    let minimised = desk.window((4140, 240), (340, 200));
    let away = desk.window((4240, 360), (340, 200));
    let _lock = desk.h.client.lock_session();
    desk.h.pump();
    std::mem::swap(
        &mut desk.lp.state.session_lock,
        &mut desk.h.wire.state.session_lock,
    );
    std::mem::swap(
        &mut desk.lp.inner.comp.registry,
        &mut desk.h.wire.inner.comp.registry,
    );
    let comp = &mut desk.lp.inner.comp;
    let id = |w| {
        comp.registry
            .id_for_handle(&SurfaceHandle::of_window(w).unwrap())
            .unwrap()
    };
    let ids = [id(&hidden), id(&minimised), id(&away)];
    let mut visual = comp.visual(ids[0]);
    visual.visible = false;
    let generation = comp.registry.get(ids[0]).unwrap().generation();
    comp.visuals.insert(ids[0], (generation, visual));
    comp.registry.set_minimized(ids[1], true).unwrap();
    comp.registry.set_workspace(ids[2], 2).unwrap();
    assert!(ids.iter().all(|id| comp.hidden_id(*id)));
    desk.unplug(&right);
    assert!(world::comp::session_lock::active(&desk.lp));
    assert!(desk.lp.inner.comp.focused().is_none());
    assert!(ids.iter().all(|id| desk.lp.inner.comp.hidden_id(*id)));
    assert_eq!(desk.at(&hidden), (200, 120));
    assert_eq!(desk.at(&minimised), (300, 240));
    assert_eq!(desk.at(&away), (400, 360));
}

#[test]
fn monitor_loss_leaves_a_reachable_straddling_frame_alone() {
    let mut desk = Desk::new(100, Transform::Normal);
    let right = desk.add_right();
    let window = desk.window((3760, 120), (340, 200));
    desk.unplug(&right);
    assert_eq!(desk.at(&window), (3760, 120));
    desk.add_right();
    assert_eq!(desk.at(&window), (3760, 120));
}

#[test]
fn monitor_loss_with_no_survivors_waits_for_a_destination() {
    let mut desk = Desk::new(100, Transform::Normal);
    let right = desk.add_right();
    let a = desk.window((300, 120), (340, 200));
    let b = desk.window((4040, 240), (340, 200));
    desk.lp.inner.unmap_output_everywhere(&right);
    desk.unplug(&desk.output.clone());
    assert_eq!(desk.at(&a), (300, 120));
    assert_eq!(desk.at(&b), (4040, 240));
    desk.lp
        .inner
        .map_output_everywhere(&desk.output, (0, 0).into());
    policy_host::control::refresh_usable(&mut desk.lp);
    assert_eq!(desk.at(&a), (300, 120));
    assert_eq!(desk.at(&b), (200, 240));
    desk.add_right();
    assert_eq!(desk.at(&b), (4040, 240));
}

#[test]
fn monitor_loss_keeps_constrained_restore_behaviour() {
    check_constrained_restore(false);
}

#[test]
fn monitor_loss_defers_only_floats_until_display_on() {
    check_constrained_restore(true);
}

fn check_constrained_restore(dark: bool) {
    use world::comp::{Placement, TileSlot, geometry};

    let mut desk = Desk::new(100, Transform::Normal);
    let right = desk.add_right();
    let tile = desk.window((4040, 120), (340, 200));
    let max = desk.window((4140, 240), (340, 200));
    let float = desk.window((4240, 360), (340, 200));
    std::mem::swap(
        &mut desk.lp.inner.comp.registry,
        &mut desk.h.wire.inner.comp.registry,
    );
    let (comp, space) = desk.lp.inner.comp_space_mut();
    let id = |w| {
        comp.registry
            .id_for_handle(&SurfaceHandle::of_window(w).unwrap())
            .unwrap()
    };
    let (t, m) = (id(&tile), id(&max));
    geometry::set_placement(
        comp,
        space,
        t,
        &tile,
        Placement::Tiled {
            output: right.name(),
            slot: TileSlot::Left,
        },
    );
    geometry::set_maximized(comp, space, m, &max, true);
    assert!(comp.placement(t).constrained());
    assert!(comp.placement(m).maximized());
    desk.display_off(dark);
    desk.unplug(&right);
    if dark {
        assert_eq!(desk.at(&float), (4240, 360));
    }
    assert!(desk.lp.inner.comp.usable.contains_key("left"));
    assert!(!desk.lp.inner.comp.usable.contains_key("right"));
    assert_eq!(desk.lp.inner.comp.placement(t), Placement::Floating);
    assert_eq!(desk.lp.inner.comp.placement(m), Placement::Floating);
    assert_eq!(desk.at(&tile).0, 200);
    assert_eq!(desk.at(&max).0, 300);
    if dark {
        desk.display_off(false);
        policy_host::control::refresh_usable(&mut desk.lp);
        assert_eq!(desk.at(&float), (400, 360));
        assert_eq!(desk.at(&tile).0, 200);
        assert_eq!(desk.at(&max).0, 300);
    }
}

#[test]
fn monitor_loss_empty_layout_clears_usable_areas() {
    let mut desk = Desk::new(100, Transform::Normal);
    policy_host::control::refresh_usable(&mut desk.lp);
    assert!(desk.lp.inner.comp.usable.contains_key("left"));
    desk.unplug(&desk.output.clone());
    assert!(desk.lp.inner.comp.usable.is_empty());
}

#[test]
fn monitor_loss_smaller_mode_at_same_origin() {
    let mut desk = Desk::new(100, Transform::Normal);
    let window = desk.window((3400, 120), (340, 200));
    let full = desk.window((0, 0), (3840, 2160));
    full.set_fullscreen(Some(WindowFullscreen {
        restore_loc: (3400, 240).into(),
        restore_size: (340, 200).into(),
        usable: None,
    }));
    std::mem::swap(
        &mut desk.lp.inner.comp.registry,
        &mut desk.h.wire.inner.comp.registry,
    );
    desk.unplug(&desk.output.clone());
    let smaller = output("left", 100, Transform::Normal);
    smaller.change_current_state(
        Some(Mode {
            size: (1920, 1080).into(),
            refresh: 60_000,
        }),
        None,
        None,
        None,
    );
    desk.lp.inner.map_output_everywhere(&smaller, (0, 0).into());
    policy_host::control::refresh_usable(&mut desk.lp);
    assert_eq!(desk.at(&window), (1580, 120));
    assert_eq!(full.fullscreen().unwrap().restore_loc, (1580, 240).into());
    assert_eq!(
        world::camera::transform::translate::slot::decided_size(&full),
        Some((1920, 1080).into())
    );
}

#[test]
fn monitor_loss_higher_zoom_at_same_origin() {
    let mut desk = Desk::new(100, Transform::Normal);
    let window = desk.window((3400, 120), (340, 200));
    desk.unplug(&desk.output.clone());
    let zoomed = output("left", 200, Transform::Normal);
    desk.lp.inner.map_output_everywhere(&zoomed, (0, 0).into());
    policy_host::control::refresh_usable(&mut desk.lp);
    assert_eq!(desk.at(&window), (1580, 120));
}

#[test]
fn monitor_loss_smaller_usable_area_at_same_origin() {
    let mut desk = Desk::new(100, Transform::Normal);
    let window = desk.window((400, 2040), (340, 200));
    desk.unplug(&desk.output.clone());
    desk.lp.inner.comp.reserved.get_mut("left").unwrap().bottom = 200;
    desk.lp
        .inner
        .map_output_everywhere(&desk.output, (0, 0).into());
    policy_host::control::refresh_usable(&mut desk.lp);
    assert_eq!(desk.at(&window), (400, 1760));
}

#[test]
fn monitor_loss_two_changes_while_dark_use_current_window_positions() {
    let mut desk = Desk::new(100, Transform::Normal);
    let right = desk.add_right();
    let still = desk.window((4040, 120), (340, 200));
    let moved = desk.window((4140, 240), (340, 200));
    let safe = desk.window((4240, 360), (340, 200));
    desk.display_off(true);
    desk.lp.inner.unmap_output_everywhere(&right);
    let extra = output("extra", 100, Transform::Normal);
    desk.lp
        .inner
        .map_output_everywhere(&extra, (7680, 0).into());
    policy_host::control::refresh_usable(&mut desk.lp);
    desk.put(&moved, (8180, 240));
    desk.put(&safe, (700, 360));
    desk.unplug(&extra);
    assert_eq!(desk.at(&still), (4040, 120));
    assert_eq!(desk.at(&moved), (8180, 240));
    desk.display_off(false);
    policy_host::control::refresh_usable(&mut desk.lp);
    assert_eq!(desk.at(&still), (200, 120));
    assert_eq!(desk.at(&safe), (700, 360));
    assert_eq!(desk.at(&moved), (500, 240));
    desk.add_right();
    assert_eq!(desk.at(&still), (4040, 120));
    assert_eq!(desk.at(&moved), (500, 240));
    assert_eq!(desk.at(&safe), (700, 360));
}

#[test]
fn monitor_loss_dark_zoom_carries_a_window_only_once() {
    let mut desk = Desk::new(100, Transform::Normal);
    let right = desk.add_right();
    let extra = desk.add_at("extra", 7680);
    let window = desk.window((4040, 120), (340, 200));
    desk.display_off(true);
    desk.unplug(&extra);
    assert!(desk.scale(&[("left", 200)]).0);
    assert_eq!(desk.geometry(&right).loc.x, 1920);
    assert_eq!(desk.at(&window), (2120, 120));
    desk.display_off(false);
    policy_host::control::refresh_usable(&mut desk.lp);
    assert_eq!(desk.at(&window), (2120, 120));
}

#[test]
fn monitor_loss_dark_zoom_preserves_a_trip_home_from_a_moving_output() {
    let mut desk = Desk::new(100, Transform::Normal);
    // The first output by name receives the window when home goes away.
    let aux = desk.add_at("aux", 3840);
    let home = desk.add_at("home", 7680);
    let extra = desk.add_at("extra", 11520);
    let window = desk.window((7980, 120), (340, 200));
    desk.unplug(&home);
    assert_eq!(desk.at(&window), (4140, 120));
    desk.display_off(true);
    desk.unplug(&extra);
    assert!(desk.scale(&[("left", 200)]).0);
    assert_eq!(desk.geometry(&aux).loc.x, 1920);
    assert_eq!(desk.at(&window), (2220, 120));
    desk.add_at("home", 5760);
    desk.display_off(false);
    policy_host::control::refresh_usable(&mut desk.lp);
    assert_eq!(desk.at(&window), (6060, 120));
}

#[test]
fn monitor_loss_dark_zoom_keeps_the_removed_output_as_home() {
    let mut desk = Desk::new(100, Transform::Normal);
    let right = desk.add_right();
    let window = desk.window((4040, 120), (340, 200));
    desk.display_off(true);
    desk.unplug(&right);
    assert!(!desk.scale(&[("left", 100)]).0);
    assert_eq!(desk.at(&window), (4040, 120));
    assert!(desk.scale(&[("left", 200)]).0);
    desk.display_off(false);
    policy_host::control::refresh_usable(&mut desk.lp);
    assert_eq!(desk.at(&window), (200, 120));
    desk.add_right();
    assert_eq!(desk.at(&window), (2120, 120));
}

#[test]
fn monitor_loss_growing_survivor_respects_the_old_boundary() {
    let mut desk = Desk::new(200, Transform::Normal);
    let right = desk.add_right();
    let window = desk.window((2120, 120), (340, 200));
    let across = desk.window((1840, 240), (340, 200));
    desk.lp.inner.unmap_output_everywhere(&right);
    // The same pass doubles the survivor's width over both windows.
    desk.output
        .change_current_state(None, None, Some(Scale::Integer(1)), None);
    policy_host::control::refresh_usable(&mut desk.lp);
    assert_eq!(desk.at(&across), (1840, 240));
    desk.add_right();
    assert_eq!(desk.at(&window), (4040, 120));
    assert_eq!(desk.at(&across), (1840, 240));
}

#[test]
fn monitor_loss_growing_home_clears_its_own_rescue() {
    let mut desk = Desk::new(100, Transform::Normal);
    let window = desk.window((3400, 120), (340, 200));
    desk.unplug(&desk.output.clone());
    let small = output("left", 200, Transform::Normal);
    desk.lp.inner.map_output_everywhere(&small, (0, 0).into());
    policy_host::control::refresh_usable(&mut desk.lp);
    assert_eq!(desk.at(&window), (1580, 120));
    desk.unplug(&small);
    desk.lp
        .inner
        .map_output_everywhere(&desk.output, (0, 0).into());
    policy_host::control::refresh_usable(&mut desk.lp);
    assert_eq!(desk.at(&window), (3400, 120));
    assert!(
        !desk
            .lp
            .inner
            .output_scales
            .remembers(window.uuid().unwrap())
    );
}

#[test]
fn monitor_loss_intersection_at_i32_limits() {
    let mut desk = Desk::new(100, Transform::Normal);
    let right = output("right", 100, Transform::Normal);
    desk.lp
        .inner
        .map_output_everywhere(&right, (i32::MAX - 3840, 0).into());
    let y = i32::MIN + 4000;
    let window = desk.window((i32::MAX - 20, y), (340, 200));
    let huge = (i32::MAX, i32::MAX).into();
    world::camera::transform::translate::slot::set_expected_size(&window, huge);
    desk.unplug(&right);
    // Only 20 pixels of width show. The height still spans the entire output.
    assert_eq!(desk.at(&window), (0, y));
}

#[test]
fn monitor_loss_makes_fullscreen_restore_reachable() {
    let mut desk = Desk::new(100, Transform::Normal);
    let right = desk.add_right();
    let window = desk.window((3840, 0), (3840, 2160));
    window.set_fullscreen(Some(WindowFullscreen {
        restore_loc: (4040, 120).into(),
        restore_size: (340, 200).into(),
        usable: None,
    }));
    std::mem::swap(
        &mut desk.lp.inner.comp.registry,
        &mut desk.h.wire.inner.comp.registry,
    );
    desk.unplug(&right);
    let restore = window.fullscreen().unwrap();
    assert_eq!(restore.restore_size, (340, 200).into());
    assert_eq!(restore.restore_loc, (200, 120).into());
    assert_eq!(desk.at(&window), (0, 0));
}

#[test]
fn offscreen_trickle_candidates() {
    use frames::draw::present::callbacks::trickle_targets;
    use world::window::draw::{occlude, thumbnail};

    let mut desk = Desk::new(100, Transform::Normal);
    let right = output("right", 100, Transform::Normal);
    desk.lp
        .inner
        .map_output_everywhere(&right, (3840, 0).into());
    let mut waiting = |x| {
        let (surface, _, _) = desk.h.mapped_toplevel(100, 100);
        let window = desk.harness_window(&desk.h.handle_of(&surface));
        desk.lp
            .inner
            .host_space_mut()
            .state
            .map_element(window.clone(), (x, 10), false);
        desk.h.client.request_frame(&surface);
        desk.h.pump();
        window
    };
    let visible = waiting(0);
    let covered = waiting(100);
    let hidden = waiting(200);
    let both = waiting(300);
    let edge = waiting(7679);
    let off = waiting(7680);
    let preview = waiting(-500);
    let _idle = desk.window((8000, 0), (100, 100));
    std::mem::swap(
        &mut desk.lp.inner.comp.registry,
        &mut desk.h.wire.inner.comp.registry,
    );
    let registry = &mut desk.lp.inner.comp.registry;
    for window in [&hidden, &both] {
        let handle = SurfaceHandle::of_window(window).unwrap();
        let id = registry.id_for_handle(&handle).unwrap();
        registry.set_minimized(id, true).unwrap();
    }
    // A stale covered vote and a policy hide must still produce one target.
    occlude::record::record(
        "left",
        None,
        &occlude::Visible {
            drawn: vec![visible.clone()],
            on_pane: vec![visible, covered.clone(), both.clone()],
            ..Default::default()
        },
        desk.lp
            .inner
            .host_space()
            .state
            .elements()
            .filter_map(Window::uuid),
    );
    thumbnail::captured(&preview);
    let targets = trickle_targets(&desk.lp);
    for (kind, window) in [
        ("covered", covered),
        ("hidden", hidden),
        ("covered and hidden", both),
        ("off screen", off),
    ] {
        let count = targets.iter().filter(|(w, _)| w == &window).count();
        assert_eq!(count, 1, "{kind}");
    }
    assert_eq!(targets.len(), 4);
    assert!(!targets.iter().any(|(w, _)| w == &edge));

    let _lock = desk.h.client.lock_session();
    desk.h.pump();
    std::mem::swap(
        &mut desk.lp.state.session_lock,
        &mut desk.h.wire.state.session_lock,
    );
    assert!(world::comp::session_lock::active(&desk.lp));
    assert!(trickle_targets(&desk.lp).is_empty());
}

#[test]
fn offscreen_window_answers_frames_and_close_after_unplug() {
    use comp_model::{reply::ControlReply, request::WindowOp};
    use frames::draw::present::callbacks;
    use std::time::{Duration, Instant};
    use world::window::draw::occlude;

    let mut desk = Desk::new(100, Transform::Normal);
    let right = output("right", 100, Transform::Normal);
    desk.lp
        .inner
        .map_output_everywhere(&right, (3840, 0).into());
    let (surface, xdg, toplevel) = desk.h.mapped_toplevel(320, 200);
    let handle = desk.h.handle_of(&surface);
    let window = desk.harness_window(&handle);
    let record = desk.h.record(&handle).unwrap();
    let close = WindowOp::Close {
        id: record.id().0,
        generation: record.generation(),
    };
    desk.lp
        .inner
        .host_space_mut()
        .state
        .map_element(window.clone(), (4000, 100), false);
    // A disconnected output never replaces its last draw vote.
    occlude::record::record(
        "right",
        None,
        &occlude::Visible {
            drawn: vec![window.clone()],
            on_pane: vec![window.clone()],
            ..Default::default()
        },
        [window.uuid().unwrap()],
    );
    desk.lp.inner.unmap_output_everywhere(&right);
    assert_eq!(desk.at(&window), (4000, 100));
    assert_eq!(desk.geometry(&desk.output).size.w, 3840);

    // No damage or redraw. The client's UI only acts on a frame boundary.
    for frame in 1..=2 {
        let start = Instant::now();
        desk.h.client.request_frame(&surface);
        desk.h.pump();
        std::mem::swap(
            &mut desk.lp.inner.comp.registry,
            &mut desk.h.wire.inner.comp.registry,
        );
        callbacks::trickle(&desk.lp);
        if frame == 2 {
            let reply = policy_host::control::window(&mut desk.lp, &close);
            assert!(matches!(reply, Some(ControlReply::Body(_))));
        }
        // Only a hang guard: a loaded machine may answer late, never early.
        let until = start + Duration::from_secs(4);
        while desk.h.client.state.frame_callbacks < frame {
            let now = Instant::now();
            assert!(now < until, "offscreen frame {frame} never arrived");
            desk._event_loop
                .dispatch(Some(until - now), &mut desk.lp)
                .unwrap();
            desk.h.client.read();
        }
        std::mem::swap(
            &mut desk.lp.inner.comp.registry,
            &mut desk.h.wire.inner.comp.registry,
        );
        assert!(start.elapsed() >= Duration::from_secs(1));
        assert_eq!(desk.h.client.state.frame_callbacks, frame);
    }
    assert_eq!(
        desk.h.client.state.close_requests,
        [testkit::client::protocol_id(&toplevel)]
    );
    toplevel.destroy();
    xdg.destroy();
    surface.destroy();
    desk.h.pump();
    assert!(desk.h.record(&handle).is_none());
}

#[test]
fn floating_windows_out_of_reach_come_back_and_return_when_untouched() {
    for (percent, width, height) in [
        (175, 2195, 1235),
        (225, 1707, 960),
        (250, 1536, 864),
        (275, 1397, 786),
    ] {
        let mut desk = Desk::new(100, Transform::Normal);
        let (w, h) = (340, 200);
        let far = desk.window((3400, 1900), (w, h));
        let right = desk.window((width + 24, 40), (w, h));
        let low = desk.window((50, height - DOCK - 10), (w, h));
        let untouched = desk.window((10, 20), (w, h));
        // Enough of it shows to take hold of, so it stays.
        let partly = desk.window((width - 100, 300), (w, h));
        let minimized = desk.window((3000, 100), (w, h));
        let id = desk
            .h
            .comp()
            .registry
            .id_for_handle(&SurfaceHandle::of_window(&minimized).unwrap())
            .unwrap();
        desk.lp.inner.comp.note_minimized(id, true);
        let first: Vec<_> = [&far, &right, &low, &untouched, &partly, &minimized]
            .map(|window| desk.at(window))
            .into();

        assert!(desk.scale(&[("left", percent)]).0);
        assert_eq!(
            desk.geometry(&desk.output).size,
            (width, height).into(),
            "at {percent}%"
        );
        let (end_x, end_y) = (width - w, height - DOCK - h);
        assert_eq!(desk.at(&far), (end_x, end_y), "at {percent}%");
        assert_eq!(desk.at(&right), (end_x, 40), "at {percent}%");
        assert_eq!(desk.at(&low), (50, end_y), "at {percent}%");
        assert_eq!(desk.at(&untouched), first[3], "at {percent}%");
        assert_eq!(desk.at(&partly), first[4], "at {percent}%");
        assert_eq!(desk.at(&minimized), (end_x, 100), "at {percent}%");

        // Through a second stop, and one window moved by a person on the way.
        desk.scale(&[("left", 300)]);
        assert_eq!(desk.at(&far), (1280 - w, 720 - DOCK - h));
        desk.put(&right, (60, 70));
        desk.scale(&[]);
        assert_eq!(desk.at(&right), (60, 70), "a moved window stays");
        for (window, at) in [&far, &low, &untouched, &partly, &minimized]
            .into_iter()
            .zip([first[0], first[2], first[3], first[4], first[5]])
        {
            assert_eq!(desk.at(window), at, "back from {percent}%");
        }
    }
}

#[test]
fn a_fullscreen_window_covers_the_new_size_and_leaves_to_a_reachable_place() {
    for (percent, size) in [(175, (2195, 1235)), (225, (1707, 960)), (275, (1397, 786))] {
        let mut desk = Desk::new(100, Transform::Normal);
        let window = desk.window((0, 0), (3840, 2160));
        window.set_fullscreen(Some(WindowFullscreen {
            restore_loc: (3400, 100).into(),
            restore_size: (340, 200).into(),
            usable: None,
        }));
        desk.scale(&[("left", percent)]);
        assert_eq!(desk.at(&window), (0, 0));
        assert_eq!(
            world::camera::transform::translate::slot::decided_size(&window),
            Some(size.into()),
            "at {percent}%"
        );
        let restore = window.fullscreen().unwrap();
        assert_eq!(restore.restore_loc, (size.0 - 340, 100).into());
        desk.scale(&[]);
        let restore = window.fullscreen().unwrap();
        assert_eq!(restore.restore_loc, (3400, 100).into());
    }
}

#[test]
fn a_neighbouring_output_stays_edge_to_edge_and_keeps_its_windows() {
    let mut desk = Desk::new(250, Transform::Normal);
    let right = output("right", 100, Transform::Normal);
    desk.lp
        .inner
        .map_output_everywhere(&right, (1536, 0).into());
    let window = desk.window((1536 + 400, 50), (340, 200));
    desk.lp.inner.comp.injection.agent_pointer = Some((1536.0 + 200.0, 90.0));
    for (percent, width) in [(175, 2195), (225, 1707), (275, 1397), (200, 1920)] {
        desk.scale(&[("left", percent)]);
        assert_eq!(desk.geometry(&desk.output).loc, (0, 0).into());
        assert_eq!(desk.geometry(&desk.output).size.w, width);
        assert_eq!(desk.geometry(&right).loc, (width, 0).into());
        assert_eq!(right.current_location(), (width, 0).into());
        assert_eq!(desk.at(&window), (width + 400, 50), "at {percent}%");
        assert_eq!(
            desk.lp.inner.comp.injection.agent_pointer,
            Some((f64::from(width) + 200.0, 90.0))
        );
    }
}

#[test]
fn an_agent_pointer_on_the_far_edge_ends_inside_the_output() {
    let mut desk = Desk::new(250, Transform::Normal);
    desk.lp.inner.comp.injection.agent_pointer = Some((1536.0, 864.0));
    desk.scale(&[("left", 275)]);
    let (x, y) = desk.lp.inner.comp.injection.agent_pointer.unwrap();
    assert!(x < 1397.0 && x > 1396.0, "{x}");
    assert!(y < 786.0 && y > 785.0, "{y}");
}

#[test]
fn open_popups_close_when_the_scale_changes() {
    let mut desk = Desk::new(100, Transform::Normal);
    let (surface, xdg, _) = desk.h.mapped_toplevel(340, 200);
    let menu = desk.h.client.create_surface();
    let _popup = desk.h.client.popup(&menu, &xdg);
    desk.h.client.commit(&menu);
    desk.h.roundtrip();
    desk.h.client.attach(&menu, 20, 20);
    desk.h.roundtrip();
    let handle = desk.h.handle_of(&surface);
    let window = desk
        .h
        .wire
        .inner
        .space
        .state
        .elements()
        .find(|window| SurfaceHandle::of_window(window).as_ref() == Some(&handle))
        .unwrap()
        .clone();
    desk.lp
        .inner
        .host_space_mut()
        .state
        .map_element(window.clone(), (100, 100), false);
    let root = window.wl_surface().unwrap().into_owned();
    assert_eq!(PopupManager::popups_for_surface(&root).count(), 1);
    assert!(!desk.scale(&[]).0);
    assert_eq!(PopupManager::popups_for_surface(&root).count(), 1);
    assert!(desk.scale(&[("left", 225)]).0);
    assert_eq!(PopupManager::popups_for_surface(&root).count(), 0);
}

#[test]
fn a_resting_pointer_keeps_its_far_corner_also_on_a_rotated_output() {
    // The far corner in physical pixels, as the person sees the screen.
    for (transform, far) in [
        (Transform::Normal, (3840.0, 2160.0)),
        (Transform::_90, (2160.0, 3840.0)),
    ] {
        for percent in [100, 125, 150, 175, 200, 225, 275, 300] {
            let mut desk = Desk::new(250, transform);
            desk.lp.inner.pointer_mut().motion = far.into();
            desk.scale(&[("left", percent)]);
            let size = desk.geometry(&desk.output).size;
            assert_eq!(size.w > size.h, transform == Transform::Normal);
            assert_eq!(
                desk.lp.inner.comp.corners.contact(),
                Some(policy::corner::Corner::BottomRight),
                "{transform:?} at {percent}%"
            );
        }
    }
}

#[test]
fn a_refused_scale_is_reported_once_when_its_output_appears() {
    let mut desk = Desk::new(100, Transform::Normal);
    assert_eq!(desk.scale(&[("late", 130)]), (false, vec![]));
    let late = output("late", 100, Transform::Normal);
    desk.lp.inner.map_output_everywhere(&late, (3840, 0).into());
    let refused = vec![("late".to_string(), 130)];
    assert_eq!(desk.lp.inner.output_scales.take_refused(), refused);
    // The same value again, or the same output again, says nothing new.
    assert_eq!(desk.scale(&[("late", 130)]), (false, vec![]));
    desk.lp.inner.unmap_output_everywhere(&late);
    desk.lp.inner.map_output_everywhere(&late, (3840, 0).into());
    assert_eq!(desk.lp.inner.output_scales.take_refused(), vec![]);
    // A good value in between makes it news again.
    assert_eq!(desk.scale(&[("late", 200)]), (true, vec![]));
    assert_eq!(desk.scale(&[("late", 130)]), (false, refused));
}

#[test]
fn a_paused_session_moves_the_pointer_inside_when_it_resumes() {
    for (percent, width, height) in [(175, 2195, 1235), (225, 1707, 960), (275, 1397, 786)] {
        let mut desk = Desk::new(100, Transform::Normal);
        desk.lp.inner.pointer_mut().motion = (3840.0, 2160.0).into();
        desk.lp.inner.output_scales.pointer_pending = true;
        policy_host::input::service_scaled_pointer(&mut desk.lp);
        assert!(desk.pointer().x > 3839.0);

        desk.lp.inner.status_session = StatusSession::Paused;
        desk.scale(&[("left", percent)]);
        policy_host::input::retarget_scaled_pointers(&mut desk.lp);
        assert!(desk.pointer().x > 3839.0, "a paused seat takes no motion");
        desk.lp.inner.status_session = StatusSession::Active;
        policy_host::input::service_scaled_pointer(&mut desk.lp);
        let at = desk.pointer();
        assert_eq!(
            (at.x.floor() as i32, at.y.floor() as i32),
            (width - 1, height - 1),
            "at {percent}%"
        );
        assert!(!desk.lp.inner.output_scales.pointer_pending);
    }
}

#[test]
fn a_held_button_follows_the_cursor_and_its_release_moves_nothing() {
    use smithay::backend::input::ButtonState;
    use smithay::input::pointer::ButtonEvent;
    for percent in [175, 225, 275] {
        let mut desk = Desk::new(100, Transform::Normal);
        desk.lp.inner.pointer_mut().motion = (3000.0, 1000.0).into();
        let pointer = desk.lp.state.seat.seat.get_pointer().unwrap();
        let mut button = |lp: &mut Loop, state| {
            pointer.button(
                &mut lp.state,
                &ButtonEvent {
                    serial: SERIAL_COUNTER.next_serial(),
                    time: 1,
                    button: 0x110,
                    state,
                },
            );
        };
        button(&mut desk.lp, ButtonState::Pressed);
        assert!(pointer.is_grabbed());
        desk.scale(&[("left", percent)]);
        // The press's own grab is not a popup's: it outlives the change.
        assert!(
            pointer
                .with_grab(|_, grab| grab.is::<ClickGrab<Dispatch>>())
                .unwrap_or(false)
        );
        policy_host::input::retarget_scaled_pointers(&mut desk.lp);
        let held = desk.pointer();
        let scale = f64::from(percent) / 100.0;
        assert!((held.x - 3000.0 / scale).abs() < 0.01, "{held:?}");
        assert!((held.y - 1000.0 / scale).abs() < 0.01, "{held:?}");
        button(&mut desk.lp, ButtonState::Released);
        assert!(!pointer.is_grabbed());
        assert_eq!(desk.pointer(), held);
    }
}

#[test]
fn a_window_move_ends_where_it_stands() {
    let mut desk = Desk::new(100, Transform::Normal);
    let window = desk.window((100, 100), (340, 200));
    let handle = SurfaceHandle::of_window(&window).unwrap();
    let interactive = |desk: &mut Desk, op| {
        desk.h.wire.inner.comp.apply(SurfaceEvent::Interactive {
            handle: handle.clone(),
            op,
        });
    };
    interactive(
        &mut desk,
        InteractiveOp::Begin {
            edges: 0,
            pointer: (110.0, 110.0).into(),
            source: InteractiveSource::Client,
        },
    );
    interactive(&mut desk, InteractiveOp::Update { dx: 900.0, dy: 0.0 });
    desk.lp.inner.comp.interactive = desk.h.wire.inner.comp.interactive.take();
    desk.scale(&[("left", 225)]);
    let grab = desk.lp.inner.comp.interactive.unwrap();
    assert!(grab.ended && !grab.updated && !grab.cancelled);
    std::mem::swap(
        &mut desk.lp.inner.comp.registry,
        &mut desk.h.wire.inner.comp.registry,
    );
    policy_host::control::apply_interactive(&mut desk.lp);
    assert!(desk.lp.inner.comp.interactive.is_none());
    assert_eq!(desk.at(&window), (100, 100));
}

#[test]
fn a_dismissed_popup_lets_go_of_the_pointer_for_other_clients() {
    let mut desk = Desk::new(100, Transform::Normal);
    // Client A opens a grabbing menu from a click on its window.
    let (surface, xdg, _) = desk.h.mapped_toplevel(340, 200);
    let serial = desk.h.press(&surface, 0x110);
    desk.h.release(&surface, 0x110);
    let menu = desk.h.client.create_surface();
    let (_, popup) = desk.h.client.popup(&menu, &xdg);
    popup.grab(desk.h.client.seat(0), serial);
    desk.h.client.commit(&menu);
    desk.h.roundtrip();
    desk.h.client.attach(&menu, 20, 20);
    desk.h.roundtrip();
    let a = desk.harness_window(&desk.h.handle_of(&surface));
    let root = a.wl_surface().unwrap().into_owned();
    desk.lp
        .inner
        .host_space_mut()
        .state
        .map_element(a, (100, 100), false);
    let keyboard = desk.h.wire.state.seat.seat.get_keyboard().unwrap();
    let keyboard_grab = |keyboard: &smithay::input::keyboard::KeyboardHandle<Dispatch>| {
        keyboard
            .with_grab(|_, grab| grab.is::<PopupKeyboardGrab<Dispatch>>())
            .unwrap_or(false)
    };
    let focus = |keyboard: &smithay::input::keyboard::KeyboardHandle<Dispatch>| {
        keyboard
            .current_focus()
            .map(|surface| SurfaceHandle::wl(&surface))
    };
    assert!(keyboard_grab(&keyboard));
    assert_eq!(focus(&keyboard), Some(desk.h.handle_of(&menu)));
    // Client B's window, elsewhere.
    let other = desk.h.add_client();
    let b = desk.h.extra_clients[other].create_surface();
    let (_b_xdg, _b_toplevel) = desk.h.extra_clients[other].toplevel(&b);
    desk.h.extra_clients[other].commit(&b);
    desk.h.roundtrip_client(other);
    desk.h.extra_clients[other].attach(&b, 300, 200);
    desk.h.roundtrip_client(other);
    desk.h.tick_frame();
    let b = desk
        .harness_window(&desk.h.handle_of_client(other, &b))
        .wl_surface()
        .unwrap()
        .into_owned();
    let pointer = desk.h.wire.state.seat.seat.get_pointer().unwrap();
    let popup_grab = |pointer: &smithay::input::pointer::PointerHandle<Dispatch>| {
        pointer
            .with_grab(|_, grab| grab.is::<PopupPointerGrab<Dispatch>>())
            .unwrap_or(false)
    };
    assert!(popup_grab(&pointer));

    // The scale change runs on the seat and popup stack the clients use.
    std::mem::swap(&mut desk.lp.state.seat, &mut desk.h.wire.state.seat);
    std::mem::swap(
        &mut desk.lp.state.popup_grab,
        &mut desk.h.wire.state.popup_grab,
    );
    assert!(desk.scale(&[("left", 225)]).0);
    std::mem::swap(&mut desk.lp.state.seat, &mut desk.h.wire.state.seat);
    std::mem::swap(
        &mut desk.lp.state.popup_grab,
        &mut desk.h.wire.state.popup_grab,
    );
    // Client A never destroys the dismissed menu; its grab is over anyway.
    assert!(!popup_grab(&pointer));
    assert!(!desk.h.wire.state.in_popup_grab());
    // Nor do its keys: the keyboard is back on the window the menu came from.
    assert!(!keyboard_grab(&keyboard));
    assert_eq!(focus(&keyboard), Some(SurfaceHandle::wl(&root)));

    let dispatch = &mut desk.h.wire.state;
    pointer.motion(
        dispatch,
        Some((b.clone(), Point::from((0.0, 0.0)))),
        &MotionEvent {
            location: Point::from((1.0, 1.0)),
            serial: SERIAL_COUNTER.next_serial(),
            time: 0,
        },
    );
    pointer.frame(dispatch);
    assert_eq!(pointer.current_focus(), Some(b));
    desk.h.roundtrip_client(other);
    assert!(desk.h.extra_clients[other].state.enter_serial.is_some());
}

#[test]
fn a_locked_output_that_grows_shows_the_blank_where_its_lock_surface_does_not_reach() {
    use smithay::backend::renderer::element::Element;
    let mut desk = Desk::new(100, Transform::Normal);
    // The lock client's output (the harness's own), right of `left`, at 200%.
    let locked = desk.h.wire.inner.output.clone();
    desk.lp
        .inner
        .map_output_everywhere(&locked, (3840, 0).into());
    assert!(desk.scale(&[("testkit-0", 200)]).0);
    assert_eq!(locked.logical_size(), Some((960, 540).into()));
    // A window where the lock surface will not reach once the output grows.
    let window = desk.window((3840 + 1500, 800), (200, 100));
    assert_eq!(desk.at(&window), (3840 + 1500, 800));

    let lock = desk.h.client.lock_session();
    desk.h.roundtrip();
    let surface = desk.h.client.create_surface();
    let _lock_surface = desk.h.client.lock_surface(&lock, &surface);
    desk.h.roundtrip();
    assert_eq!(desk.h.client.state.lock_configure_sizes, vec![(960, 540)]);
    desk.h.client.attach(&surface, 960, 540);
    desk.h.roundtrip();

    // Zoom out while locked: the output is 1920x1080 logical at once, and the
    // lock client is asked for that size but has not drawn it.
    std::mem::swap(
        &mut desk.lp.state.session_lock,
        &mut desk.h.wire.state.session_lock,
    );
    assert!(world::comp::session_lock::active(&desk.lp));
    assert!(desk.scale(&[]).0);
    assert_eq!(locked.logical_size(), Some((1920, 1080).into()));

    // What the locked output draws: the lock surface over an opaque blank that
    // covers the whole output, whatever size the lock surface is.
    let key = world::state::output_key(&locked);
    let frame = world::comp::session_lock::frame(&desk.lp, Some(key.as_str()), (1920, 1080).into())
        .expect("the output is locked");
    let whole: Rectangle<i32, smithay::utils::Physical> =
        Rectangle::new((0, 0).into(), (1920, 1080).into());
    assert_eq!(
        frame.blank.geometry(smithay::utils::Scale::from(1.0)),
        whole
    );
    assert_eq!(frame.blank.color().components(), [0.0, 0.0, 0.0, 1.0]);
    let (lock_surface, at, _) = frame.surface.expect("the lock surface is drawn");
    assert_eq!(at, Point::from((0, 0)));
    assert_eq!(SurfaceHandle::wl(&lock_surface), desk.h.handle_of(&surface));
    // Nothing else takes the pointer there either: not the window under it.
    let uncovered = Point::from((3840.0 + 1550.0, 850.0));
    assert!(matches!(
        world::comp::session_lock::hit(&desk.lp, uncovered),
        Some(None)
    ));

    std::mem::swap(
        &mut desk.lp.state.session_lock,
        &mut desk.h.wire.state.session_lock,
    );
    desk.h.roundtrip();
    assert_eq!(
        desk.h.client.state.lock_configure_sizes,
        vec![(960, 540), (1920, 1080)]
    );
}

#[test]
fn windows_placed_at_the_i32_limits_settle_within_reach() {
    let mut desk = Desk::new(250, Transform::Normal);
    let right = output("right", 100, Transform::Normal);
    desk.lp
        .inner
        .map_output_everywhere(&right, (1536, 0).into());
    // On `right`, which moves 659 right when `left` goes to 175%.
    let far = desk.window((i32::MAX - 100, 100), (340, 200));
    // On `left`, which stays where it is.
    let high = desk.window((100, i32::MIN + 100), (340, 200));
    let full = desk.window((1536, 0), (3840, 2160));
    full.set_fullscreen(Some(WindowFullscreen {
        restore_loc: (i32::MAX - 50, i32::MIN + 50).into(),
        restore_size: (340, 200).into(),
        usable: None,
    }));

    assert!(desk.scale(&[("left", 175)]).0);
    assert_eq!(desk.geometry(&right).loc, (2195, 0).into());
    let end = 2195 + 3840 - 340;
    assert_eq!(desk.at(&far), (end, 100));
    assert_eq!(desk.at(&high), (100, 0));
    assert_eq!(desk.at(&full), (2195, 0));
    assert_eq!(full.fullscreen().unwrap().restore_loc, (end, 0).into());
}

#[test]
fn a_window_whose_geometry_sits_at_the_i32_limits_comes_back_like_any_other() {
    let mut desk = Desk::new(100, Transform::Normal);
    let far = desk.window_with_geometry_at(i32::MAX - 340, (3400, 1900));
    // Smithay's Space sums saturate: this low, only a window near the left
    // edge keeps an exact bounding box to choose its output by.
    let low = desk.window_with_geometry_at(i32::MIN + 1000, (500, 1900));
    assert!(desk.scale(&[("left", 250)]).0);
    let (end_x, end_y) = (1536 - 340, 864 - DOCK - 200);
    assert_eq!(desk.at(&far), (end_x, end_y));
    assert_eq!(desk.at(&low), (500, end_y));
}

#[test]
fn a_destroyed_window_takes_its_remembered_place_with_it() {
    use world::window::lifecycle::event::WindowLifecycleEvent;
    let mut desk = Desk::new(100, Transform::Normal);
    let window = desk.window((3400, 1900), (340, 200));
    let uuid = window.uuid().unwrap();
    assert!(desk.scale(&[("left", 250)]).0);
    assert_eq!(desk.at(&window), (1536 - 340, 864 - DOCK - 200));
    assert!(desk.lp.inner.output_scales.remembers(uuid));
    desk.lp
        .inner
        .enqueue_window_lifecycle(WindowLifecycleEvent::Destroyed(uuid, Vec::new(), false));
    frames::hook::window::interface::drain_lifecycle(&mut desk.lp);
    assert!(!desk.lp.inner.output_scales.remembers(uuid));
}
