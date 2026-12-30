// SPDX-License-Identifier: MIT OR Apache-2.0
//! A rule or a remembered place shapes the window's first configure.
use comp_model::request::{ExpectPlacement, PlacementKind, RestoreGeometry};
use testkit::Harness;
use testkit::client::ToplevelConfigure;

/// `xdg_toplevel.state.maximized`
const MAXIMIZED: u32 = 1;

fn install(rules: serde_json::Value) {
    comp_model::rules::Rules::parse(&rules).install(|entry| panic!("{entry}"));
}

/// A saved session place, as `apps.launch` offers it at login.
fn remembered(app: &str) -> ExpectPlacement {
    ExpectPlacement {
        remembered: true,
        keep_above: false,
        all_workspaces: false,
        pid: None,
        app_id: Some(app.into()),
        workspace: Some(3),
        placement: Some(PlacementKind::Floating),
        output: None,
        ttl_ms: 15000,
        ordinal: Some(1),
        title_bar: None,
        geometry: Some(RestoreGeometry {
            x: 120,
            y: 80,
            w: 900,
            h: 560,
        }),
    }
}

/// Open a window up to its map, as a client does: initial commit, then a
/// buffer of the configured size. Returns every configure it was sent and the
/// workspace it landed on.
fn open(h: &mut Harness, app: &str) -> (Vec<ToplevelConfigure>, Option<u32>) {
    let surface = h.client.create_surface();
    let (_, top) = h.client.toplevel(&surface);
    top.set_app_id(app.into());
    let seen = h.client.state.toplevel_configures.len();
    h.client.commit(&surface);
    h.roundtrip();
    let first = h.client.state.toplevel_configures.last().unwrap().size;
    let size = if first == (0, 0) { (300, 200) } else { first };
    h.client.attach(&surface, size.0, size.1);
    h.roundtrip();
    h.tick_frame();
    h.roundtrip();
    let workspace = h.record(&h.handle_of(&surface)).unwrap().workspace();
    (
        h.client.state.toplevel_configures[seen..].to_vec(),
        workspace,
    )
}

#[test]
fn a_remembered_place_shapes_the_first_configure() {
    let mut h = Harness::new();
    h.wire.inner.comp.expected.admit(remembered("saved"));
    let (configures, workspace) = open(&mut h, "saved");
    assert_eq!(configures.len(), 1, "{configures:?}");
    assert_eq!(configures[0].size, (900, 560));
    assert_eq!(workspace, Some(3));
}

#[test]
fn a_remembered_maximised_window_is_first_configured_maximised() {
    let mut h = Harness::new();
    let mut saved = remembered("saved");
    saved.placement = Some(PlacementKind::Maximized);
    h.wire.inner.comp.expected.admit(saved);
    let (configures, workspace) = open(&mut h, "saved");
    assert_eq!(configures.len(), 1, "{configures:?}");
    assert!(configures[0].states.contains(&MAXIMIZED), "{configures:?}");
    assert_eq!(workspace, Some(3));
}

#[test]
fn a_rule_shapes_the_first_configure() {
    let mut h = Harness::new();
    install(serde_json::json!([
        {"app_id":"ruled","workspace":4,"geometry":{"x":96,"y":88,"width":780,"height":500}},
        {"app_id":"big","workspace":2,"placement":"maximized"}
    ]));
    let (configures, workspace) = open(&mut h, "ruled");
    assert_eq!(configures.len(), 1, "{configures:?}");
    assert_eq!(configures[0].size, (780, 500));
    assert_eq!(workspace, Some(4));

    let (configures, workspace) = open(&mut h, "big");
    assert_eq!(configures.len(), 1, "{configures:?}");
    assert!(configures[0].states.contains(&MAXIMIZED), "{configures:?}");
    assert_eq!(workspace, Some(2));
}

#[test]
fn a_rule_replaces_a_remembered_place_before_the_first_configure() {
    let mut h = Harness::new();
    install(serde_json::json!([{"app_id":"both","placement":"maximized"}]));
    h.wire.inner.comp.expected.admit(remembered("both"));
    let (configures, workspace) = open(&mut h, "both");
    assert_eq!(configures.len(), 1, "{configures:?}");
    assert!(configures[0].states.contains(&MAXIMIZED), "{configures:?}");
    assert_ne!(configures[0].size, (900, 560));
    assert_ne!(workspace, Some(3), "nothing of the saved place survives");
}

