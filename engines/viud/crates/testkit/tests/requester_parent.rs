// SPDX-License-Identifier: MIT OR Apache-2.0
//! Exercise the chooser's native surface hook on two Wayland clients.
#[path = "requester_parent/launch_dialog.rs"]
mod launch_dialog;

use std::{
    ptr::NonNull,
    sync::Arc,
    time::{Duration, Instant},
};

use comp_model::{
    observation::{ObservationRecord, PropValue},
    request::WindowOp,
    snapshot::{PortSnapshot, ReadScopes, dispatch_read},
};
use dispatcher::wire::trait_::surface_event::SurfaceEvent;
use dispatcher::wire::trait_::wire_trait::WireTrait;
use egui::{Context, Id, ViewportId};
use raw_window_handle::{
    DisplayHandle, HandleError, HasDisplayHandle, HasWindowHandle, RawDisplayHandle,
    RawWindowHandle, WaylandDisplayHandle, WaylandWindowHandle, WindowHandle,
};
use serde_json::{Value, json};
use testkit::Harness;
use wayland_client::{Connection, Proxy, protocol::wl_surface::WlSurface};
use wayland_protocols::xdg::shell::client::xdg_toplevel::XdgToplevel;
use wayland_protocols_wlr::layer_shell::v1::client::zwlr_layer_surface_v1::Anchor;
use world::order::track::base::{ComponentId, DRAW_ORDER};
use world::state::Loop;
use world::window::interface::record::window::LoopWindow;
use world::window::lifecycle::event::WindowLifecycleEvent;

// The harness owns these surfaces. Give the toolkit the same borrowed
// handles it gets from winit's native viewport.
struct Native {
    conn: Connection,
    surface: WlSurface,
}

impl HasDisplayHandle for Native {
    fn display_handle(&self) -> Result<DisplayHandle<'_>, HandleError> {
        let ptr = NonNull::new(self.conn.backend().display_ptr().cast()).unwrap();
        let raw = WaylandDisplayHandle::new(ptr).into();
        Ok(unsafe { DisplayHandle::borrow_raw(raw) })
    }
}

impl HasWindowHandle for Native {
    fn window_handle(&self) -> Result<WindowHandle<'_>, HandleError> {
        let ptr = NonNull::new(self.surface.id().as_ptr().cast()).unwrap();
        let raw = WaylandWindowHandle::new(ptr).into();
        Ok(unsafe { WindowHandle::borrow_raw(raw) })
    }
}

type Hook = Arc<
    dyn Fn(&Context, ViewportId, RawWindowHandle, RawDisplayHandle) -> Option<Box<dyn Send + Sync>>
        + Send
        + Sync,
>;

fn while_pumping<T: Send + 'static>(h: &mut Harness, f: impl FnOnce() -> T + Send + 'static) -> T {
    let thread = std::thread::spawn(f);
    let deadline = Instant::now() + Duration::from_secs(10);
    while !thread.is_finished() {
        assert!(
            Instant::now() < deadline,
            "foreign queue round trip timed out"
        );
        h.pump_server();
        std::thread::sleep(Duration::from_millis(1));
    }
    thread.join().unwrap()
}

