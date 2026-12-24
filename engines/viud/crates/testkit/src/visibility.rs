// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright 2026 Mark Constable <mc@mixviu.ai>

use crate::Harness;
use crate::client::{ClientState, find_in};
use protocol::mixviu_surface_visibility_manager_v1::MixviuSurfaceVisibilityManagerV1 as Manager;
use protocol::mixviu_surface_visibility_v1::MixviuSurfaceVisibilityV1 as Watcher;
use wayland_client::delegate_noop;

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
delegate_noop!(ClientState: ignore Watcher);

#[test]
fn visibility_rejects_a_non_layer_surface() {
    let mut h = Harness::new();
    let surface = h.client.create_surface();
    let (name, _) = find_in(&h.client.state.globals, "mixviu_surface_visibility_manager_v1");
    let qh = h.client.qh();
    let manager: Manager = h.client.registry().bind(name, 1, qh, ());
    let _watcher = manager.get_visibility(&surface, qh, ());
    let error = h.roundtrip_expecting_error();
    assert_eq!(error.object_interface, "mixviu_surface_visibility_manager_v1");
    assert_eq!(error.code, 0);
    // The system Wayland client does not retain the diagnostic text.
    assert!(error.message.is_empty() || error.message.contains("layer surface"));
}
