// SPDX-License-Identifier: MIT OR Apache-2.0
use super::*;
use wayland_protocols_wlr::layer_shell::v1::client::{
    zwlr_layer_shell_v1::Layer,
    zwlr_layer_surface_v1::{KeyboardInteractivity, ZwlrLayerSurfaceV1},
};

struct Reporter(std::process::Child, String);
impl Drop for Reporter {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}
impl Reporter {
    fn named(bus: &Bus, name: &str) -> Self {
        let child = Command::new(
            std::env::var_os("MIX_TEST_MIX_EXE").unwrap_or_else(|| "/opt/mix/bin/mix".into()),
        )
        .arg("--serve")
        .arg(Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/support/panel-focus.mix"))
        .args(["--name", name])
        .env("MIX_NODED_URL", &bus.url)
        .env("MIX_RUN", bus.root.join("run"))
        .env("MIX_ETC", bus.root.join("etc"))
        .env("MIX_VAR", bus.root.join("var"))
        .env("MIX_NODE_CONFIG", bus.root.join("etc/node.conf.mix"))
        .spawn()
        .unwrap();
        Self(child, name.into())
    }
    fn call(&self, bus: &Bus, command: &str, body: Value, rc: i32) -> Value {
        let until = Instant::now() + Duration::from_secs(10);
        loop {
            let output = helper(
                "call",
                &bus.root,
                &[
                    "focus.forward",
                    &json!({"command":command,"body":body}).to_string(),
                    &self.1,
                ],
                Some(&bus.url),
            );
            assert!(output.status.success(), "{output:?}");
            let text = String::from_utf8_lossy(&output.stdout);
            let reply: Value = serde_json::from_str(text.lines().last().unwrap()).unwrap();
            assert!(
                reply["rc"].as_i64().is_some(),
                "malformed rc reply: {reply}"
            );
            if reply["rc"] == 0 {
                let forwarded: Value = match &reply["body"] {
                    Value::String(s) => serde_json::from_str(s).unwrap(),
                    v => v.clone(),
                };
                assert_eq!(forwarded["rc"], rc, "{command} {body}: {forwarded}");
                return forwarded;
            }
            assert!(Instant::now() < until, "reporter readiness: {reply}");
            thread::sleep(Duration::from_millis(20));
        }
    }
}

fn hover_panel(bus: &Bus, bottom: bool) {
    for (x, y) in [(600, 100), if bottom { (200, 700) } else { (20, 200) }] {
        bus.call(
            "comp.input.pointer.move",
            json!({"seat":"human","output":"headless-0","x":x,"y":y}),
        );
    }
}

const BOTTOM_REPORT: &str =
    r#"{"output":"headless-0","edge":"bottom","surface":"viu-panel-bottom","mode":"docked"}"#;
const BOTTOM_ACQUIRE: &str =
    r#"{"output":"headless-0","edge":"bottom","surface":"viu-panel-bottom","acquire":true}"#;
const LEFT_REPORT: &str =
    r#"{"output":"headless-0","edge":"left","surface":"viu-panel-left","mode":"hidden"}"#;
const LEFT_ACQUIRE: &str =
    r#"{"output":"headless-0","edge":"left","surface":"viu-panel-left","acquire":true}"#;

struct SiblingFocus {
    bus: Bus,
    process: process::Process,
    prior: Pattern,
    bottom: Pattern,
    button: wayland_client::protocol::wl_surface::WlSurface,
    role: ZwlrLayerSurfaceV1,
}

impl SiblingFocus {
    fn new() -> Self {
        assert!(inactive_fixture_available());
        let bus = Bus::start("panel-sibling-focus");
        let mut process = process::spawn_transitions("panel-sibling-focus", &bus.url);
        let mut prior = Pattern::named(connect(&mut process), "focus-prior", false);
        prior.wait_callback(0);
        let mut bottom = Pattern::named(connect(&mut process), "focus-bottom", false);
        let (button, role) = bottom.layer("viu-panel-bottom", Layer::Top, 0xff213243);
        role.set_keyboard_interactivity(KeyboardInteractivity::OnDemand);
        button.commit();
        bottom.roundtrip();
        bus.ready();
        activate_panel_fixture(&process);
        hover_panel(&bus, true);
        let window = bus.window_for("focus-prior", &mut [&mut prior, &mut bottom]);
        bus.call(
            "comp.window.focus",
            place_args(&window, json!({"raise":false})),
        );
        pump_patterns(&mut [&mut prior, &mut bottom]);
        assert_eq!(prior.state.keyboard_focus.as_ref(), Some(&prior.surface));
        Self {
            bus,
            process,
            prior,
            bottom,
            button,
            role,
        }
    }

    fn press(&mut self) {
        self.bottom.roundtrip();
        assert_eq!(self.bottom.state.pointer_focus.as_ref(), Some(&self.button));
        let buttons = self.bottom.state.pointer_buttons;
        self.bus.call(
            "comp.input.pointer.button",
            json!({"seat":"human","button":"left","action":"click"}),
        );
        self.bottom.roundtrip();
        assert!(self.bottom.state.pointer_buttons > buttons);
    }

    fn map_left(&mut self) -> TestClient {
        use wayland_protocols_wlr::layer_shell::v1::client::zwlr_layer_surface_v1::Anchor;
        let mut left = TestClient::new(connect(&mut self.process));
        roundtrip(&mut left);
        left.bind_globals();
        left.bind_keyboards();
        let search = left.create_surface();
        let role = left.layer(&search, "viu-panel-left");
        role.set_anchor(Anchor::Top | Anchor::Bottom | Anchor::Left);
        role.set_size(40, 0);
        role.set_exclusive_zone(-1);
        role.set_keyboard_interactivity(KeyboardInteractivity::OnDemand);
        left.commit(&search);
        pump(&mut left, |left| !left.state.layer_configures.is_empty());
        left.attach(&search, 40, 720);
        roundtrip(&mut left);
        left
    }

    fn report_bottom(&self, reporter: &Reporter) {
        reporter.call(
            &self.bus,
            "comp.panel.mode",
            serde_json::from_str(BOTTOM_REPORT).unwrap(),
            0,
        );
    }

    fn report_left(&self, reporter: &Reporter) {
        reporter.call(
            &self.bus,
            "comp.panel.mode",
            serde_json::from_str(LEFT_REPORT).unwrap(),
            0,
        );
    }

    fn acquire(&self, reporter: &Reporter, rc: i32) {
        let reply = reporter.call(
            &self.bus,
            "comp.panel.focus",
            serde_json::from_str(LEFT_ACQUIRE).unwrap(),
            rc,
        );
        if rc == 10 {
            assert_eq!(reply["body"]["error"], "panel_input_superseded", "{reply}");
        }
    }

    fn release(&self, reporter: &Reporter) {
        let mut args: Value = serde_json::from_str(LEFT_ACQUIRE).unwrap();
        args["acquire"] = json!(false);
        reporter.call(&self.bus, "comp.panel.focus", args, 0);
    }