#[test]
fn foreign_requester_orders_with_its_parent_and_survives_either_close() {
    for close_parent_first in [true, false] {
        let mut h = Harness::new();
        let (parent, parent_xdg, parent_top) = h.mapped_toplevel(128, 96);
        let parent_handle = h.handle_of(&parent);
        let parent_id = h.comp().registry.id_for_handle(&parent_handle).unwrap();
        let record = h.comp().registry.get(parent_id).unwrap();
        let parent_uuid = record.uuid().unwrap();
        let generation = record.generation();
        let (peer, _, _) = h.mapped_toplevel(80, 60);
        let peer_uuid = h.record(&h.handle_of(&peer)).unwrap().uuid().unwrap();
        let native = Arc::new(Native {
            conn: h.client.connection(),
            surface: parent.clone(),
        });
        let export =
            while_pumping(&mut h, move || toolkit::window_parent::Export::new(native)).unwrap();

        let client = h.add_client();
        let child = h.extra_clients[client].create_surface();
        let (child_xdg, child_top) = h.extra_clients[client].toplevel(&child);
        let (ctx, native) = requester(&mut h, client, &child);
        let import = bind(&ctx, &native, export.handle());
        h.extra_clients[client].commit(&child);
        h.roundtrip_client(client);
        h.extra_clients[client].attach(&child, 64, 48);
        h.roundtrip_client(client);
        h.tick_frame();
        let child_handle = h.handle_of_client(client, &child);
        let child_id = h.comp().registry.id_for_handle(&child_handle).unwrap();
        let record = h.comp().registry.get(child_id).unwrap();
        assert!(record.mapped());
        assert_eq!(record.transient_for(), Some(&parent_handle));
        let child_uuid = record.uuid().unwrap();

        let mut lp = h.policy_loop();
        std::mem::swap(&mut lp.inner.comp, &mut h.wire.inner.comp);
        let space = &mut lp.inner.host_space_mut().state;
        let window = |uuid| {
            space
                .elements()
                .find(|w| w.uuid() == Some(uuid))
                .unwrap()
                .clone()
        };
        let (parent_window, child_window) = (window(parent_uuid), window(child_uuid));
        space.map_element(parent_window.clone(), (200, 160), false);
        lp.inner
            .window_lifecycle_mut()
            .incoming
            .push(WindowLifecycleEvent::InitialMap(child_window.clone()));
        frames::hook::window::interface::drain_lifecycle(&mut lp);
        let space = &lp.inner.host_space().state;
        let parent_bounds = space.element_geometry(&parent_window).unwrap();
        let child_bounds = space.element_geometry(&child_window).unwrap();
        assert_eq!(
            parent_bounds.loc + parent_bounds.loc + parent_bounds.size,
            child_bounds.loc + child_bounds.loc + child_bounds.size,
        );
        for uuid in [parent_uuid, child_uuid, peer_uuid] {
            lp.inner.raise_drawable(uuid);
        }
        world::comp::visibility::sync_tiers(&mut lp);
        assert_eq!(
            lp.inner.drawable_order(),
            vec![peer_uuid, child_uuid, parent_uuid]
        );
        for op in [
            WindowOp::Raise {
                id: parent_id.0,
                generation,
            },
            WindowOp::Focus {
                id: parent_id.0,
                generation,
                raise: true,
            },
        ] {
            lp.inner.raise_drawable(peer_uuid);
            let reply = policy_host::control::window(&mut lp, &op)
                .unwrap()
                .wire_json();
            frames::hook::window::interface::drain_lifecycle(&mut lp);
            assert_eq!(
                lp.inner.drawable_order(),
                vec![child_uuid, parent_uuid, peer_uuid]
            );
            if matches!(op, WindowOp::Focus { .. }) {
                assert_eq!(reply["focused"], true);
            }
        }
        std::mem::swap(&mut lp.inner.comp, &mut h.wire.inner.comp);

        if close_parent_first {
            parent_top.destroy();
            parent_xdg.destroy();
            parent.destroy();
            h.roundtrip();
            h.roundtrip_client(client);
            service_close(&mut h, &mut lp);
            assert!(h.comp().registry.id_for_handle(&parent_handle).is_none());
            let child = h.comp().registry.get(child_id).unwrap();
            assert!(child.mapped());
            assert!(child.transient_for().is_none());
            assert_eq!(lp.inner.drawable_order(), vec![peer_uuid, child_uuid]);
            drop(export);
            drop(import);
        } else {
            drop(import);
            child_top.destroy();
            child_xdg.destroy();
            child.destroy();
            h.roundtrip_client(client);
            service_close(&mut h, &mut lp);
            assert!(h.comp().registry.id_for_handle(&child_handle).is_none());
            assert!(h.comp().registry.get(parent_id).unwrap().mapped());
            assert_eq!(lp.inner.drawable_order(), vec![parent_uuid, peer_uuid]);
        }
    }
}

type PropChanges = std::collections::BTreeMap<String, (PropValue, PropValue)>;

fn projection_identity() -> policy_host::Identity {
    policy_host::Identity {
        service: "comp-testkit".into(),
        version: "test".into(),
        backend: "nested",
        engine: "testkit",
        instance: "test".into(),
        binding_profile: "nested",
        port: PortSnapshot {
            level: "ready",
            event_seq: 0,
            lost_count: 0,
            queue_depth: 0,
            reply_timeouts: 0,
            publish_timeouts: 0,
            slug_collisions: 0,
            broker: "testkit",
        },
    }
}

