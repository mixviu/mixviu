// SPDX-License-Identifier: MIT OR Apache-2.0
use super::*;

// Each proof runs through the session-user fixture, including under root.
macro_rules! map_test {
    ($name:ident, $body:block) => {
        #[test]
        #[ignore = "CBC render-node proof with the compositor and Bus binaries"]
        fn $name() {
            if skip_or_reexec(concat!("maps::", stringify!($name))) {
                return;
            }
            $body
        }
    };
}

impl Fixture {
    fn type_key(&mut self) {
        self.bus
            .call(COMP, "comp.input.key", json!({"seat":"human","key":"r"}));
        self.pump_for(30);
    }

    fn keyboard(&self, seat: &str) -> Value {
        self.bus
            .call(COMP, "comp.props.get", json!({"path":"input.seats"}))[seat]["keyboard_focus"]
            .clone()
    }

    fn check_map(&mut self, mut child: Pattern, name: &str, grant: bool) {
        let deadline = Instant::now() + Duration::from_secs(5);
        while self.app_row(name).is_none() {
            assert!(Instant::now() < deadline, "{name} did not map");
            self.pump_for(10);
            child.pump();
        }
        self.pump_for(60);
        child.roundtrip();
        let row = self.app_row(name).unwrap();
        assert_eq!(row["activated"], grant, "{name}: {row}");
        if grant {
            assert_eq!(self.keyboard("human")["id"], row["id"]);
            assert_eq!(child.state.keyboard_focus.as_ref(), Some(&child.surface));
            let before = child.state.keys;
            self.type_key();
            child.roundtrip();
            assert!(child.state.keys > before, "no typing in {name}");
        } else {
            assert_ne!(self.keyboard("human")["id"], row["id"]);
        }
        child.destroy_window();
        self.pump_for(60);
    }

    fn reply(&mut self, grant: bool) {
        let child = self.a.another_window("example.reply");
        self.check_map(child, "example.reply", grant);
    }

    fn after_guard(&mut self) {
        self.pump_for(100);
        self.focus("a", true);
        self.type_key();
        self.reply(true);
    }

    fn bottom_press(&mut self) {
        self.bus.call(
            COMP,
            "comp.input.pointer.move",
            json!({"seat":"human","output":"headless-0","x":900,"y":700}),
        );
        self.click("human");
        self.pump_for(50);
    }
}

map_test!(placement_focus_15_reply_and_agent_keyboard, {
    let mut f = Fixture::new("map-reply", true, 30, "titlebar");
    f.pump_for(550);
    f.motion("agent", "b", 50, 80);
    f.click("agent");
    f.pump_for(50);
    let agent = f.keyboard("agent");
    assert_eq!(agent["id"], f.row("b")["id"]);
    f.type_key();
    assert!(f.a.state.keys > 0);
    let child = f.a.another_window("example.reply");
    f.pump_for(80);
    assert_eq!(
        f.keyboard("human"),
        target(&f.app_row("example.reply").unwrap())
    );
    assert_eq!(f.keyboard("agent"), agent);
    f.check_map(child, "example.reply", true);
});

map_test!(placement_focus_16_stale_press, {
    let mut f = Fixture::new("map-stale", true, 30, "titlebar");
    f.type_key();
    f.pump_for(3100);
    f.motion("human", "a", 50, 80);
    f.reply(false);
    f.assert_focus("a");
});

map_test!(placement_focus_17_agent_only, {
    let mut f = Fixture::new("map-agent", true, 30, "titlebar");
    f.pump_for(550);
    f.bus.call(
        COMP,
        "comp.input.key",
        json!({"seat":"agent","key":"r","window":target(&f.row("a"))}),
    );
    f.pump_for(30);
    assert!(f.a.state.keys > 0);
    f.reply(false);
    assert_eq!(f.keyboard("human")["id"], f.row("a")["id"]);
});

map_test!(placement_focus_18_reentered, {
    let mut f = Fixture::new("map-enter", true, 30, "titlebar");
    f.type_key();
    f.focus("b", true);
    f.focus("a", true);
    f.reply(false);
    f.assert_focus("a");
});

map_test!(placement_focus_19_newer_press_elsewhere, {
    let mut f = Fixture::new("map-elsewhere", true, 30, "titlebar");
    // B holds the implicit pointer grab. A second button reaches B without
    // moving the keyboard, so only the latest recipient can veto this map.
    f.motion("human", "b", 50, 80);
    f.button("human", "press");
    f.focus("a", true);
    f.type_key();
    let enters = f.a.state.keyboard_enters;
    let buttons = f.b.state.pointer_buttons;
    right_button(&f, "press");
    right_button(&f, "release");
    f.button("human", "release");
    f.assert_focus("a");
    assert!(f.b.state.pointer_buttons >= buttons + 3);
    assert_eq!(f.a.state.keyboard_enters, enters);
    f.reply(false);
    f.assert_focus("a");
});

map_test!(placement_focus_20_background, {
    let mut f = Fixture::new("map-background", true, 30, "titlebar");
    f.type_key();
    let other = f.b.another_window("example.other");
    f.check_map(other, "example.other", false);
    f.assert_focus("a");
});

map_test!(placement_focus_21_parent, {
    let mut f = Fixture::new("map-parent", true, 30, "titlebar");
    f.type_key();
    let _other = f.b.dialog("example.other", 0xff222222);
    f.pump_for(80);
    assert_eq!(f.app_row("example.other").unwrap()["activated"], false);
    f.assert_focus("a");
    let (dialog, _, _) = f.a.dialog("example.dialog", 0xff222222);
    f.pump_for(80);
    assert_eq!(f.a.state.keyboard_focus, Some(dialog));
    assert_eq!(f.app_row("example.dialog").unwrap()["activated"], true);
});

map_test!(placement_focus_22_pointer_grab_and_release, {
    let mut f = Fixture::new("map-grab", true, 30, "titlebar");
    f.motion("human", "a", 50, 80);
    f.button("human", "press");
    f.reply(false);
    f.button("human", "release");
    f.reply(true);
});

map_test!(placement_focus_23_popup, {
    let mut f = Fixture::new("map-popup", true, 30, "titlebar");
    f.motion("human", "a", 50, 80);
    f.button("human", "press");
    f.pump_for(40);
    let (surface, popup) = f.a.popup(true);
    f.button("human", "release");
    f.pump_for(50);
    assert_eq!(f.a.state.keyboard_focus.as_ref(), Some(&surface));
    f.reply(false);
    assert_eq!(f.a.state.keyboard_focus.as_ref(), Some(&surface));
    popup.destroy();
    surface.destroy();
    f.a.roundtrip();
    // Smithay drops the ended popup's pointer grab on the next pointer event.
    f.motion("human", "a", 51, 80);
    f.after_guard();
});

map_test!(placement_focus_24_layers, {
    use wayland_protocols_wlr::layer_shell::v1::client::{
        zwlr_layer_shell_v1::Layer, zwlr_layer_surface_v1::KeyboardInteractivity,
    };
    let mut f = Fixture::new("map-layers", true, 30, "titlebar");
    for mode in [
        KeyboardInteractivity::Exclusive,
        KeyboardInteractivity::OnDemand,
    ] {
        let (surface, role) = f.a.layer("viu-panel-bottom", Layer::Overlay, 0xff222222);
        role.set_keyboard_interactivity(mode);
        surface.commit();
        f.pump_for(60);
        if mode == KeyboardInteractivity::OnDemand {
            f.bottom_press();
        }
        f.type_key();
        assert_eq!(f.a.state.keyboard_focus.as_ref(), Some(&surface));
        f.reply(false);
        assert_eq!(f.a.state.keyboard_focus.as_ref(), Some(&surface));
        role.destroy();
        surface.destroy();
        f.after_guard();
    }
});

map_test!(placement_focus_25_lock, {
    let mut f = Fixture::new("map-locked", true, 30, "titlebar");
    f.type_key();
    let lock = f.b.lock_session();
    f.pump_for(60);
    let before = f.keyboard("human");
    // Window listings are redacted while locked. Observe the committed
    // client directly, including any short-lived keyboard enter.
    let mut child = f.a.another_window("example.locked");
    child.roundtrip();
    f.pump_for(100);
    child.roundtrip();
    assert_eq!(child.state.keyboard_enters, 0);
    assert!(!child.state.activated);
    assert_eq!(f.keyboard("human"), before);
    lock.unlock_and_destroy();
    f.b.roundtrip();
    f.pump_for(100);
    assert_eq!(f.app_row("example.locked").unwrap()["activated"], false);
    f.focus("a", true);
    f.type_key();
    child.remap();
    f.check_map(child, "example.locked", true);
});

