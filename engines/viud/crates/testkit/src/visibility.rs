// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright 2026 Mark Constable <mc@mixviu.ai>

use std::sync::Mutex;

use crate::Harness;
use crate::client::{ClientState, find_in};
use comp_model::snapshot::{LayerVisibility, LayerVisibilityReason as Reason};
use dispatcher::wire::background_visibility as wire;
use protocol::mixviu_surface_visibility_manager_v1::MixviuSurfaceVisibilityManagerV1 as Manager;
use protocol::mixviu_surface_visibility_v1::MixviuSurfaceVisibilityV1 as Watcher;
use wayland_client::{Connection, Dispatch, Proxy, QueueHandle, delegate_noop};
use wayland_protocols_wlr::layer_shell::v1::client::zwlr_layer_shell_v1::Layer;

#[allow(dead_code, non_camel_case_types, unused_imports, clippy::all)]
mod protocol {
    use wayland_client;
    use wayland_client::protocol::*;
    mod __interfaces {
        use wayland_client::protocol::__interfaces::*;
        wayland_scanner::generate_interfaces!(
            "../dispatcher/protocols/mixviu-surface-visibility-v1.xml"
        );
    }
    use self::__interfaces::*;
    wayland_scanner::generate_client_code!(
        "../dispatcher/protocols/mixviu-surface-visibility-v1.xml"
    );
}

delegate_noop!(ClientState: ignore Manager);

type Events = Mutex<Vec<u32>>;

impl Dispatch<Watcher, Events> for ClientState {
    fn event(
        _: &mut Self,
        _: &Watcher,
        event: <Watcher as Proxy>::Event,
        events: &Events,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        let protocol::mixviu_surface_visibility_v1::Event::Visibility { visible } = event;
        events.lock().unwrap().push(visible);
    }
}

fn watch(h: &Harness, surface: &wayland_client::protocol::wl_surface::WlSurface) -> Watcher {
    let (name, _) = find_in(&h.client.state.globals, Manager::interface().name);
    let qh = h.client.qh();
    let manager: Manager = h.client.registry().bind(name, 1, qh, ());
    manager.get_visibility(surface, qh, Events::default())
}