fn watch_projection(lp: &mut Loop) -> policy_host::edges::Edges {
    let mut edges = policy_host::edges::Edges::new();
    edges.watch(lp, projection_identity(), true);
    edges.pass(lp, projection_identity);
    edges
}

fn prop_changes(edges: &mut policy_host::edges::Edges, lp: &mut Loop) -> PropChanges {
    edges
        .pass(lp, projection_identity)
        .into_iter()
        .filter_map(|event| match event {
            ObservationRecord::PropsChanged { path, old, new, .. } => Some((path, (old, new))),
            _ => None,
        })
        .collect()
}

fn assert_transient_changes(
    changes: &PropChanges,
    child_id: u64,
    trees: &[&str],
    old: PropValue,
    new: PropValue,
) {
    assert_eq!(
        changes
            .keys()
            .filter(|path| path.ends_with(".transient_for"))
            .count(),
        trees.len(),
        "{changes:?}"
    );
    for tree in trees {
        assert_eq!(
            changes[&format!("{tree}.s{child_id}.transient_for")],
            (old.clone(), new.clone())
        );
    }
}

fn assert_no_transient_changes(edges: &mut policy_host::edges::Edges, lp: &mut Loop) {
    let changes = prop_changes(edges, lp);
    assert!(
        !changes.keys().any(|path| path.ends_with(".transient_for")),
        "{changes:?}"
    );
}

fn windows_list(snapshot: &comp_model::snapshot::CompSnapshot, args: Value) -> Vec<Value> {
    let (rc, body) = dispatch_read(snapshot, "comp.windows.list", &args);
    assert_eq!(rc, 0, "{body}");
    let mut list: Value = serde_json::from_str(&body).unwrap();
    serde_json::from_value(list["windows"].take()).unwrap()
}

fn window_row(rows: &[Value], id: u64) -> &Value {
    rows.iter().find(|row| row["id"] == id).unwrap()
}

fn assert_transient_prop(
    snapshot: &comp_model::snapshot::CompSnapshot,
    tree: &str,
    child_id: u64,
    expected: &Value,
) {
    let args = json!({"path": format!("{tree}.s{child_id}.transient_for")});
    let (rc, body) = dispatch_read(snapshot, "comp.props.get", &args);
    assert_eq!(rc, 0, "{body}");
    assert_eq!(&serde_json::from_str::<Value>(&body).unwrap(), expected);
    assert_eq!(dispatch_read(snapshot, "comp.props.describe", &args).0, 0);
}

fn assert_transient_rows(lp: &Loop, child_id: u64, parent_id: Option<u64>) -> Vec<Value> {
    let snapshot = policy_host::project(lp, projection_identity(), &ReadScopes::All);
    let rows = windows_list(&snapshot, json!({}));
    let expected = json!(parent_id);
    assert_eq!(
        window_row(&rows, child_id).get("transient_for"),
        Some(&expected)
    );
    if let Some(parent_id) = parent_id {
        window_row(&rows, parent_id);
    }
    for tree in ["surfaces", "windows"] {
        assert_transient_prop(&snapshot, tree, child_id, &expected);
    }
    assert_eq!(snapshot.surfaces[&format!("s{child_id}")].parent, None);
    rows
}

#[test]
fn transient_parent_is_listed_and_diffed_until_its_window_row_goes() {
    let mut h = Harness::new();
    let (parent, _, _) = h.mapped_toplevel(128, 96);
    let (child, _, _) = h.mapped_toplevel(64, 48);
    let parent_handle = h.handle_of(&parent);
    let parent_id = h.record(&parent_handle).unwrap().id().0;
    let child_handle = h.handle_of(&child);
    let child_id = h.record(&child_handle).unwrap().id().0;
    let mut lp = h.policy_loop();
    std::mem::swap(&mut lp.inner.comp, &mut h.wire.inner.comp);
    let mut edges = watch_projection(&mut lp);
    lp.inner.comp.apply(SurfaceEvent::TransientFor {
        handle: child_handle.clone(),
        owner: Some(parent_handle.clone()),
    });
    assert_transient_rows(&lp, child_id, Some(parent_id));
    assert_transient_changes(
        &prop_changes(&mut edges, &mut lp),
        child_id,
        &["surfaces", "windows"],
        PropValue::null(),
        PropValue::U64(parent_id),
    );
    assert_no_transient_changes(&mut edges, &mut lp);

    // The parent can cease to have a row before the child drops the link.
    lp.inner
        .comp
        .apply(SurfaceEvent::Dormant(parent_handle.clone()));
    let child = lp.inner.comp.registry.id_for_handle(&child_handle).unwrap();
    assert_eq!(
        lp.inner.comp.registry.get(child).unwrap().transient_for(),
        Some(&parent_handle)
    );
    assert_transient_rows(&lp, child_id, None);
    assert_transient_changes(
        &prop_changes(&mut edges, &mut lp),
        child_id,
        &["surfaces", "windows"],
        PropValue::U64(parent_id),
        PropValue::null(),
    );
    assert_no_transient_changes(&mut edges, &mut lp);
}

