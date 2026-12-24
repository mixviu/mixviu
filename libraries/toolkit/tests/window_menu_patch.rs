// SPDX-License-Identifier: MIT OR Apache-2.0
//! Refresh guard for the viewport-scoped Wayland window-menu bridge.
#[test]
fn window_menu_bridge_survives_vendor_refresh() {
    let bridge = include_str!("../../../vendor/eframe/src/native/winit_integration.rs");
    assert!(bridge.contains("(\"eframe.window-menu\", viewport)"));
    assert!(bridge.contains("remove_temp::<egui::Pos2>(key)"));
    assert!(bridge.contains("RawDisplayHandle::Wayland"));
    assert!(bridge.contains("window.scale_factor() as f32 * ctx.zoom_factor()"));
    assert!(bridge.contains("window.show_window_menu(winit::dpi::PhysicalPosition::new("));
    for renderer in [
        include_str!("../../../vendor/eframe/src/native/wgpu_integration.rs"),
        include_str!("../../../vendor/eframe/src/native/glow_integration.rs"),
    ] {
        assert!(renderer.contains("viewport_id, &window)"));
        assert!(renderer.contains("show_window_menu(&egui_ctx, ids.this, window)"));
    }
}

#[test]
fn xkb_actions_are_taken_before_the_physical_key_fallback() {
    let integration = include_str!("../../../vendor/eframe/src/native/epi_integration.rs");
    assert!(integration.contains("super::keyboard::group_action"));
    assert!(
        integration.find("super::keyboard::group_action").unwrap()
            < integration
                .find("egui_winit.on_window_event(window, event)")
                .unwrap()
    );
    let bridge = include_str!("../../../vendor/eframe/src/native/keyboard.rs");
    assert!(bridge.contains("eframe.xkb-group-action"));
    assert!(bridge.contains("Key::Unidentified(NativeKey::Xkb"));
    assert!(bridge.contains("NamedKey::GroupNext"));
    assert!(bridge.contains("keys.remove(&physical)"));
    for renderer in [
        include_str!("../../../vendor/eframe/src/native/wgpu_integration.rs"),
        include_str!("../../../vendor/eframe/src/native/glow_integration.rs"),
    ] {
        let renderer = renderer.split_whitespace().collect::<String>();
        let call = renderer
            .split("integration.on_window_event(")
            .nth(1)
            .expect("renderer must pass its viewport to the shared input bridge");
        assert!(call.split("event,").next().unwrap().contains("viewport_id"));
    }
}