map_test!(placement_focus_41_unlock_after_the_window_went, {
    for gone in ["unmapped", "destroyed"] {
        let mut f = Fixture::new("map-unlock", false, 0, "titlebar");
        // Still there: the keyboard goes back to it, though b is above it.
        f.bus.call(COMP, "comp.window.raise", target(&f.row("b")));
        f.assert_focus("a");
        // lock_session waits for ext_session_lock_v1.locked on each request.
        let lock = f.b.lock_session();
        lock.unlock_and_destroy();
        f.b.roundtrip();
        f.pump_for(100);
        f.assert_focus("a");

        let order = f.survivors("a");
        let lock = f.b.lock_session();
        let counts = |f: &Fixture| {
            [&f.a, &f.b].map(|client| (client.state.keyboard_enters, client.state.keys))
        };
        let before = counts(&f);
        if gone == "unmapped" {
            f.a.unmap();
        } else {
            f.a.destroy_window();
        }
        f.pump_for(60);
        // This locker maps no lock surface, so there is no keyboard target.
        let reply = f
            .bus
            .request(COMP, "comp.input.key", json!({"seat":"human","key":"r"}));
        assert_eq!(reply["body"]["error_code"], "no_keyboard_target");
        f.pump_for(40);
        assert_eq!(counts(&f), before);
        lock.unlock_and_destroy();
        f.b.roundtrip();
        f.pump_for(100);
        f.check_receiver("b", order);
    }
});

map_test!(placement_focus_26_other_workspace, {
    let mut f = Fixture::new("map-away", true, 30, "titlebar");
    f.bus.call(
        COMP,
        "comp.workspaces.set_count",
        json!({"count":2,"persist":false}),
    );
    f.bus.call(
        COMP,
        "comp.window.expect",
        json!({"app_id":"example.away","workspace":2,"placement":"floating"}),
    );
    f.type_key();
    let away = f.a.another_window("example.away");
    f.pump_for(80);
    assert_eq!(f.app_row("example.away").unwrap()["workspace"], 2);
    f.check_map(away, "example.away", false);
    f.assert_focus("a");
    f.reply(true);
});

// Compare surviving windows in both stacks. The published stack also
// contains layers, and an unmapped window can retain its placement.
struct Survivors {
    windows: Vec<Value>,
    stacks: [Value; 2],
}

impl Fixture {
    fn survivors(&self, name: &str) -> Survivors {
        self.without(&self.row(name))
    }

    fn without(&self, row: &Value) -> Survivors {
        Survivors {
            windows: self
                .rows()
                .as_array()
                .unwrap()
                .iter()
                .filter(|r| r["id"] != row["id"])
                .map(|r| r["id"].clone())
                .collect(),
            stacks: self.stack_orders(),
        }
    }

    fn check_receiver(&mut self, name: &str, before: Survivors) {
        self.check_receiver_window(name, None, before);
    }

    fn check_receiver_window(&mut self, name: &str, window: Option<Value>, before: Survivors) {
        self.pump_for(70);
        let keys = (self.a.state.keys, self.b.state.keys);
        let reply = self
            .bus
            .request(COMP, "comp.input.key", json!({"seat":"human","key":"r"}));
        self.pump_for(40);
        let expected = match name {
            "a" => (2, 0),
            "b" => (0, 2),
            "none" => (0, 0),
            _ => unreachable!(),
        };
        assert_eq!(
            (self.a.state.keys - keys.0, self.b.state.keys - keys.1),
            expected,
            "receiver {name}: {reply}"
        );
        let wanted = if name == "none" {
            assert!(reply.to_string().contains("no_keyboard_target"), "{reply}");
            Value::Null
        } else {
            target(&window.unwrap_or_else(|| self.row(name)))
        };
        assert_eq!(self.keyboard("human"), wanted);
        for row in self.rows().as_array().unwrap() {
            assert_eq!(row["focused"], row["id"] == wanted["id"], "{row}");
            assert_eq!(row["activated"], row["id"] == wanted["id"], "{row}");
        }
        let remaining = |stack: Value| {
            let mut ids = stack.as_array().unwrap().clone();
            ids.retain(|id| before.windows.contains(id));
            ids
        };
        assert_eq!(
            self.stack_orders().map(remaining),
            before.stacks.map(remaining)
        );
    }
}

map_test!(placement_focus_51_remap_after_return, {
    let mut f = Fixture::new("close-remap", false, 0, "titlebar");
    f.assert_focus("a");
    let order = f.survivors("a");
    f.a.unmap();
    f.check_receiver("b", order);
    assert!(f.b.state.activated);
    f.a.map_again();
    f.pump_for(70);
    f.check_receiver("b", f.without(&Value::Null));
    // Check the actual xdg configures as well as the published focus rows.
    assert!(!f.a.state.activated);
    assert!(f.b.state.activated);
});

map_test!(placement_focus_52_layer_relinquishes_keyboard, {
    for (locked, mode) in [
        (false, KeyboardInteractivity::None),
        (true, KeyboardInteractivity::None),
        (true, KeyboardInteractivity::OnDemand),
    ] {
        let mut f = Fixture::new("close-layer", false, 0, "titlebar");
        let order = f.survivors("a");
        let (_reporter, layer, role) = f.launch_panel(KeyboardInteractivity::Exclusive);
        assert_eq!(f.a.state.keyboard_focus.as_ref(), Some(&layer));
        let lock = locked.then(|| f.b.lock_session());
        f.a.destroy_window();
        role.set_keyboard_interactivity(mode);
        layer.commit();
        f.a.roundtrip();
        if let Some(lock) = lock {
            lock.unlock_and_destroy();
            f.b.roundtrip();
        }
        f.check_receiver("b", order);
    }
});

map_test!(placement_focus_53_popup_outlasts_latch, {
    popup_outlasts_latch(KeyboardInteractivity::None, Latches::Single);
});

map_test!(placement_focus_58_popup_delays_on_demand_downgrade, {
    popup_outlasts_latch(KeyboardInteractivity::OnDemand, Latches::Single);
});

map_test!(placement_focus_62_two_releases_under_one_popup, {
    popup_outlasts_latch(KeyboardInteractivity::OnDemand, Latches::Sequential);
});

map_test!(placement_focus_65_overlapping_latches_under_one_popup, {
    popup_outlasts_latch(KeyboardInteractivity::OnDemand, Latches::Overlap);
});

map_test!(placement_focus_66_new_layer_role_under_popup, {
    popup_outlasts_latch(KeyboardInteractivity::OnDemand, Latches::Retake);
});

enum Latches {
    Single,
    Sequential,
    Overlap,
    Retake,
}

fn popup_outlasts_latch(mode: KeyboardInteractivity, latches: Latches) {
    let mut f = Fixture::new("close-latch-popup", false, 0, "titlebar");
    f.assert_focus("a");
    let order = f.survivors("a");
    let (_reporter, layer, role) = f.launch_panel(KeyboardInteractivity::Exclusive);
    f.bottom_press();
    let (surface, popup) = f.a.layer_popup_grabbed(&role, true);
    assert_eq!(f.a.state.keyboard_focus.as_ref(), Some(&surface));
    assert!(!f.b.state.activated);
    f.a.destroy_window();
    let latch = |f: &Fixture| {
        let focus = f.bus.call(COMP, "comp.props.get", json!({"path":"focus"}));
        focus["exclusive_latch"].clone()
    };
    let first = latch(&f);
    assert!(first.is_number());
    let release = |f: &mut Fixture| {
        role.set_keyboard_interactivity(mode);
        layer.commit();
        f.a.roundtrip();
        f.pump_for(70);
    };
    if !matches!(latches, Latches::Overlap) {
        release(&mut f);
        assert!(latch(&f).is_null());
    }
    if matches!(latches, Latches::Retake) {
        layer.attach(None, 0, 0);
        layer.commit();
        role.destroy();
        let (_, replacement) = f.a.layer_on(
            Some(layer.clone()),
            "viu-panel-bottom",
            Layer::Overlay,
            0xff222222,
        );
        replacement.set_keyboard_interactivity(mode);
        layer.commit();
        f.a.roundtrip();
        f.pump_for(70);
    }
    if matches!(latches, Latches::Sequential | Latches::Overlap) {
        let (other, role) = f.b.layer("prompt", Layer::Overlay, 0xff333333);
        role.set_keyboard_interactivity(KeyboardInteractivity::Exclusive);
        other.commit();
        f.b.roundtrip();
        f.pump_for(70);
        let second = latch(&f);
        assert!(second.is_number());
        assert_ne!(second, first);
        if matches!(latches, Latches::Overlap) {
            release(&mut f);
            assert_eq!(latch(&f), second);
        }
        assert_eq!(f.a.state.keyboard_focus.as_ref(), Some(&surface));
        role.set_keyboard_interactivity(KeyboardInteractivity::OnDemand);
        other.commit();
        f.b.roundtrip();
        f.pump_for(70);
        assert!(latch(&f).is_null());
    }
    let keys = f.a.state.keys;
    f.type_key();
    assert_eq!(f.a.state.keyboard_focus.as_ref(), Some(&surface));
    assert_eq!(f.a.state.keys, keys + 2);
    assert!(!f.b.state.activated, "popup still has the keyboard");
    popup.destroy();
    surface.destroy();
    f.a.roundtrip();
    f.check_receiver("b", order);
    assert!(f.b.state.activated);
}

map_test!(placement_focus_63_unlock_after_popup_destroyed, {
    unlock_after_popup_destroyed(false);
});