#[test]
fn transient_parent_appears_when_the_parent_maps_after_the_child() {
    let mut h = Harness::new();
    let parent = h.client.create_surface();
    let (_xdg, top) = h.client.toplevel(&parent);
    h.client.commit(&parent);
    h.roundtrip();
    let child = mapped_dialog(&mut h, &top, 64, 48);
    let parent_handle = h.handle_of(&parent);
    let child_handle = h.handle_of(&child);
    let parent_id = h.record(&parent_handle).unwrap().id().0;
    let child_record = h.record(&child_handle).unwrap();
    let child_id = child_record.id().0;
    assert_eq!(child_record.transient_for(), Some(&parent_handle));

    let mut lp = h.policy_loop();
    std::mem::swap(&mut lp.inner.comp, &mut h.wire.inner.comp);
    let mut edges = watch_projection(&mut lp);
    let rows = assert_transient_rows(&lp, child_id, None);
    assert!(rows.iter().all(|row| row["id"] != parent_id));

    std::mem::swap(&mut lp.inner.comp, &mut h.wire.inner.comp);
    h.client.attach(&parent, 128, 96);
    h.roundtrip();
    h.tick_frame();
    let mut lp = h.policy_loop();
    std::mem::swap(&mut lp.inner.comp, &mut h.wire.inner.comp);
    assert_transient_rows(&lp, child_id, Some(parent_id));
    assert_transient_changes(
        &prop_changes(&mut edges, &mut lp),
        child_id,
        &["surfaces", "windows"],
        PropValue::null(),
        PropValue::U64(parent_id),
    );
    assert_no_transient_changes(&mut edges, &mut lp);
}