#[test]
fn visibility_xml_documents_the_disclosure_and_coverage_limit() {
    let xml = include_str!("../../dispatcher/protocols/mixviu-surface-visibility-v1.xml");
    let (_, event) = xml.split_once(r#"<event name="visibility">"#).unwrap();
    let (description, _) = event.split_once("</description>").unwrap();
    let words = description.split_whitespace().collect::<Vec<_>>().join(" ");
    assert!(words.contains("only whether the wallpaper may be visible"));
    assert!(words.contains("covered"));
    assert!(words.contains("must exactly match the whole output area"));
    assert!(words.contains("must be opaque over that area on its own"));
}

#[test]
fn visibility_rejects_a_non_layer_surface() {
    let mut h = Harness::new();
    let surface = h.client.create_surface();
    let _watcher = watch(&h, &surface);
    let error = h.roundtrip_expecting_error();
    assert_eq!(
        error.object_interface,
        "mixviu_surface_visibility_manager_v1"
    );
    assert_eq!(error.code, 0);
    // The system Wayland client does not retain the diagnostic text.
    assert!(error.message.is_empty() || error.message.contains("layer surface"));
}

#[test]
fn visibility_rejects_a_destroyed_layer_role_object() {
    let mut h = Harness::new();
    let surface = h.client.create_surface();
    let layer = h.client.layer(&surface, "wallpaper");
    layer.destroy();
    h.roundtrip();
    let _watcher = watch(&h, &surface);
    let error = h.roundtrip_expecting_error();
    assert_eq!(error.object_interface, Manager::interface().name);
    assert_eq!(error.code, 0);
}

#[test]
fn visibility_only_sends_boolean_edges_and_retains_snapshot_reasons() {
    let mut h = Harness::new();
    let surface = h.client.create_surface();
    let layer = h.client.layer(&surface, "wallpaper");
    layer.set_layer(Layer::Background);
    let watcher = watch(&h, &surface);
    surface.commit();
    h.roundtrip();
    let root = h.wire.state.layershell.wlr.layer_surfaces().next().unwrap();
    for reason in [
        Reason::Exposed,
        Reason::Covered,
        Reason::Locked,
        Reason::Blanked,
        Reason::OutputOff,
        Reason::Exposed,
    ] {
        let state = LayerVisibility::new(reason);
        assert!(wire::set(root.wl_surface(), state));
        assert_eq!(wire::get(root.wl_surface()), Some(state));
        h.roundtrip();
    }
    let events = watcher.data::<Events>().unwrap().lock().unwrap();
    assert_eq!(*events, [0, 1, 0, 1]);
}

mod render {
    use super::*;
    use crate::client::{TestClient, protocol_id};
    use comp_model::request::{ClipRect, VisualAttributes};
    use dispatcher::state::RedrawReason;
    use dispatcher::wayland::compositor::dispatch::wire::WindowPlacedMarker;
    use dispatcher::wire::trait_::surface_event::SurfaceHandle;
    use dispatcher::wire::trait_::wire_trait::WireTrait;
    use frames::scene::{PreparedGles, background_visibility, scene};
    use smithay::backend::egl::{EGLContext, EGLDisplay, native::EGLSurfacelessDisplay};
    use smithay::backend::renderer::gles::GlesRenderer;
    use smithay::desktop::{Window, layer_map_for_output};
    use smithay::output::{Mode, Scale};
    use smithay::reexports::wayland_protocols::xdg::decoration::zv1::server::zxdg_toplevel_decoration_v1::Mode as DecorationMode;
    use smithay::utils::{IsAlive, Transform};
    use surfaces::SurfaceId;
    use wayland_client::protocol::wl_surface::WlSurface;
    use wayland_protocols_wlr::layer_shell::v1::client::zwlr_layer_surface_v1::ZwlrLayerSurfaceV1;
    use wayland_protocols_wlr::layer_shell::v1::client::zwlr_layer_surface_v1::Anchor;
    use world::camera::transform::translate::slot;
    use world::comp::{TileSlot, fullscreen, geometry, placement::Placement};
    use world::order::track::base::DrawLayer;
    use world::state::Loop;
    use world::window::interface::record::window::LoopWindow;

    fn renderer() -> GlesRenderer {
        let display = unsafe { EGLDisplay::new(EGLSurfacelessDisplay) }.unwrap();
        let context = EGLContext::new(&display).unwrap();
        unsafe { GlesRenderer::new(context) }.unwrap()
    }

    fn output(h: &Harness, size: (i32, i32), scale: f64, transform: Transform) {
        h.wire.inner.output.change_current_state(
            Some(Mode {
                size: size.into(),
                refresh: 60_000,
            }),
            Some(transform),
            Some(Scale::Fractional(scale)),
            None,
        );
    }

    fn background(h: &mut Harness, zone: i32) -> WlSurface {
        background_with_role(h, zone).0
    }

    fn background_with_role(h: &mut Harness, zone: i32) -> (WlSurface, ZwlrLayerSurfaceV1) {
        let surface = h.client.create_surface();
        let layer = h.client.layer(&surface, "wallpaper");
        map_background(h, &surface, &layer, zone);
        (surface, layer)
    }

    fn map_background(h: &mut Harness, surface: &WlSurface, layer: &ZwlrLayerSurfaceV1, zone: i32) {
        layer.set_layer(Layer::Background);
        layer.set_anchor(Anchor::all());
        layer.set_size(0, 0);
        layer.set_exclusive_zone(zone);
        surface.commit();
        h.roundtrip();
        let (w, height) = h.client.state.layer_sizes[&protocol_id(layer)];
        h.client.attach(surface, w as i32, height as i32);
        h.roundtrip();
    }

    fn panel(
        h: &mut Harness,
        anchor: Anchor,
        zone: i32,
        w: i32,
        height: i32,
    ) -> (WlSurface, ZwlrLayerSurfaceV1) {
        let surface = h.client.create_surface();
        let layer = h.client.layer(&surface, "panel");
        layer.set_anchor(anchor);
        layer.set_size(w as u32, height as u32);
        layer.set_exclusive_zone(zone);
        surface.commit();
        h.roundtrip();
        let (w, height) = h.client.state.layer_sizes[&protocol_id(&layer)];
        h.client.attach(&surface, w as i32, height as i32);
        h.roundtrip();
        (surface, layer)
    }

    fn window(h: &mut Harness, width: i32, height: i32) -> (WlSurface, SurfaceId, Window) {
        let (surface, _, _) = h.mapped_toplevel(width, height);
        let (id, window) = placed_window(h, h.handle_of(&surface));
        (surface, id, window)
    }

    fn extra_window(
        h: &mut Harness,
        client: usize,
        width: i32,
        height: i32,
    ) -> (WlSurface, SurfaceId, Window) {
        let surface = h.extra_clients[client].create_surface();
        let (_xdg, _top) = h.extra_clients[client].toplevel(&surface);
        surface.commit();
        h.roundtrip_client(client);
        h.extra_clients[client].attach(&surface, width, height);
        h.roundtrip_client(client);
        h.tick_frame();
        let (id, window) = placed_window(h, h.handle_of_client(client, &surface));
        (surface, id, window)
    }

    fn placed_window(h: &Harness, handle: SurfaceHandle) -> (SurfaceId, Window) {
        let id = h.comp().registry.id_for_handle(&handle).unwrap();
        let window = h
            .wire
            .inner
            .space
            .state
            .elements()
            .find(|window| SurfaceHandle::of_window(window).as_ref() == Some(&handle))
            .unwrap()
            .clone();
        // TestHost services the initial map without the production placement hook.
        window.user_data().insert_if_missing(|| WindowPlacedMarker);
        (id, window)
    }

    fn maximize(h: &mut Harness, id: SurfaceId, window: &Window) -> (i32, i32) {
        let host = &mut h.wire.inner;
        assert!(
            geometry::set_maximized(&mut host.comp, &mut host.space.state, id, window, true)
                .windows
        );
        h.roundtrip();
        let size = slot::decided_size(window).unwrap();
        (size.w, size.h)
    }

    fn attach_opaque(client: &mut TestClient, surface: &WlSurface, width: i32, height: i32) {
        client.set_opaque_rect(surface, Some((0, 0, width, height)));
        client.attach(surface, width, height);
    }

    fn opaque_floater(h: &mut Harness) -> Window {
        let client = h.add_client();
        let (surface, _, window) = extra_window(h, client, 320, 240);
        slot::set_expected_size(&window, (320, 240).into());
        attach_opaque(&mut h.extra_clients[client], &surface, 320, 240);
        h.roundtrip_client(client);
        window
    }

    fn stack(lp: &mut Loop, windows: &[&Window]) {
        for window in windows {
            lp.inner
                .register_drawable(window.uuid().unwrap(), DrawLayer::CONTENT);
        }
    }

    fn move_floater(lp: &mut Loop, floating: &Window, over_cover: bool) {
        let x = if over_cover { 0 } else { 320 };
        lp.inner
            .host_space_mut()
            .state
            .map_element(floating.clone(), (x, 0), false);
    }

    fn render(h: &mut Harness, lp: &mut Loop, renderer: &mut GlesRenderer) -> Vec<Window> {
        lp.state.redraw.request_for(RedrawReason::Commit);
        let visible = render_scene(h, lp, renderer);
        h.roundtrip();
        visible
    }

    fn render_scene(h: &mut Harness, lp: &mut Loop, renderer: &mut GlesRenderer) -> Vec<Window> {
        std::mem::swap(&mut lp.inner.comp, &mut h.wire.inner.comp);
        world::camera::pin::pin(&mut lp.inner);
        let mode = h.wire.inner.output.current_mode().unwrap();
        let result = scene(
            lp,
            renderer,
            mode.size,
            PreparedGles {
                surfaces: Vec::new(),
                surfaces_screen: Vec::new(),
                surfaces_dim: Vec::new(),
                notify: None,
                effects: Vec::new(),
            },
        );
        background_visibility::service(lp, false, false);
        std::mem::swap(&mut lp.inner.comp, &mut h.wire.inner.comp);
        result.visible_window
    }

    fn visibility(h: &Harness, wallpaper: &WlSurface) -> Reason {
        let handle = h.handle_of(wallpaper);
        let root = h
            .wire
            .state
            .layershell
            .wlr
            .layer_surfaces()
            .find(|layer| SurfaceHandle::wl(layer.wl_surface()) == handle)
            .unwrap();
        wire::get(root.wl_surface()).unwrap().reason
    }

    #[test]
    #[ignore = "needs surfaceless GLES"]
    fn maximized_native_titlebar_covers_below_a_fractional_top_panel() {
        check_fractional_panel(1.25, 30, Anchor::Top, Transform::Normal, (0, 38));
    }

    #[test]
    #[ignore = "needs surfaceless GLES"]
    fn maximized_native_titlebar_covers_beside_a_fractional_left_panel_on_a_rotated_output() {
        check_fractional_panel(2.5, 51, Anchor::Left, Transform::_90, (128, 0));
    }

    fn check_fractional_panel(
        scale: f64,
        zone: i32,
        edge: Anchor,
        transform: Transform,
        expected_offset: (i32, i32),
    ) {
        let mut h = Harness::new();
        output(&h, (800, 800), scale, transform);
        let (anchors, w, height) = if edge == Anchor::Top {
            (edge | Anchor::Left | Anchor::Right, 0, zone)
        } else {
            (edge | Anchor::Top | Anchor::Bottom, zone, 0)
        };
        panel(&mut h, anchors, zone, w, height);
        let wallpaper = background(&mut h, 0);
        let (surface, id, window) = window(&mut h, 160, 120);
        decor::window::initialise(decor::ChromeStyle::default());
        let toplevel = window.toplevel().unwrap();
        toplevel.with_pending_state(|state| {
            state.decoration_mode = Some(DecorationMode::ServerSide);
        });
        toplevel.send_configure();
        h.roundtrip();
        surface.commit();
        h.roundtrip();
        assert!(decor::window::decorated(&window));
        let (w, height) = maximize(&mut h, id, &window);
        let zone = layer_map_for_output(&h.wire.inner.output).non_exclusive_zone();
        let at = zone.loc.to_f64().to_physical(scale).to_i32_round();
        assert_eq!((at.x, at.y), expected_offset);
        assert!(
            height < zone.size.h,
            "window content leaves room for the titlebar"
        );
        h.client.set_opaque_rect(&surface, Some((0, 0, w, height)));
        h.client.attach(&surface, w, height);
        h.roundtrip();

        let mut lp = h.policy_loop();
        render(&mut h, &mut lp, &mut renderer());
        assert_eq!(visibility(&h, &wallpaper), Reason::Covered);
    }

    #[test]
    #[ignore = "needs surfaceless GLES"]
    fn fullscreen_covers_wallpaper_at_a_non_round_tripping_scale() {
        let mut h = Harness::new();
        output(&h, (3840, 2160), 2.75, Transform::Normal);
        let wallpaper = background(&mut h, -1);
        let (surface, _, window) = window(&mut h, 160, 120);
        let mut lp = h.policy_loop();
        let host = &mut h.wire.inner;
        let area = host.space.state.output_geometry(&host.output).unwrap();
        assert_eq!((area.size.w, area.size.h), (1397, 786));
        std::mem::swap(&mut lp.inner.comp, &mut host.comp);
        let target = fullscreen::target(&mut lp, &window);
        std::mem::swap(&mut lp.inner.comp, &mut host.comp);
        assert_eq!(target, Some((area.loc, area.size)));
        assert!(
            world::window::interface::draw::fullscreen::fullscreen_set_in_space(
                &mut host.comp,
                &mut host.space.state,
                &window,
                true,
                target,
                false,
            )
        );
        h.roundtrip();
        h.client
            .set_opaque_rect(&surface, Some((0, 0, area.size.w, area.size.h)));
        h.client.attach(&surface, area.size.w, area.size.h);
        h.roundtrip();

        lp.inner
            .host_space_mut()
            .state
            .map_element(window, area.loc, false);
        let mut renderer = renderer();
        render(&mut h, &mut lp, &mut renderer);
        assert_eq!(visibility(&h, &wallpaper), Reason::Covered);
        for (width, height) in [(1, 1), (area.size.w - 2, area.size.h - 2)] {
            h.client.attach(&wallpaper, width, height);
            h.roundtrip();
            render(&mut h, &mut lp, &mut renderer);
            assert_eq!(visibility(&h, &wallpaper), Reason::Exposed);
        }
    }

    #[test]
    #[ignore = "needs surfaceless GLES"]
    fn wallpaper_keeps_cover_under_a_floating_window_and_two_tiled_halves() {
        check_whole_window_cull(true);
    }

    #[test]
    #[ignore = "needs surfaceless GLES"]
    fn wallpaper_stays_exposed_when_a_translucent_maximized_window_is_culled() {
        check_whole_window_cull(false);
    }

    fn check_whole_window_cull(opaque: bool) {
        let mut h = Harness::new();
        output(&h, (320, 240), 1.0, Transform::Normal);
        let wallpaper = background(&mut h, 0);
        let (cover, id, maximized) = window(&mut h, 320, 240);
        let (w, height) = maximize(&mut h, id, &maximized);
        if opaque {
            attach_opaque(&mut h.client, &cover, w, height);
            h.roundtrip();
        }
        let (surface, _, floating) = window(&mut h, w, height);
        slot::set_expected_size(&floating, (w, height).into());
        attach_opaque(&mut h.client, &surface, w, height);
        let output_name = h.wire.inner.output.name();
        h.wire.inner.comp.set_tile_gap(0);
        let mut halves = Vec::new();
        for tile in [TileSlot::Left, TileSlot::Right] {
            let (surface, id, half) = window(&mut h, w / 2, height);
            let host = &mut h.wire.inner;
            assert!(
                geometry::set_placement(
                    &mut host.comp,
                    &mut host.space.state,
                    id,
                    &half,
                    Placement::Tiled {
                        slot: tile,
                        output: output_name.clone(),
                    },
                )
                .windows
            );
            h.roundtrip();
            assert_eq!(slot::decided_size(&half), Some((w / 2, height).into()));
            attach_opaque(&mut h.client, &surface, w / 2, height);
            h.roundtrip();
            let at = h.wire.inner.space.state.element_location(&half).unwrap();
            halves.push((half, at));
        }

        let mut lp = h.policy_loop();
        stack(
            &mut lp,
            &[&maximized, &floating, &halves[0].0, &halves[1].0],
        );
        let mut renderer = renderer();
        let reason = if opaque {
            Reason::Covered
        } else {
            Reason::Exposed
        };
        for (whole, tiled) in [(false, false), (true, false), (false, true), (false, false)] {
            let space = &mut lp.inner.host_space_mut().state;
            space.map_element(floating.clone(), (if whole { 0 } else { w }, 0), false);
            for (half, at) in &halves {
                let mut at = *at;
                if !tiled {
                    at.x += w;
                }
                space.map_element(half.clone(), at, false);
            }
            let visible = render(&mut h, &mut lp, &mut renderer);
            assert_eq!(
                visible.contains(&maximized),
                !(whole || tiled),
                "whole={whole}, tiled={tiled}"
            );
            assert_eq!(visibility(&h, &wallpaper), reason);
        }
    }

    #[test]
    #[ignore = "needs surfaceless GLES"]
    fn wallpaper_only_client_keeps_cover_when_another_client_culls_it() {
        let mut h = Harness::new();
        output(&h, (320, 240), 1.0, Transform::Normal);
        let wallpaper = background(&mut h, 0);
        let watcher = watch(&h, &wallpaper);
        let cover_client = h.add_client();
        let floating_client = h.add_client();
        let (surface, id, maximized) = extra_window(&mut h, cover_client, 320, 240);
        let (w, height) = maximize(&mut h, id, &maximized);
        h.roundtrip_client(cover_client);
        attach_opaque(&mut h.extra_clients[cover_client], &surface, w, height);
        h.roundtrip_client(cover_client);
        let (surface, _, floating) = extra_window(&mut h, floating_client, w, height);
        slot::set_expected_size(&floating, (w, height).into());
        attach_opaque(&mut h.extra_clients[floating_client], &surface, w, height);
        h.roundtrip_client(floating_client);

        let mut lp = h.policy_loop();
        stack(&mut lp, &[&maximized, &floating]);
        let mut renderer = renderer();
        for x in [1, 0, 1] {
            lp.inner
                .host_space_mut()
                .state
                .map_element(floating.clone(), (x, 0), false);
            let visible = render(&mut h, &mut lp, &mut renderer);
            assert_eq!(visible.contains(&maximized), x != 0, "x={x}");
            assert_eq!(visibility(&h, &wallpaper), Reason::Covered, "x={x}");
            assert_eq!(*watcher.data::<Events>().unwrap().lock().unwrap(), [0]);
        }
    }

    #[test]
    #[ignore = "needs surfaceless GLES"]
    fn wallpaper_keeps_cover_when_another_client_plugs_a_one_pixel_hole() {
        let mut h = Harness::new();
        output(&h, (33, 25), 1.0, Transform::Normal);
        let wallpaper = background(&mut h, 0);
        let watcher = watch(&h, &wallpaper);
        let (surface, id, maximized) = window(&mut h, 33, 25);
        let (w, height) = maximize(&mut h, id, &maximized);
        attach_opaque(&mut h.client, &surface, w, height);
        h.roundtrip();

        // The 1:1 fit of a small, transparent buffer leaves a one-pixel hole
        // in the opaque letterbox fill. That fill participates in the real cull.
        let (_, id, with_hole) = window(&mut h, 1, 1);
        assert_eq!(maximize(&mut h, id, &with_hole), (w, height));
        let floating_client = h.add_client();
        let (pixel, _, floating) = extra_window(&mut h, floating_client, 1, 1);
        slot::set_expected_size(&floating, (1, 1).into());
        attach_opaque(&mut h.extra_clients[floating_client], &pixel, 1, 1);
        h.roundtrip_client(floating_client);

        let mut lp = h.policy_loop();
        stack(&mut lp, &[&maximized, &with_hole, &floating]);
        let mut renderer = renderer();
        for dx in [1, 0, 1] {
            lp.inner.host_space_mut().state.map_element(
                floating.clone(),
                (w / 2 + dx, height / 2),
                false,
            );
            let visible = render(&mut h, &mut lp, &mut renderer);
            assert_eq!(visible.contains(&maximized), dx != 0, "dx={dx}");
            assert!(visible.contains(&with_hole));
            assert_eq!(visibility(&h, &wallpaper), Reason::Covered, "dx={dx}");
            assert_eq!(*watcher.data::<Events>().unwrap().lock().unwrap(), [0]);
        }
    }

    #[test]
    #[ignore = "needs surfaceless GLES"]
    fn wallpaper_keeps_cover_when_a_panel_changes_its_area() {
        for with_floater in [false, true] {
            for start_with_panel in [false, true] {
                let mut h = Harness::new();
                output(&h, (320, 240), 1.0, Transform::Normal);
                let anchors = Anchor::Left | Anchor::Top | Anchor::Bottom;
                let mut reservation = start_with_panel.then(|| panel(&mut h, anchors, 20, 20, 0));
                let wallpaper = background(&mut h, 0);
                let watcher = watch(&h, &wallpaper);
                let cover_client = h.add_client();
                let (surface, id, maximized) = extra_window(&mut h, cover_client, 320, 240);
                let floating = with_floater.then(|| opaque_floater(&mut h));
                let mut lp = h.policy_loop();
                stack(&mut lp, &[&maximized]);
                if let Some(floating) = &floating {
                    stack(&mut lp, &[floating]);
                    lp.inner
                        .host_space_mut()
                        .state
                        .map_element(floating.clone(), (320, 0), false);
                }
                let mut renderer = renderer();
                for step in 0..3 {
                    if step != 0 {
                        if let Some((surface, layer)) = reservation.take() {
                            layer.destroy();
                            surface.destroy();
                            h.roundtrip();
                        } else {
                            reservation = Some(panel(&mut h, anchors, 20, 20, 0));
                        }
                    }
                    let width = if reservation.is_some() { 300 } else { 320 };
                    let zone = layer_map_for_output(&h.wire.inner.output).non_exclusive_zone();
                    assert_eq!(zone.size, (width, 240).into());
                    h.client.attach(&wallpaper, width, 240);
                    h.roundtrip();
                    assert_eq!(maximize(&mut h, id, &maximized), (width, 240));
                    h.roundtrip_client(cover_client);
                    attach_opaque(&mut h.extra_clients[cover_client], &surface, width, 240);
                    h.roundtrip_client(cover_client);
                    lp.inner
                        .host_space_mut()
                        .state
                        .map_element(maximized.clone(), zone.loc, false);
                    if step == 0 {
                        assert!(render(&mut h, &mut lp, &mut renderer).contains(&maximized));
                        assert_eq!(visibility(&h, &wallpaper), Reason::Covered);
                        if let Some(floating) = &floating {
                            lp.inner.host_space_mut().state.map_element(
                                floating.clone(),
                                (0, 0),
                                false,
                            );
                        }
                    }
                    let visible = render(&mut h, &mut lp, &mut renderer);
                    assert_eq!(visible.contains(&maximized), !with_floater);
                    assert_eq!(
                        visibility(&h, &wallpaper),
                        Reason::Covered,
                        "step={step}, with_floater={with_floater}, start_with_panel={start_with_panel}",
                    );
                    assert_eq!(*watcher.data::<Events>().unwrap().lock().unwrap(), [0]);
                }
            }
        }
    }

    #[test]
    #[ignore = "needs surfaceless GLES"]
    fn wallpaper_keeps_cover_when_wallpapers_change_zone() {
        for with_floater in [false, true] {
            let mut h = Harness::new();
            output(&h, (320, 240), 1.0, Transform::Normal);
            let (wallpaper, layer) = background_with_role(&mut h, 0);
            let cover_client = h.add_client();
            let (surface, id, maximized) = extra_window(&mut h, cover_client, 320, 240);
            let (w, height) = maximize(&mut h, id, &maximized);
            h.roundtrip_client(cover_client);
            attach_opaque(&mut h.extra_clients[cover_client], &surface, w, height);
            h.roundtrip_client(cover_client);
            let floating = opaque_floater(&mut h);
            let mut lp = h.policy_loop();
            stack(&mut lp, &[&maximized, &floating]);
            move_floater(&mut lp, &floating, false);
            let mut renderer = renderer();
            let mut draw = |h: &mut Harness, lp: &mut Loop| {
                // Use the real dispatcher schedule, including the zone-only commit.
                std::mem::swap(&mut lp.state.redraw, &mut h.wire.state.redraw);
                let visible = render_scene(h, lp, &mut renderer);
                std::mem::swap(&mut lp.state.redraw, &mut h.wire.state.redraw);
                h.roundtrip();
                visible
            };
            assert!(draw(&mut h, &mut lp).contains(&maximized));
            assert_eq!(visibility(&h, &wallpaper), Reason::Covered);
            move_floater(&mut lp, &floating, with_floater);
            h.wire.state.redraw.request_for(RedrawReason::Commit);
            assert_eq!(draw(&mut h, &mut lp).contains(&maximized), !with_floater);
            assert_eq!(visibility(&h, &wallpaper), Reason::Covered);

            let (second, second_layer) = background_with_role(&mut h, -1);
            assert_eq!(draw(&mut h, &mut lp).contains(&maximized), !with_floater);
            let added = [visibility(&h, &wallpaper), visibility(&h, &second)];
            h.client.destroy_layer(&second_layer);
            second.destroy();
            h.roundtrip();
            assert_eq!(draw(&mut h, &mut lp).contains(&maximized), !with_floater);
            let removed = visibility(&h, &wallpaper);

            let revision = h.wire.state.redraw.coverage_revision();
            layer.set_exclusive_zone(-1);
            wallpaper.commit();
            h.dispatch_before_drain();
            assert!(matches!(
                h.wire.state.committed.as_slice(),
                [(_, RedrawReason::Commit)]
            ));
            assert_eq!(h.wire.state.redraw.coverage_revision(), revision + 1);
            h.roundtrip();
            assert_eq!(draw(&mut h, &mut lp).contains(&maximized), !with_floater);
            let switched = visibility(&h, &wallpaper);

            assert_eq!(
                added,
                [Reason::Covered; 2],
                "add zone -1, floater={with_floater}"
            );
            assert_eq!(
                removed,
                Reason::Covered,
                "removed zone -1, floater={with_floater}"
            );
            assert_eq!(
                switched,
                Reason::Covered,
                "switch to zone -1, floater={with_floater}"
            );
        }
    }

    #[test]
    #[ignore = "needs surfaceless GLES"]
    fn wallpaper_keeps_cover_when_mapped_after_the_window_was_drawn() {
        let mut answers = Vec::new();
        for with_floater in [false, true] {
            let mut h = Harness::new();
            output(&h, (320, 240), 1.0, Transform::Normal);
            let (surface, id, maximized) = window(&mut h, 320, 240);
            let (w, height) = maximize(&mut h, id, &maximized);
            attach_opaque(&mut h.client, &surface, w, height);
            h.roundtrip();
            let floating = opaque_floater(&mut h);
            let mut lp = h.policy_loop();
            stack(&mut lp, &[&maximized, &floating]);
            move_floater(&mut lp, &floating, false);
            let mut renderer = renderer();
            assert!(render(&mut h, &mut lp, &mut renderer).contains(&maximized));
            let first_answer =
                background_visibility::has_own_cover(&h.wire.inner.output, &maximized);

            move_floater(&mut lp, &floating, with_floater);
            let (wallpaper, layer) = background_with_role(&mut h, 0);
            let visible = render(&mut h, &mut lp, &mut renderer);
            assert_eq!(visible.contains(&maximized), !with_floater);
            let first_map = visibility(&h, &wallpaper);

            move_floater(&mut lp, &floating, false);
            h.client.attach_null(&wallpaper);
            h.roundtrip();
            assert!(render(&mut h, &mut lp, &mut renderer).contains(&maximized));
            assert_eq!(visibility(&h, &wallpaper), Reason::Unmapped);
            let unmapped_answer =
                background_visibility::has_own_cover(&h.wire.inner.output, &maximized);
            move_floater(&mut lp, &floating, with_floater);
            map_background(&mut h, &wallpaper, &layer, 0);
            let visible = render(&mut h, &mut lp, &mut renderer);
            assert_eq!(visible.contains(&maximized), !with_floater);
            let remap = visibility(&h, &wallpaper);

            answers.push((first_answer, first_map, unmapped_answer, remap));
        }
        assert_eq!(answers, [(true, Reason::Covered, true, Reason::Covered); 2]);
    }

    #[test]
    #[ignore = "needs surfaceless GLES"]
    fn wallpaper_ignoring_panels_gains_cover_when_a_panel_is_removed() {
        for with_floater in [false, true] {
            let mut h = Harness::new();
            output(&h, (320, 240), 1.0, Transform::Normal);
            let anchors = Anchor::Left | Anchor::Top | Anchor::Bottom;
            let (panel_surface, panel_layer) = panel(&mut h, anchors, 20, 20, 0);
            let neutral = background(&mut h, 0);
            let full = background(&mut h, -1);
            let (surface, id, maximized) = window(&mut h, 320, 240);
            let (w, height) = maximize(&mut h, id, &maximized);
            assert_eq!((w, height), (300, 240));
            attach_opaque(&mut h.client, &surface, w, height);
            h.roundtrip();
            let floating = opaque_floater(&mut h);
            let mut lp = h.policy_loop();
            stack(&mut lp, &[&maximized, &floating]);
            move_floater(&mut lp, &floating, false);
            let mut renderer = renderer();
            assert!(render(&mut h, &mut lp, &mut renderer).contains(&maximized));
            assert_eq!(visibility(&h, &neutral), Reason::Covered);
            assert_eq!(visibility(&h, &full), Reason::Exposed);

            move_floater(&mut lp, &floating, with_floater);
            let visible = render(&mut h, &mut lp, &mut renderer);
            assert_eq!(visible.contains(&maximized), !with_floater);
            assert_eq!(visibility(&h, &neutral), Reason::Covered);
            assert_eq!(visibility(&h, &full), Reason::Exposed);

            h.client.destroy_layer(&panel_layer);
            panel_surface.destroy();
            h.roundtrip();
            for (width, expected) in [(320, Reason::Covered), (300, Reason::Exposed)] {
                if width == 300 {
                    panel(&mut h, anchors, 20, 20, 0);
                }
                let zone = layer_map_for_output(&h.wire.inner.output).non_exclusive_zone();
                assert_eq!(zone.size, (width, 240).into());
                h.client.attach(&neutral, width, 240);
                h.roundtrip();
                assert_eq!(maximize(&mut h, id, &maximized), (width, 240));
                attach_opaque(&mut h.client, &surface, width, 240);
                h.roundtrip();
                lp.inner
                    .host_space_mut()
                    .state
                    .map_element(maximized.clone(), zone.loc, false);
                let visible = render(&mut h, &mut lp, &mut renderer);
                assert_eq!(visible.contains(&maximized), !with_floater);
                assert_eq!(visibility(&h, &neutral), Reason::Covered);
                assert_eq!(
                    visibility(&h, &full),
                    expected,
                    "floater={with_floater}, zone-0 width={width}"
                );
            }
        }
    }

    #[test]
    #[ignore = "needs surfaceless GLES"]
    fn wallpaper_forgets_cover_when_the_window_leaves_the_workspace_or_output() {
        for move_output in [false, true] {
            let mut h = Harness::two_outputs();
            output(&h, (320, 240), 1.0, Transform::Normal);
            let primary = h.wire.inner.output.clone();
            let secondary = h
                .wire
                .inner
                .space
                .state
                .outputs()
                .find(|o| **o != primary)
                .unwrap()
                .clone();
            secondary.change_current_state(primary.current_mode(), None, None, None);
            let wallpaper = background(&mut h, 0);
            let (surface, id, maximized) = window(&mut h, 320, 240);
            let (width, height) = maximize(&mut h, id, &maximized);
            attach_opaque(&mut h.client, &surface, width, height);
            h.roundtrip();
            let floating = opaque_floater(&mut h);
            let mut lp = h.policy_loop();
            lp.inner
                .host_space_mut()
                .state
                .map_output(&secondary, (1920, 0));
            stack(&mut lp, &[&maximized, &floating]);
            let mut renderer = renderer();
            for (x, reason) in [(320, Reason::Covered), (0, Reason::Covered)] {
                lp.inner
                    .host_space_mut()
                    .state
                    .map_element(floating.clone(), (x, 0), false);
                let visible = render(&mut h, &mut lp, &mut renderer);
                assert_eq!(visible.contains(&maximized), x != 0);
                assert_eq!(visibility(&h, &wallpaper), reason);
            }
            assert!(background_visibility::has_own_cover(&primary, &maximized));
            assert!(!background_visibility::has_own_cover(
                &secondary, &maximized
            ));
            let workspace = h.comp().registry.get(id).unwrap().workspace().unwrap();
            for away in [true, false] {
                if move_output {
                    let target = if away { &secondary } else { &primary };
                    let host = &mut h.wire.inner;
                    assert!(
                        geometry::set_maximized_on(
                            &mut host.comp,
                            &mut host.space.state,
                            id,
                            &maximized,
                            true,
                            Some(&target.name()),
                        )
                        .windows
                    );
                    let at = host.space.state.element_location(&maximized).unwrap();
                    assert_eq!(at.x, if away { 1920 } else { 0 });
                    lp.inner
                        .host_space_mut()
                        .state
                        .map_element(maximized.clone(), at, false);
                    h.roundtrip();
                } else {
                    let target = if away { workspace + 1 } else { workspace };
                    h.wire
                        .inner
                        .comp
                        .registry
                        .set_workspace(id, target)
                        .unwrap();
                }
                assert!(!render(&mut h, &mut lp, &mut renderer).contains(&maximized));
                assert_eq!(visibility(&h, &wallpaper), Reason::Exposed);
                assert!(!background_visibility::has_own_cover(&primary, &maximized));
            }
        }
    }

    #[test]
    #[ignore = "needs surfaceless GLES"]
    fn wallpaper_needs_a_drawn_answer_from_a_window_first_seen_culled() {
        let mut h = Harness::new();
        output(&h, (320, 240), 1.0, Transform::Normal);
        let wallpaper = background(&mut h, 0);
        let floating = opaque_floater(&mut h);
        let mut lp = h.policy_loop();
        let mut renderer = renderer();
        lp.inner
            .host_space_mut()
            .state
            .map_element(floating.clone(), (0, 0), false);
        assert!(render(&mut h, &mut lp, &mut renderer).contains(&floating));

        let (surface, id, maximized) = window(&mut h, 320, 240);
        let (w, height) = maximize(&mut h, id, &maximized);
        attach_opaque(&mut h.client, &surface, w, height);
        h.roundtrip();
        lp.inner
            .host_space_mut()
            .state
            .map_element(maximized.clone(), (0, 0), false);
        stack(&mut lp, &[&maximized, &floating]);
        for (x, reason) in [
            (0, Reason::Exposed),
            (320, Reason::Covered),
            (0, Reason::Covered),
        ] {
            lp.inner
                .host_space_mut()
                .state
                .map_element(floating.clone(), (x, 0), false);
            let visible = render(&mut h, &mut lp, &mut renderer);
            assert_eq!(visible.contains(&maximized), x != 0);
            assert_eq!(visibility(&h, &wallpaper), reason);
        }
    }

    #[test]
    #[ignore = "needs surfaceless GLES"]
    fn wallpaper_keeps_the_drawn_answer_after_a_hidden_opacity_commit() {
        let mut h = Harness::new();
        output(&h, (320, 240), 1.0, Transform::Normal);
        let wallpaper = background(&mut h, 0);
        let (surface, id, maximized) = window(&mut h, 320, 240);
        let (w, height) = maximize(&mut h, id, &maximized);
        attach_opaque(&mut h.client, &surface, w, height);
        h.roundtrip();
        let floating = opaque_floater(&mut h);
        let mut lp = h.policy_loop();
        stack(&mut lp, &[&maximized, &floating]);
        let mut renderer = renderer();
        for (step, (x, reason)) in [
            (320, Reason::Covered),
            (0, Reason::Covered),
            (0, Reason::Covered),
            (320, Reason::Exposed),
        ]
        .into_iter()
        .enumerate()
        {
            lp.inner
                .host_space_mut()
                .state
                .map_element(floating.clone(), (x, 0), false);
            let visible = render(&mut h, &mut lp, &mut renderer);
            assert_eq!(visible.contains(&maximized), x != 0);
            assert_eq!(visibility(&h, &wallpaper), reason);
            if step == 1 {
                // Accepted residual: the hidden commit does not replace the
                // window's last drawn answer until it can be drawn again.
                h.client.set_opaque_rect(&surface, Some((0, 0, 1, 1)));
                h.client.attach(&surface, w, height);
                h.roundtrip();
            }
        }
    }

    #[test]
    #[ignore = "needs surfaceless GLES"]
    fn wallpaper_keeps_separate_answers_for_the_two_panel_zones() {
        let mut h = Harness::new();
        output(&h, (320, 240), 1.0, Transform::Normal);
        panel(
            &mut h,
            Anchor::Top | Anchor::Left | Anchor::Right,
            20,
            0,
            20,
        );
        let neutral = background(&mut h, 0);
        let full = background(&mut h, -1);
        let (surface, id, maximized) = window(&mut h, 320, 240);
        let (w, height) = maximize(&mut h, id, &maximized);
        attach_opaque(&mut h.client, &surface, w, height);
        h.roundtrip();
        let floating = opaque_floater(&mut h);
        let mut lp = h.policy_loop();
        stack(&mut lp, &[&maximized, &floating]);
        let mut renderer = renderer();
        for x in [320, 0] {
            lp.inner
                .host_space_mut()
                .state
                .map_element(floating.clone(), (x, 0), false);
            let visible = render(&mut h, &mut lp, &mut renderer);
            assert_eq!(visible.contains(&maximized), x != 0);
            assert_eq!(visibility(&h, &neutral), Reason::Covered);
            assert_eq!(visibility(&h, &full), Reason::Exposed);
        }
    }

    #[test]
    #[ignore = "needs surfaceless GLES"]
    fn wallpaper_forgets_cover_when_the_hidden_window_is_destroyed() {
        let mut h = Harness::new();
        output(&h, (320, 240), 1.0, Transform::Normal);
        let wallpaper = background(&mut h, 0);
        let (surface, xdg, toplevel) = h.mapped_toplevel(320, 240);
        let (id, maximized) = placed_window(&h, h.handle_of(&surface));
        let (w, height) = maximize(&mut h, id, &maximized);
        attach_opaque(&mut h.client, &surface, w, height);
        h.roundtrip();
        let floating = opaque_floater(&mut h);
        let mut lp = h.policy_loop();
        stack(&mut lp, &[&maximized, &floating]);
        let mut renderer = renderer();
        for x in [320, 0] {
            lp.inner
                .host_space_mut()
                .state
                .map_element(floating.clone(), (x, 0), false);
            let visible = render(&mut h, &mut lp, &mut renderer);
            assert_eq!(visible.contains(&maximized), x != 0);
            assert_eq!(visibility(&h, &wallpaper), Reason::Covered);
        }
        toplevel.destroy();
        xdg.destroy();
        surface.destroy();
        h.roundtrip();
        assert!(!maximized.alive());
        assert!(!render(&mut h, &mut lp, &mut renderer).contains(&maximized));
        assert_eq!(visibility(&h, &wallpaper), Reason::Exposed);
        assert!(!background_visibility::has_own_cover(
            &h.wire.inner.output,
            &maximized
        ));
    }

    #[test]
    #[ignore = "needs surfaceless GLES"]
    fn wallpaper_stays_exposed_with_a_maximized_label_and_an_auto_slot() {
        let mut h = Harness::new();
        output(&h, (320, 240), 1.0, Transform::Normal);
        let wallpaper = background(&mut h, 0);
        let (surface, id, maximized) = window(&mut h, 320, 240);
        let host = &mut h.wire.inner;
        host.comp.set_placement(
            id,
            &maximized,
            Placement::Maximized {
                output: host.output.name(),
            },
        );
        host.space
            .state
            .map_element(maximized.clone(), (0, 0), false);
        slot::set_expected_auto(&maximized);
        assert_eq!(slot::expected_size(&maximized), Some((320, 240).into()));
        assert_eq!(slot::decided_size(&maximized), None);
        attach_opaque(&mut h.client, &surface, 320, 240);
        h.roundtrip();

        let mut lp = h.policy_loop();
        let mut renderer = renderer();
        assert!(render(&mut h, &mut lp, &mut renderer).contains(&maximized));
        assert_eq!(visibility(&h, &wallpaper), Reason::Exposed);
        assert_eq!(maximize(&mut h, id, &maximized), (320, 240));
        assert!(render(&mut h, &mut lp, &mut renderer).contains(&maximized));
        assert_eq!(visibility(&h, &wallpaper), Reason::Covered);
    }

    #[test]
    #[ignore = "needs surfaceless GLES"]
    fn wallpaper_stays_exposed_with_a_visually_translucent_or_clipped_maximized_window() {
        let mut h = Harness::new();
        output(&h, (320, 240), 1.0, Transform::Normal);
        let wallpaper = background(&mut h, 0);
        let (surface, id, maximized) = window(&mut h, 320, 240);
        let (w, height) = maximize(&mut h, id, &maximized);
        attach_opaque(&mut h.client, &surface, w, height);
        h.roundtrip();
        let mut lp = h.policy_loop();
        let mut renderer = renderer();
        let visual = maximized
            .user_data()
            .get_or_insert_threadsafe(|| Mutex::new(VisualAttributes::default()));
        for (attributes, reason) in [
            (VisualAttributes::default(), Reason::Covered),
            (
                VisualAttributes {
                    opacity: 0.5,
                    ..Default::default()
                },
                Reason::Exposed,
            ),
            (
                VisualAttributes {
                    clip: Some(ClipRect {
                        x: 0.0,
                        y: 0.0,
                        width: 319.0,
                        height: 240.0,
                    }),
                    ..Default::default()
                },
                Reason::Exposed,
            ),
        ] {
            *visual.lock().unwrap() = attributes;
            render(&mut h, &mut lp, &mut renderer);
            assert_eq!(visibility(&h, &wallpaper), reason);
        }
    }

    #[test]
    #[ignore = "needs surfaceless GLES"]
    fn another_window_cannot_fill_a_maximized_windows_opaque_gap() {
        let mut h = Harness::new();
        output(&h, (320, 240), 1.0, Transform::Normal);
        let wallpaper = background(&mut h, 0);
        let (cover, id, maximized) = window(&mut h, 160, 120);
        let (w, height) = maximize(&mut h, id, &maximized);
        h.client
            .set_opaque_rect(&cover, Some((0, 0, w - 1, height)));
        h.client.attach(&cover, w, height);
        h.roundtrip();
        let (edge, _, floating) = window(&mut h, 32, height);
        h.wire
            .inner
            .space
            .state
            .map_element(floating, (w - 1, 0), false);
        let mut lp = h.policy_loop();
        let mut renderer = renderer();
        for opaque in [None, Some((0, 0, 32, height)), None] {
            h.client.set_opaque_rect(&edge, opaque);
            h.client.attach(&edge, 32, height);
            h.roundtrip();
            render(&mut h, &mut lp, &mut renderer);
            assert_eq!(visibility(&h, &wallpaper), Reason::Exposed);
        }
    }

    #[test]
    #[ignore = "needs surfaceless GLES"]
    fn reservations_cannot_turn_a_floating_window_into_cover() {
        let mut h = Harness::new();
        output(&h, (320, 240), 1.0, Transform::Normal);
        panel(
            &mut h,
            Anchor::Bottom | Anchor::Left | Anchor::Right,
            239,
            0,
            239,
        );
        panel(
            &mut h,
            Anchor::Right | Anchor::Top | Anchor::Bottom,
            319,
            319,
            0,
        );
        let wallpaper = background(&mut h, 0);
        let (surface, _, floating) = window(&mut h, 32, 32);
        h.wire
            .inner
            .space
            .state
            .map_element(floating, (0, 0), false);
        assert_eq!(
            layer_map_for_output(&h.wire.inner.output)
                .non_exclusive_zone()
                .size,
            (1, 1).into()
        );
        let mut lp = h.policy_loop();
        let mut renderer = renderer();
        for opaque in [None, Some((0, 0, 32, 32)), None] {
            h.client.set_opaque_rect(&surface, opaque);
            h.client.attach(&surface, 32, 32);
            h.roundtrip();
            render(&mut h, &mut lp, &mut renderer);
            assert_eq!(visibility(&h, &wallpaper), Reason::Exposed);
        }
    }

    #[test]
    #[ignore = "needs surfaceless GLES"]
    fn a_top_layer_watcher_stays_at_zero() {
        let mut h = Harness::new();
        output(&h, (320, 240), 1.0, Transform::Normal);
        let anchors = Anchor::Top | Anchor::Left | Anchor::Right;
        let (top, _) = panel(&mut h, anchors, 0, 0, 30);
        let watcher = watch(&h, &top);
        let wallpaper = background(&mut h, 0);
        let mut lp = h.policy_loop();
        let mut renderer = renderer();
        render(&mut h, &mut lp, &mut renderer);
        assert_eq!(visibility(&h, &wallpaper), Reason::Exposed);
        background_visibility::service(&mut lp, false, true);
        assert_eq!(visibility(&h, &wallpaper), Reason::OutputOff);
        render(&mut h, &mut lp, &mut renderer);
        assert_eq!(visibility(&h, &wallpaper), Reason::Exposed);
        assert_eq!(*watcher.data::<Events>().unwrap().lock().unwrap(), [0]);
    }
}