map_test!(placement_focus_67_popup_destroyed_with_lock_request, {
    unlock_after_popup_destroyed(true);
});

fn unlock_after_popup_destroyed(same_batch: bool) {
    let mut f = Fixture::new("unlock-popup", false, 0, "titlebar");
    f.motion("human", "a", 50, 80);
    f.button("human", "press");
    f.pump_for(40);
    let (surface, popup) = f.a.popup(true);
    f.button("human", "release");
    f.bus.call(COMP, "comp.window.raise", target(&f.row("b")));
    f.pump_for(70);
    let order = f.without(&Value::Null);
    assert_eq!(order.stacks[0][0], f.row("b")["id"]);
    assert_eq!(f.a.state.keyboard_focus.as_ref(), Some(&surface));
    // Use one connection so the lock and teardown are flushed in order.
    let lock = if same_batch {
        f.a.request_lock()
    } else {
        f.b.lock_session()
    };
    popup.destroy();
    surface.destroy();
    if same_batch {
        f.a.wait_locked(Instant::now() + Duration::from_secs(5));
    }
    f.a.roundtrip();
    lock.unlock_and_destroy();
    f.pump_for(70);
    f.check_receiver("a", order);
}

map_test!(placement_focus_68_unlock_after_new_window_role, {
    let mut f = Fixture::new("unlock-retake", true, 0, "titlebar");
    f.motion("human", "b", 50, 80);
    f.pump_for(60);
    f.focus("a", true);
    f.pump_for(60);
    f.assert_focus("a");
    assert_eq!(f.human_pointer()["pointer_focus"]["id"], f.row("b")["id"]);
    let old = f.row("a");
    let order = f.without(&old);
    let lock = f.b.lock_session();
    f.a.retake_role_batched("example.replacement");
    f.pump_for(70);
    lock.unlock_and_destroy();
    f.b.roundtrip();
    f.pump_for(70);
    let new = f.app_row("example.replacement").unwrap();
    assert_eq!(new["id"], old["id"]);
    assert_ne!(new["generation"], old["generation"]);
    f.check_receiver("b", order);
});

map_test!(placement_focus_64_latch_keeps_draw_order_rule, {
    let mut f = Fixture::new("latch-order", false, 0, "titlebar");
    f.bus.call(COMP, "comp.window.raise", target(&f.row("b")));
    f.assert_focus("a");
    let order = f.without(&Value::Null);
    assert_eq!(order.stacks[0][0], f.row("b")["id"]);
    let (_reporter, layer, role) = f.launch_panel(KeyboardInteractivity::Exclusive);
    assert_eq!(f.a.state.keyboard_focus.as_ref(), Some(&layer));
    role.destroy();
    layer.destroy();
    f.a.roundtrip();
    f.check_receiver("b", order);
});

map_test!(placement_focus_54_lock_refuses_visibility_changes, {
    let mut f = Fixture::new("close-locked-dialog", false, 0, "titlebar");
    f.bus.call(
        COMP,
        "comp.workspaces.set_count",
        json!({"count":2,"persist":false}),
    );
    f.focus("b", true);
    f.focus("a", false);
    f.type_key();
    let (surface, xdg, dialog) = f.a.dialog("example.dialog", 0xff222222);
    f.pump_for(70);
    let row = f.app_row("example.dialog").unwrap();
    assert_eq!(f.keyboard("human"), target(&row));
    let order = f.without(&row);
    assert_eq!(order.stacks[0][1], f.row("b")["id"]);
    let lock = f.b.lock_session();
    let mut hide = target(&row);
    hide["visible"] = json!(false);
    let mut send = target(&row);
    send["index"] = json!(2);
    for (op, args) in [
        ("comp.window.place", hide),
        ("comp.window.minimize", target(&row)),
        ("comp.window.send_to_workspace", send),
    ] {
        let reply = f.bus.request(COMP, op, args);
        assert!(reply.to_string().contains("locked"), "{op}: {reply}");
    }
    dialog.destroy();
    xdg.destroy();
    surface.destroy();
    f.a.roundtrip();
    lock.unlock_and_destroy();
    f.b.roundtrip();
    f.check_receiver("a", order);
});

map_test!(placement_focus_55_dialog_loses_inherited_stickiness, {
    let mut f = Fixture::new("close-locked-parent", false, 0, "titlebar");
    f.bus.call(
        COMP,
        "comp.workspaces.set_count",
        json!({"count":2,"persist":false}),
    );
    let (parent_surface, _xdg, parent) = f.a.dialog("example.parent", 0xff223344);
    parent.set_parent(None);
    parent_surface.commit();
    f.a.roundtrip();
    f.pump_for(70);
    let parent_row = f.app_row("example.parent").unwrap();
    f.bus.call(
        COMP,
        "comp.window.all_workspaces",
        json!({"id":f.row("a")["id"]}),
    );
    f.focus("b", true);
    f.focus("a", false);
    f.type_key();
    let (surface, _dialog_xdg, dialog) = f.a.dialog("example.dialog", 0xff222222);
    f.pump_for(70);
    let row = f.app_row("example.dialog").unwrap();
    let mut send = target(&row);
    send["index"] = json!(2);
    send["follow"] = json!(false);
    f.bus.call(COMP, "comp.window.send_to_workspace", send);
    f.pump_for(70);
    assert_eq!(f.app_row("example.dialog").unwrap()["workspace"], 2);
    assert_eq!(f.keyboard("human"), target(&row));
    let order = f.without(&row);
    assert_eq!(order.stacks[0][1], f.row("b")["id"]);
    let lock = f.b.lock_session();
    // A client can change its transient parent even under lock. The new
    // parent is on workspace one and does not confer all-workspaces.
    dialog.set_parent(Some(&parent));
    surface.commit();
    f.a.roundtrip();
    f.pump_for(70);
    lock.unlock_and_destroy();
    f.b.roundtrip();
    f.check_receiver_window("a", Some(parent_row), order);
});

impl Fixture {
    fn send_away(&mut self, row: &Value, workspace: u32) {
        let mut send = target(row);
        send["index"] = json!(workspace);
        send["follow"] = json!(false);
        self.bus.call(COMP, "comp.window.send_to_workspace", send);
        self.pump_for(70);
        let moved = self.app_row(row["app_id"].as_str().unwrap()).unwrap();
        assert_eq!(moved["workspace"], workspace);
    }
}

map_test!(placement_focus_56_minimise_dialog_under_latch, {
    let mut f = Fixture::new("close-minimised", false, 0, "titlebar");
    f.focus("b", true);
    f.focus("a", false);
    f.type_key();
    let _dialog = f.a.dialog("example.dialog", 0xff222222);
    f.pump_for(70);
    let row = f.app_row("example.dialog").unwrap();
    assert_eq!(f.keyboard("human"), target(&row));
    let order = f.without(&row);
    assert_eq!(order.stacks[0][1], f.row("b")["id"]);
    let (_reporter, layer, role) = f.launch_panel(KeyboardInteractivity::Exclusive);
    f.bus.call(COMP, "comp.window.minimize", target(&row));
    f.pump_for(70);
    assert_eq!(f.app_row("example.dialog").unwrap()["minimized"], true);
    assert_eq!(f.a.state.keyboard_focus.as_ref(), Some(&layer));
    role.destroy();
    layer.destroy();
    f.a.roundtrip();
    f.check_receiver("a", order);
});

map_test!(placement_focus_57_send_dialog_under_popup, {
    let mut f = Fixture::new("close-away-popup", false, 0, "titlebar");
    f.bus.call(
        COMP,
        "comp.workspaces.set_count",
        json!({"count":2,"persist":false}),
    );
    f.focus("b", true);
    f.focus("a", false);
    f.type_key();
    let (_surface, xdg, _dialog) = f.a.dialog("example.dialog", 0xff222222);
    f.pump_for(70);
    let row = f.app_row("example.dialog").unwrap();
    assert_eq!(f.keyboard("human"), target(&row));
    f.bus.call(
        COMP,
        "comp.input.pointer.move",
        json!({"seat":"human","window":target(&row),"x":50,"y":80}),
    );
    f.button("human", "press");
    f.pump_for(40);
    let (surface, popup) = f.a.popup_on(&xdg, true);
    f.button("human", "release");
    f.pump_for(50);
    assert_eq!(f.a.state.keyboard_focus.as_ref(), Some(&surface));
    let order = f.without(&row);
    assert_eq!(order.stacks[0][1], f.row("b")["id"]);
    f.send_away(&row, 2);
    assert_eq!(f.a.state.keyboard_focus.as_ref(), Some(&surface));
    popup.destroy();
    surface.destroy();
    f.a.roundtrip();
    f.check_receiver("a", order);
});