#[test]
fn transient_parent_survives_minimising_and_moving_the_parent() {
    let mut h = Harness::two_outputs();
    let (root, _, top) = h.mapped_toplevel(128, 96);
    let child = mapped_dialog(&mut h, &top, 64, 48);
    let (parent_id, parent) = window(&h, &root);
    let (child_id, child_window) = window(&h, &child);
    let (parent_id, child_id) = (parent_id.0, child_id.0);
    let generation = h.record(&h.handle_of(&root)).unwrap().generation();
    let second_output = h
        .wire
        .inner
        .space
        .state
        .outputs()
        .find(|o| o.name() == "testkit-1")
        .unwrap()
        .clone();
    let mut lp = h.policy_loop();
    std::mem::swap(&mut lp.inner.comp, &mut h.wire.inner.comp);
    let main = world::world::manager::MAIN_WORLD;
    let space = &mut lp.inner.space_of_mut(main).state;
    space.map_output(&second_output, (1920, 0));
    space.map_element(parent.clone(), (200, 160), false);
    space.map_element(child_window.clone(), (220, 180), false);
    let mut edges = watch_projection(&mut lp);

    for (op, minimized) in [
        (
            WindowOp::Minimize {
                id: parent_id,
                generation,
            },
            true,
        ),
        (
            WindowOp::Restore {
                target: Some((parent_id, generation)),
                activate: false,
            },
            false,
        ),
    ] {
        let reply = policy_host::control::window(&mut lp, &op)
            .unwrap()
            .wire_json();
        assert_eq!(reply["minimized"], minimized, "{reply}");
        let rows = assert_transient_rows(&lp, child_id, Some(parent_id));
        assert_eq!(window_row(&rows, parent_id)["minimized"], minimized);
        assert_no_transient_changes(&mut edges, &mut lp);
    }

    let from = lp.inner.comp.current_workspace();
    let to = if from == 1 { 2 } else { 1 };
    let reply = policy_host::control::window(
        &mut lp,
        &WindowOp::SendToWorkspace {
            id: parent_id,
            generation,
            index: comp_model::request::WorkspaceIndex::Absolute(to),
            follow: false,
        },
    )
    .unwrap()
    .wire_json();
    let rows = assert_transient_rows(&lp, child_id, Some(parent_id));
    assert_eq!(window_row(&rows, parent_id)["workspace"], to, "{reply}");
    assert_eq!(window_row(&rows, child_id)["workspace"], from);
    assert_no_transient_changes(&mut edges, &mut lp);

    // A caller's optional filter can omit a row that still exists in the model.
    let snapshot = policy_host::project(&lp, projection_identity(), &ReadScopes::All);
    let filtered = windows_list(&snapshot, json!({"workspace": from}));
    assert_eq!(window_row(&filtered, child_id)["transient_for"], parent_id);
    assert!(filtered.iter().all(|row| row["id"] != parent_id));

    lp.inner
        .space_of_mut(main)
        .state
        .map_element(parent.clone(), (2000, 160), false);
    lp.inner.comp.settings_changed("", "test.output");
    let rows = assert_transient_rows(&lp, child_id, Some(parent_id));
    let output_key = comp_model::snapshot::output_key("testkit-1");
    assert_eq!(window_row(&rows, parent_id)["output"], output_key);
    assert_ne!(window_row(&rows, child_id)["output"], output_key);
    assert_no_transient_changes(&mut edges, &mut lp);

    let other = lp.inner.worlds.add(world::kind::build::base::spatial(
        uuid::Uuid::now_v7(),
        "requester-projection-world",
        Vec::new(),
        &lp.inner.kernel,
    ));
    lp.inner.space_of_mut(main).state.unmap_elem(&parent);
    lp.inner
        .space_of_mut(other)
        .state
        .map_element(parent.clone(), (0, 0), false);
    assert_eq!(lp.inner.world_of_window(&parent), Some(other));
    assert_eq!(lp.inner.world_of_window(&child_window), Some(main));
    lp.inner.comp.settings_changed("", "test.world");
    let rows = assert_transient_rows(&lp, child_id, Some(parent_id));
    assert_eq!(window_row(&rows, parent_id)["output"], Value::Null);
    assert_no_transient_changes(&mut edges, &mut lp);
}

#[test]
fn transient_parent_is_redacted_while_the_session_is_locked() {
    let mut h = Harness::new();
    let (root, _, top) = h.mapped_toplevel(128, 96);
    let child = mapped_dialog(&mut h, &top, 64, 48);
    let (parent_id, _) = window(&h, &root);
    let (child_id, _) = window(&h, &child);
    let (parent_id, child_id) = (parent_id.0, child_id.0);
    let locker = h.add_client();
    let client = &mut h.extra_clients[locker];
    let lock = client.lock_session();
    let surface = client.create_surface();
    let _lock_surface = client.lock_surface(&lock, &surface);
    h.roundtrip_client(locker);
    let client = &mut h.extra_clients[locker];
    let (width, height) = client.state.lock_configure_sizes[0];
    client.attach(&surface, width as i32, height as i32);
    h.roundtrip_client(locker);
    let output = h.wire.inner.output.name();

    let mut lp = h.policy_loop();
    std::mem::swap(&mut lp.inner.comp, &mut h.wire.inner.comp);
    assert_transient_rows(&lp, child_id, Some(parent_id));
    let mut edges = watch_projection(&mut lp);
    std::mem::swap(&mut lp.state, &mut h.wire.state);
    lp.state.session_lock.mark_built(&output);
    lp.state.session_lock.mark_presented(&output);
    world::comp::session_lock::service(&mut lp);
    assert_eq!(
        world::comp::session_lock::phase(&lp),
        dispatcher::wayland::sessionlock::Phase::Locked
    );
    let snapshot = policy_host::project(&lp, projection_identity(), &ReadScopes::All);
    assert!(windows_list(&snapshot, json!({})).is_empty());
    assert_transient_prop(&snapshot, "surfaces", child_id, &Value::Null);
    assert!(snapshot.windows.is_empty());
    let window_path = format!("windows.s{child_id}");
    let changes = prop_changes(&mut edges, &mut lp);
    assert_transient_changes(
        &changes,
        child_id,
        &["surfaces"],
        PropValue::U64(parent_id),
        PropValue::null(),
    );
    let (PropValue::WindowRow(old), PropValue::Null(())) = &changes[&window_path] else {
        panic!("expected the child window row to disappear");
    };
    assert_eq!(old.transient_for, Some(parent_id));
    assert_no_transient_changes(&mut edges, &mut lp);

    std::mem::swap(&mut lp.state, &mut h.wire.state);
    lock.unlock_and_destroy();
    h.dispatch_before_drain();
    std::mem::swap(&mut lp.state, &mut h.wire.state);
    lp.drain_protocol();
    world::comp::session_lock::service(&mut lp);
    assert!(!world::comp::session_lock::active(&lp));
    assert_transient_rows(&lp, child_id, Some(parent_id));
    let changes = prop_changes(&mut edges, &mut lp);
    assert_transient_changes(
        &changes,
        child_id,
        &["surfaces"],
        PropValue::null(),
        PropValue::U64(parent_id),
    );
    let (PropValue::Null(()), PropValue::WindowRow(new)) = &changes[&window_path] else {
        panic!("expected the child window row to return");
    };
    assert_eq!(new.transient_for, Some(parent_id));
    assert_no_transient_changes(&mut edges, &mut lp);
}

