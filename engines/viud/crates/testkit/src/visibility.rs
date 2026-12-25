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
    assert!(words.contains("must span the whole output area"));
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