map_test!(placement_focus_59_parent_drops_stickiness, {
    let mut f = Fixture::new("close-unstick", false, 0, "titlebar");
    f.bus.call(
        COMP,
        "comp.workspaces.set_count",
        json!({"count":2,"persist":false}),
    );
    let parent = json!({"id":f.row("a")["id"]});
    f.bus
        .call(COMP, "comp.window.all_workspaces", parent.clone());
    f.focus("b", true);
    f.focus("a", false);
    f.type_key();
    let _dialog = f.a.dialog("example.dialog", 0xff222222);
    f.pump_for(70);
    let row = f.app_row("example.dialog").unwrap();
    f.send_away(&row, 2);
    assert_eq!(f.keyboard("human"), target(&row));
    let order = f.without(&row);
    assert_eq!(order.stacks[0][1], f.row("b")["id"]);
    f.bus.call(COMP, "comp.window.all_workspaces", parent);
    f.check_receiver("a", order);
});

map_test!(placement_focus_60_sticky_send_between_other_workspaces, {
    let mut f = Fixture::new("close-sticky-send", false, 0, "titlebar");
    f.bus.call(
        COMP,
        "comp.workspaces.set_count",
        json!({"count":3,"persist":false}),
    );
    f.bus.call(
        COMP,
        "comp.window.all_workspaces",
        json!({"id":f.row("a")["id"]}),
    );
    f.send_away(&f.row("b"), 2);
    f.bus
        .call(COMP, "comp.workspace.switch", json!({"index":2}));
    f.pump_for(70);
    f.focus("a", true);
    f.assert_focus("a");
    let row = f.row("a");
    assert_eq!(row["workspace"], 1);
    let order = f.without(&Value::Null);
    f.send_away(&row, 3);
    f.check_receiver("b", order);
});

map_test!(placement_focus_61_panel_pick_hidden_before_confirmation, {
    use smithay::utils::SERIAL_COUNTER;
    use wayland_client::Proxy as _;
    use wayland_protocols::xdg::shell::client::xdg_toplevel::State;
    use world::comp::latch;
    use world::order::track::base::DrawLayer;

    // Step the real seat and service separately so the change cannot race
    // a timer or a Bus round trip.
    let mut h = testkit::Harness::new();
    h.client.bind_keyboards();
    h.roundtrip();
    let (parent, _, top) = h.mapped_toplevel(120, 120);
    let (_, _, dialog) = h.mapped_toplevel(80, 80);
    dialog.set_parent(Some(&top));
    h.roundtrip();
    h.focus_keyboard(&parent);
    h.client.state.toplevel_configures.clear();
    let mut lp = h.policy_loop();
    std::mem::swap(&mut lp.state, &mut h.wire.state);
    std::mem::swap(&mut lp.inner.comp, &mut h.wire.inner.comp);
    for (uuid, _) in h.wire.inner.draw_orders[0].ordered() {
        lp.inner.register_drawable(uuid.0, DrawLayer::CONTENT);
    }
    let order = lp.inner.drawable_order();
    let keyboard = lp.state.seat.seat.get_keyboard().unwrap();
    let original = keyboard.current_focus().unwrap();
    let owner = lp.inner.comp.id_for_surface(&original).unwrap();
    let child = lp.inner.comp.registry.id_for_uuid(order[0]).unwrap();
    assert_ne!(child, owner);
    let registry = &mut lp.inner.comp.registry;
    registry.set_all_workspaces(owner, true).unwrap();
    registry.set_workspace(child, 2).unwrap();
    lp.inner.set_activated_exclusive(None);
    lp.state
        .focus_keyboard(&keyboard, None, SERIAL_COUNTER.next_serial());
    lp.drain_protocol();
    let picked = latch::fallback(&mut lp).unwrap();
    assert_eq!(lp.inner.comp.id_for_surface(&picked), Some(child));
    lp.state
        .focus_keyboard(&keyboard, Some(picked), SERIAL_COUNTER.next_serial());
    lp.drain_protocol();
    assert_eq!(lp.inner.comp.focused(), Some(child));
    lp.inner
        .comp
        .registry
        .set_all_workspaces(owner, false)
        .unwrap();
    assert!(lp.inner.comp.hidden_id(child));
    latch::service(&mut lp);
    lp.drain_protocol();
    assert_eq!(keyboard.current_focus(), Some(original));
    assert_eq!(lp.inner.comp.focused(), Some(owner));
    assert_eq!(lp.inner.drawable_order(), order);
    std::mem::swap(&mut lp.state, &mut h.wire.state);
    std::mem::swap(&mut lp.inner.comp, &mut h.wire.inner.comp);
    h.key(27, true, false);
    h.key(27, false, false);
    assert_eq!(h.client.state.keys, [(19, true), (19, false)]);
    let activated: Vec<_> = h
        .client
        .state
        .toplevel_configures
        .iter()
        .filter(|event| event.states.contains(&(State::Activated as u32)))
        .map(|event| event.toplevel)
        .collect();
    assert_eq!(activated, [top.id().protocol_id()]);
});

map_test!(placement_focus_42_destroy_unmap_and_withdraw, {
    use smithay::reexports::x11rb::protocol::xproto::ConnectionExt;
    for edge in ["destroy", "unmap", "role"] {
        let mut f = Fixture::new("close-window", false, 0, "titlebar");
        let order = f.survivors("a");
        match edge {
            "destroy" => f.a.destroy_window(),
            "unmap" => f.a.unmap(),
            _ => f.a.destroy_toplevel(),
        }
        f.check_receiver("b", order);
    }
    let (mut f, conn, screen) = xwayland_fixture("close-x11");
    let xid = map_x11(&mut f, &conn, screen, "Withdraw", None);
    let row = f.app_row("Withdraw").unwrap();
    f.bus.call(COMP, "comp.window.focus", target(&row));
    f.pump_for(70);
    assert_eq!(f.keyboard("human"), target(&row));
    let order = f.without(&row);
    conn.unmap_window(xid).unwrap().check().unwrap();
    let deadline = Instant::now() + Duration::from_secs(5);
    while f.app_row("Withdraw").is_some() {
        assert!(Instant::now() < deadline, "X11 withdraw");
        f.pump_for(10);
    }
    f.check_receiver("a", order);
});

map_test!(placement_focus_43_unfocused_and_empty, {
    let mut f = Fixture::new("close-unfocused", false, 0, "titlebar");
    let order = f.survivors("b");
    f.b.destroy_window();
    f.check_receiver("a", order);
    // Reveal a survivor without activating it. Closing the minimised
    // window must leave this visible window without the keyboard.
    let mut c = f.b.another_window("dev.mix.focusc");
    f.pump_for(70);
    let mut args = target(&f.row("c"));
    args["visible"] = json!(false);
    f.bus.call(COMP, "comp.window.place", args.clone());
    f.bus
        .call(COMP, "comp.window.minimize", target(&f.row("a")));
    args["visible"] = json!(true);
    f.bus.call(COMP, "comp.window.place", args);
    f.pump_for(50);
    assert!(f.keyboard("human").is_null());
    let order = f.survivors("a");
    f.a.destroy_window();
    f.check_receiver("none", order);
    c.roundtrip();
    assert_eq!(c.state.keys, 0);
});

map_test!(placement_focus_44_dialog_parent_below_another, {
    let mut f = Fixture::new("close-dialog", false, 0, "titlebar");
    f.focus("b", true);
    f.focus("a", false);
    f.type_key();
    let (surface, xdg, dialog) = f.a.dialog("example.dialog", 0xff222222);
    f.pump_for(70);
    let row = f.app_row("example.dialog").unwrap();
    assert_eq!(f.keyboard("human"), target(&row));
    let order = f.without(&row);
    assert_eq!(order.stacks[0][1], f.row("b")["id"]);
    dialog.destroy();
    xdg.destroy();
    surface.destroy();
    f.a.roundtrip();
    f.check_receiver("a", order);
});

map_test!(placement_focus_45_only_shown_windows, {
    let mut f = Fixture::new("close-hidden", false, 0, "titlebar");
    f.bus.call(
        COMP,
        "comp.workspaces.set_count",
        json!({"count":2,"persist":false}),
    );
    f.bus.call(
        COMP,
        "comp.window.expect",
        json!({"app_id":"example.away","workspace":2,"placement":"floating"}),
    );
    let mut away = f.a.another_window("example.away");
    let mut hidden = f.b.another_window("example.hidden");
    f.pump_for(80);
    assert_eq!(f.app_row("example.away").unwrap()["workspace"], 2);
    let mut args = target(&f.app_row("example.hidden").unwrap());
    args["visible"] = json!(false);
    f.bus.call(COMP, "comp.window.place", args);
    f.bus
        .call(COMP, "comp.window.minimize", target(&f.row("b")));
    f.focus("a", true);
    f.pump_for(50);
    let order = f.survivors("a");
    f.a.unmap();
    f.check_receiver("none", order);
    away.roundtrip();
    hidden.roundtrip();
    assert_eq!((away.state.keys, hidden.state.keys), (0, 0));
});

map_test!(placement_focus_46_pointer_or_highest, {
    for follows in [true, false] {
        let mut f = Fixture::new("close-pointer", follows, 0, "titlebar");
        let mut c = f.a.another_window("dev.mix.focusc");
        f.pump_for(70);
        f.place("c", 850, 100);
        f.focus("b", true);
        f.motion("human", "a", 50, 80);
        f.pump_for(60);
        f.focus("c", true);
        f.pump_for(60);
        assert_eq!(f.keyboard("human"), target(&f.row("c")));
        assert_eq!(f.human_pointer()["pointer_focus"]["id"], f.row("a")["id"]);
        let order = f.survivors("c");
        assert_eq!(order.stacks[0][1], f.row("b")["id"]);
        c.destroy_window();
        f.check_receiver(if follows { "a" } else { "b" }, order);
    }
});