fn assert_unruled(configures: &[ToplevelConfigure], workspace: Option<u32>) {
    assert_eq!(configures.len(), 1, "{configures:?}");
    assert!(!configures[0].states.contains(&MAXIMIZED), "{configures:?}");
    assert_eq!(configures[0].size, (0, 0));
    assert_ne!(workspace, Some(4));
}

fn install_maximised(app: &str) {
    install(serde_json::json!([{"app_id":app,"workspace":4,"placement":"maximized"}]));
}

#[test]
fn a_dialog_is_not_placed_by_its_applications_rule() {
    let mut h = Harness::new();
    install_maximised("app");
    let parent = h.client.create_surface();
    let (_, parent_top) = h.client.toplevel(&parent);
    parent_top.set_app_id("app".into());
    h.client.commit(&parent);
    h.roundtrip();

    let dialog = h.client.create_surface();
    let (_, top) = h.client.toplevel(&dialog);
    top.set_app_id("app".into());
    top.set_parent(Some(&parent_top));
    let seen = h.client.state.toplevel_configures.len();
    h.client.commit(&dialog);
    h.roundtrip();
    let configures = h.client.state.toplevel_configures[seen..].to_vec();
    let workspace = h.record(&h.handle_of(&dialog)).unwrap().workspace();
    assert_unruled(&configures, workspace);
}

#[test]
fn a_shown_again_window_keeps_its_placement() {
    let mut h = Harness::new();
    let (surface, _, top) = h.mapped_toplevel(300, 200);
    top.set_app_id("app".into());
    h.roundtrip();
    let before = h.record(&h.handle_of(&surface)).unwrap().workspace();
    install_maximised("app");

    h.client.attach_null(&surface);
    h.roundtrip();
    // The unmap's commit is answered with a configure; the next is the re-show.
    let seen = h.client.state.toplevel_configures.len();
    h.client.commit(&surface);
    h.roundtrip();
    for configure in &h.client.state.toplevel_configures[seen..] {
        assert!(!configure.states.contains(&MAXIMIZED), "{configure:?}");
    }
    h.client.attach(&surface, 300, 200);
    h.roundtrip();
    h.tick_frame();
    assert_eq!(
        h.record(&h.handle_of(&surface)).unwrap().workspace(),
        before
    );
}

#[test]
fn a_tab_torn_off_in_a_drag_is_not_placed_by_the_rule() {
    let mut h = Harness::new();
    let (origin, _, _) = h.mapped_toplevel(300, 200);
    h.client.bind_data_devices();
    h.roundtrip();
    let serial = h.press(&origin, 0x110);
    let _drag = h.client.start_toplevel_drag(0, &origin, serial);
    h.roundtrip();
    install_maximised("app");

    let (configures, workspace) = open(&mut h, "app");
    assert_unruled(&configures, workspace);

    // Once the drag is over, the application's next window is ruled again.
    // The drag grab takes the release, so `Harness::release` cannot see it.
    let pointer = h.wire.state.seat.seat.get_pointer().unwrap();
    pointer.button(
        &mut h.wire.state,
        &smithay::input::pointer::ButtonEvent {
            serial: smithay::utils::SERIAL_COUNTER.next_serial(),
            time: 0,
            button: 0x110,
            state: smithay::backend::input::ButtonState::Released,
        },
    );
    pointer.frame(&mut h.wire.state);
    h.roundtrip();
    let (configures, workspace) = open(&mut h, "app");
    assert!(configures[0].states.contains(&MAXIMIZED), "{configures:?}");
    assert_eq!(workspace, Some(4));
}