#[test]
fn requester_fits_the_parent_output_inside_its_exclusive_zone() {
    let mut h = Harness::two_outputs();
    let display = h.client.bind_output(1);
    let panel = h.client.create_surface();
    let layer = h
        .client
        .layer_on_output(&panel, "requester-test-panel", Some(&display));
    layer.set_anchor(Anchor::Bottom | Anchor::Left | Anchor::Right);
    layer.set_size(0, 48);
    layer.set_exclusive_zone(48);
    h.client.commit(&panel);
    h.roundtrip();
    h.client.attach(&panel, 1920, 48);
    h.roundtrip();

    let (root, _, top) = h.mapped_toplevel(1040, 680);
    let (_, parent) = window(&h, &root);
    let normal = mapped_dialog(&mut h, &top, 615, 450);
    let oversized = mapped_dialog(&mut h, &top, 2000, 450);
    let too_tall = mapped_dialog(&mut h, &top, 615, 1200);
    let cases = [
        (window(&h, &normal).1, (3225, 582)),
        (window(&h, &oversized).1, (1920, 582)),
        (window(&h, &too_tall).1, (3225, 0)),
    ];
    let mut lp = h.policy_loop();
    let other_output = h
        .wire
        .inner
        .space
        .state
        .outputs()
        .find(|output| output.name() == "testkit-1")
        .unwrap()
        .clone();
    let space = &mut lp.inner.host_space_mut().state;
    space.map_output(&other_output, (1920, 0));
    space.map_element(parent, (3120, 620), false);
    assert_ne!(lp.inner.active_output(), &other_output);
    std::mem::swap(&mut lp.inner.comp, &mut h.wire.inner.comp);
    for (dialog, expected) in cases {
        lp.inner
            .window_lifecycle_mut()
            .incoming
            .push(WindowLifecycleEvent::InitialMap(dialog.clone()));
        frames::hook::window::interface::drain_lifecycle(&mut lp);
        assert_eq!(
            lp.inner.host_space().state.element_location(&dialog),
            Some(expected.into())
        );
    }
}

#[test]
fn requester_uses_normal_placement_when_its_parents_output_is_unplugged() {
    let mut h = Harness::two_outputs();
    let (root, _, top) = h.mapped_toplevel(1040, 680);
    let child = mapped_dialog(&mut h, &top, 615, 450);
    let (_, parent) = window(&h, &root);
    let (_, dialog) = window(&h, &child);
    let unplugged = h
        .wire
        .inner
        .space
        .state
        .outputs()
        .find(|output| output.name() == "testkit-1")
        .unwrap()
        .clone();
    let mut lp = h.policy_loop();
    std::mem::swap(&mut lp.inner.comp, &mut h.wire.inner.comp);
    let space = &mut lp.inner.host_space_mut().state;
    space.map_output(&unplugged, (1920, 0));
    space.map_element(parent.clone(), (3120, 620), false);
    space.unmap_output(&unplugged);
    policy_host::control::refresh_default_output(&mut lp);
    let output = lp.inner.active_output().name();
    let usable = smithay::utils::Rectangle::new((20, 30).into(), (1000, 900).into());
    lp.inner.comp.usable.insert(output, usable);
    lp.inner
        .window_lifecycle_mut()
        .incoming
        .push(WindowLifecycleEvent::InitialMap(dialog.clone()));
    frames::hook::window::interface::drain_lifecycle(&mut lp);
    let space = &lp.inner.host_space().state;
    assert_eq!(space.element_location(&parent), Some((3120, 620).into()));
    assert!(usable.contains_rect(space.element_geometry(&dialog).unwrap()));
}