use ::bus::native_client::NodedClient;
use wayland_client::protocol::wl_surface::WlSurface;
use wayland_protocols_wlr::layer_shell::v1::client::{
    zwlr_layer_shell_v1::Layer,
    zwlr_layer_surface_v1::{KeyboardInteractivity, ZwlrLayerSurfaceV1},
};

struct LaunchReporter {
    runtime: tokio::runtime::Runtime,
    client: NodedClient,
    name: String,
}

impl LaunchReporter {
    fn new(f: &Fixture, name: &str) -> Self {
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        let client = runtime
            .block_on(NodedClient::connect(name, &f.bus.url))
            .unwrap();
        Self {
            runtime,
            client,
            name: name.into(),
        }
    }

    fn call(&self, verb: &str, edge: &str, extra: Value, expected: u8) -> Value {
        let mut args = json!({"output":"headless-0","edge":edge,"surface":format!("viu-panel-{edge}"),"generation":1});
        args.as_object_mut()
            .unwrap()
            .extend(extra.as_object().unwrap().clone());
        let (rc, body, _) = self
            .runtime
            .block_on(self.client.call_with_headers_raw(
                COMP,
                verb,
                &Default::default(),
                &args.to_string(),
            ))
            .unwrap();
        assert_eq!(rc, expected, "{} {verb} {args}: {body}", self.name);
        serde_json::from_str(&body).unwrap()
    }

    fn report(&self, edge: &str) {
        self.call("comp.panel.mode", edge, json!({"mode":"docked"}), 0);
    }

    fn mint(&self) -> String {
        self.call("comp.launch.token", "bottom", json!({}), 0)["token"]
            .as_str()
            .unwrap()
            .into()
    }

    fn refused(&self, code: &str) {
        let reply = self.call("comp.launch.token", "bottom", json!({}), 10);
        assert_eq!(reply["error"], code, "{reply}");
        assert!(
            reply["token"].is_null() && reply["hint"].is_string(),
            "{reply}"
        );
    }
}

impl Fixture {
    fn launch_panel(
        &mut self,
        mode: KeyboardInteractivity,
    ) -> (LaunchReporter, WlSurface, ZwlrLayerSurfaceV1) {
        let (surface, role) = self.a.layer("viu-panel-bottom", Layer::Overlay, 0xff222222);
        role.set_keyboard_interactivity(mode);
        surface.commit();
        self.a.roundtrip();
        self.pump_for(70);
        let reporter = LaunchReporter::new(self, "launch-reporter");
        reporter.report("bottom");
        (reporter, surface, role)
    }

    fn panel_motion(&self, seat: &str, x: i32, y: i32) {
        self.bus.call(
            COMP,
            "comp.input.pointer.move",
            json!({"seat":seat,"output":"headless-0","x":x,"y":y}),
        );
    }

    fn title_bar_press(&mut self, name: &str) {
        let id = self.row(name)["id"].clone();
        let truth = self.bus.call(COMP, "viud.truth", json!({}));
        let bar = &truth["chrome"]["windows"][id.to_string()]["titlebar"];
        let centre = |origin: usize, extent: usize| {
            bar[origin].as_f64().unwrap() + bar[extent].as_f64().unwrap() / 2.0
        };
        self.bus.call(
            COMP,
            "comp.input.pointer.move",
            json!({"seat":"human","output":"headless-0","x":centre(0, 2),"y":centre(1, 3)}),
        );
        self.click("human");
        self.pump_for(50);
        assert_eq!(self.keyboard("human")["id"], id);
    }

    fn launch_map(&mut self, name: &str, token: String, grant: bool) {
        let child = self.b.window_with_token(name, token);
        self.check_map(child, name, grant);
    }

    fn wait_launch_focus(&mut self, child: &mut Pattern, name: &str) {
        let wanted = target(&self.app_row(name).unwrap());
        let until = Instant::now() + Duration::from_secs(3);
        while self.keyboard("human") != wanted {
            assert!(
                Instant::now() < until,
                "deferred launch did not focus {name}"
            );
            self.pump_for(20);
        }
        child.roundtrip();
        assert_eq!(child.state.keyboard_focus.as_ref(), Some(&child.surface));
        assert_eq!(self.app_row(name).unwrap()["activated"], true);
        assert_eq!(self.row("a")["activated"], false);
        let prior = child.state.keys;
        self.type_key();
        child.roundtrip();
        assert!(child.state.keys > prior);
    }
}

// #41 covers the session lock. Exercise the other keyboard owners through
// their own release paths, including a panel release during a popup grab.
map_test!(placement_focus_47_guards_give_back, {
    for guard in ["exclusive", "bar", "popup"] {
        let mut f = Fixture::new("close-guard", false, 0, "titlebar");
        let order = f.survivors("a");
        let exclusive = guard == "exclusive";
        let mode = if exclusive {
            KeyboardInteractivity::Exclusive
        } else {
            KeyboardInteractivity::OnDemand
        };
        let (reporter, layer, role) = f.launch_panel(mode);
        if !exclusive {
            f.bottom_press();
        }
        let popup = (guard == "popup").then(|| f.a.layer_popup_grabbed(&role, true));
        let owner = popup.as_ref().map_or(&layer, |(surface, _)| surface);
        assert_eq!(f.a.state.keyboard_focus.as_ref(), Some(owner));
        f.a.destroy_window();
        f.pump_for(50);
        let keys = f.a.state.keys;
        f.type_key();
        assert_eq!(f.a.state.keyboard_focus.as_ref(), Some(owner));
        assert_eq!(f.a.state.keys, keys + 2);
        assert_eq!(f.b.state.keys, 0);
        if exclusive {
            role.destroy();
            layer.destroy();
        } else {
            reporter.call("comp.panel.focus", "bottom", json!({"acquire":false}), 0);
            if let Some((surface, popup)) = popup {
                assert_eq!(f.a.state.keyboard_focus.as_ref(), Some(&surface));
                popup.destroy();
                surface.destroy();
            }
        }
        f.a.roundtrip();
        f.check_receiver("b", order);
    }
    let mut menu = KeyMenu::new("close-menu");
    let order = menu.f.survivors("a");
    menu.open();
    menu.key("9", "tap");
    menu.f.pump_for(40);
    assert_eq!(menu.f.b.state.keys, 0);
    menu.f.a.destroy_window();
    menu.expect(false);
    menu.f.check_receiver("b", order);
});

map_test!(placement_focus_48_agent_keyboard_and_close, {
    let mut f = Fixture::new("close-agent-seat", false, 0, "titlebar");
    f.motion("agent", "b", 50, 80);
    f.click("agent");
    f.pump_for(50);
    assert_eq!(f.keyboard("agent"), target(&f.row("b")));
    let order = f.survivors("b");
    f.b.destroy_window();
    f.check_receiver("a", order);
    assert!(f.keyboard("agent").is_null());

    let mut f = Fixture::new("close-agent-request", false, 0, "titlebar");
    let order = f.survivors("a");
    f.bus.call(COMP, "comp.window.close", target(&f.row("a")));
    f.a.roundtrip();
    f.a.destroy_window();
    f.check_receiver("b", order);
});

map_test!(placement_focus_49_no_replayed_press, {
    let mut f = Fixture::new("close-held", false, 0, "titlebar");
    let order = f.survivors("a");
    f.bus.call(
        COMP,
        "comp.input.key",
        json!({"seat":"human","key":"x","action":"press"}),
    );
    f.a.roundtrip();
    assert_eq!(f.a.state.key_codes, [45]);
    f.a.destroy_window();
    f.check_receiver("b", order);
    assert_eq!(f.b.state.key_codes, [19, 19]);
    f.bus.call(
        COMP,
        "comp.input.key",
        json!({"seat":"human","key":"x","action":"release"}),
    );
});

map_test!(placement_focus_50_launch_grant_survives, {
    let mut f = Fixture::new("close-launch", true, 0, "titlebar");
    let (reporter, _, _) = f.launch_panel(KeyboardInteractivity::None);
    f.bottom_press();
    let token = reporter.mint();
    f.focus("a", true);
    let order = f.survivors("a");
    f.a.destroy_window();
    f.pump_for(70);
    assert_eq!(f.keyboard("human"), target(&f.row("b")));
    assert_eq!(f.row("b")["focused"], true);
    // A real key before the first map would revoke the grant.
    let child = f.a.window_with_token("launch.after-close", token);
    f.check_map(child, "launch.after-close", true);
    f.check_receiver("b", order);
});