#[test]
fn a_rule_naming_a_missing_output_uses_the_default_output() {
    let mut h = Harness::new();
    install(serde_json::json!([{"app_id":"app","output":"example-gone",
        "geometry":{"x":96,"y":88,"width":780,"height":500}}]));
    let (configures, _) = open(&mut h, "app");
    assert_eq!(configures.len(), 1, "{configures:?}");
    assert_eq!(configures[0].size, (780, 500));
    assert!(
        !comp_model::rules::first_missing_output("example-gone"),
        "the miss was already reported"
    );
}

/// X11 has no initial configure: it is placed at its first map. An offline
/// `X11Surface` stands in for Xwayland.
mod x11 {
    use super::*;
    use dispatcher::wire::trait_::surface_event::{SurfaceEvent, SurfaceHandle};
    use dispatcher::wire::trait_::wire_trait::WireTrait;
    use smithay::desktop::Window;
    use smithay::utils::Rectangle;
    use smithay::xwayland::X11Surface;
    use smithay::xwayland::xwm::Atoms;
    use std::sync::{Arc, Weak, atomic::AtomicBool};
    use surfaces::SurfaceRole;
    use world::comp::expected::InitialArea;

    fn surface(xid: u32, class: &str) -> X11Surface {
        // SAFETY: `Atoms` holds only `u32` atom fields, so all-zero is valid.
        let atoms: Atoms = unsafe { std::mem::zeroed() };
        let surface = X11Surface::new(
            None,
            xid,
            false,
            Weak::new(),
            atoms,
            None,
            Rectangle::new((0, 0).into(), (100, 100).into()),
            Arc::new(AtomicBool::new(false)),
        );
        surface.set_class_offline(class);
        surface
    }

    /// Run the first-map decision; returns the workspace and the size staged.
    fn map(h: &mut Harness, x11: &X11Surface, pid: u64) -> (Option<u32>, Option<(i32, i32)>) {
        let window = Window::new_x11_window(x11.clone());
        let handle = SurfaceHandle::x11(x11);
        let host = &mut h.wire.inner;
        host.surface_event(SurfaceEvent::RoleTaken {
            handle: handle.clone(),
            role: SurfaceRole::X11 {
                override_redirect: false,
            },
            parent: None,
        });
        host.initialize_surface_data(window.clone());
        host.space.state.map_element(window.clone(), (0, 0), false);
        let id = host.comp.registry.id_for_handle(&handle).unwrap();
        host.comp.registry.set_pid(id, Some(pid)).unwrap();
        world::comp::expected::prepare_map(&mut host.comp, &host.space.state, &window);
        let area = window
            .user_data()
            .get::<InitialArea>()
            .and_then(|area| area.0.lock().unwrap().take());
        (
            host.comp.registry.get(id).unwrap().workspace(),
            area.map(|area| (area.size.w, area.size.h)),
        )
    }

    fn install_floating() {
        install(serde_json::json!([{"app_id":"Example","workspace":4,
            "geometry":{"x":96,"y":88,"width":780,"height":500}}]));
    }

    #[test]
    fn a_rule_places_an_x11_window_and_replaces_its_saved_place() {
        let mut h = Harness::new();
        install_floating();
        h.wire.inner.comp.expected.admit(remembered("Example"));
        let placed = map(&mut h, &surface(0x710001, "Example"), 41);
        assert_eq!(placed, (Some(4), Some((780, 500))));
    }

    #[test]
    fn an_explicit_hint_places_an_x11_window_once_and_beats_the_rule() {
        let mut h = Harness::new();
        install_floating();
        let mut hint = remembered("unused");
        hint.remembered = false;
        hint.app_id = None;
        hint.pid = Some(42);
        h.wire.inner.comp.expected.admit(hint);
        let placed = map(&mut h, &surface(0x710002, "Example"), 42);
        assert_eq!(placed, (Some(3), Some((900, 560))));
        assert!(h.wire.inner.comp.expected.take(Some(42), None).is_none());
    }

    #[test]
    fn an_x11_dialog_is_not_placed_by_the_rule() {
        let mut h = Harness::new();
        install_floating();
        let dialog = surface(0x710003, "Example");
        dialog.set_transient_for_offline(Some(0x710001));
        let (workspace, area) = map(&mut h, &dialog, 43);
        assert_ne!(workspace, Some(4));
        assert_eq!(area, None);
    }
}