    fn release_bar(&self, reporter: &Reporter) {
        let mut args: Value = serde_json::from_str(BOTTOM_ACQUIRE).unwrap();
        args["acquire"] = json!(false);
        reporter.call(&self.bus, "comp.panel.focus", args, 0);
    }
}

#[test]
#[ignore = "requires the native compositor and private Bus fixtures"]
fn press_on_sibling_layer_grants_the_opened_edge() {
    for press in [false, true] {
        let mut fixture = SiblingFocus::new();
        let reporter = Reporter::named(&fixture.bus, "panel-sibling-reporter");
        fixture.report_bottom(&reporter);
        if press {
            fixture.press();
            assert_eq!(
                fixture.bottom.state.keyboard_focus.as_ref(),
                Some(&fixture.button)
            );
        }
        let mut left = fixture.map_left();
        fixture.report_left(&reporter);
        fixture.acquire(&reporter, if press { 0 } else { 10 });
        if press {
            fixture
                .bus
                .call("comp.input.key", json!({"seat":"human","key":"a"}));
            roundtrip(&mut left);
            assert!(left.state.keyboard_enter_serial.is_some());
            assert_eq!(left.state.keys, [(30, true), (30, false)]);
        }
    }
}

#[test]
#[ignore = "requires the native compositor and private Bus fixtures"]
fn a_fresh_sibling_press_grants_the_same_mapped_edge_again() {
    let mut fixture = SiblingFocus::new();
    let reporter = Reporter::named(&fixture.bus, "panel-sibling-reporter");
    fixture.report_bottom(&reporter);
    fixture.press();
    let mut left = fixture.map_left();
    fixture.report_left(&reporter);
    fixture.acquire(&reporter, 0);
    roundtrip(&mut left);
    let first_enter = left.state.keyboard_enter_serial.unwrap();

    fixture.press();
    assert_eq!(
        fixture.bottom.state.keyboard_focus.as_ref(),
        Some(&fixture.button)
    );
    fixture.acquire(&reporter, 0);
    fixture
        .bus
        .call("comp.input.key", json!({"seat":"human","key":"a"}));
    roundtrip(&mut left);
    assert_ne!(left.state.keyboard_enter_serial.unwrap(), first_enter);
    assert_eq!(left.state.keys, [(30, true), (30, false)]);
}

fn open_launcher() -> (SiblingFocus, Reporter, TestClient) {
    let mut fixture = SiblingFocus::new();
    // Keep the bar layer, but remove its test client's extra toplevel.
    fixture.bottom.destroy_window();
    let reporter = Reporter::named(&fixture.bus, "panel-sibling-reporter");
    fixture.report_bottom(&reporter);
    fixture.press();
    let mut left = fixture.map_left();
    fixture.report_left(&reporter);
    fixture.acquire(&reporter, 0);
    roundtrip(&mut left);
    assert!(left.state.keyboard_enter_serial.is_some());
    (fixture, reporter, left)
}

fn closed_launcher() -> (SiblingFocus, Reporter, TestClient) {
    let (mut fixture, reporter, left) = open_launcher();
    fixture.press();
    let enters = fixture.prior.state.keyboard_enters;
    fixture.release(&reporter);
    wait_keyboard_return(&mut [&mut fixture.prior, &mut fixture.bottom], enters);
    assert_eq!(
        fixture.prior.state.keyboard_focus.as_ref(),
        Some(&fixture.prior.surface)
    );
    (fixture, reporter, left)
}

#[test]
fn reopening_launcher_after_the_last_window_closes_keeps_typing() {
    if !inactive_fixture_available() {
        return;
    }
    let (mut fixture, reporter, mut left) = closed_launcher();
    let first_enter = left.state.keyboard_enter_serial.unwrap();
    // The bar can also have queued a release before it saw the keyboard leave.
    fixture.release_bar(&reporter);
    fixture.prior.destroy_window();
    let windows = fixture.bus.call("comp.windows.list", json!({}));
    assert_eq!(windows["windows"], json!([]));

    fixture.press();
    fixture.acquire(&reporter, 0);
    for key in ["c", "a"] {
        fixture
            .bus
            .call("comp.input.key", json!({"seat":"human","key":key}));
    }
    roundtrip(&mut left);
    assert_ne!(left.state.keyboard_enter_serial.unwrap(), first_enter);
    assert_eq!(
        left.state.keys,
        [(46, true), (46, false), (30, true), (30, false)]
    );
}

#[test]
fn a_popup_after_the_window_regains_focus_does_not_restore_the_closed_bar() {
    if !inactive_fixture_available() {
        return;
    }
    for grab in [false, true] {
        let (mut fixture, reporter, mut left) = closed_launcher();
        let (surface, popup) = fixture.bottom.layer_popup_grabbed(&fixture.role, grab);
        fixture.bottom.roundtrip();
        assert_eq!(
            fixture.bottom.state.keyboard_focus.as_ref(),
            grab.then_some(&surface)
        );
        fixture.release_bar(&reporter);
        popup.destroy();
        surface.destroy();
        fixture.bottom.roundtrip();
        // Smithay finishes a popup grab on the next input.
        fixture
            .bus
            .call("comp.input.key", json!({"seat":"human","key":"Escape"}));
        fixture.prior.roundtrip();
        let before = fixture.prior.state.keys;
        assert_eq!(
            fixture.prior.state.keyboard_focus.as_ref(),
            Some(&fixture.prior.surface)
        );
        fixture
            .bus
            .call("comp.input.key", json!({"seat":"human","key":"a"}));
        fixture.prior.roundtrip();
        assert!(fixture.prior.state.keys > before);
        reopen_and_type(&mut fixture, &reporter, &mut left);
    }
}

fn reopen_and_type(f: &mut SiblingFocus, reporter: &Reporter, left: &mut TestClient) {
    let first = left.state.keyboard_enter_serial.unwrap();
    hover_panel(&f.bus, true);
    f.press();
    f.acquire(reporter, 0);
    f.bus
        .call("comp.input.key", json!({"seat":"human","key":"a"}));
    roundtrip(left);
    assert_ne!(left.state.keyboard_enter_serial.unwrap(), first);
    assert_eq!(left.state.keys, [(30, true), (30, false)]);
}

#[test]
fn the_click_that_ends_a_grab_can_reopen_the_launcher() {
    if !inactive_fixture_available() {
        return;
    }
    for menu in [false, true] {
        let (mut f, reporter, mut left) = closed_launcher();
        if menu {
            for (key, action) in [("Alt_L", "press"), ("space", "tap"), ("Alt_L", "release")] {
                f.bus.call(
                    "comp.input.key",
                    json!({"seat":"human","key":key,"action":action}),
                );
            }
            f.prior.roundtrip();
            assert!(f.prior.state.keyboard_focus.is_none());
            f.release_bar(&reporter);
        } else {
            let (surface, popup) = f.bottom.layer_popup_grabbed(&f.role, true);
            assert_eq!(f.bottom.state.keyboard_focus.as_ref(), Some(&surface));
            f.release_bar(&reporter);
            popup.destroy();
            surface.destroy();
            f.bottom.roundtrip();
        }
        reopen_and_type(&mut f, &reporter, &mut left);
    }
}

#[test]
fn a_duplicate_bar_release_during_a_lock_or_prompt_does_not_spend_the_next_press() {
    reopen_after_guard(closed_launcher, SiblingFocus::release_bar);
}

#[test]
fn launcher_release_during_a_lock_or_prompt_leaves_the_next_click_ready_to_type() {
    reopen_after_guard(open_launcher, SiblingFocus::release);
}

#[test]
fn first_bar_release_during_a_lock_or_prompt_leaves_the_next_click_ready_to_type() {
    reopen_after_guard(
        || {
            let (mut fixture, reporter, left) = closed_launcher();
            fixture.press();
            assert_eq!(
                fixture.bottom.state.keyboard_focus.as_ref(),
                Some(&fixture.button)
            );
            (fixture, reporter, left)
        },
        SiblingFocus::release_bar,
    );
}

fn reopen_after_guard(
    setup: fn() -> (SiblingFocus, Reporter, TestClient),
    release: fn(&SiblingFocus, &Reporter),
) {
    if !inactive_fixture_available() {
        return;
    }
    for lock in [true, false] {
        let (mut fixture, reporter, mut left) = setup();
        let enters = fixture.prior.state.keyboard_enters;
        if lock {
            let session = fixture.bottom.lock_session();
            release(&fixture, &reporter);
            session.unlock_and_destroy();
        } else {
            let before = fixture.bottom.state.keyboard_enters;
            let (surface, role) = fixture.bottom.layer("prompt", Layer::Overlay, 0xff213243);
            role.set_keyboard_interactivity(KeyboardInteractivity::Exclusive);
            surface.commit();
            wait_keyboard_return(&mut [&mut fixture.bottom, &mut fixture.prior], before);
            release(&fixture, &reporter);
            fixture.bottom.roundtrip();
            assert_eq!(fixture.bottom.state.keyboard_focus.as_ref(), Some(&surface));
            role.destroy();
            surface.destroy();
        }
        fixture.bottom.roundtrip();
        wait_keyboard_return(&mut [&mut fixture.prior, &mut fixture.bottom], enters);
        assert_eq!(
            fixture.prior.state.keyboard_focus.as_ref(),
            Some(&fixture.prior.surface)
        );
        reopen_and_type(&mut fixture, &reporter, &mut left);
    }
}

#[test]
fn a_sibling_release_under_lock_survives_the_panels_menu() {
    release_behind_menu(MenuClose::Locked);
}

#[test]
fn a_held_menu_cannot_restore_a_released_launcher() {
    release_behind_menu(MenuClose::Released);
}

#[test]
fn a_late_menu_hold_cannot_restore_a_released_launcher() {
    release_behind_menu(MenuClose::LateHold);
}

#[test]
fn a_held_menu_returns_to_a_window_after_its_launcher_is_destroyed() {
    release_behind_menu(MenuClose::Destroyed);
}

#[derive(PartialEq)]
enum MenuClose {
    Locked,
    Released,
    LateHold,
    Destroyed,
}

fn release_behind_menu(order: MenuClose) {
    if !inactive_fixture_available() {
        return;
    }
    let mut f = SiblingFocus::new();
    f.bottom.destroy_window();
    let reporter = Reporter::named(&f.bus, "panel-sibling-reporter");
    f.report_bottom(&reporter);
    let (left, role) = f.bottom.layer("viu-panel-left", Layer::Top, 0xff213243);
    role.set_keyboard_interactivity(KeyboardInteractivity::OnDemand);
    left.commit();
    f.bottom.roundtrip();
    f.report_left(&reporter);
    f.press();
    f.acquire(&reporter, 0);
    f.bottom.roundtrip();
    assert_eq!(f.bottom.state.keyboard_focus.as_ref(), Some(&left));
    let (menu, menu_role) = f.bottom.layer("menu", Layer::Overlay, 0xff213243);
    menu_role.set_keyboard_interactivity(KeyboardInteractivity::OnDemand);
    menu.commit();
    f.bottom.roundtrip();
    let hold = || {
        reporter.call(
            &f.bus,
            "comp.panel.hold",
            json!({"output":"headless-0","edge":"left","surface":"menu","holder":"popup","acquire":true}),
            0,
        );
    };
    if order != MenuClose::LateHold {
        hold();
    }
    hover_panel(&f.bus, false);
    f.bus.call(
        "comp.input.pointer.button",
        json!({"seat":"human","button":"left","action":"click"}),
    );
    f.bottom.roundtrip();
    assert_eq!(f.bottom.state.keyboard_focus.as_ref(), Some(&menu));
    let lock = (order == MenuClose::Locked).then(|| f.bottom.lock_session());
    if order == MenuClose::Destroyed {
        role.destroy();
        left.destroy();
    } else {
        f.release(&reporter);
    }
    if order == MenuClose::LateHold {
        hold();
    }
    if let Some(lock) = lock {
        let enters = f.bottom.state.keyboard_enters;
        lock.unlock_and_destroy();
        wait_keyboard_return(&mut [&mut f.bottom, &mut f.prior], enters);
    }
    f.bottom.roundtrip();
    assert_eq!(f.bottom.state.keyboard_focus.as_ref(), Some(&menu));
    let enters = f.bottom.state.keyboard_enters;
    let keys = f.prior.state.key_codes.len();
    menu_role.destroy();
    menu.destroy();
    f.bottom.roundtrip();
    f.bus
        .call("comp.input.key", json!({"seat":"human","key":"a"}));
    f.bottom.roundtrip();
    f.prior.roundtrip();
    assert_eq!(f.bottom.state.keyboard_enters, enters);
    assert!(!f.bottom.state.key_codes.contains(&30));
    assert_eq!(&f.prior.state.key_codes[keys..], &[30, 30]);
    assert_eq!(
        f.prior.state.keyboard_focus.as_ref(),
        Some(&f.prior.surface)
    );
    if order == MenuClose::Destroyed {
        return;
    }
    hover_panel(&f.bus, true);
    f.press();
    f.acquire(&reporter, 0);
    f.bus
        .call("comp.input.key", json!({"seat":"human","key":"a"}));
    f.bottom.roundtrip();
    assert_eq!(f.bottom.state.keyboard_focus.as_ref(), Some(&left));
    assert!(f.bottom.state.key_codes.contains(&30));
}

#[test]
fn a_grabbed_popup_returns_past_a_closed_window_to_the_remaining_window() {
    if !inactive_fixture_available() {
        return;
    }
    let mut f = SiblingFocus::new();
    let reporter = Reporter::named(&f.bus, "panel-sibling-reporter");
    f.report_bottom(&reporter);
    f.press();
    let (surface, popup) = f.bottom.layer_popup_grabbed(&f.role, true);
    assert_eq!(f.bottom.state.keyboard_focus.as_ref(), Some(&surface));
    f.prior.destroy_window();
    f.release_bar(&reporter);
    popup.destroy();
    surface.destroy();
    f.bottom.roundtrip();
    f.bus
        .call("comp.input.key", json!({"seat":"human","key":"Escape"}));
    // The deferred return runs at the end of a pass, so the first answers can
    // overtake it. A few passes are enough, however slow the machine is.
    for _ in 0..5 {
        f.bottom.roundtrip();
        if f.bottom.state.keyboard_focus.as_ref() == Some(&f.bottom.surface) {
            break;
        }
    }
    assert_eq!(
        f.bottom.state.keyboard_focus.as_ref(),
        Some(&f.bottom.surface)
    );
    f.bus
        .call("comp.input.key", json!({"seat":"human","key":"a"}));
    f.bottom.roundtrip();
    assert!(f.bottom.state.key_codes.contains(&30));
    // The bar is the same client: the key must have found the window, and the
    // window keeps the keyboard past the end of that pass.
    f.bottom.roundtrip();
    assert_eq!(
        f.bottom.state.keyboard_focus.as_ref(),
        Some(&f.bottom.surface)
    );
}

#[test]
#[ignore = "requires the native compositor and private Bus fixtures"]
fn hover_on_sibling_layer_grants_nothing() {
    let mut fixture = SiblingFocus::new();
    let reporter = Reporter::named(&fixture.bus, "panel-sibling-reporter");
    fixture.report_bottom(&reporter);
    for (command, args) in [
        (
            "comp.input.pointer.move",
            json!({"seat":"human","output":"headless-0","x":600,"y":100}),
        ),
        (
            "comp.input.pointer.move",
            json!({"seat":"human","output":"headless-0","x":200,"y":700}),
        ),
        (
            "comp.input.pointer.move",
            json!({"seat":"human","output":"headless-0","x":210,"y":700}),
        ),
        ("comp.input.pointer.scroll", json!({"seat":"human","dy":10})),
    ] {
        fixture.bus.call(command, args);
    }
    fixture.bottom.roundtrip();
    assert_eq!(
        fixture.bottom.state.pointer_focus.as_ref(),
        Some(&fixture.button)
    );
    let _left = fixture.map_left();
    fixture.report_left(&reporter);
    fixture.acquire(&reporter, 10);
}

#[test]
#[ignore = "requires the native compositor and private Bus fixtures"]
fn foreign_layer_is_not_a_sibling() {
    use bus::native_client::NodedClient;
    for different_reporter in [false, true] {
        let mut fixture = SiblingFocus::new();
        let reporter = Reporter::named(&fixture.bus, "panel-sibling-reporter");
        let other =
            different_reporter.then(|| Reporter::named(&fixture.bus, "panel-foreign-reporter"));
        if let Some(other) = &other {
            fixture.report_bottom(other);
        }
        fixture.press();
        let _left = fixture.map_left();
        fixture.report_left(&reporter);
        fixture.acquire(&reporter, 10);
    }

    let mut fixture = SiblingFocus::new();
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    runtime.block_on(async {
        let url = &fixture.bus._owner.url;
        let old = NodedClient::connect("panel-sibling-reporter", url)
            .await
            .unwrap();
        let new = NodedClient::connect_anonymous(url).await.unwrap();
        old.call(
            "comp-headless",
            "comp.panel.mode",
            serde_json::from_str(BOTTOM_REPORT).unwrap(),
        )
        .await
        .unwrap();
        fixture.press();
        let _left = fixture.map_left();
        // Put the replacement inside one roster notice, where the reporter
        // name remains present but the connection recorded on K is old.
        tokio::time::sleep(Duration::from_millis(110)).await;
        let _pulse = NodedClient::connect("panel-roster-pulse", &fixture.bus._owner.url)
            .await
            .unwrap();
        old.deregister().await.unwrap();
        new.register_as("panel-sibling-reporter").await.unwrap();
        new.call(
            "comp-headless",
            "comp.panel.mode",
            serde_json::from_str(LEFT_REPORT).unwrap(),
        )
        .await
        .unwrap();
        let (rc, body, _) = new
            .call_with_headers_raw_within(
                "comp-headless",
                "comp.panel.focus",
                &Default::default(),
                LEFT_ACQUIRE,
                Duration::from_secs(3),
            )
            .await
            .unwrap();
        assert_eq!(rc, 10, "different reporter connection: {body}");
        assert_eq!(
            serde_json::from_str::<Value>(&body).unwrap()["error"],
            "panel_input_superseded"
        );
    });
}

#[test]
#[ignore = "requires the native compositor and private Bus fixtures"]
fn sibling_press_is_spent_once() {
    let mut fixture = SiblingFocus::new();
    let reporter = Reporter::named(&fixture.bus, "panel-sibling-reporter");
    fixture.report_bottom(&reporter);
    fixture.press();
    let _left = fixture.map_left();
    fixture.report_left(&reporter);
    fixture.acquire(&reporter, 0);
    fixture.acquire(&reporter, 10);
}

#[test]
#[ignore = "requires the native compositor and private Bus fixtures"]
fn sibling_key_press_transfers_but_release_does_not() {
    let mut fixture = SiblingFocus::new();
    let reporter = Reporter::named(&fixture.bus, "panel-sibling-reporter");
    fixture.report_bottom(&reporter);
    fixture.press();
    let mut left = fixture.map_left();
    fixture.report_left(&reporter);
    fixture.acquire(&reporter, 0);

    expect_fixture_ack(&fixture.process, b"YK", "key press on the left edge");
    roundtrip(&mut left);
    assert_eq!(left.state.keys, [(30, true)]);
    reporter.call(
        &fixture.bus,
        "comp.panel.focus",
        serde_json::from_str(BOTTOM_ACQUIRE).unwrap(),
        0,
    );
    fixture.bottom.roundtrip();
    assert_eq!(
        fixture.bottom.state.keyboard_focus.as_ref(),
        Some(&fixture.button)
    );
    let keys = fixture.bottom.state.key_codes.len();
    expect_fixture_ack(&fixture.process, b"Yr", "key release on the bottom edge");
    fixture.bottom.roundtrip();
    assert_eq!(fixture.bottom.state.key_codes[keys..], [30]);
    fixture.acquire(&reporter, 10);
}

#[test]
#[ignore = "requires the native compositor and private Bus fixtures"]
fn sibling_touch_down_transfers_but_touch_up_does_not() {
    let mut fixture = SiblingFocus::new();
    let reporter = Reporter::named(&fixture.bus, "panel-sibling-reporter");
    fixture.report_bottom(&reporter);
    let mut left = fixture.map_left();
    left.bind_touch(0);
    roundtrip(&mut left);
    fixture.report_left(&reporter);
    expect_fixture_ack(
        &fixture.process,
        &[b'Y', b't', 20, 0, 200, 0],
        "touch down on left",
    );
    roundtrip(&mut left);
    assert!(left.state.touch_focus.is_some());
    let bottom: Value = serde_json::from_str(BOTTOM_ACQUIRE).unwrap();
    reporter.call(&fixture.bus, "comp.panel.focus", bottom.clone(), 0);
    expect_fixture_ack(
        &fixture.process,
        &[b'Y', b'e', 20, 0, 200, 0],
        "touch up on left",
    );
    roundtrip(&mut left);
    assert!(left.state.touch_focus.is_none());
    let reply = reporter.call(&fixture.bus, "comp.panel.focus", bottom, 10);
    assert_eq!(reply["body"]["error"], "panel_input_superseded");
}

#[test]
#[ignore = "requires the native compositor and private Bus fixtures"]
fn sibling_touch_up_emulating_a_click_does_not_transfer() {
    let mut fixture = SiblingFocus::new();
    let reporter = Reporter::named(&fixture.bus, "panel-sibling-reporter");
    fixture.report_bottom(&reporter);
    let _left = fixture.map_left();
    fixture.report_left(&reporter);
    expect_fixture_ack(
        &fixture.process,
        b"t",
        "pointer-mode tap with a deferred press",
    );
    let buttons = fixture.bottom.state.pointer_buttons;
    for action in [b't', b'e'] {
        let [y0, y1] = 700u16.to_le_bytes();
        expect_fixture_ack(
            &fixture.process,
            &[b'Y', action, 200, 0, y0, y1],
            "tap on pointer-only bottom edge",
        );
        fixture.bottom.roundtrip();
        if action == b't' {
            assert_eq!(fixture.bottom.state.pointer_buttons, buttons);
        }
    }
    assert!(fixture.bottom.state.pointer_buttons > buttons);
    fixture.acquire(&reporter, 10);
}

#[test]
#[ignore = "requires the native compositor and private Bus fixtures"]
fn sibling_button_release_and_scroll_cannot_rearm_a_grant() {
    let mut fixture = SiblingFocus::new();
    let reporter = Reporter::named(&fixture.bus, "panel-sibling-reporter");
    fixture.report_bottom(&reporter);
    let _left = fixture.map_left();
    fixture.report_left(&reporter);
    let button = |action| json!({"seat":"human","button":"left","action":action});
    fixture
        .bus
        .call("comp.input.pointer.button", button("press"));
    fixture.acquire(&reporter, 0);
    fixture.bottom.roundtrip();
    let buttons = fixture.bottom.state.pointer_buttons;
    fixture
        .bus
        .call("comp.input.pointer.button", button("release"));
    fixture.bottom.roundtrip();
    assert!(fixture.bottom.state.pointer_buttons > buttons);
    fixture.acquire(&reporter, 10);
    let axes = fixture.bottom.state.pointer_axes;
    fixture
        .bus
        .call("comp.input.pointer.scroll", json!({"seat":"human","dy":10}));
    fixture.bottom.roundtrip();
    assert!(fixture.bottom.state.pointer_axes > axes);
    fixture.acquire(&reporter, 10);
}

#[test]
#[ignore = "requires the native compositor and private Bus fixtures"]
fn sibling_request_cannot_overtake_lock_new_input_or_new_window() {
    for newer in ["lock", "press", "window"] {
        let mut fixture = SiblingFocus::new();
        let reporter = Reporter::named(&fixture.bus, "panel-sibling-reporter");
        fixture.report_bottom(&reporter);
        fixture.press();
        let _left = fixture.map_left();
        fixture.report_left(&reporter);
        match newer {
            "lock" => {
                let lock = fixture
                    .bottom
                    .lock_session_before(fixture.process.before_watchdog(Duration::from_secs(5)));
                let focus = json!({"path":"input.seats.human.keyboard_focus"});
                let before = fixture.bus.call("comp.props.get", focus.clone());
                let reply = reporter.call(
                    &fixture.bus,
                    "comp.panel.focus",
                    serde_json::from_str(LEFT_ACQUIRE).unwrap(),
                    10,
                );
                assert_eq!(reply["body"]["error"], "locked");
                assert_eq!(fixture.bus.call("comp.props.get", focus), before);
                lock.unlock_and_destroy();
                fixture.bottom.roundtrip();
            }
            "press" => {
                let prior = fixture
                    .bus
                    .window_for("focus-prior", &mut [&mut fixture.prior]);
                fixture.bus.call("comp.input.pointer.button", json!({"seat":"human","window":{"id":prior["id"],"generation":prior["generation"]},"button":"left","action":"click","raise":false}));
                fixture.acquire(&reporter, 10);
                assert_eq!(
                    fixture
                        .bus
                        .window_for("focus-prior", &mut [&mut fixture.prior])["focused"],
                    true
                );
            }
            "window" => {
                expect_fixture_ack(&fixture.process, b"w", "click-to-focus window policy");
                let mut new = Pattern::named(connect(&mut fixture.process), "focus-new", false);
                new.wait_callback(0);
                assert_eq!(
                    fixture.bus.window_for("focus-new", &mut [&mut new])["focused"],
                    true
                );
                fixture.acquire(&reporter, 10);
                assert_eq!(
                    fixture.bus.window_for("focus-new", &mut [&mut new])["focused"],
                    true
                );
            }
            _ => unreachable!(),
        }
    }
}

#[test]
#[ignore = "requires the native compositor and private Bus fixtures"]
fn explicit_sibling_release_spends_the_second_press() {
    for saved_return in [true, false] {
        let mut fixture = SiblingFocus::new();
        let reporter = Reporter::named(&fixture.bus, "panel-sibling-reporter");
        fixture.report_bottom(&reporter);
        fixture.press();
        let _left = fixture.map_left();
        fixture.report_left(&reporter);
        fixture.acquire(&reporter, 0);
        fixture.press();
        if !saved_return {
            expect_fixture_ack(&fixture.process, b"s", "opening edge with no saved return");
        }
        fixture.release(&reporter);
        fixture.acquire(&reporter, 10);
    }
}

#[test]
#[ignore = "requires the native compositor and private Bus fixtures"]
fn late_sibling_grant_returns_past_the_second_press() {
    let mut fixture = SiblingFocus::new();
    let reporter = Reporter::named(&fixture.bus, "panel-sibling-reporter");
    fixture.report_bottom(&reporter);
    fixture.press();
    let mut left = fixture.map_left();
    fixture.report_left(&reporter);
    fixture.press();
    fixture.acquire(&reporter, 0);
    roundtrip(&mut left);
    assert!(left.state.keyboard_enter_serial.is_some());
    let enters = fixture.prior.state.keyboard_enters;
    fixture.release(&reporter);
    wait_keyboard_return(&mut [&mut fixture.prior, &mut fixture.bottom], enters);
    assert_eq!(
        fixture.prior.state.keyboard_focus.as_ref(),
        Some(&fixture.prior.surface)
    );
}

#[test]
#[ignore = "requires the native compositor and private Bus fixtures"]
fn closing_the_opened_edge_returns_the_prior_window() {
    for (second_press, release) in [(false, false), (false, true), (true, false), (true, true)] {
        let mut fixture = SiblingFocus::new();
        let reporter = Reporter::named(&fixture.bus, "panel-sibling-reporter");
        fixture.report_bottom(&reporter);
        fixture.press();
        let mut left = fixture.map_left();
        fixture.report_left(&reporter);
        fixture.acquire(&reporter, 0);
        roundtrip(&mut left);
        assert!(left.state.keyboard_enter_serial.is_some());
        if second_press {
            fixture.press();
            assert_eq!(
                fixture.bottom.state.keyboard_focus.as_ref(),
                Some(&fixture.button)
            );
        }
        let enters = fixture.prior.state.keyboard_enters;
        if release {
            fixture.release(&reporter);
        } else {
            drop(left);
        }
        wait_keyboard_return(&mut [&mut fixture.prior, &mut fixture.bottom], enters);
        assert_eq!(
            fixture.prior.state.keyboard_focus.as_ref(),
            Some(&fixture.prior.surface)
        );
    }
}

fn activate_panel_fixture(process: &process::Process) {
    let control = process.control.as_ref().unwrap();
    control
        .send(b"a")
        .expect("request panel test seat activation");
    let mut ack = [0];
    // The fixture control socket has a read deadline. A plain viud binary
    // ignores this opcode, so surface that mismatch before waiting for input.
    control
        .recv(&mut ack)
        .expect("panel test seat did not activate (requires viud/test-support)");
    assert_eq!(ack, *b"a");
}

fn expect_fixture_ack(process: &process::Process, command: &[u8], expected: &str) {
    let control = process.control.as_ref().unwrap();
    let budget = process
        .before_watchdog(Duration::from_secs(8))
        .saturating_duration_since(Instant::now());
    assert!(
        !budget.is_zero(),
        "watchdog deadline while waiting for {expected}"
    );
    let previous = control.read_timeout().unwrap();
    control.set_read_timeout(Some(budget)).unwrap();
    control.send(command).unwrap();
    let mut ack = [0];
    let result = control.recv(&mut ack);
    control.set_read_timeout(previous).unwrap();
    assert_eq!(
        result.unwrap_or_else(|error| panic!("waiting for {expected}: {error}")),
        1
    );
    assert_eq!(&ack, &command[..1], "waiting for {expected}");
}

fn native_motion(process: &process::Process, dx: i32, dy: i32, expected: &str) {
    let mut motion = [0; 9];
    motion[0] = b'M';
    motion[1..5].copy_from_slice(&dx.to_le_bytes());
    motion[5..9].copy_from_slice(&dy.to_le_bytes());
    expect_fixture_ack(process, &motion, expected);
}

fn wait_keyboard_return(clients: &mut [&mut Pattern], previous: u64) {
    let until = Instant::now() + Duration::from_secs(10);
    while clients[0].state.keyboard_enters <= previous {
        assert!(
            Instant::now() < until,
            "modal keyboard return was not delivered"
        );
        pump_patterns(clients);
        thread::sleep(Duration::from_millis(20));
    }
}

fn physical_input(
    bus: &Bus,
    process: &process::Process,
    command: u8,
    clients: &mut [&mut Pattern],
) -> String {
    process.control.as_ref().unwrap().send(&[command]).unwrap();
    let deadline = Instant::now() + Duration::from_secs(10);
    let title = format!("physical-input-{}", command as char);
    loop {
        // comp.windows.list deliberately hides windows while locked. The
        // owned fixture observes its applied marker through compositor truth.
        let row = if matches!(command, b'K' | b'r' | b'z') {
            let truth = bus.call("viud.truth", json!({}));
            truth["windows"]
                .as_array()
                .unwrap()
                .iter()
                .find(|row| row["app_id"] == "focus-prior")
                .unwrap()
                .clone()
        } else {
            bus.window_for("focus-prior", clients)
        };
        if let Some(applied) = row["title"]
            .as_str()
            .filter(|value| value.starts_with(&title))
        {
            return applied.to_owned();
        }
        assert!(
            Instant::now() < deadline,
            "physical input was not applied: {title}"
        );
        pump_patterns(clients);
        thread::sleep(Duration::from_millis(20));
    }
}

#[test]
fn delayed_panel_focus_requires_a_corner_click_on_the_granted_seat() {
    if !inactive_fixture_available() {
        return;
    }
    let bus = Bus::start("panel-corner-focus");
    let mut process = process::spawn_agent_transitions("panel-corner-focus", &bus.url);
    let mut prior = Pattern::named(connect(&mut process), "corner-prior", false);
    prior.wait_callback(0);
    let mut owner = Pattern::named(connect(&mut process), "corner-owner", false);
    owner.wait_callback(0);
    bus.ready();
    activate_panel_fixture(&process);
    let prior_row = bus.window_for("corner-prior", &mut [&mut prior]);
    bus.call(
        "comp.window.focus",
        place_args(&prior_row, json!({"raise":false})),
    );
    let reporter = Reporter::named(&bus, "panel-corner-reporter");
    let args = |extra: Value| {
        let mut args = json!({"output":"headless-0","edge":"bottom","surface":"viu-panel-bottom"});
        args.as_object_mut()
            .unwrap()
            .extend(extra.as_object().unwrap().clone());
        args
    };
    reporter.call(&bus, "comp.panel.mode", args(json!({"mode":"hidden"})), 0);
    bus.call(
        "comp.input.pointer.move",
        json!({"seat":"human","output":"headless-0","x":1,"y":719}),
    );
    bus.call(
        "comp.input.pointer.button",
        json!({"seat":"human","button":"left","action":"click"}),
    );
    // Route a small physical motion before the shell reports the pin.
    native_motion(&process, 1, 0, "pointer motion after the corner click");
    // Report the pin before there is even a layer to receive input.
    reporter.call(
        &bus,
        "comp.panel.mode",
        args(json!({"mode":"pinned","seat":"human"})),
        0,
    );
    let enters = owner.state.keyboard_enters;
    let (surface, role) = owner.layer("viu-panel-bottom", Layer::Top, 0xff213243);
    role.set_keyboard_interactivity(KeyboardInteractivity::OnDemand);
    surface.commit();
    wait_keyboard_return(&mut [&mut owner, &mut prior], enters);
    assert_eq!(owner.state.keyboard_focus.as_ref(), Some(&surface));

    let enters = prior.state.keyboard_enters;
    reporter.call(&bus, "comp.panel.focus", args(json!({"acquire":false})), 0);
    wait_keyboard_return(&mut [&mut prior, &mut owner], enters);
    reporter.call(&bus, "comp.panel.mode", args(json!({"mode":"docked"})), 0);

    // Keep the agent pointer active. Claiming its seat with no corner click
    // must leave both keyboards where they were.
    bus.call(
        "comp.input.pointer.move",
        json!({"seat":"agent","output":"headless-0","x":600,"y":100}),
    );
    let seats = || bus.call("comp.props.get", json!({"path":"input.seats"}));
    let before = seats();
    assert!(before["agent"]["pointer"].is_object(), "{before}");
    assert!(before["human"]["keyboard_focus"].is_object(), "{before}");
    reporter.call(
        &bus,
        "comp.panel.mode",
        args(json!({"mode":"pinned","seat":"agent"})),
        0,
    );
    let after = seats();
    for seat in ["agent", "human"] {
        assert_eq!(
            after[seat]["keyboard_focus"], before[seat]["keyboard_focus"],
            "{seat} focus changed without a click"
        );
    }

    let corner_click = || {
        for (x, y) in [(600, 100), (1, 719)] {
            bus.call(
                "comp.input.pointer.move",
                json!({"seat":"human","output":"headless-0","x":x,"y":y}),
            );
        }
        bus.call(
            "comp.input.pointer.button",
            json!({"seat":"human","button":"left","action":"click"}),
        );
    };
    // Leave the corner outside the mapped panel so the first native motion
    // crosses into it and the second stays on the same pointer surface.
    role.set_margin(0, 0, 8, 0);
    surface.commit();
    owner.roundtrip();
    reporter.call(&bus, "comp.panel.mode", args(json!({"mode":"docked"})), 0);
    corner_click();
    owner.roundtrip();
    assert_ne!(owner.state.pointer_focus.as_ref(), Some(&surface));
    native_motion(&process, 199, -19, "pointer enter after the corner click");
    owner.roundtrip();
    assert_eq!(owner.state.pointer_focus.as_ref(), Some(&surface));
    assert_eq!(prior.state.keyboard_focus.as_ref(), Some(&prior.surface));
    let keys = prior.state.keys;
    expect_fixture_ack(&process, b"Yk", "native key in the focused window");
    pump_patterns(&mut [&mut owner, &mut prior]);
    assert!(
        prior.state.keys > keys,
        "keystroke missed the focused window"
    );
    let motions = owner.state.pointer_motions;
    native_motion(&process, 1, 0, "same-surface pointer motion after typing");
    owner.roundtrip();
    assert_eq!(owner.state.pointer_focus.as_ref(), Some(&surface));
    assert!(owner.state.pointer_motions > motions);

    let enters = owner.state.keyboard_enters;
    reporter.call(&bus, "comp.panel.mode", args(json!({"mode":"pinned"})), 0);
    assert_eq!(
        seats()["human"]["keyboard_focus"],
        before["human"]["keyboard_focus"],
        "pin report moved keyboard focus"
    );
    pump_patterns(&mut [&mut owner, &mut prior]);
    assert_eq!(
        owner.state.keyboard_enters, enters,
        "pin fulfilment revived the corner click after typing"
    );

    reporter.call(&bus, "comp.panel.mode", args(json!({"mode":"docked"})), 0);
    corner_click();
    role.destroy();
    surface.destroy();
    owner.roundtrip();
    reporter.call(&bus, "comp.panel.mode", args(json!({"mode":"pinned"})), 0);
    // Same client and namespace, with no input after the original layer ended.
    let (replacement, replacement_role) = owner.layer("viu-panel-bottom", Layer::Top, 0xff213243);
    replacement_role.set_keyboard_interactivity(KeyboardInteractivity::OnDemand);
    replacement.commit();
    owner.roundtrip();
    assert_eq!(
        seats()["human"]["keyboard_focus"],
        before["human"]["keyboard_focus"]
    );
    owner.roundtrip();
    assert_eq!(
        owner.state.keyboard_enters, enters,
        "replacement inherited the corner click"
    );

    // A human keyboard grab must neither discard the Agent click nor block
    // its pin report. The Human keyboard stays on the popup throughout.
    replacement_role.set_margin(0, 0, 8, 0);
    replacement.commit();
    owner.roundtrip();
    reporter.call(&bus, "comp.panel.mode", args(json!({"mode":"docked"})), 0);
    hover_panel(&bus, true);
    owner.roundtrip();
    assert_eq!(owner.state.pointer_focus.as_ref(), Some(&replacement));
    let pinned_surface = seats()["human"]["pointer_focus"].clone();
    assert!(pinned_surface.is_object(), "{pinned_surface}");
    bus.call(
        "comp.input.pointer.button",
        json!({"seat":"human","button":"left","action":"press"}),
    );
    owner.roundtrip();
    let (popup_surface, popup) = owner.layer_popup_grabbed(&replacement_role, true);
    owner.roundtrip();
    assert_eq!(owner.state.keyboard_focus.as_ref(), Some(&popup_surface));
    let grabbed = seats();
    bus.call(
        "comp.input.pointer.move",
        json!({"seat":"agent","output":"headless-0","x":1,"y":719}),
    );
    bus.call(
        "comp.input.pointer.button",
        json!({"seat":"agent","button":"left","action":"click"}),
    );
    reporter.call(
        &bus,
        "comp.panel.mode",
        args(json!({"mode":"pinned","seat":"agent"})),
        0,
    );
    let after = seats();
    assert_eq!(after["agent"]["keyboard_focus"], pinned_surface, "{after}");
    assert_eq!(
        after["human"]["keyboard_focus"],
        grabbed["human"]["keyboard_focus"]
    );
    popup.destroy();
    popup_surface.destroy();
    bus.call(
        "comp.input.pointer.button",
        json!({"seat":"human","button":"left","action":"release"}),
    );
}

#[test]
fn native_contact_input_invalidates_delayed_corner_focus() {
    if !inactive_fixture_available() {
        return;
    }
    let bus = Bus::start("panel-contact-focus");
    let mut process = process::spawn_agent_transitions("panel-contact-focus", &bus.url);
    let mut prior = TestClient::new(connect(&mut process));
    roundtrip(&mut prior);
    prior.bind_globals();
    prior.bind_tablet();
    prior.bind_touch(0);
    let window = prior.create_surface();
    let (_xdg, role) = prior.toplevel(&window);
    role.set_app_id("contact-prior".into());
    prior.commit(&window);
    pump(&mut prior, |c| c.state.configures > 0);
    prior.attach(&window, 500, 400);
    roundtrip(&mut prior);
    let mut owner = Pattern::named(connect(&mut process), "contact-panel-owner", false);
    owner.wait_callback(0);
    bus.ready();
    activate_panel_fixture(&process);
    let prior_row = bus.window_for("contact-prior", &mut [&mut owner]);
    bus.call(
        "comp.window.place",
        place_args(
            &prior_row,
            json!({"x":100,"y":100,"width":500,"height":400,"z":10}),
        ),
    );
    bus.call(
        "comp.window.focus",
        place_args(&prior_row, json!({"raise":true})),
    );
    let focus = || {
        bus.call("comp.props.get", json!({"path":"input.seats"}))["human"]["keyboard_focus"].clone()
    };
    let before = focus();
    assert!(before.is_object(), "{before}");
    assert_eq!(
        bus.window_for("contact-prior", &mut [&mut owner])["focused"],
        true
    );

    let reporter = Reporter::named(&bus, "panel-contact-reporter");
    let report_mode = |mode| {
        reporter.call(
            &bus,
            "comp.panel.mode",
            json!({"output":"headless-0","edge":"bottom","surface":"viu-panel-bottom","mode":mode}),
            0,
        );
    };
    let sample = |action, name, prior: &mut TestClient| {
        expect_fixture_ack(&process, &[b'Y', action], name);
        roundtrip(prior);
    };
    sample(b'p', "pen proximity in the focused window", &mut prior);
    assert_ne!(prior.state.tablet.proximity_serial, 0);
    assert!(prior.state.tablet.tips.is_empty());

    for (action, name) in [
        (b'd', "pressure-derived pen down"),
        (b'u', "pressure-derived pen up"),
        (b'm', "motion of an active native touch contact"),
    ] {
        report_mode("hidden");
        if action == b'm' {
            sample(b't', "touch down in the focused window", &mut prior);
            assert_eq!(prior.state.touch_focus.as_ref(), Some(&window));
        }
        for (x, y) in [(600, 100), (1, 719)] {
            bus.call(
                "comp.input.pointer.move",
                json!({"seat":"human","output":"headless-0","x":x,"y":y}),
            );
        }
        bus.call(
            "comp.input.pointer.button",
            json!({"seat":"human","button":"left","action":"click"}),
        );
        assert_eq!(focus(), before, "corner click changed the prior focus");
        sample(action, name, &mut prior);
        match action {
            b'd' => assert_eq!(
                prior
                    .state
                    .tablet
                    .tips
                    .iter()
                    .map(|(_, down)| *down)
                    .collect::<Vec<_>>(),
                [true]
            ),
            b'u' => assert_eq!(
                prior
                    .state
                    .tablet
                    .tips
                    .iter()
                    .map(|(_, down)| *down)
                    .collect::<Vec<_>>(),
                [true, false]
            ),
            _ => assert_eq!(prior.state.touch_motions, 1),
        }
        assert_eq!(focus(), before, "{name} changed the prior focus");

        let enters = owner.state.keyboard_enters;
        report_mode("pinned");
        assert_eq!(focus(), before, "pin report granted focus after {name}");
        owner.roundtrip();
        assert_eq!(
            owner.state.keyboard_enters, enters,
            "keyboard enter at the pin report after {name}"
        );

        let (surface, panel) = owner.layer("viu-panel-bottom", Layer::Top, 0xff213243);
        panel.set_keyboard_interactivity(KeyboardInteractivity::OnDemand);
        surface.commit();
        owner.roundtrip();
        assert_eq!(focus(), before, "pin fulfilment granted focus after {name}");
        owner.roundtrip();
        assert_eq!(
            owner.state.keyboard_enters, enters,
            "keyboard enter at pin fulfilment after {name}"
        );
        panel.destroy();
        surface.destroy();
        owner.roundtrip();
    }
    sample(b'e', "touch up", &mut prior);
    assert!(prior.state.touch_focus.is_none());
}

#[test]
fn native_contact_input_preserves_pending_pin_focus_on_the_panel() {
    use wayland_protocols_wlr::layer_shell::v1::client::zwlr_layer_surface_v1::Anchor;

    if !inactive_fixture_available() {
        return;
    }
    let bus = Bus::start("panel-contact-preservation");
    let mut process = process::spawn_agent_transitions("panel-contact-preservation", &bus.url);
    let mut prior = Pattern::named(connect(&mut process), "contact-prior", false);
    prior.wait_callback(0);
    let mut panel = TestClient::new(connect(&mut process));
    roundtrip(&mut panel);
    panel.bind_globals();
    panel.bind_tablet();
    panel.bind_touch(0);
    panel.bind_keyboards();
    let surface = panel.create_surface();
    let layer = panel.layer(&surface, "viu-panel-bottom");
    layer.set_anchor(Anchor::Bottom);
    layer.set_size(400, 40);
    layer.set_exclusive_zone(-1);
    layer.set_keyboard_interactivity(KeyboardInteractivity::OnDemand);
    panel.commit(&surface);
    pump(&mut panel, |c| !c.state.layer_configures.is_empty());
    panel.attach(&surface, 400, 40);
    roundtrip(&mut panel);
    bus.ready();
    activate_panel_fixture(&process);
    let prior_row = bus.window_for("contact-prior", &mut [&mut prior]);
    bus.call(
        "comp.window.focus",
        place_args(&prior_row, json!({"raise":true})),
    );
    let focus = || {
        bus.call("comp.props.get", json!({"path":"input.seats"}))["human"]["keyboard_focus"].clone()
    };
    let before = focus();
    assert!(before.is_object(), "{before}");
    let reporter = Reporter::named(&bus, "panel-preservation-reporter");
    let args = |extra: Value| {
        let mut args = json!({"output":"headless-0","edge":"bottom","surface":"viu-panel-bottom"});
        args.as_object_mut()
            .unwrap()
            .extend(extra.as_object().unwrap().clone());
        args
    };
    let sample = |action, name, panel: &mut TestClient| {
        // Inside the bottom layer and well away from either hot corner.
        let [x0, x1] = 640u16.to_le_bytes();
        let [y0, y1] = 700u16.to_le_bytes();
        expect_fixture_ack(&process, &[b'Y', action, x0, x1, y0, y1], name);
        roundtrip(panel);
    };

    for (action, name) in [
        (b'm', "tracked touch motion on the panel"),
        (b'h', "below-threshold pen axis on the panel"),
        (b'u', "pressure-derived pen up on the panel"),
    ] {
        reporter.call(&bus, "comp.panel.mode", args(json!({"mode":"docked"})), 0);
        match action {
            b'm' => {
                sample(b't', "touch down on the panel", &mut panel);
                assert_eq!(panel.state.touch_focus.as_ref(), Some(&surface));
            }
            b'h' => {
                sample(b'p', "pen proximity on the panel", &mut panel);
                assert_ne!(panel.state.tablet.proximity_serial, 0);
            }
            b'u' => {
                sample(b'd', "pen down on the panel", &mut panel);
                assert!(matches!(panel.state.tablet.tips.as_slice(), [(_, true)]));
            }
            _ => {}
        }
        // The contact start can focus an OnDemand layer. Start the corner
        // sequence with the keyboard back on the application.
        bus.call(
            "comp.window.focus",
            place_args(&prior_row, json!({"raise":true})),
        );
        for (x, y) in [(600, 100), (1, 719)] {
            bus.call(
                "comp.input.pointer.move",
                json!({"seat":"human","output":"headless-0","x":x,"y":y}),
            );
        }
        bus.call(
            "comp.input.pointer.button",
            json!({"seat":"human","button":"left","action":"click"}),
        );
        sample(action, name, &mut panel);
        match action {
            b'm' => assert_eq!(panel.state.touch_motions, 1),
            b'h' => {
                assert!(
                    panel
                        .state
                        .tablet
                        .pressure
                        .is_some_and(|pressure| pressure > 0)
                );
                assert!(panel.state.tablet.tips.is_empty());
            }
            b'u' => assert!(matches!(
                panel.state.tablet.tips.as_slice(),
                [(_, true), (_, false)]
            )),
            _ => unreachable!(),
        }
        assert_eq!(focus(), before, "{name} changed focus before the pin");
        reporter.call(&bus, "comp.panel.mode", args(json!({"mode":"pinned"})), 0);
        let keys = panel.state.keys.len();
        bus.call("comp.input.key", json!({"seat":"human","key":"a"}));
        roundtrip(&mut panel);
        assert!(
            panel.state.keys.len() > keys,
            "pin after {name} did not grant the keyboard"
        );
        reporter.call(&bus, "comp.panel.focus", args(json!({"acquire":false})), 0);
        assert_eq!(focus(), before, "release after {name} lost the prior focus");
        if action == b'm' {
            sample(b'e', "touch up", &mut panel);
        }
    }
}

#[test]
fn native_panel_focus_restores_prior_and_refuses_dead_or_foreign_layers() {
    if !inactive_fixture_available() {
        return;
    }
    let bus = Bus::start("panel-focus");
    let mut process = process::spawn_transitions("panel-focus", &bus.url);
    let mut prior = Pattern::named(connect(&mut process), "focus-prior", false);
    prior.wait_callback(0);
    let mut top = Pattern::named(connect(&mut process), "focus-top", false);
    top.wait_callback(0);
    let mut owner = Pattern::named(connect(&mut process), "focus-owner", false);
    owner.wait_callback(0);
    let (surface, mut role) = owner.layer("viu-panel-bottom", Layer::Top, 0xff213243);
    role.set_keyboard_interactivity(KeyboardInteractivity::OnDemand);
    surface.commit();
    owner.pump();
    bus.ready();
    activate_panel_fixture(&process);
    let control = process.control.as_ref().unwrap();
    let prior_row = bus.window_for("focus-prior", &mut [&mut prior, &mut top, &mut owner]);
    let reporter = Reporter::named(&bus, "panel-focus-gate");
    let second = Reporter::named(&bus, "panel-focus-other");
    let identity = json!({"output":"headless-0","edge":"bottom","surface":"viu-panel-bottom"});
    let args = |extra: Value| {
        let mut args = identity.clone();
        args.as_object_mut()
            .unwrap()
            .extend(extra.as_object().unwrap().clone());
        args
    };
    reporter.call(&bus, "comp.panel.mode", args(json!({"mode":"docked"})), 0);
    physical_input(
        &bus,
        &process,
        b'e',
        &mut [&mut prior, &mut top, &mut owner],
    );
    // Focus without raising: the previous window deliberately differs from
    // the highest visible window, making the restore negative control useful.
    bus.call(
        "comp.window.focus",
        place_args(&prior_row, json!({"raise":false})),
    );
    physical_input(
        &bus,
        &process,
        b'v',
        &mut [&mut prior, &mut top, &mut owner],
    );
    let owed_lock = owner.lock_session_before(process.before_watchdog(Duration::from_secs(5)));
    physical_input(
        &bus,
        &process,
        b'z',
        &mut [&mut prior, &mut top, &mut owner],
    );
    let enters = prior.state.keyboard_enters;
    owed_lock.unlock_and_destroy();
    owner.pump();
    wait_keyboard_return(&mut [&mut prior, &mut top, &mut owner], enters);
    let before = owner.state.keyboard_enters;
    reporter.call(&bus, "comp.panel.focus", args(json!({"acquire":true})), 10);
    hover_panel(&bus, true);
    // Unconsumed hover authority still loses to typing elsewhere.
    let keys_before = prior.state.keys;
    bus.call("comp.input.key", json!({"seat":"human","key":"a"}));
    pump_patterns(&mut [&mut prior, &mut top, &mut owner]);
    assert!(
        prior.state.keys > keys_before,
        "typing missed the focused window"
    );
    reporter.call(&bus, "comp.panel.focus", args(json!({"acquire":true})), 10);
    owner.pump();
    // Physical motion must not revive authority after the user typed elsewhere.
    let pointer = owner.state.pointer_focus.clone();
    physical_input(
        &bus,
        &process,
        b'M',
        &mut [&mut prior, &mut top, &mut owner],
    );
    owner.pump();
    assert_eq!(
        owner.state.pointer_focus, pointer,
        "motion unexpectedly entered a surface"
    );
    reporter.call(&bus, "comp.panel.focus", args(json!({"acquire":true})), 10);
    bus.call(
        "comp.input.pointer.move",
        json!({"seat":"human","output":"headless-0","x":600,"y":100}),
    );
    physical_input(
        &bus,
        &process,
        b'I',
        &mut [&mut prior, &mut top, &mut owner],
    );
    owner.pump();
    assert_eq!(
        owner.state.pointer_focus.as_ref(),
        Some(&surface),
        "physical enter missed the panel"
    );
    reporter.call(&bus, "comp.panel.focus", args(json!({"acquire":true})), 10);
    hover_panel(&bus, true);
    let fresh_top = bus.window_for("focus-top", &mut [&mut prior, &mut top, &mut owner]);
    bus.call(
        "comp.window.focus",
        place_args(&fresh_top, json!({"raise":false})),
    );
    reporter.call(&bus, "comp.panel.focus", args(json!({"acquire":true})), 10);
    bus.call(
        "comp.window.focus",
        place_args(&prior_row, json!({"raise":false})),
    );
    hover_panel(&bus, true);
    reporter.call(&bus, "comp.panel.focus", args(json!({"acquire":true})), 0);
    pump_patterns(&mut [&mut owner, &mut prior, &mut top]);
    assert!(
        owner.state.keyboard_enters > before,
        "native grant never reached layer"
    );
    // A grant is one-shot, even while this layer still has keyboard focus.
    reporter.call(&bus, "comp.panel.focus", args(json!({"acquire":true})), 10);
    let panel_keys = owner.state.keys;
    bus.call("comp.input.key", json!({"seat":"human","key":"a"}));
    pump_patterns(&mut [&mut prior, &mut top, &mut owner]);
    assert!(
        owner.state.keys > panel_keys,
        "typing missed the focused panel"
    );
    reporter.call(&bus, "comp.panel.focus", args(json!({"acquire":true})), 0);
    // This grant did not move focus: consumption itself must prevent reuse.
    reporter.call(&bus, "comp.panel.focus", args(json!({"acquire":true})), 10);
    reporter.call(&bus, "comp.panel.focus", args(json!({"acquire":false})), 0);
    assert_eq!(
        bus.window_for("focus-prior", &mut [&mut prior, &mut top, &mut owner])["focused"],
        true,
        "release did not restore displaced window"
    );
    let keys_before = prior.state.keys;
    bus.call("comp.input.key", json!({"seat":"human","key":"a"}));
    pump_patterns(&mut [&mut prior, &mut top, &mut owner]);
    assert!(
        prior.state.keys > keys_before,
        "typing missed the restored window"
    );
    reporter.call(&bus, "comp.panel.focus", args(json!({"acquire":true})), 10);
    hover_panel(&bus, true);
    reporter.call(&bus, "comp.panel.focus", args(json!({"acquire":true})), 0);
    let locked = owner.lock_session_before(process.before_watchdog(Duration::from_secs(5)));
    pump_patterns(&mut [&mut prior, &mut top, &mut owner]);
    let restore_enters = owner.state.keyboard_enters;
    locked.unlock_and_destroy();
    owner.pump();
    wait_keyboard_return(&mut [&mut owner, &mut prior, &mut top], restore_enters);
    reporter.call(&bus, "comp.panel.focus", args(json!({"acquire":false})), 0);
    assert_eq!(
        bus.window_for("focus-prior", &mut [&mut prior, &mut top, &mut owner])["focused"],
        true,
        "lock lost panel return"
    );

    // A complete unguarded P -> W -> P queue must replace the stale return.
    hover_panel(&bus, true);
    reporter.call(&bus, "comp.panel.focus", args(json!({"acquire":true})), 0);
    physical_input(
        &bus,
        &process,
        b'o',
        &mut [&mut prior, &mut top, &mut owner],
    );
    reporter.call(&bus, "comp.panel.focus", args(json!({"acquire":false})), 0);
    assert_eq!(
        bus.window_for("focus-top", &mut [&mut prior, &mut top, &mut owner])["focused"],
        true,
        "roundtrip retained stale saved return"
    );
    bus.call(
        "comp.window.focus",
        place_args(&prior_row, json!({"raise":false})),
    );
    hover_panel(&bus, true);
    reporter.call(&bus, "comp.panel.focus", args(json!({"acquire":true})), 0);
    bus.call("comp.input.key", json!({"seat":"human","key":"a"}));
    let locked_release = owner.lock_session_before(process.before_watchdog(Duration::from_secs(5)));
    pump_patterns(&mut [&mut prior, &mut top, &mut owner]);
    reporter.call(&bus, "comp.panel.focus", args(json!({"acquire":false})), 0);
    assert_eq!(
        physical_input(
            &bus,
            &process,
            b'r',
            &mut [&mut prior, &mut top, &mut owner]
        ),
        "physical-input-r",
        "guarded release retained authority"
    );
    locked_release.unlock_and_destroy();
    owner.pump();
    let deadline = Instant::now() + Duration::from_secs(10);
    while bus.window_for("focus-prior", &mut [&mut prior, &mut top, &mut owner])["focused"] != true
    {
        assert!(
            Instant::now() < deadline,
            "guarded release restore was not serviced"
        );
        pump_patterns(&mut [&mut prior, &mut top, &mut owner]);
    }
    reporter.call(&bus, "comp.panel.focus", args(json!({"acquire":true})), 10);

    hover_panel(&bus, true);
    reporter.call(&bus, "comp.panel.focus", args(json!({"acquire":true})), 0);
    bus.call(
        "comp.input.pointer.button",
        json!({"seat":"human","button":"left","action":"press"}),
    );
    owner.pump();
    let popup_enters = owner.state.keyboard_enters;
    let (popup_surface, popup) = owner.layer_popup_grabbed(&role, true);
    pump_patterns(&mut [&mut prior, &mut top, &mut owner]);
    assert!(
        owner.state.keyboard_enters > popup_enters,
        "popup never grabbed keyboard"
    );
    let restore_enters = owner.state.keyboard_enters;
    bus.call(
        "comp.input.pointer.button",
        json!({"seat":"human","button":"left","action":"release"}),
    );
    // The client dismisses its popup in response to Escape, with no later button.
    let key_events = owner.state.key_codes.len();
    bus.call("comp.input.key", json!({"seat":"human","key":"Escape"}));
    owner.pump();
    assert!(
        owner.state.key_codes[key_events..].contains(&1),
        "popup client missed Escape"
    );
    popup.destroy();
    popup_surface.destroy();
    owner.pump();
    // Smithay services an ended popup keyboard grab on the next input.
    bus.call("comp.input.key", json!({"seat":"human","key":"a"}));
    wait_keyboard_return(&mut [&mut owner, &mut prior, &mut top], restore_enters);
    reporter.call(&bus, "comp.panel.focus", args(json!({"acquire":false})), 0);
    assert_eq!(
        bus.window_for("focus-prior", &mut [&mut prior, &mut top, &mut owner])["focused"],
        true,
        "popup grab lost panel return"
    );

    // A deliberate departure happened before this lock. Defer its queued
    // notification to force service while locked, then prove it was dropped.
    hover_panel(&bus, true);
    reporter.call(&bus, "comp.panel.focus", args(json!({"acquire":true})), 0);
    physical_input(
        &bus,
        &process,
        b'J',
        &mut [&mut prior, &mut top, &mut owner],
    );
    let lock = owner.lock_session_before(process.before_watchdog(Duration::from_secs(5)));
    assert_eq!(
        physical_input(
            &bus,
            &process,
            b'K',
            &mut [&mut prior, &mut top, &mut owner]
        ),
        "physical-input-K-cleared",
        "deliberate departure retained its return under a later lock"
    );
    let enters = top.state.keyboard_enters;
    lock.unlock_and_destroy();
    owner.pump();
    wait_keyboard_return(&mut [&mut top, &mut prior, &mut owner], enters);
    reporter.call(&bus, "comp.panel.focus", args(json!({"acquire":false})), 0);
    assert_eq!(
        bus.window_for("focus-top", &mut [&mut prior, &mut top, &mut owner])["focused"],
        true,
        "deferred return stole keyboard after unlock"
    );
    bus.call(
        "comp.window.focus",
        place_args(&prior_row, json!({"raise":false})),
    );

    hover_panel(&bus, true);
    reporter.call(&bus, "comp.panel.focus", args(json!({"acquire":true})), 0);
    bus.call("comp.input.key", json!({"seat":"human","key":"a"}));
    expect_fixture_ack(&process, b"G", "consumed touch gesture");
    reporter.call(&bus, "comp.panel.focus", args(json!({"acquire":true})), 10);
    // Pointer already belongs to W; keyboard stays on the panel. Rearm by key,
    // then motion within W (no enter) must revoke that authority.
    let other_window = bus.window_for("focus-owner", &mut [&mut prior, &mut top, &mut owner]);
    let move_to_window = |x| json!({"seat":"human","window":{"id":other_window["id"],"generation":other_window["generation"]},"x":x,"y":10,"require_hit":true});
    bus.call("comp.input.pointer.move", move_to_window(10));
    owner.pump();
    let pointer_focus = owner.state.pointer_focus.clone();
    assert!(
        pointer_focus.is_some() && pointer_focus.as_ref() != Some(&surface),
        "motion did not enter another window"
    );
    let motions = owner.state.pointer_motions;
    bus.call("comp.input.key", json!({"seat":"human","key":"a"}));
    bus.call("comp.input.pointer.move", move_to_window(11));
    owner.pump();
    assert_eq!(
        owner.state.pointer_focus, pointer_focus,
        "motion changed enter target"
    );
    assert!(
        owner.state.pointer_motions > motions,
        "motion was not delivered"
    );
    reporter.call(&bus, "comp.panel.focus", args(json!({"acquire":true})), 10);
    reporter.call(&bus, "comp.panel.focus", args(json!({"acquire":false})), 0);

    // Physical discrete scroll in W revokes a key delivered to the panel,
    // even though no keyboard focus change or pointer enter occurs.
    hover_panel(&bus, true);
    reporter.call(&bus, "comp.panel.focus", args(json!({"acquire":true})), 0);
    let scroll_window = bus.window_for("focus-owner", &mut [&mut prior, &mut top, &mut owner]);
    bus.call("comp.input.pointer.move", json!({"seat":"human","window":{
        "id":scroll_window["id"],"generation":scroll_window["generation"]},"x":10,"y":10,"require_hit":true}));
    bus.call("comp.input.key", json!({"seat":"human","key":"a"}));
    owner.pump();
    let axes = owner.state.pointer_axes;
    physical_input(
        &bus,
        &process,
        b'S',
        &mut [&mut prior, &mut top, &mut owner],
    );
    owner.pump();
    assert!(
        owner.state.pointer_axes > axes,
        "physical scroll never reached the window"
    );
    reporter.call(&bus, "comp.panel.focus", args(json!({"acquire":true})), 10);
    // The compositor consumes this scroll while the pointer is on the panel.
    // Its former authority must still be revoked before region routing.
    hover_panel(&bus, true);
    bus.call("comp.input.key", json!({"seat":"human","key":"a"}));
    owner.pump();
    let axes = owner.state.pointer_axes;
    physical_input(
        &bus,
        &process,
        b'C',
        &mut [&mut prior, &mut top, &mut owner],
    );
    owner.pump();
    assert_eq!(
        owner.state.pointer_axes, axes,
        "region selection did not consume scroll"
    );
    reporter.call(&bus, "comp.panel.focus", args(json!({"acquire":true})), 10);
    reporter.call(&bus, "comp.panel.focus", args(json!({"acquire":false})), 0);

    // A role recreated on the same wl_surface receives neither old authority
    // nor the previous incarnation's displaced-window return.
    hover_panel(&bus, true);
    surface.attach(None, 0, 0);
    surface.commit();
    role.destroy();
    owner.pump();
    (_, role) = owner.layer_on(
        Some(surface.clone()),
        "viu-panel-bottom",
        Layer::Top,
        0xff213243,
    );
    role.set_keyboard_interactivity(KeyboardInteractivity::OnDemand);
    surface.commit();
    owner.pump();
    reporter.call(&bus, "comp.panel.mode", args(json!({"mode":"docked"})), 0);
    reporter.call(&bus, "comp.panel.focus", args(json!({"acquire":true})), 10);
    hover_panel(&bus, true);
    reporter.call(&bus, "comp.panel.focus", args(json!({"acquire":true})), 0);
    surface.attach(None, 0, 0);
    surface.commit();
    role.destroy();
    owner.pump();
    (_, role) = owner.layer_on(
        Some(surface.clone()),
        "viu-panel-bottom",
        Layer::Top,
        0xff213243,
    );
    role.set_keyboard_interactivity(KeyboardInteractivity::OnDemand);
    surface.commit();
    owner.pump();
    reporter.call(&bus, "comp.panel.mode", args(json!({"mode":"docked"})), 0);
    let top_row = bus.window_for("focus-top", &mut [&mut prior, &mut top, &mut owner]);
    bus.call(
        "comp.window.focus",
        place_args(&top_row, json!({"raise":false})),
    );
    hover_panel(&bus, true);
    let recreated_enters = owner.state.keyboard_enters;
    bus.call(
        "comp.input.pointer.button",
        json!({"seat":"human","button":"left","action":"click"}),
    );
    pump_patterns(&mut [&mut prior, &mut top, &mut owner]);
    assert!(
        owner.state.keyboard_enters > recreated_enters,
        "click missed recreated layer"
    );
    reporter.call(&bus, "comp.panel.focus", args(json!({"acquire":false})), 0);
    assert_eq!(
        bus.window_for("focus-top", &mut [&mut prior, &mut top, &mut owner])["focused"],
        true,
        "new layer inherited an old saved return"
    );
    // xdg activation currently records correlation only. It changes neither
    // keyboard focus nor recency, and cannot rearm consumed panel authority.
    let focus_path = json!({"path":"input.seats.human.keyboard_focus"});
    let before_activation = bus.call("comp.props.get", focus_path.clone());
    prior.self_activate_without_serial();
    pump_patterns(&mut [&mut prior, &mut top, &mut owner]);
    assert_eq!(
        bus.call("comp.props.get", focus_path.clone()),
        before_activation,
        "xdg activation moved focus"
    );
    reporter.call(&bus, "comp.panel.focus", args(json!({"acquire":true})), 10);
    hover_panel(&bus, true);
    prior.self_activate_without_serial();
    pump_patterns(&mut [&mut prior, &mut top, &mut owner]);
    reporter.call(&bus, "comp.panel.focus", args(json!({"acquire":true})), 0);
    reporter.call(&bus, "comp.panel.focus", args(json!({"acquire":false})), 0);
    bus.call(
        "comp.window.focus",
        place_args(&prior_row, json!({"raise":false})),
    );
    bus.call_rc("comp.panel.focus", args(json!({"acquire":true})), 10);
    let mut unknown = args(json!({"acquire":true}));
    unknown["edge"] = json!("right");
    reporter.call(&bus, "comp.panel.focus", unknown, 10);
    let lock = owner.lock_session_before(process.before_watchdog(Duration::from_secs(5)));
    let focus_path = json!({"path":"input.seats.human.keyboard_focus"});
    let locked_focus = bus.call("comp.props.get", focus_path.clone());
    reporter.call(&bus, "comp.panel.focus", args(json!({"acquire":true})), 10);
    assert_eq!(
        bus.call("comp.props.get", focus_path),
        locked_focus,
        "locked request moved focus"
    );
    lock.unlock_and_destroy();
    owner.pump();
    bus.call(
        "comp.window.focus",
        place_args(&prior_row, json!({"raise":false})),
    );
    // A click into a persistent OnDemand layer also needs an exact return.
    let before = owner.state.keyboard_enters;
    bus.call(
        "comp.input.pointer.move",
        json!({"seat":"human","output":"headless-0","x":20,"y":700}),
    );
    bus.call(
        "comp.input.pointer.button",
        json!({"seat":"human","button":"left","action":"click"}),
    );
    pump_patterns(&mut [&mut owner, &mut prior, &mut top]);
    assert!(
        owner.state.keyboard_enters > before,
        "click did not focus layer"
    );
    reporter.call(&bus, "comp.panel.focus", args(json!({"acquire":false})), 0);
    assert_eq!(
        bus.window_for("focus-prior", &mut [&mut prior, &mut top, &mut owner])["focused"],
        true
    );
    hover_panel(&bus, true);
    reporter.call(&bus, "comp.panel.focus", args(json!({"acquire":true})), 0);
    let top_row = bus.window_for("focus-top", &mut [&mut prior, &mut top, &mut owner]);
    bus.call(
        "comp.window.focus",
        place_args(&top_row, json!({"raise":false})),
    );
    reporter.call(&bus, "comp.panel.focus", args(json!({"acquire":true})), 10);
    hover_panel(&bus, true);
    reporter.call(&bus, "comp.panel.focus", args(json!({"acquire":true})), 0);
    bus.call(
        "comp.input.pointer.button",
        json!({"seat":"human","window":{"id":top_row["id"],"generation":top_row["generation"]},"button":"left","action":"click","raise":false}),
    );
    reporter.call(&bus, "comp.panel.focus", args(json!({"acquire":true})), 10);
    assert_eq!(
        bus.window_for("focus-top", &mut [&mut prior, &mut top, &mut owner])["focused"],
        true,
        "stale panel request stole keyboard"
    );
    reporter.call(&bus, "comp.panel.focus", args(json!({"acquire":false})), 0);
    assert_eq!(
        bus.window_for("focus-top", &mut [&mut prior, &mut top, &mut owner])["focused"],
        true
    );
    bus.call(
        "comp.window.focus",
        place_args(&prior_row, json!({"raise":false})),
    );
    bus.call(
        "comp.workspaces.set_count",
        json!({"count":2,"persist":false}),
    );
    hover_panel(&bus, true);
    reporter.call(&bus, "comp.panel.focus", args(json!({"acquire":true})), 0);
    // Change visibility before focus settlement: release must check its saved target.
    control.send(b"W").unwrap();
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        let row = bus.window_for("focus-prior", &mut [&mut prior, &mut top, &mut owner]);
        if row["workspace"] == 2 {
            break;
        }
        assert!(
            Instant::now() < deadline,
            "hidden workspace was not applied: {row}"
        );
        pump_patterns(&mut [&mut prior, &mut top, &mut owner]);
        thread::sleep(Duration::from_millis(20));
    }
    pump_patterns(&mut [&mut prior, &mut top, &mut owner]);
    let hidden_enters = prior.state.keyboard_enters;
    reporter.call(&bus, "comp.panel.focus", args(json!({"acquire":false})), 0);
    pump_patterns(&mut [&mut prior, &mut top, &mut owner]);
    assert_eq!(
        prior.state.keyboard_enters, hidden_enters,
        "keyboard entered hidden return target"
    );
    assert_eq!(
        bus.window_for("focus-prior", &mut [&mut prior, &mut top, &mut owner])["focused"],
        false,
        "restored hidden target"
    );
    bus.call(
        "comp.window.send_to_workspace",
        place_args(&prior_row, json!({"index":1,"follow":false})),
    );
    bus.call(
        "comp.window.focus",
        place_args(&prior_row, json!({"raise":false})),
    );
    // The original pinned transition remains a one-shot grant.
    let before = owner.state.keyboard_enters;
    hover_panel(&bus, true);
    reporter.call(&bus, "comp.panel.mode", args(json!({"mode":"pinned"})), 0);
    pump_patterns(&mut [&mut owner, &mut prior, &mut top]);
    assert!(
        owner.state.keyboard_enters > before,
        "pin transition lost keyboard grant"
    );
    reporter.call(&bus, "comp.panel.focus", args(json!({"acquire":false})), 0);
    assert_eq!(
        bus.window_for("focus-prior", &mut [&mut prior, &mut top, &mut owner])["focused"],
        true
    );
    // A reporter cannot use another client's namespace as its layer.
    bus.call(
        "comp.input.pointer.move",
        json!({"seat":"human","output":"headless-0","x":20,"y":200}),
    );
    let (other_surface, other_role) = top.layer("viu-panel-left", Layer::Top, 0xff213243);
    other_role.set_keyboard_interactivity(KeyboardInteractivity::OnDemand);
    other_surface.commit();
    top.pump();
    let other = |extra: Value| {
        let mut a = args(extra);
        a["edge"] = json!("left");
        a["surface"] = json!("viu-panel-left");
        a
    };
    second.call(&bus, "comp.panel.mode", other(json!({"mode":"docked"})), 0);
    // Mapping under a stationary cursor supplies no user-input authority.
    second.call(&bus, "comp.panel.focus", other(json!({"acquire":true})), 10);
    hover_panel(&bus, true);
    reporter.call(&bus, "comp.panel.focus", args(json!({"acquire":true})), 0);
    hover_panel(&bus, false);
    second.call(&bus, "comp.panel.focus", other(json!({"acquire":true})), 0);
    reporter.call(&bus, "comp.panel.focus", args(json!({"acquire":false})), 0);
    second.call(&bus, "comp.panel.focus", other(json!({"acquire":false})), 0);
    assert_eq!(
        bus.window_for("focus-prior", &mut [&mut prior, &mut top, &mut owner])["focused"],
        true
    );
    hover_panel(&bus, true);
    reporter.call(&bus, "comp.panel.focus", args(json!({"acquire":true})), 0);
    hover_panel(&bus, false);
    let enters = prior.state.keyboard_enters;
    expect_fixture_ack(&process, b"j", "panel B click and unmap before arbitration");
    prior.roundtrip();
    assert!(
        prior.state.keyboard_enters > enters,
        "panel B teardown lost the lower window's return"
    );
    other_role.destroy();
    other_surface.destroy();
    top.roundtrip();
    let (other_surface, other_role) = top.layer("viu-panel-left", Layer::Top, 0xff213243);
    other_role.set_keyboard_interactivity(KeyboardInteractivity::OnDemand);
    other_surface.commit();
    top.roundtrip();
    // Keep both layers alive for the concurrent destruction case below.
    let (_foreign_surface, _foreign_role) = top.layer("foreign-panel", Layer::Top, 0xff213243);
    let mut foreign = args(json!({"acquire":true}));
    foreign["surface"] = json!("foreign-panel");
    reporter.call(&bus, "comp.panel.focus", foreign, 10);
    _foreign_role.destroy();
    _foreign_surface.destroy();
    top.pump();
    hover_panel(&bus, true);
    reporter.call(&bus, "comp.panel.focus", args(json!({"acquire":true})), 0);
    hover_panel(&bus, false);
    second.call(&bus, "comp.panel.focus", other(json!({"acquire":true})), 0);
    role.destroy();
    surface.destroy();
    other_role.destroy();
    other_surface.destroy();
    top.pump();
    owner.pump();
    let until = Instant::now() + Duration::from_secs(5);
    while bus.window_for("focus-prior", &mut [&mut prior, &mut top, &mut owner])["focused"] != true
    {
        assert!(
            Instant::now() < until,
            "destroyed layer did not restore prior focus"
        );
        pump_patterns(&mut [&mut prior, &mut top, &mut owner]);
    }
    reporter.call(&bus, "comp.panel.focus", args(json!({"acquire":true})), 10);
    let (_replacement, _replacement_role) = top.layer("viu-panel-bottom", Layer::Top, 0xff213243);
    reporter.call(&bus, "comp.panel.focus", args(json!({"acquire":true})), 10);
    assert_eq!(
        bus.window_for("focus-prior", &mut [&mut prior, &mut top, &mut owner])["focused"],
        true
    );
    println!("PANEL_FOCUS_NATIVE_CHILD_RC=0");
}