map_test!(placement_focus_32_launch_token, {
    let mut f = Fixture::new("launch-token", true, 30, "titlebar");
    let (reporter, _, _) = f.launch_panel(KeyboardInteractivity::None);
    f.bottom_press();
    let token = reporter.mint();
    // Keep an incumbent to distinguish a grant from the empty-keyboard fallback.
    f.focus("a", true);
    let control = f.b.another_window("launch.control");
    f.check_map(control, "launch.control", false);
    f.assert_focus("a");
    f.pump_for(3100); // A slow launch can outlive the three-second mint window.
    f.launch_map("launch.granted", token, true);
});

map_test!(placement_focus_33_mint_refusals, {
    let mut f = Fixture::new("launch-refusals", true, 30, "titlebar");
    let (reporter, _, _) = f.launch_panel(KeyboardInteractivity::None);
    reporter.refused("no_launch_press");
    f.panel_motion("agent", 900, 700);
    f.click("agent");
    reporter.refused("no_launch_press");
    f.bottom_press();
    f.pump_for(3100);
    reporter.refused("no_launch_press");
    f.focus("b", true);
    f.type_key();
    reporter.refused("no_launch_press");
    f.bottom_press();
    let other = LaunchReporter::new(&f, "other-reporter");
    other.refused("panel_reporter_mismatch");
    other.report("bottom"); // Another name reporting the edge does not take it over.
    other.refused("panel_reporter_mismatch");
    reporter.mint();
    reporter.refused("no_launch_press");
    let lock = f.b.lock_session();
    reporter.refused("locked");
    lock.unlock_and_destroy();
    f.b.roundtrip();

    // Reuse the service name from a new connection without a fresh mode report.
    reporter
        .runtime
        .block_on(reporter.client.register_as("retired-reporter"))
        .unwrap();
    let replacement = LaunchReporter::new(&f, "launch-reporter");
    f.bottom_press();
    let reply = replacement.call("comp.launch.token", "bottom", json!({}), 10);
    assert!(reply["token"].is_null() && reply["hint"].is_string());
    replacement.report("bottom");
    replacement.mint();
});

map_test!(placement_focus_34_cancelled, {
    let mut f = Fixture::new("launch-cancelled", true, 30, "titlebar");
    let (reporter, _, _) = f.launch_panel(KeyboardInteractivity::None);
    f.bottom_press();
    let token = reporter.mint();
    f.focus("b", true);
    f.type_key();
    f.focus("a", true);
    f.launch_map("launch.foreign", token, false);

    let (other_layer, _other_role) = f.b.layer("viu-panel-left", Layer::Overlay, 0xff222222);
    f.b.roundtrip();
    reporter.report("left");
    f.bottom_press();
    let token = reporter.mint();
    f.panel_motion("human", 20, 200);
    f.click("human");
    f.b.roundtrip();
    assert_eq!(f.b.state.pointer_focus.as_ref(), Some(&other_layer));
    f.focus("a", true);
    f.launch_map("launch.other-edge", token, false);

    f.bottom_press();
    let token = reporter.mint();
    let lock = f.b.lock_session();
    lock.unlock_and_destroy();
    f.b.roundtrip();
    f.pump_for(70);
    f.focus("a", true);
    f.bottom_press(); // Even a fresh press to the owner cannot undo the lock.
    f.focus("a", true);
    f.launch_map("launch.locked", token, false);

    let token = reporter.mint();
    f.bottom_press(); // A newer press went to the same Wayland client.
    f.focus("a", true);
    let mut first = f.b.window_with_token("launch.first", token.clone());
    f.pump_for(80);
    f.wait_launch_focus(&mut first, "launch.first");
    // Keep the first window (and its token log) alive, but use a separate
    // connection for the second window so related-map focus cannot mask reuse.
    f.bottom_press();
    f.focus("b", true);
    let second = f.a.window_with_token("launch.reused", token);
    f.check_map(second, "launch.reused", false);
    first.destroy_window();
});

// The compositor draws this title bar, so the press on it reaches no client.
map_test!(placement_focus_39_title_bar_press, {
    let mut f = Fixture::new("launch-title-bar", true, 30, "titlebar");
    let (reporter, _, _) = f.launch_panel(KeyboardInteractivity::None);
    Fixture::set(&f.bus, json!({"window.decorations":"auto"}));
    f.pump_for(100);
    let mut decorated = Pattern::sized(
        UnixStream::connect(f.process.root.join("wayland-headless-test")).unwrap(),
        "dev.mix.focusc",
        (300, 220),
        true,
    );
    decorated.pump();
    f.pump_for(100);
    f.place("c", 250, 100);
    f.pump_for(100);

    f.bottom_press();
    f.title_bar_press("c");
    decorated.roundtrip();
    assert_eq!(
        decorated.state.pointer_buttons, 0,
        "the press reached the window, so this proves nothing"
    );
    reporter.refused("no_launch_press");

    f.pump_for(600); // The next press must not count as a double click.
    f.bottom_press();
    let token = reporter.mint();
    f.title_bar_press("c");
    f.launch_map("launch.title-bar", token, false);

    f.bottom_press();
    let token = reporter.mint();
    f.launch_map("launch.after", token, true);
});

map_test!(placement_focus_35_deferred, {
    let mut f = Fixture::new("launch-deferred", true, 30, "titlebar");
    let (reporter, layer, role) = f.launch_panel(KeyboardInteractivity::OnDemand);
    f.bottom_press();
    assert_eq!(f.a.state.keyboard_focus.as_ref(), Some(&layer));
    let mut child = f.b.window_with_token("launch.ondemand", reporter.mint());
    f.pump_for(80);
    assert_eq!(f.a.state.keyboard_focus.as_ref(), Some(&layer));
    assert_eq!(f.app_row("launch.ondemand").unwrap()["activated"], false);
    reporter.call("comp.panel.focus", "bottom", json!({"acquire":false}), 0);
    f.wait_launch_focus(&mut child, "launch.ondemand");
    assert_ne!(f.keyboard("human")["id"], f.row("a")["id"]);
    child.destroy_window();

    f.focus("a", true);
    role.set_keyboard_interactivity(KeyboardInteractivity::Exclusive);
    layer.commit();
    f.pump_for(80);
    f.bottom_press();
    let mut child = f.b.window_with_token("launch.exclusive", reporter.mint());
    f.pump_for(80);
    assert_eq!(f.a.state.keyboard_focus.as_ref(), Some(&layer));
    assert_eq!(f.app_row("launch.exclusive").unwrap()["activated"], false);
    // Give the latch a different fallback so that only the queued grant can focus the launch.
    f.bus.call(COMP, "comp.window.raise", target(&f.row("a")));
    role.set_keyboard_interactivity(KeyboardInteractivity::None);
    layer.commit();
    f.a.roundtrip();
    f.wait_launch_focus(&mut child, "launch.exclusive");
    child.destroy_window();

    f.focus("a", true);
    f.panel_motion("human", 900, 700);
    f.button("human", "press");
    f.a.roundtrip();
    f.focus("a", true);
    let mut child = f.b.window_with_token("launch.pointer", reporter.mint());
    f.pump_for(80);
    f.assert_focus("a");
    assert_eq!(f.app_row("launch.pointer").unwrap()["activated"], false);
    let buttons = f.a.state.pointer_buttons;
    f.button("human", "release");
    f.a.roundtrip();
    assert_eq!(
        f.a.state.pointer_buttons,
        buttons + 1,
        "pointer release reached the layer"
    );
    f.wait_launch_focus(&mut child, "launch.pointer");
    child.destroy_window();

    f.focus("a", true);
    f.bottom_press();
    let token = reporter.mint();
    // The layer and the old toplevel share the reporter's Wayland client in this fixture.
    f.motion("human", "a", 50, 80);
    f.button("human", "press");
    f.a.roundtrip();
    let (popup_surface, popup) = f.a.popup(true);
    f.button("human", "release");
    f.pump_for(80);
    assert_eq!(f.a.state.keyboard_focus.as_ref(), Some(&popup_surface));
    let mut child = f.b.window_with_token("launch.popup", token);
    f.pump_for(80);
    assert_eq!(f.app_row("launch.popup").unwrap()["activated"], false);
    popup.destroy();
    popup_surface.destroy();
    f.a.roundtrip();
    f.motion("human", "a", 51, 80);
    f.wait_launch_focus(&mut child, "launch.popup");
});

// The top bar: a click gives it the keyboard, and the mint gives that back,
// long before the app has a window.
map_test!(placement_focus_40_bar_gives_back, {
    let mut f = Fixture::new("launch-bar", true, 30, "titlebar");
    let (reporter, layer, _) = f.launch_panel(KeyboardInteractivity::OnDemand);
    for (name, typed) in [("launch.bar", false), ("launch.typed", true)] {
        f.focus("a", true);
        f.bottom_press();
        assert_eq!(f.a.state.keyboard_focus.as_ref(), Some(&layer));
        let serial = f.a.state.last_press.as_ref().expect("the bar's press").0;
        // A newer press on the bar keeps the keyboard from an older launch.
        f.bottom_press();
        let old = json!({"release_serial":serial});
        reporter.call("comp.launch.token", "bottom", old, 0);
        f.pump_for(50);
        assert_eq!(f.a.state.keyboard_focus.as_ref(), Some(&layer));
        f.bottom_press();
        let serial = f.a.state.last_press.as_ref().expect("the bar's press").0;
        let own = json!({"release_serial":serial});
        let reply = reporter.call("comp.launch.token", "bottom", own, 0);
        let token = reply["token"].as_str().unwrap().to_owned();
        f.pump_for(50);
        f.assert_focus("a");
        if typed {
            // `a` shares the panel client, so type into `b`. That is the
            // client of the launched window, which a press there would let
            // in, so `a` has the keyboard again at the map.
            f.focus("b", true);
            f.type_key();
            f.focus("a", true);
        }
        f.launch_map(name, token, !typed);
    }
});