#[test]
fn raising_a_requester_cannot_register_its_parent_in_another_world() {
    let mut h = Harness::new();
    let (root, _, top) = h.mapped_toplevel(128, 96);
    let child = mapped_dialog(&mut h, &top, 64, 48);
    let (_, parent) = window(&h, &root);
    let (_, requester) = window(&h, &child);
    let (parent_uuid, child_uuid) = (parent.uuid().unwrap(), requester.uuid().unwrap());
    let mut lp = h.policy_loop();
    let world = world::world::manager::MAIN_WORLD;
    let other = lp.inner.worlds.add(world::kind::build::base::spatial(
        uuid::Uuid::now_v7(),
        "requester-test-world",
        Vec::new(),
        &lp.inner.kernel,
    ));
    lp.inner.space_of_mut(world).state.unmap_elem(&parent);
    lp.inner
        .space_of_mut(other)
        .state
        .map_element(parent, (0, 0), false);
    lp.inner.raise_drawable_of(world, child_uuid);
    lp.inner.raise_drawable_of(other, parent_uuid);
    std::mem::swap(&mut lp.inner.comp, &mut h.wire.inner.comp);
    world::comp::visibility::sync_tiers(&mut lp);
    lp.inner.raise_drawable_of(world, child_uuid);
    assert_eq!(lp.inner.drawable_order(), vec![child_uuid]);
    assert!(
        lp.inner
            .worlds
            .get(other)
            .storage()
            .get(&DRAW_ORDER)
            .key(ComponentId(parent_uuid))
            .is_some()
    );
}

#[test]
fn nested_requester_stays_above_its_direct_parent_when_the_family_moves() {
    let mut h = Harness::new();
    let (root, _, top) = h.mapped_toplevel(128, 96);
    let dialog = mapped_dialog(&mut h, &top, 64, 48);
    let (_, dialog_window) = window(&h, &dialog);
    // Use the real foreign export/import path for the innermost dialog.
    let native = Arc::new(Native {
        conn: h.client.connection(),
        surface: dialog.clone(),
    });
    let export =
        while_pumping(&mut h, move || toolkit::window_parent::Export::new(native)).unwrap();
    let client = h.add_client();
    let leaf = h.extra_clients[client].create_surface();
    let (_xdg, _top) = h.extra_clients[client].toplevel(&leaf);
    let (ctx, native) = requester(&mut h, client, &leaf);
    let _import = bind(&ctx, &native, export.handle());
    h.extra_clients[client].commit(&leaf);
    h.roundtrip_client(client);
    h.extra_clients[client].attach(&leaf, 32, 24);
    h.roundtrip_client(client);
    h.tick_frame();
    let (peer, _, _) = h.mapped_toplevel(80, 60);
    let (root_id, root_window) = window(&h, &root);
    let (dialog_id, _) = window(&h, &dialog);
    let peer_uuid = window(&h, &peer).1.uuid().unwrap();
    let leaf_record = h.record(&h.handle_of_client(client, &leaf)).unwrap();
    let leaf_id = leaf_record.id();
    let expected = vec![
        leaf_record.uuid().unwrap(),
        dialog_window.uuid().unwrap(),
        root_window.uuid().unwrap(),
        peer_uuid,
    ];
    let mut lp = h.policy_loop();
    std::mem::swap(&mut lp.inner.comp, &mut h.wire.inner.comp);
    for &id in expected.iter().rev() {
        lp.inner.raise_drawable(id);
    }
    world::comp::visibility::sync_tiers(&mut lp);
    for id in [dialog_id, root_id, leaf_id] {
        let generation = lp.inner.comp.registry.get(id).unwrap().generation();
        for op in [
            WindowOp::Raise {
                id: id.0,
                generation,
            },
            WindowOp::Focus {
                id: id.0,
                generation,
                raise: true,
            },
        ] {
            lp.inner.raise_drawable(peer_uuid);
            let reply = policy_host::control::window(&mut lp, &op)
                .unwrap()
                .wire_json();
            frames::hook::window::interface::drain_lifecycle(&mut lp);
            assert_eq!(lp.inner.drawable_order(), expected);
            if matches!(op, WindowOp::Focus { .. }) {
                assert_eq!(reply["focused"], true);
            }
        }
    }
    let generation = lp.inner.comp.registry.get(leaf_id).unwrap().generation();
    policy_host::control::window(
        &mut lp,
        &WindowOp::Lower {
            id: leaf_id.0,
            generation,
        },
    )
    .unwrap();
    assert_eq!(
        lp.inner.drawable_order(),
        vec![peer_uuid, expected[0], expected[1], expected[2]]
    );
}