map_test!(placement_focus_old_close_cannot_spend_the_next_bar_press, {
    let mut f = Fixture::new("bar-reopen", true, 30, "titlebar");
    let (reporter, layer, _) = f.launch_panel(KeyboardInteractivity::OnDemand);
    f.focus("a", true);
    f.bottom_press();
    let close = f.a.state.last_press.as_ref().unwrap().0;
    assert_eq!(f.a.state.last_keyboard_enter, Some(close));
    f.bottom_press();
    let next = f.a.state.last_press.as_ref().unwrap().0;
    assert_ne!(close, next);
    for (serial, rc) in [(close, 10), (next, 0)] {
        reporter.call(
            "comp.panel.focus",
            "bottom",
            json!({"acquire":false,"release_serial":serial}),
            rc,
        );
        f.pump_for(50);
        if serial == close {
            assert_eq!(f.a.state.keyboard_focus.as_ref(), Some(&layer));
        }
    }
    f.assert_focus("a");
});

map_test!(
    placement_focus_letter_after_escape_does_not_cancel_return,
    {
        let mut f = Fixture::new("bar-escape", true, 30, "titlebar");
        let (reporter, layer, _) = f.launch_panel(KeyboardInteractivity::OnDemand);
        f.focus("a", true);
        f.bottom_press();
        f.bus.call(
            COMP,
            "comp.input.key",
            json!({"seat":"human","key":"Escape","action":"tap"}),
        );
        f.pump_for(30);
        let escape = f.a.state.key_press_serial.unwrap();
        f.type_key();
        assert_ne!(f.a.state.key_press_serial, Some(escape));
        assert_eq!(f.a.state.keyboard_focus.as_ref(), Some(&layer));
        reporter.call(
            "comp.panel.focus",
            "bottom",
            json!({"acquire":false,"release_serial":escape}),
            0,
        );
        f.pump_for(50);
        f.assert_focus("a");
    }
);

map_test!(placement_focus_36_not_visible, {
    let mut f = Fixture::new("launch-hidden", true, 30, "titlebar");
    let (reporter, _, _) = f.launch_panel(KeyboardInteractivity::None);
    f.bus.call(
        COMP,
        "comp.workspaces.set_count",
        json!({"count":2,"persist":false}),
    );
    f.bus.call(
        COMP,
        "comp.window.expect",
        json!({"app_id":"launch.away","workspace":2,"placement":"floating"}),
    );
    f.bottom_press();
    f.focus("a", true);
    let child = f.b.window_with_token("launch.away", reporter.mint());
    f.pump_for(80);
    assert_eq!(f.app_row("launch.away").unwrap()["workspace"], 2);
    f.check_map(child, "launch.away", false);
    f.assert_focus("a");
});

map_test!(placement_focus_37_agent_and_follow_off, {
    let mut f = Fixture::new("launch-seats", true, 30, "titlebar");
    let (reporter, layer, role) = f.launch_panel(KeyboardInteractivity::None);
    f.motion("agent", "a", 50, 80);
    f.click("agent");
    let agent = f.keyboard("agent");
    assert_eq!(agent["id"], f.row("a")["id"]);
    f.bottom_press();
    f.focus("a", true);
    f.launch_map("launch.human", reporter.mint(), true);
    assert_eq!(f.keyboard("agent"), agent);

    Fixture::write(&f.bus, false, 30, "titlebar");
    f.wait_policy(false, 30, "titlebar");
    role.set_keyboard_interactivity(KeyboardInteractivity::OnDemand);
    layer.commit();
    f.a.roundtrip();
    f.bottom_press();
    assert_eq!(f.a.state.keyboard_focus.as_ref(), Some(&layer));
    let control = f.b.another_window("launch.off-control");
    f.check_map(control, "launch.off-control", true);
    f.focus("a", true);
    f.bottom_press();
    assert_eq!(f.a.state.keyboard_focus.as_ref(), Some(&layer));
    f.launch_map("launch.off", reporter.mint(), true);
    assert_eq!(f.keyboard("agent"), agent);
});

map_test!(placement_focus_38_other_tokens, {
    let mut f = Fixture::new("launch-other-tokens", true, 30, "titlebar");
    f.launch_map("launch.unknown", "unknown".into(), false);
    f.motion("human", "a", 50, 80);
    f.click("human");
    f.a.roundtrip();
    let token = f.a.launch_token();
    f.launch_map("launch.client-token", token, false);
    f.assert_focus("a");
});

map_test!(placement_focus_29_refusal, {
    let mut f = Fixture::new("map-refused", true, 30, "titlebar");
    let mut stale = target(&f.row("a"));
    stale["generation"] = json!(1000000);
    let refused = f.bus.request(
        COMP,
        "comp.input.key",
        json!({"seat":"human","key":"r","window":stale}),
    );
    assert_ne!(refused["rc"], 0);
    f.reply(false);
    f.assert_focus("a");

    // Alt+x reaches A. Alt+Space opens the window menu, so the next
    // targeted press fails. Closing the menu would cause a new enter
    // and mask a missing rollback, so compare the record directly.
    let unchanged = |f: &Fixture| {
        let control = f.process.control.as_ref().unwrap();
        control.send(b"p").unwrap();
        let mut reply = [0];
        assert_eq!(control.recv(&mut reply).unwrap(), 1);
        reply[0] == 1
    };
    f.bus.call(
        COMP,
        "comp.input.key",
        json!({"seat":"human","key":"Alt_L","action":"press"}),
    );
    f.pump_for(30);
    assert!(!unchanged(&f));
    assert!(unchanged(&f), "Alt press missing");
    let before = f.a.state.key_codes.len();
    let refused = f.bus.request(
        COMP,
        "comp.input.key",
        json!({"seat":"human","window":target(&f.row("a")),"text":"x y"}),
    );
    f.pump_for(30);
    assert_ne!(refused["rc"], 0, "{refused}");
    assert!(refused.to_string().contains("target_changed"), "{refused}");
    assert_eq!(&f.a.state.key_codes[before..], &[45, 45], "{refused}");
    assert!(unchanged(&f), "refused text replaced the Alt press");
});

map_test!(placement_focus_27_follow_off, {
    let mut f = Fixture::new("map-off", false, 30, "titlebar");
    let other = f.b.another_window("example.other");
    f.check_map(other, "example.other", true);

    let mut sibling = f.a.another_window("example.sibling");
    f.pump_for(80);
    let sibling_row = f.app_row("example.sibling").unwrap();
    assert_eq!(f.keyboard("human"), target(&sibling_row));
    sibling.unmap();
    sibling.roundtrip();
    f.focus("a", true);
    let keys = f.a.state.keys;
    f.type_key();
    assert!(f.a.state.keys > keys);
    sibling.map_again();
    f.check_map(sibling, "example.sibling", false);
    f.assert_focus("a");
});

map_test!(
    placement_focus_30_background_with_pointer_over_empty_space,
    {
        let mut f = Fixture::new("map-empty-pointer", true, 0, "titlebar");
        f.bus.call(
            COMP,
            "comp.input.pointer.move",
            json!({"seat":"human","output":"headless-0","x":950,"y":610}),
        );
        f.focus("a", true);
        assert!(f.human_pointer()["pointer_focus"].is_null());
        let keys = f.a.state.keys;
        f.type_key();
        assert!(f.a.state.keys > keys);
        let other = f.b.another_window("example.other");
        f.check_map(other, "example.other", false);
        f.assert_focus("a");
    }
);

map_test!(placement_focus_31_x11_map_retries_only_related_windows, {
    use dispatcher::hover::Forwarding;
    use dispatcher::wire::trait_::{
        surface_event::{SurfaceEvent, SurfaceHandle},
        wire_trait::{ActivationOrigin, WireTrait},
    };
    use smithay::backend::input::KeyState;
    use smithay::desktop::Window;
    use smithay::reexports::x11rb::connection::Connection;
    use smithay::reexports::x11rb::protocol::xproto::{
        ConnectionExt, CreateWindowAux, WindowClass,
    };
    use smithay::utils::SERIAL_COUNTER;
    use smithay::xwayland::{X11Surface, xwm::Atoms};
    use std::sync::{Arc, atomic::AtomicBool};
    use world::window::lifecycle::event::WindowLifecycleEvent;

    // Borrow a real resource-ID mask from the X connection. The in-process
    // harness owns its surface associations and runs one lifecycle drain.
    let (_fixture, conn, screen) = xwayland_fixture("map-x11-queue");
    let conn = Arc::new(conn);
    let x11 = || {
        let xid = conn.generate_id().unwrap();
        conn.create_window(
            0,
            xid,
            conn.setup().roots[screen].root,
            0,
            0,
            100,
            100,
            0,
            WindowClass::INPUT_OUTPUT,
            0,
            &CreateWindowAux::new(),
        )
        .unwrap()
        .check()
        .unwrap();
        // SAFETY: Atoms contains only u32 fields. This test reads no atoms.
        let atoms: Atoms = unsafe { std::mem::zeroed() };
        X11Surface::new(
            None,
            xid,
            false,
            Arc::downgrade(&conn),
            atoms,
            None,
            smithay::utils::Rectangle::new((0, 0).into(), (100, 100).into()),
            Arc::new(AtomicBool::new(false)),
        )
    };
    let register = |lp: &mut world::state::Loop, x11: &X11Surface| {
        let handle = SurfaceHandle::x11(x11);
        lp.inner.surface_event(SurfaceEvent::RoleTaken {
            handle: handle.clone(),
            role: surfaces::SurfaceRole::X11 {
                override_redirect: false,
            },
            parent: None,
        });
        let window = Window::new_x11_window(x11.clone());
        lp.inner.initialize_surface_data(window.clone());
        lp.inner
            .host_space_mut()
            .state
            .map_element(window.clone(), (0, 0), false);
        lp.inner.surface_event(SurfaceEvent::Placed(handle));
        window
    };

    let mut h = testkit::Harness::new();
    h.client.bind_keyboards();
    h.roundtrip();
    let (surface, _, _) = h.mapped_toplevel(100, 100);
    h.focus_keyboard(&surface);
    let mut lp = h.policy_loop();
    std::mem::swap(&mut lp.state, &mut h.wire.state);
    let keyboard = lp.state.seat.seat.get_keyboard().unwrap();
    let focus = keyboard.current_focus().unwrap();
    let parent = x11();
    parent.set_wl_surface_offline(Some(focus.clone()));
    x11_wm::focus::index(&focus, parent.clone());
    // Give the X11 window sole ownership of the keyboard surface in Space.
    let space = &mut lp.inner.host_space_mut().state;
    let xdg = space.elements().next().unwrap().clone();
    space.unmap_elem(&xdg);
    register(&mut lp, &parent);
    world::camera::pin::pin(&mut lp.inner);

    let serial = SERIAL_COUNTER.next_serial();
    lp.state.seat.human_input_dispatch = true;
    lp.state.hover.forwarding = Some(Forwarding::Key(KeyState::Pressed, serial));
    keyboard.input_forward(
        &mut lp.state,
        27u32.into(),
        KeyState::Pressed,
        serial,
        0,
        false,
    );
    lp.state.hover.forwarding = None;
    assert!(
        lp.state
            .hover
            .permits_map(&focus, Some(parent.window_id()), serial)
    );

    let related = x11();
    related.set_transient_for_offline(Some(parent.window_id()));
    let related = register(&mut lp, &related);
    let unrelated = register(&mut lp, &x11());
    assert!(related.x11_surface().unwrap().wl_surface().is_none());
    assert!(unrelated.x11_surface().unwrap().wl_surface().is_none());

    lp.inner
        .request_activation(unrelated, ActivationOrigin::Map);
    lp.inner
        .request_activation(related.clone(), ActivationOrigin::Map);
    frames::hook::window::interface::drain_lifecycle(&mut lp);
    let queue = &lp.inner.window_lifecycle_mut().incoming;
    assert!(
        matches!(queue.as_slice(), [WindowLifecycleEvent::Activate(window, ActivationOrigin::Map)] if *window == related),
        "only the related unassociated transient must be queued again, queue length {}",
        queue.len()
    );
    assert_eq!(keyboard.current_focus(), Some(focus));
});

fn map_x11(
    f: &mut Fixture,
    conn: &smithay::reexports::x11rb::rust_connection::RustConnection,
    screen: usize,
    name: &str,
    parent: Option<u32>,
) -> u32 {
    use smithay::reexports::x11rb::{
        connection::Connection,
        protocol::xproto::{AtomEnum, ConnectionExt, CreateWindowAux, PropMode, WindowClass},
        wrapper::ConnectionExt as _,
    };
    let wid = conn.generate_id().unwrap();
    conn.create_window(
        0,
        wid,
        conn.setup().roots[screen].root,
        0,
        0,
        260,
        180,
        0,
        WindowClass::INPUT_OUTPUT,
        0,
        &CreateWindowAux::new(),
    )
    .unwrap();
    conn.change_property8(
        PropMode::REPLACE,
        wid,
        AtomEnum::WM_CLASS,
        AtomEnum::STRING,
        format!("map\0{name}\0").as_bytes(),
    )
    .unwrap();
    if let Some(owner) = parent {
        conn.change_property32(
            PropMode::REPLACE,
            wid,
            AtomEnum::WM_TRANSIENT_FOR,
            AtomEnum::WINDOW,
            &[owner],
        )
        .unwrap();
    }
    conn.map_window(wid).unwrap().check().unwrap();
    let deadline = Instant::now() + Duration::from_secs(5);
    while f.app_row(name).is_none() {
        assert!(Instant::now() < deadline, "{name} not mapped");
        f.pump_for(15);
    }
    f.pump_for(100);
    wid
}

map_test!(placement_focus_28_x11_transient, {
    use smithay::reexports::x11rb::protocol::xproto::ConnectionExt;
    let (mut f, conn, screen) = xwayland_fixture("map-x11");
    Fixture::write(&f.bus, true, 30, "titlebar");
    f.wait_policy(true, 30, "titlebar");
    let map =
        |f: &mut Fixture, conn: &_, name: &str, parent| map_x11(f, conn, screen, name, parent);
    let parent = map(&mut f, &conn, "MapParent", None);
    f.bus.call(
        COMP,
        "comp.window.focus",
        target(&f.app_row("MapParent").unwrap()),
    );
    f.pump_for(100);
    let focus = || conn.get_input_focus().unwrap().reply().unwrap().focus;
    assert_eq!(focus(), parent);
    f.type_key();
    map(&mut f, &conn, "Unrelated", None);
    assert_eq!(focus(), parent);

    // An ordinary click focuses immediately. Hold W1's implicit grab
    // across a focus change so the next press goes to W1 with W2 focused.
    // A targeted button leaves the cursor in place. Keep it on content
    // so the canvas won't consume the untargeted second press.
    f.motion("human", "a", 50, 80);
    let w1 = target(&f.app_row("Unrelated").unwrap());
    let first = f.bus.call(
        COMP,
        "comp.input.pointer.button",
        json!({"seat":"human","window":w1,"button":"left","action":"press"}),
    );
    assert_eq!(first["target"], w1);
    let w2 = target(&f.app_row("MapParent").unwrap());
    f.bus.call(COMP, "comp.window.focus", w2.clone());
    f.pump_for(50);
    assert_eq!(focus(), parent);
    assert_eq!(f.keyboard("human"), w2);
    let press = f.bus.call(
        COMP,
        "comp.input.pointer.button",
        json!({"seat":"human","button":"right","action":"press"}),
    );
    assert_eq!(press["target"], w1);
    right_button(&f, "release");
    f.button("human", "release");
    assert_eq!(f.keyboard("human"), w2);
    assert_eq!(focus(), parent);
    map(&mut f, &conn, "WrongRecipient", Some(parent));
    assert_eq!(focus(), parent, "press in W1 authorised W2's dialog");

    // Both connections belong to this process. Only the parent connection
    // can use WM_TRANSIENT_FOR to carry the keyboard to its dialog.
    let x = f
        .bus
        .call(COMP, "comp.props.get", json!({"path":"xwayland"}));
    let (other, _) =
        smithay::reexports::x11rb::connect(Some(x["display"].as_str().unwrap())).unwrap();
    f.type_key();
    map(&mut f, &other, "ForeignDialog", Some(parent));
    assert_eq!(focus(), parent, "foreign X connection took focus");
    let dialog = map(&mut f, &conn, "MapDialog", Some(parent));
    assert_eq!(focus(), dialog);

    // X11 readmission, like a returning xdg buffer, retains placement.
    conn.unmap_window(dialog).unwrap().check().unwrap();
    let deadline = Instant::now() + Duration::from_secs(5);
    while f.app_row("MapDialog").is_some() {
        assert!(Instant::now() < deadline, "dialog did not withdraw");
        f.pump_for(15);
    }
    f.bus.call(
        COMP,
        "comp.window.focus",
        target(&f.app_row("MapParent").unwrap()),
    );
    f.pump_for(100);
    assert_eq!(focus(), parent);
    f.type_key();
    conn.map_window(dialog).unwrap().check().unwrap();
    let deadline = Instant::now() + Duration::from_secs(5);
    while focus() != dialog {
        assert!(
            Instant::now() < deadline,
            "remapped dialog missed focus: X11={}, Human={}, dialog={:?}",
            focus(),
            f.keyboard("human"),
            f.app_row("MapDialog")
        );
        f.pump_for(15);
    }
});