fn mapped_dialog(h: &mut Harness, parent: &XdgToplevel, width: i32, height: i32) -> WlSurface {
    let surface = h.client.create_surface();
    let (_xdg, top) = h.client.toplevel(&surface);
    top.set_parent(Some(parent));
    h.client.commit(&surface);
    h.roundtrip();
    h.client.attach(&surface, width, height);
    h.roundtrip();
    h.tick_frame();
    surface
}

fn window(h: &Harness, surface: &WlSurface) -> (surfaces::SurfaceId, smithay::desktop::Window) {
    let handle = h.handle_of(surface);
    let record = h.record(&handle).unwrap();
    let window = h
        .wire
        .inner
        .space
        .state
        .elements()
        .find(|w| w.uuid() == record.uuid())
        .unwrap();
    (record.id(), window.clone())
}

fn service_close(h: &mut Harness, lp: &mut Loop) {
    let host = &mut h.wire.inner;
    std::mem::swap(&mut lp.inner.comp, &mut host.comp);
    lp.inner
        .window_lifecycle_mut()
        .incoming
        .append(&mut host.lifecycle[host.active_world]);
    lp.inner.host_space_mut().state.refresh();
    frames::hook::window::interface::drain_lifecycle(lp);
    world::comp::visibility::sync_tiers(lp);
    std::mem::swap(&mut lp.inner.comp, &mut host.comp);
}

fn requester(h: &mut Harness, client: usize, surface: &WlSurface) -> (Context, Arc<Native>) {
    let ctx = Context::default();
    let native = Arc::new(Native {
        conn: h.extra_clients[client].connection(),
        surface: surface.clone(),
    });
    toolkit::decorations::initialise_frame(&ctx);
    let display_owner = native.clone();
    let context = ctx.clone();
    while_pumping(h, move || {
        toolkit::window_parent::install_importer(&context, display_owner)
    });
    (ctx, native)
}

fn bind(ctx: &Context, native: &Native, parent: &str) -> Option<Box<dyn Send + Sync>> {
    let id = ViewportId::ROOT;
    toolkit::window_parent::set_parent(ctx, id, parent);
    let hook = ctx
        .data(|data| data.get_temp::<Hook>(Id::unique("toolkit.native-corner-owner")))
        .unwrap();
    hook(
        ctx,
        id,
        native.window_handle().unwrap().as_raw(),
        native.display_handle().unwrap().as_raw(),
    )
}

#[test]
fn requester_still_maps_when_parent_is_unusable() {
    for (parent, missing_protocol) in [
        ("", false),
        ("wayland:", false),
        ("wayland:bad handle", false),
        ("x11:42", false),
        ("wayland:unknown", false),
        ("wayland:unused", true),
    ] {
        let mut h = Harness::new();
        if missing_protocol {
            let global = h
                .wire
                .state
                .xdg_foreign_state
                .xdg_foreign_state
                .importer_global();
            h.wire
                .state
                .output
                .display_handle
                .remove_global::<dispatcher::state::Dispatch>(global);
        }
        let client = h.add_client();
        let surface = h.extra_clients[client].create_surface();
        let (_xdg, _top) = h.extra_clients[client].toplevel(&surface);
        let (ctx, native) = requester(&mut h, client, &surface);
        let _guards = bind(&ctx, &native, parent);
        h.extra_clients[client].commit(&surface);
        h.roundtrip_client(client);
        h.extra_clients[client].attach(&surface, 64, 48);
        h.roundtrip_client(client);
        h.tick_frame();
        let handle = h.handle_of_client(client, &surface);
        let record = h.record(&handle).unwrap();
        assert!(record.mapped());
        assert!(record.transient_for().is_none());
    }
}
