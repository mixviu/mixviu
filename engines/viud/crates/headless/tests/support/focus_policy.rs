// SPDX-License-Identifier: MIT OR Apache-2.0
//! Focus policy proofs through the protected, same-uid native Bus and real clients.
#[path = "bus.rs"]
mod bus;
use super::{pattern::Pattern, process};
use bus::Bus;
use serde_json::{Value, json};
use std::{
    os::unix::net::UnixStream,
    thread,
    time::{Duration, Instant},
};

const COMP: &str = "comp-headless";
#[path = "focus_overlap.rs"]
mod overlap;

#[path = "focus_map.rs"]
mod maps;

#[test]
#[ignore = "CBC render-node proof; requires built viud, viu, mix and mixd"]
fn placement_focus_14_device_motion_focuses_overlapped_term_without_raising() {
    if skip_or_reexec("placement_focus_14_device_motion_focuses_overlapped_term_without_raising") {
        return;
    }
    overlap::run();
}

/// Skip GPU-dependent proofs on GPU-less hosted runners. The capture lane can
/// also run as root, which is deliberately excluded from Human authority.
/// Re-enter just this proof with an isolated, real session uid, not an admission bypass.
fn skip_or_reexec(name: &str) -> bool {
    if process::skip_without_render_node(name) {
        return true;
    }
    if unsafe { libc::geteuid() } != 0 {
        return false;
    }
    use std::os::unix::fs::MetadataExt;
    let root = tempfile::tempdir_in("/tmp").unwrap();
    let path = std::ffi::CString::new(root.path().as_os_str().as_encoded_bytes()).unwrap();
    assert_eq!(unsafe { libc::chown(path.as_ptr(), 65534, 65534) }, 0);
    let mut groups = std::collections::BTreeSet::new();
    if let Ok(nodes) = std::fs::read_dir("/dev/dri") {
        for node in nodes.flatten() {
            if node.file_name().to_string_lossy().starts_with("renderD") {
                groups.insert(node.metadata().unwrap().gid().to_string());
            }
        }
    }
    let groups = if groups.is_empty() {
        "--clear-groups".into()
    } else {
        format!(
            "--groups={}",
            groups.into_iter().collect::<Vec<_>>().join(",")
        )
    };
    let status = std::process::Command::new("setpriv")
        .args(["--reuid=65534", "--regid=65534", &groups])
        .arg(std::env::current_exe().unwrap())
        .args([
            &format!("focus_policy::{name}"),
            "--ignored",
            "--exact",
            "--nocapture",
            "--test-threads=1",
        ])
        .env("TMPDIR", root.path())
        .env("HOME", root.path())
        .env("XDG_RUNTIME_DIR", root.path())
        .status()
        .unwrap();
    assert!(
        status.success(),
        "session-user focus proof failed: {name}: {status}"
    );
    true
}
fn binding() -> Value {
    json!({"instance":"headless-test","profile":"default"})
}
fn target(row: &Value) -> Value {
    json!({"id":row["id"],"generation":row["generation"]})
}

#[test]
#[ignore = "CBC render-node proof; requires built viud, mix and default mixd"]
fn placement_window_rules() {
    if skip_or_reexec("placement_window_rules") {
        return;
    }
    let mut f = Fixture::new("window-rules", false, 0, "titlebar");
    let current =
        |f: &Fixture| f.bus.call(COMP, "comp.workspaces.list", json!({}))["current"].clone();
    // A window is shaped by its first configure and never resized after it.
    let in_place = |f: &mut Fixture, client: &mut Pattern, maximized: bool| {
        f.pump_for(100);
        client.pump();
        let configures = client.configures().to_vec();
        let (w, h, first) = configures[0];
        assert_eq!(first, maximized, "first configure: {configures:?}");
        assert!(w > 0 && h > 0, "first configure: {configures:?}");
        assert!(
            configures.iter().all(|c| *c == (w, h, first)),
            "resized after the first configure: {configures:?}"
        );
        (w, h)
    };
    let set_rules = |f: &mut Fixture, rules: Value, valid: Value| {
        Fixture::set(&f.bus, json!({"windows.rules": rules}));
        let deadline = Instant::now() + Duration::from_secs(5);
        loop {
            let listed = f.bus.call(COMP, "comp.rules.list", json!({}));
            if listed["rules"] == valid {
                break listed;
            }
            assert!(Instant::now() < deadline, "rules did not reload: {listed}");
            f.pump_for(20);
        }
    };
    let map = |f: &mut Fixture, app: &str| {
        let mut client = Pattern::sized(
            UnixStream::connect(f.process.root.join("wayland-headless-test")).unwrap(),
            app,
            (300, 220),
            false,
        );
        let deadline = Instant::now() + Duration::from_secs(5);
        loop {
            if let Some(row) = f.app_row(app) {
                break (client, row);
            }
            assert!(Instant::now() < deadline, "window did not map: {app}");
            client.pump();
            f.pump_for(20);
        }
    };
    let good = json!([
        {"app_id":"example.mail","workspace":2,"placement":"maximized"},
        {"app_id":"example.browser","workspace":"last"},
        {"app_id":"example.browser2","workspace":"last"},
        {"app_id":"example.clamp","workspace":99},
        {"app_id":"example.restore","workspace":2},
        {"app_id":"example.sized","geometry":{"x":96,"y":88,"width":420,"height":300}},
        {"app_id":"example.editor","workspace":"last","placement":"maximized"}
    ]);
    let mut entries = good.as_array().unwrap().clone();
    entries.insert(0, json!({"app_id":"example.mail","workspace":0}));
    let listed = set_rules(&mut f, json!(entries), good);
    assert_eq!(listed["skipped"][0]["index"], 0);
    assert_eq!(listed["skipped"][0]["app_id"], "example.mail");
    assert_eq!(listed["skipped"][0]["field"], "workspace");
    let hint = listed["skipped"][0]["hint"].as_str().unwrap();
    assert!(hint.contains("windows.rules"));
    assert_eq!(listed["skipped"].as_array().unwrap().len(), 1);

    // The focused launcher receives Human seat input and obtains its token
    // before launch. The client presents it after mapping its surface.
    f.focus("a", true);
    f.motion("human", "a", 120, 100);
    f.click("human");
    f.pump_for(30);
    let token = f.a.launch_token();

    f.bus.call(
        COMP,
        "comp.window.expect",
        json!({"app_id":"example.mail","workspace":1,"remembered":true}),
    );
    let (mut mail, row) = map(&mut f, "example.mail");
    assert_eq!(
        row["workspace"], 2,
        "matching rule must override the saved place"
    );
    assert_eq!(row["placement"], "maximized", "{row}");
    assert_eq!(current(&f), 1);
    in_place(&mut f, &mut mail, true);

    mail.present_launch_token(token);
    let deadline = Instant::now() + Duration::from_secs(5);
    while current(&f) != 2 {
        assert!(Instant::now() < deadline, "valid activation did not follow");
        f.pump_for(20);
    }
    assert_eq!(f.human_pointer()["keyboard_focus"]["id"], row["id"]);
    f.bus.call(
        COMP,
        "comp.window.expect",
        json!({"app_id":"example.saved","workspace":1,"remembered":true,
            "geometry":{"x":40,"y":60,"w":440,"h":320}}),
    );
    let (mut saved, row) = map(&mut f, "example.saved");
    assert_eq!(row["workspace"], 1, "saved place beats current workspace");
    assert_eq!(in_place(&mut f, &mut saved, false), (440, 320));
    let (mut sized, row) = map(&mut f, "example.sized");
    assert_eq!(in_place(&mut f, &mut sized, false), (420, 300), "{row}");
    let (_unmatched, row) = map(&mut f, "Example.Mail");
    assert_eq!(
        row["workspace"], 2,
        "unmatched window joins the current workspace"
    );
    for (count, app) in [
        (3, "example.browser"),
        (5, "example.browser2"),
        (5, "example.clamp"),
    ] {
        f.bus.call(
            COMP,
            "comp.workspaces.set_count",
            json!({"count":count,"persist":false}),
        );
        let (_client, row) = map(&mut f, app);
        assert_eq!(row["workspace"], count);
        assert_eq!(current(&f), 2);
    }

    f.bus.call(
        COMP,
        "comp.window.expect",
        json!({
            "app_id":"example.restore","workspace":1,"placement":"floating"
        }),
    );
    let (_restored, row) = map(&mut f, "example.restore");
    assert_eq!(row["workspace"], 1, "pending expect wins");
    assert_eq!(row["placement"], "floating");

    // The rule moves the application, not its dialogs.
    let (mut editor, row) = map(&mut f, "example.editor");
    let parent = row["id"].clone();
    assert_eq!(row["placement"], "maximized", "{row}");
    let _dialog = editor.dialog("example.editor", 0xffaa3377);
    let deadline = Instant::now() + Duration::from_secs(5);
    let dialog = loop {
        let rows = f.rows();
        let found = rows
            .as_array()
            .unwrap()
            .iter()
            .find(|r| r["app_id"] == "example.editor" && r["id"] != parent);
        if let Some(row) = found {
            break row.clone();
        }
        assert!(Instant::now() < deadline, "dialog did not map");
        editor.pump();
        f.pump_for(20);
    };
    assert_eq!(dialog["placement"], "floating", "{dialog}");
    assert_eq!(dialog["workspace"], current(&f), "{dialog}");
    assert_eq!(
        (&dialog["width"], &dialog["height"]),
        (&json!(200), &json!(160))
    );

    let updated = json!([{"app_id":"example.mail","workspace":1}]);
    set_rules(&mut f, updated.clone(), updated);
    assert_eq!(f.app_row("example.mail").unwrap()["workspace"], 2);
    drop(mail);
    let deadline = Instant::now() + Duration::from_secs(5);
    while f.app_row("example.mail").is_some() {
        assert!(Instant::now() < deadline, "old mail window did not close");
        f.pump_for(20);
    }
    let (_mail, row) = map(&mut f, "example.mail");
    assert_eq!(row["workspace"], 1);
}

struct Fixture {
    process: process::Process,
    a: Pattern,
    b: Pattern,
    bus: Bus,
    stop: Option<tokio::sync::oneshot::Sender<()>>,
    settings: Option<thread::JoinHandle<()>>,
}
impl Fixture {
    fn new(label: &str, follows: bool, delay: u32, raise: &str) -> Self {
        Self::with_policy(label, Some((follows, delay, raise)), "1280x720", 1.0)
    }

    fn with_policy(label: &str, policy: Option<(bool, u32, &str)>, size: &str, scale: f64) -> Self {
        Self::start(label, policy, size, scale, false, None)
    }

    fn start(
        label: &str,
        policy: Option<(bool, u32, &str)>,
        size: &str,
        scale: f64,
        xwayland: bool,
        preferences: Option<Value>,
    ) -> Self {
        // Z1 admits the session user, never root or a mesh-origin caller.
        assert_ne!(
            unsafe { libc::geteuid() },
            0,
            "run as the builder's session user"
        );
        let bus = Bus::start(label);
        let root = tempfile::tempdir().unwrap();
        drop(
            settingsd::store::Store::create(
                root.path(),
                settings::Binding {
                    instance: "headless-test".into(),
                    profile: "default".into(),
                },
                std::collections::BTreeMap::from([("agent_seat.default".into(), json!(true))]),
            )
            .unwrap(),
        );
        let url = bus.url.clone();
        let mut options =
            ::bus::native_client::UnixConnectOptions::new(::bus::native_client::BrokerAccount {
                // The owned broker runs with the fixture process credentials.
                uid: unsafe { libc::geteuid() },
                gid: unsafe { libc::getegid() },
            });
        options.endpoint = Some(bus.root().join("run/noded/bus.sock"));
        let (stop, stopped) = tokio::sync::oneshot::channel();
        let settings = thread::spawn(move || {
            let runtime = tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .unwrap();
            runtime
                .block_on(settingsd::service::serve_at_until(
                    root.path().into(),
                    settings::Binding {
                        instance: "headless-test".into(),
                        profile: "default".into(),
                    },
                    url,
                    options,
                    async {
                        let _ = stopped.await;
                    },
                ))
                .unwrap();
        });
        let deadline = Instant::now() + Duration::from_secs(10);
        loop {
            let read = bus.request("settingsd", "settings.get", json!({"binding":binding()}));
            if read["rc"] == 0 {
                break;
            }
            assert!(Instant::now() < deadline, "settingsd did not start: {read}");
            thread::sleep(Duration::from_millis(10));
        }
        if let Some((follows, delay, raise)) = policy {
            Self::write(&bus, follows, delay, raise);
        }
        let keymap = bus.root().join("focus-keymap.v1");
        std::fs::write(&keymap, json!({"version":1,"physical":[]}).to_string()).unwrap();
        let process = process::spawn_focus_policy(
            label,
            &bus.url,
            bus.root(),
            &keymap,
            (size, scale),
            xwayland,
            preferences,
        );
        bus.ready(COMP);
        // The existing offscreen native-seat fixture supplies the Human devices.
        // Ordinary --headless intentionally has no Human input sources.
        let control = process.control.as_ref().unwrap();
        control.send(b"A").unwrap();
        let mut ack = [0];
        control.recv(&mut ack).unwrap();
        assert_eq!(ack, *b"A");
        let stream = || UnixStream::connect(process.root.join("wayland-headless-test")).unwrap();
        let a = Pattern::sized(stream(), "dev.mix.focusa", (300, 220), false);
        let b = Pattern::sized(stream(), "dev.mix.focusb", (300, 220), false);
        let mut f = Self {
            process,
            a,
            b,
            bus,
            stop: Some(stop),
            settings: Some(settings),
        };
        let (follows, delay, raise) = policy.unwrap_or((true, 250, "titlebar"));
        f.wait_policy(follows, delay, raise);
        f.pump_for(50);
        f.place("a", 100, 100);
        f.place("b", 500, 100);
        f.focus("a", true);
        f.bind_key("a");
        f
    }
    fn write(bus: &Bus, follows: bool, delay: u32, raise: &str) {
        Self::set(
            bus,
            json!({"window.focus_follows_cursor":follows,"window.focus_delay_ms":delay,"window.raise_on_click":raise}),
        );
    }
    fn set(bus: &Bus, changes: Value) {
        let current = bus.call("settingsd", "settings.get", json!({"binding":binding()}));
        bus.call(
            "settingsd",
            "settings.apply",
            json!({
                "binding":binding(),"expected_incarnation":current["incarnation"],
                "expected_revision":current["revision"],"operation_id":format!("focus-{}",uuid()),
                "changes":changes
            }),
        );
    }
    fn bind_key(&mut self, name: &str) {
        let mut args = target(&self.row(name));
        args["raise"] = json!(true);
        std::fs::write(self.bus.root().join("focus-keymap.v1"), json!({"version":1,"physical":[{"stroke":{"code":63},"action":"comp.window.focus","args":args}]}).to_string()).unwrap();
        let deadline = Instant::now() + Duration::from_secs(5);
        loop {
            let bindings = self
                .bus
                .call(COMP, "comp.props.get", json!({"path":"bindings"}));
            if bindings["user"]
                .as_array()
                .is_some_and(|rows| rows.iter().any(|r| r["args"] == args))
            {
                break;
            }
            assert!(
                Instant::now() < deadline,
                "key binding did not load: {bindings}"
            );
            self.pump_for(10);
        }
    }
    fn keyboard_switch(&self) {
        self.bus.call(
            COMP,
            "comp.input.key",
            json!({"seat":"human","key":"F5","action":"tap"}),
        );
    }
    fn show_osd(&self) -> TitlebarApp {
        // OSD mutations require a named citizen, unlike the session-uid Human
        // input port. Use the same supervised Mix caller as the OSD acceptance suite.
        let args = json!({"id":"focus-proof","scene":{"kind":"card","text":"Focus","width":240,"height":100},"pointer_input":true,"anchor":{"output":"headless-0","edge":"bottom-right","margin":24}});
        let script = self.bus.root().join("focus-osd-call.mix");
        std::fs::write(&script, format!(
            "send \"osd-comp-headless\" \"osd.show\" timeout=10 body={}\n$shown={{rc:$rc,body:$result}}\non fixture.status\n reply(0,json_encode($shown))\nend\n",
            serde_json::to_string(&args.to_string()).unwrap()
        )).unwrap();
        let child = std::process::Command::new(bus::test_binaries::binary(
            "mixd",
            env!("CARGO_MANIFEST_DIR"),
        ))
        .arg("--serve")
        .arg(script)
        .args(["--name", "focus-osd-owner"])
        .env("MIX_NODED_URL", &self.bus.url)
        .env("MIX_RUN", self.bus.root().join("run"))
        .env("MIX_ETC", self.bus.root().join("etc"))
        .env("MIX_VAR", self.bus.root().join("var"))
        .env("MIX_NODE_CONFIG", self.bus.root().join("etc/node.conf.mix"))
        .spawn()
        .unwrap();
        let owner = TitlebarApp(child);
        let deadline = Instant::now() + Duration::from_secs(15);
        loop {
            let reply = self
                .bus
                .request("focus-osd-owner", "fixture.status", json!({}));
            if reply["rc"] == 0 {
                assert_eq!(reply["body"]["rc"], 0, "{reply}");
                break;
            }
            assert!(
                Instant::now() < deadline,
                "OSD owner did not start: {reply}"
            );
            thread::sleep(Duration::from_millis(10));
        }
        owner
    }
    fn wait_policy(&mut self, follows: bool, delay: u32, raise: &str) {
        let deadline = Instant::now() + Duration::from_secs(10);
        loop {
            let truth = self.bus.call(COMP, "viud.truth", json!({}));
            if truth["focus_policy"]
                == json!({"follows":follows,"delay_ms":delay,"raise_on_click":raise})
            {
                break;
            }
            assert!(Instant::now() < deadline, "policy did not arrive: {truth}");
            self.pump_for(10);
        }
    }
    fn pump_for(&mut self, millis: u64) {
        let end = Instant::now() + Duration::from_millis(millis);
        loop {
            self.a.pump();
            self.b.pump();
            self.process.assert_running();
            if Instant::now() >= end {
                break;
            }
            thread::sleep(Duration::from_millis(2));
        }
    }
    fn rows(&self) -> Value {
        let mut windows = self.bus.call(COMP, "comp.windows.list", json!({}))["windows"].clone();
        // The compact windows list omits activation and stacking. Observe
        // those through the native surface properties, never absent JSON fields.
        let surfaces = self
            .bus
            .call(COMP, "comp.props.get", json!({"path":"surfaces"}));
        for window in windows.as_array_mut().unwrap() {
            let surface = &surfaces[format!("s{}", window["id"].as_u64().unwrap())];
            assert!(surface["activated"].is_boolean(), "{surface}");
            assert!(surface["sequence"].is_u64(), "{surface}");
            window["activated"] = surface["activated"].clone();
            window["sequence"] = surface["sequence"].clone();
        }
        windows
    }
    fn row(&self, name: &str) -> Value {
        self.app_row(&format!("dev.mix.focus{name}")).unwrap()
    }
    fn app_row(&self, app: &str) -> Option<Value> {
        self.rows()
            .as_array()
            .unwrap()
            .iter()
            .find(|r| r["app_id"] == app)
            .cloned()
    }
    fn focus(&self, name: &str, raise: bool) {
        let mut args = target(&self.row(name));
        args["raise"] = json!(raise);
        self.bus.call(COMP, "comp.window.focus", args);
    }
    fn place(&self, name: &str, x: i32, y: i32) {
        let mut args = target(&self.row(name));
        args["x"] = json!(x);
        args["y"] = json!(y);
        self.bus.call(COMP, "comp.window.place", args);
    }
    fn motion(&self, seat: &str, name: &str, x: i32, y: i32) {
        self.bus.call(
            COMP,
            "comp.input.pointer.move",
            json!({"seat":seat,"window":target(&self.row(name)),"x":x,"y":y}),
        );
    }
    fn button(&self, seat: &str, action: &str) {
        self.bus.call(
            COMP,
            "comp.input.pointer.button",
            json!({"seat":seat,"button":"left","action":action}),
        );
    }
    fn click(&self, seat: &str) {
        self.button(seat, "press");
        self.button(seat, "release");
    }
    fn order(&self) -> Value {
        // Compare only the observed stacking field, not focus or activation.
        Value::Array(
            self.rows()
                .as_array()
                .unwrap()
                .iter()
                .map(|r| json!([r["id"], r["sequence"]]))
                .collect(),
        )
    }
    fn stack_orders(&self) -> [Value; 2] {
        [
            self.bus.call(COMP, "viud.truth", json!({}))["engine"]["space_order"].clone(),
            self.bus
                .call(COMP, "comp.props.get", json!({"path":"stack"})),
        ]
    }
    fn human_pointer(&self) -> Value {
        self.bus
            .call(COMP, "comp.props.get", json!({"path":"input.seats"}))["human"]
            .clone()
    }
    fn calculator(&mut self) -> (TitlebarApp, Value) {
        // Use the shipped app and run its actual renderer, registration and form.
        let app_dir =
            std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../../../apps/calc");
        let root = &self.process.root;
        let mut calc = TitlebarApp(
            std::process::Command::new(bus::test_binaries::binary(
                "viu",
                env!("CARGO_MANIFEST_DIR"),
            ))
            .arg("run")
            .arg(app_dir)
            .env("WAYLAND_DISPLAY", "wayland-headless-test")
            .env("XDG_RUNTIME_DIR", root)
            .env("XDG_CONFIG_HOME", root.join("config"))
            .env("XDG_STATE_HOME", root.join("state"))
            .env("XDG_CACHE_HOME", root.join("cache"))
            .env("HOME", root)
            .env("MIX_DECORATIONS", "csd")
            .env("MIX_COMP_SERVICE", COMP)
            .env("MIX_SETTINGS_INSTANCE", "headless-test")
            .env("MIX_NODED_URL", &self.bus.url)
            .env("MIX_BUS_SOCKET", self.bus.root().join("run/noded/bus.sock"))
            .env("MIX_RUN", self.bus.root().join("run"))
            .env("MIX_ETC", self.bus.root().join("etc"))
            .env("MIX_VAR", self.bus.root().join("var"))
            .env("MIX_NODE_CONFIG", self.bus.root().join("etc/node.conf.mix"))
            .spawn()
            .unwrap(),
        );
        let deadline = Instant::now() + Duration::from_secs(15);
        let row = loop {
            if let Some(row) = self.app_row("mix.calc") {
                let reply = self.bus.request("calc", "calc.read", json!({}));
                if reply["rc"] == 0 {
                    break row;
                }
            }
            assert_eq!(calc.0.try_wait().unwrap(), None, "viu Calculator exited");
            assert!(
                Instant::now() < deadline,
                "viu Calculator did not map or register"
            );
            self.pump_for(20);
        };
        (calc, row)
    }
    fn declare_titlebar(&mut self) -> TitlebarApp {
        let app = TitlebarApp(
            std::process::Command::new(bus::test_binaries::binary(
                "mix",
                env!("CARGO_MANIFEST_DIR"),
            ))
            .arg("--serve")
            .arg(
                std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
                    .join("tests/support/focus_titlebar.mix"),
            )
            .args(["--name", "focusa"])
            .env("MIX_NODED_URL", &self.bus.url)
            .env("MIX_RUN", self.bus.root().join("run"))
            .env("MIX_ETC", self.bus.root().join("etc"))
            .env("MIX_VAR", self.bus.root().join("var"))
            .env("MIX_NODE_CONFIG", self.bus.root().join("etc/node.conf.mix"))
            .spawn()
            .unwrap(),
        );
        let deadline = Instant::now() + Duration::from_secs(10);
        loop {
            let reply = self.bus.request("focusa", "fixture.state", json!({}));
            if reply["rc"] == 0 && reply["body"]["reads"].as_u64().unwrap_or(0) > 0 {
                break;
            }
            assert!(
                Instant::now() < deadline,
                "titlebar form was not read: {reply}"
            );
            self.pump_for(20);
        }
        self.pump_for(50);
        app
    }
    fn assert_focus(&mut self, name: &str) {
        self.pump_for(30);
        let truth = self.bus.call(COMP, "viud.truth", json!({}));
        assert_eq!(truth["focus"]["window"], target(&self.row(name)), "{truth}");
        assert_eq!(self.row(name)["activated"], true);
        assert!(
            if name == "a" {
                self.a.state.activated
            } else {
                self.b.state.activated
            },
            "client did not receive activation"
        );
        assert!(
            !if name == "a" {
                self.b.state.activated
            } else {
                self.a.state.activated
            },
            "the other client remained activated"
        );
        assert_eq!(
            if name == "a" {
                &self.a.state.keyboard_focus
            } else {
                &self.b.state.keyboard_focus
            },
            &Some(if name == "a" {
                self.a.surface.clone()
            } else {
                self.b.surface.clone()
            })
        );
    }
}
fn uuid() -> u128 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_nanos()
}
struct TitlebarApp(std::process::Child);
impl Drop for TitlebarApp {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}
impl Drop for Fixture {
    fn drop(&mut self) {
        if let Some(stop) = self.stop.take() {
            let _ = stop.send(());
        }
        if let Some(settings) = self.settings.take() {
            settings.join().unwrap();
        }
    }
}

#[test]
#[ignore = "CBC render-node proof; requires built viud, mix and mixd"]
fn placement_focus_01_old_policy_is_explicitly_inert() {
    if skip_or_reexec("placement_focus_01_old_policy_is_explicitly_inert") {
        return;
    }
    let mut f = Fixture::new("focus-inert", false, 30, "anywhere");
    f.motion("human", "b", 50, 80);
    f.pump_for(100);
    f.assert_focus("a");
    let order = f.order();
    f.click("human");
    f.assert_focus("b");
    assert_ne!(f.order(), order);
}

#[test]
#[ignore = "CBC render-node proof; requires built viud, mix and mixd"]
fn placement_focus_02_hover_activates_delivers_keys_and_never_raises() {
    if skip_or_reexec("placement_focus_02_hover_activates_delivers_keys_and_never_raises") {
        return;
    }
    let mut f = Fixture::new("focus-commit", true, 30, "titlebar");
    let order = f.order();
    f.motion("human", "b", 50, 80);
    f.pump_for(100);
    f.assert_focus("b");
    assert_eq!(f.order(), order);
    f.bus.call(
        COMP,
        "comp.input.key",
        json!({"seat":"human","key":"a","action":"tap"}),
    );
    f.pump_for(30);
    assert!(f.b.state.keys > 0);
    assert_eq!(f.a.state.keys, 0);
    assert_eq!(f.order(), order);
}

#[test]
#[ignore = "CBC render-node proof; requires built viud, mix and mixd"]
fn placement_focus_03_delay_crossing_and_zero_delay() {
    if skip_or_reexec("placement_focus_03_delay_crossing_and_zero_delay") {
        return;
    }
    let mut f = Fixture::new("focus-delay", true, 250, "titlebar");
    f.motion("human", "a", 50, 80);
    f.pump_for(300);
    let enters = (f.a.state.keyboard_enters, f.b.state.keyboard_enters);
    f.motion("human", "b", 50, 80);
    f.motion("human", "a", 51, 80);
    f.pump_for(300);
    f.assert_focus("a");
    assert_eq!(
        (f.a.state.keyboard_enters, f.b.state.keyboard_enters),
        enters
    );
    Fixture::write(&f.bus, true, 0, "titlebar");
    f.wait_policy(true, 0, "titlebar");
    f.motion("human", "b", 50, 80);
    f.assert_focus("b");
}

#[test]
#[ignore = "CBC render-node proof; requires built viud, mix and mixd"]
fn placement_focus_04_stationary_pointer_cannot_steal_keyboard() {
    if skip_or_reexec("placement_focus_04_stationary_pointer_cannot_steal_keyboard") {
        return;
    }
    let mut f = Fixture::new("focus-stationary", true, 30, "titlebar");
    f.motion("human", "b", 140, 200);
    f.pump_for(100);
    f.focus("a", true);
    let order = f.order();
    f.place("a", 500, 100);
    f.pump_for(100);
    f.assert_focus("a");
    f.place("a", 100, 100);
    f.pump_for(100);
    f.assert_focus("a");
    let pointer = f
        .bus
        .call(COMP, "comp.props.get", json!({"path":"input.seats"}));
    assert_eq!(pointer["human"]["pointer_focus"]["id"], f.row("b")["id"]);
    let mut c = Pattern::sized(
        UnixStream::connect(f.process.root.join("wayland-headless-test")).unwrap(),
        "dev.mix.focusc",
        (300, 220),
        false,
    );
    c.pump();
    f.pump_for(50);
    f.assert_focus("a");
    let pointer = f
        .bus
        .call(COMP, "comp.props.get", json!({"path":"input.seats"}));
    assert_eq!(
        pointer["human"]["pointer_focus"]["id"],
        f.row("c")["id"],
        "new C must map under the standing pointer: {pointer}; {}",
        f.bus.call(COMP, "viud.truth", json!({}))
    );
    f.place("c", 500, 100);
    c.allow_resize();
    f.pump_for(50);
    f.assert_focus("a");
    let mut resize = target(&f.row("c"));
    resize["x"] = json!(500);
    resize["y"] = json!(100);
    resize["width"] = json!(350);
    resize["height"] = json!(240);
    f.bus.call(COMP, "comp.window.place", resize);
    let deadline = Instant::now() + Duration::from_secs(5);
    while c.state.size != (350, 240) {
        c.pump();
        f.pump_for(10);
        assert!(
            Instant::now() < deadline,
            "resize configure did not arrive: {:?}",
            c.state.size
        );
    }
    c.commit_configured_size();
    f.pump_for(100);
    assert_eq!(f.row("c")["width"], 350);
    assert_eq!(f.row("c")["height"], 240);
    f.assert_focus("a");
    let mut raise = target(&f.row("c"));
    f.bus.call(COMP, "comp.window.raise", raise.take());
    f.pump_for(100);
    f.assert_focus("a");
    drop(c);
    f.pump_for(100);
    f.assert_focus("a");
    // Negative control is a real Human crossing: the same standing hit then commits.
    f.motion("human", "a", 50, 80);
    f.motion("human", "b", 51, 80);
    f.pump_for(100);
    f.assert_focus("b");
    assert_eq!(f.order(), order);
}

#[test]
#[ignore = "CBC render-node proof; requires built viud, mix and mixd"]
fn placement_focus_05_background_never_clears_keyboard() {
    if skip_or_reexec("placement_focus_05_background_never_clears_keyboard") {
        return;
    }
    let mut f = Fixture::new("focus_background", true, 30, "titlebar");
    f.bus.call(
        COMP,
        "comp.input.pointer.move",
        json!({"seat":"human","output":"headless-0","x":1100,"y":600}),
    );
    f.pump_for(100);
    f.assert_focus("a");
    let deadline = Instant::now() + Duration::from_secs(15);
    loop {
        if f.bus.request("osd-comp-headless", "osd.list", json!({}))["rc"] == 0 {
            break;
        }
        assert!(Instant::now() < deadline, "OSD did not register");
        f.pump_for(20);
    }
    let _owner = f.show_osd();
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        let surfaces = f
            .bus
            .call(COMP, "comp.props.get", json!({"path":"surfaces"}));
        if surfaces
            .as_object()
            .unwrap()
            .values()
            .any(|s| s["role"] == "layer" && s["mapped"] == true && s["visible"] == true)
        {
            break;
        }
        assert!(Instant::now() < deadline, "OSD did not map: {surfaces}");
        f.pump_for(20);
    }
    f.bus.call(
        COMP,
        "comp.input.pointer.move",
        json!({"seat":"human","output":"headless-0","x":1100,"y":640}),
    );
    f.pump_for(100);
    f.assert_focus("a");
    let pointer = f
        .bus
        .call(COMP, "comp.props.get", json!({"path":"input.seats"}));
    assert!(
        !pointer["human"]["pointer_focus"].is_null(),
        "the OSD proof must hit a mapped surface: {pointer}"
    );
    use wayland_protocols_wlr::layer_shell::v1::client::zwlr_layer_shell_v1::Layer;
    for namespace in ["viu-panel-bottom", "focus-topbar"] {
        let (surface, role) = f.a.layer(namespace, Layer::Top, 0xff222222);
        f.bus.call(
            COMP,
            "comp.input.pointer.move",
            json!({"seat":"human","output":"headless-0","x":900,"y":700}),
        );
        f.pump_for(100);
        f.assert_focus("a");
        role.destroy();
        surface.destroy();
        f.a.pump();
        f.pump_for(30);
    }
}

#[test]
#[ignore = "CBC render-node proof; requires built viud, mix and mixd"]
fn placement_focus_06_implicit_grab_freezes_target_and_release_does_not_commit() {
    if skip_or_reexec("placement_focus_06_implicit_grab_freezes_target_and_release_does_not_commit")
    {
        return;
    }
    let mut f = Fixture::new("focus-grab", true, 30, "titlebar");
    f.motion("human", "a", 50, 80);
    f.button("human", "press");
    f.motion("human", "b", 50, 80);
    f.pump_for(100);
    f.assert_focus("a");
    f.button("human", "release");
    f.pump_for(100);
    f.assert_focus("a");
    f.motion("human", "b", 51, 80);
    f.pump_for(100);
    f.assert_focus("b");

    f.motion("human", "a", 50, 80);
    f.button("human", "press");
    f.pump_for(30);
    let (surface, popup) = f.a.popup(true);
    f.motion("human", "b", 50, 80);
    f.pump_for(100);
    assert!(f.b.state.keyboard_focus.is_none());
    popup.destroy();
    surface.destroy();
    f.a.pump();
    f.button("human", "release");
    f.pump_for(100);
    assert!(f.b.state.keyboard_focus.is_none());
    f.motion("human", "b", 51, 80);
    f.pump_for(100);
    f.assert_focus("b");

    let source = f.a.drag_device("seat0");
    let _target = f.b.drag_device("seat0");
    f.motion("human", "a", 50, 80);
    f.button("human", "press");
    f.pump_for(30);
    let icon = f.a.start_drag(&source);
    f.pump_for(30);
    f.motion("human", "b", 50, 80);
    f.pump_for(100);
    f.assert_focus("a");
    f.button("human", "release");
    icon.destroy();
    f.a.pump();
    f.pump_for(100);
    f.assert_focus("a");
    f.motion("human", "b", 51, 80);
    f.pump_for(100);
    f.assert_focus("b");

    f.motion("human", "a", 50, 80);
    f.pump_for(100);
    f.assert_focus("a");
    let constraint = f.a.confine_region(300, 220);
    f.pump_for(30);
    assert!(
        f.a.state.confined,
        "the guard proof requires an active constraint"
    );
    f.bus.call(
        COMP,
        "comp.input.pointer.move",
        json!({"seat":"human","dx":500,"dy":0}),
    );
    f.pump_for(100);
    f.assert_focus("a");
    constraint.destroy();
    f.a.pump();
    f.pump_for(100);
    f.assert_focus("a");
    f.motion("human", "b", 51, 80);
    f.pump_for(100);
    f.assert_focus("b");

    use wayland_protocols_wlr::layer_shell::v1::client::{
        zwlr_layer_shell_v1::Layer, zwlr_layer_surface_v1::KeyboardInteractivity,
    };
    let (surface, role) = f.a.layer("focus-exclusive", Layer::Overlay, 0xff222222);
    role.set_keyboard_interactivity(KeyboardInteractivity::Exclusive);
    surface.commit();
    f.a.pump();
    f.pump_for(30);
    let before = f.bus.call(COMP, "viud.truth", json!({}))["focus"].clone();
    f.motion("human", "b", 50, 80);
    f.pump_for(100);
    assert_eq!(f.bus.call(COMP, "viud.truth", json!({}))["focus"], before);
    role.destroy();
    surface.destroy();
    f.a.pump();
    f.pump_for(100);
    let after = f.bus.call(COMP, "viud.truth", json!({}))["focus"].clone();
    f.pump_for(100);
    assert_eq!(f.bus.call(COMP, "viud.truth", json!({}))["focus"], after);
    f.motion("human", "a", 51, 80);
    f.motion("human", "b", 51, 80);
    f.pump_for(100);
    f.assert_focus("b");

    let a_target = target(&f.row("a"));
    let lock = f.a.lock_session();
    let before = f.bus.call(COMP, "viud.truth", json!({}))["focus"].clone();
    let _ = f.bus.request(
        COMP,
        "comp.input.pointer.move",
        json!({"seat":"human","window":a_target,"x":50,"y":80}),
    );
    f.pump_for(100);
    assert_eq!(f.bus.call(COMP, "viud.truth", json!({}))["focus"], before);
    lock.unlock_and_destroy();
    f.a.pump();
    f.pump_for(100);
    let after = f.bus.call(COMP, "viud.truth", json!({}))["focus"].clone();
    f.pump_for(100);
    assert_eq!(f.bus.call(COMP, "viud.truth", json!({}))["focus"], after);
    f.motion("human", "a", 51, 80);
    f.pump_for(100);
    f.assert_focus("a");
}

#[test]
#[ignore = "CBC render-node proof; requires built viud, mix and mixd"]
fn placement_focus_07_keyboard_choice_cancels_pending_and_nudge_keeps_it() {
    if skip_or_reexec("placement_focus_07_keyboard_choice_cancels_pending_and_nudge_keeps_it") {
        return;
    }
    let mut f = Fixture::new("focus-precedence", true, 150, "titlebar");
    f.focus("b", true);
    f.motion("human", "a", 50, 80);
    f.motion("human", "b", 50, 80);
    f.keyboard_switch();
    f.pump_for(200);
    f.motion("human", "b", 51, 80);
    f.pump_for(200);
    f.assert_focus("a");
}

#[test]
#[ignore = "CBC render-node proof; requires built viud, mix and mixd"]
fn placement_focus_08_agent_motion_changes_neither_keyboard() {
    if skip_or_reexec("placement_focus_08_agent_motion_changes_neither_keyboard") {
        return;
    }
    let mut f = Fixture::new("focus_agent", true, 30, "titlebar");
    f.pump_for(550); // Human delivery yield expires independently of hover policy.
    let before = f
        .bus
        .call(COMP, "comp.props.get", json!({"path":"input.seats"}));
    f.motion("agent", "b", 50, 80);
    f.pump_for(100);
    f.assert_focus("a");
    let after = f
        .bus
        .call(COMP, "comp.props.get", json!({"path":"input.seats"}));
    assert_eq!(
        before["agent"]["keyboard_focus"],
        after["agent"]["keyboard_focus"]
    );
}

#[test]
#[ignore = "CBC render-node proof; requires built viud, mix and mixd"]
fn placement_focus_09_content_press_and_typing_do_not_raise() {
    if skip_or_reexec("placement_focus_09_content_press_and_typing_do_not_raise") {
        return;
    }
    let mut f = Fixture::new("focus-titlebar", false, 30, "titlebar");
    let order = f.order();
    f.motion("human", "b", 50, 80);
    f.click("human");
    f.assert_focus("b");
    assert!(f.b.state.pointer_buttons > 0);
    assert_eq!(f.order(), order);
    f.bus.call(
        COMP,
        "comp.input.key",
        json!({"seat":"human","key":"a","action":"tap"}),
    );
    assert_eq!(f.order(), order);
    f.pump_for(550);
    f.motion("agent", "b", 50, 10);
    f.click("agent");
    assert_eq!(f.order(), order);

    // No declaration: plain Human top-row press is still content.
    f.motion("human", "b", 50, 10);
    f.click("human");
    assert_eq!(f.order(), order);
    // Accepted move raises at grab start, not at the first motion. A stale serial cannot.
    f.motion("human", "a", 50, 80);
    f.button("human", "press");
    f.pump_for(20);
    f.b.request_foreign_move(&f.a);
    f.pump_for(50);
    assert_eq!(f.order(), order);
    f.button("human", "release");
    f.motion("human", "b", 50, 80);
    f.button("human", "press");
    f.pump_for(20);
    f.b.request_move(1);
    f.pump_for(50);
    assert_eq!(f.order(), order);
    f.b.request_move(0);
    f.pump_for(50);
    assert_ne!(f.order(), order);
    f.button("human", "release");
    f.focus("a", true);
    let order = f.order();
    f.motion("human", "b", 50, 80);
    f.button("human", "press");
    f.pump_for(20);
    f.b.allow_resize();
    f.b.request_resize(1);
    f.pump_for(50);
    assert_eq!(f.order(), order);
    f.b.request_resize(0);
    f.pump_for(50);
    assert_ne!(f.order(), order);
    f.button("human", "release");
    f.focus("a", true);

    let _app = f.declare_titlebar();
    f.focus("b", true);
    let order = f.order();
    // Human press in declared full-width band raises, including the caption end.
    f.motion("human", "a", 280, 31);
    f.click("human");
    f.pump_for(20);
    assert_ne!(f.order(), order);
    f.focus("b", true);
    let order = f.order();
    f.motion("human", "a", 280, 33);
    f.click("human");
    assert_eq!(f.order(), order);
    f.pump_for(550);
    f.motion("agent", "a", 280, 31);
    f.click("agent");
    assert_eq!(f.order(), order);

    // The declaring registration is focusa; claiming focusb cannot attach its band.
    f.bus.call(
        "focusa",
        "fixture.band",
        json!({"service":"focusb","bands":{"":200}}),
    );
    f.pump_for(150);
    f.focus("a", true);
    let order = f.order();
    f.motion("human", "b", 50, 10);
    f.click("human");
    assert_eq!(f.order(), order);

    // Keyboard-driven window choice raises through the same native user-key path.
    f.bind_key("b");
    f.focus("a", true);
    let order = f.order();
    f.keyboard_switch();
    f.assert_focus("b");
    assert_ne!(f.order(), order);

    Fixture::set(&f.bus, json!({"window.decorations":"auto"}));
    f.pump_for(100);
    let previous = [
        f.row("a")["sequence"].as_u64().unwrap(),
        f.row("b")["sequence"].as_u64().unwrap(),
    ];
    let mut c = Pattern::sized(
        UnixStream::connect(f.process.root.join("wayland-headless-test")).unwrap(),
        "dev.mix.focusc",
        (300, 220),
        true,
    );
    c.pump();
    f.pump_for(100);
    assert!(
        f.row("c")["sequence"].as_u64().unwrap() > *previous.iter().max().unwrap(),
        "new window must map on top"
    );
    f.place("c", 850, 100);
    f.focus("b", true);
    let order = f.order();
    f.motion("human", "c", 50, -10);
    f.click("human");
    c.pump();
    f.pump_for(50);
    assert_ne!(f.order(), order, "SSD chrome press must raise");
    c.fullscreen(true);
    c.pump();
    f.pump_for(100);
    f.motion("human", "a", 50, 80);
    f.click("human");
    f.pump_for(50);
    assert!(
        f.row("c")["sequence"].as_u64().unwrap() > f.row("a")["sequence"].as_u64().unwrap(),
        "fullscreen stays above its peers"
    );
}

#[test]
#[ignore = "CBC render-node proof; requires built viud, mix and mixd"]
fn placement_focus_10_anywhere_content_click_raises() {
    if skip_or_reexec("placement_focus_10_anywhere_content_click_raises") {
        return;
    }
    let mut f = Fixture::new("focus_anywhere", false, 30, "anywhere");
    let order = f.order();
    f.motion("human", "b", 50, 80);
    f.click("human");
    f.assert_focus("b");
    assert_ne!(f.order(), order);
}

#[test]
#[ignore = "CBC render-node proof; requires built viud, mix and mixd"]
fn placement_focus_11_map_keeps_input_and_draw_stacks_in_sync() {
    if skip_or_reexec("placement_focus_11_map_keeps_input_and_draw_stacks_in_sync") {
        return;
    }
    let mut f = Fixture::new("focus-map-stack", true, 30, "titlebar");
    let a = f.row("a")["id"].clone();
    let b = f.row("b")["id"].clone();
    let map = |f: &mut Fixture, name| {
        let mut client = Pattern::sized(
            UnixStream::connect(f.process.root.join("wayland-headless-test")).unwrap(),
            &format!("dev.mix.focus{name}"),
            (300, 220),
            false,
        );
        client.pump();
        f.pump_for(50);
        client
    };
    let assert_stacks = |f: &Fixture, expected: &[Value]| {
        let truth = f.bus.call(COMP, "viud.truth", json!({}));
        let draw = f.bus.call(COMP, "comp.props.get", json!({"path":"stack"}));
        let draw: Vec<_> = draw
            .as_array()
            .unwrap()
            .iter()
            .filter(|id| expected.contains(id))
            .cloned()
            .collect();
        let seats = f
            .bus
            .call(COMP, "comp.props.get", json!({"path":"input.seats"}));
        assert_eq!(
            (
                &truth["engine"]["space_order"],
                draw.as_slice(),
                &seats["human"]["pointer_focus"]["id"],
            ),
            (&json!(expected), expected, &expected[0]),
            "Space order, draw order, and Human pointer hit"
        );
    };

    // The next ordinary window maps under the stationary Human pointer.
    f.motion("human", "b", 140, 200);
    f.pump_for(100);
    f.focus("a", true);
    let _c = map(&mut f, "c");
    let c = f.row("c")["id"].clone();
    f.assert_focus("a");
    assert_stacks(&f, &[c.clone(), a.clone(), b.clone()]);

    f.a.allow_resize();
    f.a.fullscreen(true);
    let deadline = Instant::now() + Duration::from_secs(5);
    while f.a.state.size != (1280, 720) {
        assert!(Instant::now() < deadline, "fullscreen configure");
        f.pump_for(10);
    }
    f.a.commit_configured_size();
    f.pump_for(50);
    f.motion("human", "c", 50, 80);
    assert_stacks(&f, &[a.clone(), c.clone(), b.clone()]);
    let _d = map(&mut f, "d");
    let d = f.row("d")["id"].clone();
    f.motion("human", "d", 50, 80);
    assert_stacks(&f, &[a, d, c, b]);
    f.assert_focus("a");
}

#[test]
#[ignore = "CBC render-node proof; requires built viud, viu, mix and mixd"]
fn placement_focus_12_titlebar_click_raises_on_press_without_motion() {
    if skip_or_reexec("placement_focus_12_titlebar_click_raises_on_press_without_motion") {
        return;
    }
    let mut f = Fixture::new("focus-title-click", true, 30, "titlebar");
    let check_click = |f: &Fixture, id: &Value, label: &str| {
        let before = f.stack_orders();
        assert!(
            before.iter().all(|order| order[0] != *id),
            "{label}: {before:?}"
        );
        let pointer = f.human_pointer()["pointer"].clone();
        f.button("human", "press");
        let pressed = f.stack_orders();
        f.button("human", "release");
        let released = f.stack_orders();
        assert_eq!(
            f.human_pointer()["pointer"],
            pointer,
            "{label} pointer moved"
        );
        assert!(
            pressed.iter().all(|order| order[0] == *id),
            "{label} did not raise on press in Space and draw order: {pressed:?}; after release: {released:?}"
        );
        assert_eq!(released, pressed, "{label} release changed either order");
    };
    Fixture::set(&f.bus, json!({"window.decorations":"auto"}));
    f.pump_for(100);
    let mut ssd = Pattern::sized(
        UnixStream::connect(f.process.root.join("wayland-headless-test")).unwrap(),
        "dev.mix.focusc",
        (300, 220),
        true,
    );
    ssd.pump();
    f.pump_for(100);
    f.place("c", 250, 100);
    let ssd_id = f.row("c")["id"].clone();
    f.focus("a", true);
    let truth = f.bus.call(COMP, "viud.truth", json!({}));
    let titlebar = &truth["chrome"]["windows"][ssd_id.to_string()]["titlebar"];
    let centre = |origin: usize, extent: usize| {
        titlebar[origin].as_f64().unwrap() + titlebar[extent].as_f64().unwrap() / 2.0
    };
    f.bus.call(
        COMP,
        "comp.input.pointer.move",
        json!({"seat":"human","output":"headless-0","x":centre(0, 2),"y":centre(1, 3)}),
    );
    check_click(&f, &ssd_id, "SSD");

    let (_calc, row) = f.calculator();
    let mut place = target(&row);
    place["x"] = json!(800);
    place["y"] = json!(100);
    f.bus.call(COMP, "comp.window.place", place);
    f.focus("a", true);
    f.pump_for(700);
    let truth = f.bus.call(COMP, "viud.truth", json!({}));
    assert!(
        truth["chrome"]["windows"][row["id"].to_string()].is_null(),
        "Calculator must draw its own title bar"
    );
    let form = f.bus.call("calc", "calc.ui.titlebar.form", json!({}));
    assert_eq!(form["service"], "calc");
    let height = form["bands"][""].as_f64().unwrap();
    assert!(height > 0.0);
    f.bus.call(
        COMP,
        "comp.input.pointer.move",
        json!({"seat":"human","window":target(&row),"x":190,"y":height * 0.5}),
    );
    f.pump_for(100);
    let human = f.human_pointer();
    assert_eq!(human["pointer_focus"]["id"], row["id"]);
    assert_eq!(human["keyboard_focus"]["id"], row["id"]);
    check_click(&f, &row["id"], &format!("viu CSD, titlebar form {form}"));
}

#[test]
#[ignore = "CBC render-node proof; requires built viud, mix and mixd"]
fn placement_focus_13_client_press_outside_declared_band_preserves_stacks() {
    if skip_or_reexec("placement_focus_13_client_press_outside_declared_band_preserves_stacks") {
        return;
    }
    let mut f = Fixture::new("focus-client-click", true, 30, "titlebar");
    let _app = f.declare_titlebar();
    f.focus("b", true);
    f.motion("human", "a", 140, 33);
    let before = f.stack_orders();
    let id = f.row("b")["id"].clone();
    assert!(before.iter().all(|order| order[0] == id), "{before:?}");
    let buttons = f.a.state.pointer_buttons;
    f.button("human", "press");
    assert_eq!(f.stack_orders(), before);
    f.button("human", "release");
    f.assert_focus("a");
    assert_eq!(f.a.state.pointer_buttons, buttons + 2);
    assert_eq!(f.stack_orders(), before);
}

fn window_menu_shell(f: &mut Fixture) -> (TitlebarApp, std::path::PathBuf) {
    let log = f.process.root.join("shell.log");
    let stderr = std::fs::File::create(&log).unwrap();
    let shell = TitlebarApp(
        std::process::Command::new(bus::test_binaries::binary(
            "viu",
            env!("CARGO_MANIFEST_DIR"),
        ))
        .arg("--host")
        .env("WAYLAND_DISPLAY", "wayland-headless-test")
        .env("XDG_RUNTIME_DIR", &f.process.root)
        .env("HOME", &f.process.root)
        .env("MIX_VIU_SERVICE", "shell")
        .env("MIX_VIU_COMP_SERVICE", COMP)
        .env("MIX_SETTINGS_INSTANCE", "headless-test")
        .env("MIX_SETTINGS_PROFILE", "default")
        .env("MIX_NODED_URL", &f.bus.url)
        .env("MIX_RUN", f.bus.root().join("run"))
        .env_remove("DISPLAY")
        .env_remove("NOTIFY_SOCKET")
        .env_remove("MIX_VT")
        .stderr(stderr)
        .spawn()
        .unwrap(),
    );
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        let reply = f
            .bus
            .request("shell", "shell.props.get", json!({"output":"headless-0"}));
        if reply["rc"] == 0 {
            break;
        }
        assert!(
            Instant::now() < deadline,
            "shell output unavailable: {reply}\n{}",
            std::fs::read_to_string(&log).unwrap(),
        );
        f.pump_for(20);
    }
    (shell, log)
}

/// A window menu that the keyboard opened on window `a`, with its shell.
struct KeyMenu {
    f: Fixture,
    window: Value,
    events: usize,
    _observer: bus::Observer,
    _shell: TitlebarApp,
}

impl KeyMenu {
    fn new(label: &str) -> Self {
        let mut f = Fixture::new(label, false, 0, "titlebar");
        let observer = f.bus.observe();
        let (shell, _) = window_menu_shell(&mut f);
        f.focus("a", true);
        f.pump_for(60);
        let window = target(&f.row("a"));
        Self {
            f,
            window,
            events: 0,
            _observer: observer,
            _shell: shell,
        }
    }
    fn key(&self, key: &str, action: &str) {
        self.f.bus.call(
            COMP,
            "comp.input.key",
            json!({"seat":"human","key":key,"action":action}),
        );
    }
    /// The next menu record says `open`, and it is the only new one.
    fn expect(&mut self, open: bool) {
        self.events += 1;
        let deadline = Instant::now() + Duration::from_secs(2);
        loop {
            let events = self.records();
            if events.len() >= self.events {
                assert_eq!(events.len(), self.events, "{events:?}");
                assert_eq!(events[self.events - 1]["body"]["open"], open, "{events:?}");
                return;
            }
            assert!(
                Instant::now() < deadline,
                "waiting for the menu to say open={open}: {events:?}"
            );
            self.f.pump_for(15);
        }
    }
    fn records(&self) -> Vec<Value> {
        self.f
            .bus
            .call("headless-observer", "observer.menu", json!({}))["events"]
            .as_array()
            .unwrap()
            .clone()
    }
    fn open(&mut self) {
        self.key("Alt_L", "press");
        self.key("space", "tap");
        self.key("Alt_L", "release");
        self.expect(true);
        self.f.pump_for(40);
        assert!(self.f.a.state.keyboard_focus.is_none());
    }
    fn focused(&self) -> Value {
        self.f.human_pointer()["keyboard_focus"]["id"].clone()
    }
}

#[test]
#[ignore = "CBC render-node proof; requires built viud, viu, mix and mixd"]
fn window_menu_key_lets_the_agent_stop_through() {
    if skip_or_reexec("window_menu_key_lets_the_agent_stop_through") {
        return;
    }
    let mut m = KeyMenu::new("window-menu-agent-stop");
    let agent = |m: &KeyMenu| {
        m.f.bus
            .call(COMP, "comp.props.get", json!({"path":"input.seats"}))["agent"]["pointer"]
            .clone()
    };
    m.f.motion("agent", "a", 40, 90);
    assert!(!agent(&m).is_null());
    m.open();
    assert!(
        !agent(&m).is_null(),
        "the menu alone does not stop the agent"
    );
    let codes = m.f.a.state.key_codes.len();
    m.key("Super_L", "press");
    m.key("Control_L", "press");
    m.key("Escape", "press");
    m.expect(false);
    m.f.pump_for(60);
    assert!(agent(&m).is_null(), "the stop chord must stop the agent");
    assert_eq!(m.focused(), m.window["id"]);
    // Its keys go up after the menu is gone, and are still not the client's.
    for key in ["Escape", "Control_L", "Super_L"] {
        m.key(key, "release");
    }
    m.f.pump_for(60);
    assert_eq!(m.f.a.state.key_codes.len(), codes);
    const CTRL_OR_SUPER: u32 = 4 | 64;
    assert_eq!(
        m.f.a.state.keyboard_mods & CTRL_OR_SUPER,
        0,
        "the client must hear that the modifiers went up"
    );
    m.key("9", "tap");
    m.f.pump_for(60);
    assert_eq!(m.f.a.state.key_codes[codes..], [10, 10]);
}

#[test]
#[ignore = "CBC render-node proof; requires built viud, viu, mix and mixd"]
fn window_menu_key_keeps_other_chords_and_the_agents_keys_apart() {
    if skip_or_reexec("window_menu_key_keeps_other_chords_and_the_agents_keys_apart") {
        return;
    }
    let mut m = KeyMenu::new("window-menu-other-chords");
    m.open();
    let codes = m.f.a.state.key_codes.len();
    let other = m.f.b.state.key_codes.len();
    m.key("9", "press");
    m.f.bus.call(
        COMP,
        "comp.input.key",
        json!({"seat":"agent","window":target(&m.f.row("b")),"key":"9"}),
    );
    m.f.pump_for(60);
    assert_eq!(m.f.b.state.key_codes[other..], [10, 10]);
    m.key("Escape", "tap");
    m.expect(false);
    // The agent's 9 went up; the person's is still the menu's.
    m.key("9", "release");
    m.f.pump_for(60);
    assert_eq!(m.focused(), m.window["id"]);
    assert_eq!(m.f.a.state.key_codes.len(), codes);

    // Super+Shift+M brings the last minimised window back, but not from under a menu.
    m.f.bus
        .call(COMP, "comp.window.minimize", target(&m.f.row("b")));
    m.f.focus("a", true);
    m.f.pump_for(60);
    assert_eq!(m.f.row("b")["minimized"], true);
    m.open();
    let restore = |m: &mut KeyMenu| {
        for (key, action) in [
            ("Super_L", "press"),
            ("Shift_L", "press"),
            ("m", "tap"),
            ("Shift_L", "release"),
            ("Super_L", "release"),
        ] {
            m.key(key, action);
        }
        m.f.pump_for(60);
    };
    restore(&mut m);
    assert_eq!(m.f.row("b")["minimized"], true, "the menu has this chord");
    assert_eq!(m.records().len(), m.events, "the menu stays open");
    m.key("Escape", "tap");
    m.expect(false);
    restore(&mut m);
    assert_eq!(m.f.row("b")["minimized"], false);
}

#[test]
#[ignore = "CBC render-node proof; requires built viud, viu, mix and mixd"]
fn window_menu_key_gives_the_focus_back_after_a_lock() {
    if skip_or_reexec("window_menu_key_gives_the_focus_back_after_a_lock") {
        return;
    }
    let mut m = KeyMenu::new("window-menu-lock");
    m.open();
    let codes = m.f.a.state.key_codes.len();
    m.key("9", "press");
    let lock = m.f.b.lock_session();
    m.f.pump_for(60);
    assert!(m.f.a.state.keyboard_focus.is_none());
    lock.unlock_and_destroy();
    m.f.b.pump();
    m.expect(false);
    m.f.pump_for(60);
    assert_eq!(m.focused(), m.window["id"]);
    assert!(m.f.a.state.keyboard_focus.is_some());
    assert_eq!(m.f.a.state.key_codes.len(), codes);
    m.key("8", "tap");
    m.f.pump_for(60);
    assert_eq!(m.f.a.state.key_codes[codes..], [9, 9]);

    // The same when the lock is given up before anybody saw it.
    m.open();
    let codes = m.f.a.state.key_codes.len();
    m.f.b.give_up_lock();
    m.expect(false);
    m.f.pump_for(60);
    assert_eq!(m.focused(), m.window["id"]);
    m.key("8", "tap");
    m.f.pump_for(60);
    assert_eq!(m.f.a.state.key_codes[codes..], [9, 9]);
}

#[test]
#[ignore = "CBC render-node proof; requires built viud, viu, mix and mixd"]
fn window_menu_key_holds_keyboard_and_restores_focus() {
    if skip_or_reexec("window_menu_key_holds_keyboard_and_restores_focus") {
        return;
    }
    let mut f = Fixture::new("window-menu-key", false, 0, "titlebar");
    let _observer = f.bus.observe();
    let (_shell, log) = window_menu_shell(&mut f);
    let (_calc, row) = f.calculator();
    let window = target(&row);
    let mut place = window.clone();
    place["x"] = json!(800);
    place["y"] = json!(100);
    f.bus.call(COMP, "comp.window.place", place);
    f.bus.call(COMP, "comp.window.focus", window.clone());
    f.pump_for(80);
    let key = |f: &Fixture, key, action| {
        f.bus.call(
            COMP,
            "comp.input.key",
            json!({"seat":"human","key":key,"action":action}),
        );
    };
    let events =
        |f: &Fixture| f.bus.call("headless-observer", "observer.menu", json!({}))["events"].clone();
    let await_event = |f: &mut Fixture, count: usize, open| {
        let deadline = Instant::now() + Duration::from_secs(2);
        loop {
            let events = events(f);
            let records = events.as_array().unwrap();
            if records.len() >= count {
                assert_eq!(records.len(), count, "{events}");
                let body = &records[count - 1]["body"];
                assert_eq!(body["open"], open, "{body}");
                return body.clone();
            }
            assert!(
                Instant::now() < deadline,
                "waiting for menu event {count}: {events}"
            );
            f.pump_for(15);
        }
    };
    let calc_menu = |f: &Fixture| f.bus.call("calc", "calc.ui.menu", json!({}))["menu"].clone();

    key(&f, "Alt_L", "press");
    f.pump_for(80);
    key(&f, "space", "press");
    let opened = await_event(&mut f, 1, true);
    assert_eq!(opened["id"], row["id"]);
    assert_eq!(opened["anchor"]["x"].as_f64(), Some(800.0));
    assert_eq!(opened["anchor"]["y"].as_f64(), Some(100.0));
    assert_eq!(
        opened["anchor"]["output"],
        comp_model::snapshot::output_key("headless-0")
    );
    let deadline = Instant::now() + Duration::from_secs(2);
    while !std::fs::read_to_string(&log)
        .unwrap()
        .contains("VIU_WINDOW_MENU_OPEN_PAINT_MS=")
    {
        assert!(Instant::now() < deadline, "keyboard menu did not paint");
        f.pump_for(15);
    }
    assert!(f.human_pointer()["keyboard_focus"].is_null());
    for (name, edge) in [
        ("space", "press"),
        ("space", "release"),
        ("Alt_L", "release"),
        ("9", "tap"),
        ("F5", "tap"),
    ] {
        key(&f, name, edge);
    }
    f.pump_for(80);
    assert_eq!(events(&f).as_array().unwrap().len(), 1);
    assert_eq!(calc_menu(&f), Value::Null);
    key(&f, "Escape", "tap");
    assert_eq!(await_event(&mut f, 2, false)["id"], row["id"]);
    assert_eq!(f.human_pointer()["keyboard_focus"]["id"], row["id"]);
    f.pump_for(80);
    assert_eq!(calc_menu(&f), Value::Null);
    key(&f, "2", "tap");
    f.pump_for(80);
    assert_eq!(f.bus.call("calc", "calc.read", json!({}))["display"], "2");
    f.keyboard_switch();
    assert_eq!(f.human_pointer()["keyboard_focus"]["id"], f.row("a")["id"]);

    Fixture::set(&f.bus, json!({"window.decorations":"ssd"}));
    f.a.destroy_window();
    f.pump_for(40);
    f.a = Pattern::sized(
        UnixStream::connect(f.process.root.join("wayland-headless-test")).unwrap(),
        "dev.mix.focusa",
        (300, 220),
        true,
    );
    let deadline = Instant::now() + Duration::from_secs(2);
    while f
        .app_row("dev.mix.focusa")
        .is_none_or(|row| row["title_bar"] != "shown")
    {
        assert!(
            Instant::now() < deadline,
            "server-decorated client did not map"
        );
        f.pump_for(15);
    }
    f.focus("a", true);
    f.pump_for(40);
    let codes = f.a.state.key_codes.len();
    let enters = f.a.state.keyboard_enters;
    key(&f, "Alt_L", "press");
    key(&f, "space", "tap");
    assert_eq!(await_event(&mut f, 3, true)["id"], f.row("a")["id"]);
    f.pump_for(40);
    assert!(f.a.state.keyboard_focus.is_none());
    key(&f, "Escape", "tap");
    await_event(&mut f, 4, false);
    key(&f, "Alt_L", "release");
    f.pump_for(40);
    assert_eq!(f.a.state.keyboard_enters, enters + 1);
    assert!(f.a.state.keyboard_focus.is_some());
    assert!(f.a.state.key_codes[codes..].iter().all(|code| *code == 56));

    key(&f, "Alt_L", "press");
    key(&f, "space", "tap");
    await_event(&mut f, 5, true);
    key(&f, "space", "tap");
    await_event(&mut f, 6, false);
    key(&f, "Alt_L", "release");
    assert_eq!(f.human_pointer()["keyboard_focus"]["id"], f.row("a")["id"]);

    // Alt goes down under the menu and up after the chord closed it. The client
    // gets neither key, but must not be left believing that Alt is held.
    const MOD_ALT: u32 = 8;
    key(&f, "Alt_L", "press");
    key(&f, "space", "tap");
    key(&f, "Alt_L", "release");
    await_event(&mut f, 7, true);
    f.pump_for(40);
    // The client last heard of Alt before the menu opened: forget that.
    f.a.state.keyboard_mods = 0;
    let codes = f.a.state.key_codes.len();
    key(&f, "Alt_L", "press");
    key(&f, "space", "tap");
    await_event(&mut f, 8, false);
    f.pump_for(40);
    assert_eq!(f.a.state.keyboard_mods & MOD_ALT, MOD_ALT);
    key(&f, "Alt_L", "release");
    f.pump_for(40);
    assert_eq!(f.a.state.keyboard_mods & MOD_ALT, 0);
    assert_eq!(f.a.state.key_codes.len(), codes);

    key(&f, "Alt_L", "press");
    key(&f, "space", "tap");
    key(&f, "Alt_L", "release");
    await_event(&mut f, 9, true);
    f.focus("b", true);
    await_event(&mut f, 10, false);
    assert_eq!(f.human_pointer()["keyboard_focus"]["id"], f.row("b")["id"]);

    key(&f, "Alt_L", "press");
    key(&f, "space", "tap");
    key(&f, "Alt_L", "release");
    await_event(&mut f, 11, true);
    let closed = f.row("b")["id"].clone();
    f.b.destroy_window();
    await_event(&mut f, 12, false);
    assert_ne!(f.human_pointer()["keyboard_focus"]["id"], closed);

    f.bus.call(
        COMP,
        "comp.input.key",
        json!({"seat":"agent","window":window,"key":"3"}),
    );
    f.pump_for(80);
    assert_eq!(f.bus.call("calc", "calc.read", json!({}))["display"], "23");
}

#[test]
#[ignore = "CBC render-node proof; requires built viud, mix and mixd"]
fn window_menu_key_respects_fullscreen_modal_and_agent_focus() {
    use wayland_protocols_wlr::layer_shell::v1::client::{
        zwlr_layer_shell_v1::Layer, zwlr_layer_surface_v1::KeyboardInteractivity,
    };
    if skip_or_reexec("window_menu_key_respects_fullscreen_modal_and_agent_focus") {
        return;
    }
    let mut f = Fixture::new("window-menu-exclusions", false, 0, "titlebar");
    let _observer = f.bus.observe();
    let chord = |f: &Fixture, seat: &str, window: Option<Value>| {
        let mut args = json!({"seat":seat,"key":"space","modifiers":["alt"]});
        if let Some(window) = window {
            args["window"] = window;
        }
        f.bus.call(COMP, "comp.input.key", args);
    };
    let spaces = |p: &Pattern| p.state.key_codes.iter().filter(|code| **code == 57).count();
    let window = target(&f.row("a"));
    chord(&f, "agent", Some(window.clone()));
    f.pump_for(60);
    assert_eq!(spaces(&f.a), 2, "agent chord must reach its window");
    f.a.fullscreen(true);
    f.pump_for(80);
    assert_eq!(f.row("a")["fullscreen"], true);
    chord(&f, "human", None);
    f.pump_for(60);
    assert_eq!(spaces(&f.a), 4, "fullscreen chord must reach its window");
    f.a.fullscreen(false);
    f.pump_for(80);

    let (surface, role) =
        f.b.layer("window-menu-key-modal", Layer::Overlay, 0xff884422);
    role.set_keyboard_interactivity(KeyboardInteractivity::Exclusive);
    surface.commit();
    f.b.pump();
    f.pump_for(80);
    assert_eq!(f.b.state.keyboard_focus.as_ref(), Some(&surface));
    chord(&f, "human", None);
    f.pump_for(60);
    assert_eq!(spaces(&f.b), 2, "modal layer must get the chord");
    role.destroy();
    surface.destroy();
    f.b.pump();

    let locker = f.b.lock_session();
    let locked = f.bus.request(
        COMP,
        "comp.input.key",
        json!({"seat":"human","key":"space","modifiers":["alt"]}),
    );
    assert_ne!(
        locked["rc"], 0,
        "input command must remain blocked while locked"
    );
    locker.unlock_and_destroy();
    f.b.pump();
    f.pump_for(60);
    let events = f.bus.call("headless-observer", "observer.menu", json!({}));
    assert_eq!(events["events"], json!([]));

    f.focus("a", true);
    let key = |f: &Fixture, key: &str, action: &str| {
        f.bus.call(
            COMP,
            "comp.input.key",
            json!({"seat":"human","key":key,"action":action}),
        );
    };
    for (name, action) in [
        ("Super_L", "press"),
        ("Shift_L", "press"),
        ("m", "press"),
        ("Shift_L", "release"),
        ("Super_L", "release"),
    ] {
        key(&f, name, action);
    }
    chord(&f, "human", None);
    let deadline = Instant::now() + Duration::from_secs(2);
    loop {
        let events = f.bus.call("headless-observer", "observer.menu", json!({}));
        if let Some(event) = events["events"].get(0) {
            assert_eq!(event["body"]["id"], window["id"]);
            assert_eq!(event["body"]["open"], true);
            break;
        }
        assert!(
            Instant::now() < deadline,
            "ordinary chord did not open the menu"
        );
        f.pump_for(15);
    }
    let letters = |p: &Pattern| p.state.key_codes.iter().filter(|code| **code == 50).count();
    key(&f, "m", "release");
    key(&f, "Escape", "tap");
    f.pump_for(80);
    assert_eq!(letters(&f.a), 0, "the shortcut's key is not the client's");
    key(&f, "m", "tap");
    f.pump_for(60);
    assert_eq!(
        letters(&f.a),
        2,
        "a plain key gets its press and its release"
    );
    // The chord also closes a menu that it did not open.
    f.bus.call(COMP, "comp.window.menu", window.clone());
    chord(&f, "human", None);
    f.pump_for(60);
    let events = f.bus.call("headless-observer", "observer.menu", json!({}))["events"].clone();
    let opens: Vec<_> = events
        .as_array()
        .unwrap()
        .iter()
        .map(|event| event["body"]["open"].clone())
        .collect();
    assert_eq!(opens, [true, false, true, false], "{events}");
    assert_eq!(f.human_pointer()["keyboard_focus"]["id"], window["id"]);
    drop(_observer);
    drop(f);

    let mut f = Fixture::start(
        "window-menu-layout-switch",
        Some((false, 0, "titlebar")),
        "1280x720",
        1.0,
        false,
        Some(json!({"keyboard":{"source":"Manual","layouts":["us","de"],"switch":"AltSpace"}})),
    );
    let _observer = f.bus.observe();
    assert_eq!(f.a.state.keyboard_group, 0);
    chord(&f, "human", None);
    f.pump_for(60);
    assert_eq!(f.a.state.keyboard_group, 1);
    assert_eq!(spaces(&f.a), 2);
    let events = f.bus.call("headless-observer", "observer.menu", json!({}));
    assert_eq!(events["events"], json!([]));
}

#[test]
#[ignore = "CBC render-node proof; requires built viud, viu, mix and mixd"]
fn window_menu_csd_click_admission_and_dismissal() {
    if skip_or_reexec("window_menu_csd_click_admission_and_dismissal") {
        return;
    }
    let mut f = Fixture::new("window-menu", false, 0, "titlebar");
    Fixture::set(
        &f.bus,
        json!({
            "window.menu_side":"left",
            "shell.panels.left.enabled":true,
            "shell.panels.left.autohide":true,
            "shell.panels.left.mode":"overlay"
        }),
    );
    let _observer = f.bus.observe();
    let (mut shell, log) = window_menu_shell(&mut f);
    f.bus.call(
        "shell",
        "shell.scene.load",
        json!({"source":include_str!("../../../../../../share/scenes/launcher/scene.mix"),"output":"headless-0"}),
    );
    let assert_launcher_hidden = |f: &Fixture| {
        let left = f.bus.call(
            "shell",
            "shell.props.get",
            json!({"output":"headless-0","path":"panels.left"}),
        );
        assert!(
            left["pages"]
                .as_array()
                .unwrap()
                .iter()
                .any(|page| page == "scene-launcher"),
            "launcher is missing from the fixture: {left}"
        );
        assert_eq!(left["visible"], false, "{left}");
    };
    assert_launcher_hidden(&f);
    let (_calc, row) = f.calculator();
    let window = target(&row);
    let call = |f: &Fixture, command, args| f.bus.call(COMP, command, args);
    let menu = |f: &Fixture| f.bus.call("headless-observer", "observer.menu", json!({}));
    let events = |f: &Fixture| menu(f)["events"].as_array().unwrap().clone();
    let await_events = |f: &mut Fixture, count: usize| {
        let deadline = Instant::now() + Duration::from_secs(5);
        loop {
            let events = events(f);
            if events.len() >= count {
                assert_eq!(events.len(), count, "{events:?}");
                return events[count - 1].clone();
            }
            assert!(
                Instant::now() < deadline,
                "waiting for event {count}: {events:?}\n{}",
                std::fs::read_to_string(&log).unwrap(),
            );
            f.pump_for(20);
        }
    };
    let mut place = window.clone();
    place["x"] = json!(800);
    place["y"] = json!(100);
    call(&f, "comp.window.place", place);
    call(&f, "comp.workspaces.set_count", json!({"count": 3}));
    f.pump_for(700);
    let form = f.bus.call("calc", "calc.ui.titlebar.form", json!({}));
    let height = form["bands"][""].as_f64().unwrap();
    assert!(height > 0.0, "{form}");
    let launcher_reveals = menu(&f)["launcher_reveals"].clone();
    let open = |f: &mut Fixture, count: usize, shell: &mut TitlebarApp| {
        call(
            f,
            "comp.input.pointer.move",
            json!({"seat":"human","window":window,"x":16,"y":height * 0.5}),
        );
        f.pump_for(40);
        assert_eq!(f.human_pointer()["pointer_focus"]["id"], row["id"]);
        f.button("human", "press");
        f.pump_for(50);
        assert_eq!(events(f).len(), 2 * count - 2, "menu opens on release");
        f.button("human", "release");
        let event = await_events(f, 2 * count - 1);
        assert_eq!(event["service"], COMP);
        assert_eq!(event["origin"], "local");
        assert_eq!(event["body"]["open"], true);
        assert_launcher_hidden(f);
        assert_eq!(event["body"]["id"], window["id"]);
        assert_eq!(event["body"]["generation"], window["generation"]);
        assert_eq!(event["body"]["workspaces"].as_array().unwrap().len(), 3);
        assert_eq!(event["body"]["current_workspace"], 1);
        let deadline = Instant::now() + Duration::from_secs(5);
        loop {
            let shell_log = std::fs::read_to_string(&log).unwrap();
            if shell_log.matches("VIU_WINDOW_MENU_OPEN_PAINT_MS=").count() == count {
                break;
            }
            assert_eq!(shell.0.try_wait().unwrap(), None, "{shell_log}");
            assert!(
                Instant::now() < deadline,
                "shell never painted: {shell_log}"
            );
            f.pump_for(20);
        }
    };

    for (index, reason) in ["escape", "outside", "focus", "lower", "maximise"]
        .into_iter()
        .enumerate()
    {
        open(&mut f, index + 1, &mut shell);
        match reason {
            "escape" => {
                call(
                    &f,
                    "comp.input.key",
                    json!({"seat":"human","key":"Escape","action":"press"}),
                );
            }
            "outside" => {
                // Use output coordinates because the overlay owns pointer input.
                call(
                    &f,
                    "comp.input.pointer.move",
                    json!({"seat":"human","output":"headless-0","x":1100,"y":450}),
                );
                f.click("human");
                assert_eq!(f.human_pointer()["keyboard_focus"]["id"], row["id"]);
            }
            "focus" => f.focus("b", false),
            "lower" => {
                call(&f, "comp.window.lower", window.clone());
            }
            "maximise" => {
                call(&f, "comp.window.maximize", window.clone());
            }
            _ => unreachable!(),
        }
        let event = await_events(&mut f, 2 * index + 2);
        assert_eq!(event["body"]["open"], false, "{reason}: {event}");
        assert_eq!(event["body"]["id"], window["id"], "{reason}: {event}");
        assert_launcher_hidden(&f);
        if reason == "escape" {
            // Leave the first Escape release undelivered. A fresh press with
            // the menu closed must still reach this client.
            f.focus("b", false);
            let keys = f.b.state.keys;
            call(
                &f,
                "comp.input.key",
                json!({"seat":"human","key":"Escape","action":"tap"}),
            );
            f.pump_for(50);
            assert_eq!(f.b.state.keys, keys + 2);
        }
    }
    call(
        &f,
        "comp.window.send_to_workspace",
        json!({"id":window["id"],"generation":window["generation"],"index":3}),
    );
    let workspace = call(
        &f,
        "comp.props.get",
        json!({"path":format!("windows.s{}.workspace", window["id"])}),
    );
    assert_eq!(workspace, 3);
    assert_launcher_hidden(&f);
    assert_eq!(
        menu(&f)["launcher_reveals"],
        launcher_reveals,
        "window actions must not reveal the launcher"
    );
}

#[test]
#[ignore = "CBC render-node proof; requires built viud, mix and mixd"]
fn window_lower_title_press_and_command_agree_in_both_stacks() {
    if skip_or_reexec("window_lower_title_press_and_command_agree_in_both_stacks") {
        return;
    }
    let mut f = Fixture::new("window-lower", false, 0, "titlebar");
    let _titlebar = f.declare_titlebar();
    let mut c = Pattern::sized(
        UnixStream::connect(f.process.root.join("wayland-headless-test")).unwrap(),
        "dev.mix.focusc",
        (300, 220),
        false,
    );
    c.pump();
    f.pump_for(100);
    f.place("c", 800, 100);
    f.focus("a", true);
    let row = f.row("a");
    let b = f.row("b");
    let c = f.row("c");
    let assert_order = |f: &Fixture, ids: [&Value; 3]| {
        for order in f.stack_orders() {
            let normal: Vec<_> = order
                .as_array()
                .unwrap()
                .iter()
                .filter(|id| **id == row["id"] || **id == b["id"] || **id == c["id"])
                .collect();
            assert_eq!(normal, ids, "full stack: {order}");
        }
    };
    assert_order(&f, [&row["id"], &c["id"], &b["id"]]);
    f.motion("human", "a", 140, 12);
    assert_eq!(f.human_pointer()["pointer_focus"]["id"], row["id"]);
    f.bus.call(
        COMP,
        "comp.input.pointer.button",
        json!({"seat":"human","button":"right","action":"press"}),
    );
    assert_order(&f, [&c["id"], &b["id"], &row["id"]]);
    f.bus.call(
        COMP,
        "comp.input.pointer.button",
        json!({"seat":"human","button":"right","action":"release"}),
    );
    assert_order(&f, [&c["id"], &b["id"], &row["id"]]);
    f.focus("a", true);
    assert_order(&f, [&row["id"], &c["id"], &b["id"]]);
    f.bus.call(COMP, "comp.window.lower", target(&row));
    assert_order(&f, [&c["id"], &b["id"], &row["id"]]);
}

#[test]
#[ignore = "CBC render-node proof; requires built viud, mix and mixd"]
fn window_lower_refused_title_click_reaches_client() {
    if skip_or_reexec("window_lower_refused_title_click_reaches_client") {
        return;
    }
    let mut f = Fixture::new("window-lower-refused", false, 0, "titlebar");
    let _titlebar = f.declare_titlebar();
    f.bus
        .call(COMP, "comp.window.keep_above", target(&f.row("a")));
    f.motion("human", "a", 140, 12);
    let before = f.stack_orders();
    let buttons = f.a.state.pointer_buttons;
    right_button(&f, "press");
    f.pump_for(20);
    assert_eq!(f.a.state.pointer_buttons, buttons + 1);
    right_button(&f, "release");
    f.pump_for(20);
    assert_eq!(f.a.state.pointer_buttons, buttons + 2);
    assert_eq!(f.stack_orders(), before);
}

#[test]
#[ignore = "CBC render-node proof; requires built viud, mix and mixd"]
fn window_lower_title_press_on_bottom_window_is_swallowed() {
    if skip_or_reexec("window_lower_title_press_on_bottom_window_is_swallowed") {
        return;
    }
    let mut f = Fixture::new("window-lower-bottom", false, 0, "titlebar");
    let _titlebar = f.declare_titlebar();
    f.place("a", 100, 100);
    f.place("b", 500, 100);
    f.focus("b", true);
    f.pump_for(20);
    let a = f.row("a");
    f.motion("human", "a", 140, 12);
    assert_eq!(f.human_pointer()["pointer_focus"]["id"], a["id"]);
    let before = f.stack_orders();
    let buttons = f.a.state.pointer_buttons;
    // `a` is already at the back: the lower gesture is a no-op, but it must
    // still be swallowed, not delivered and not turned into a raise.
    right_button(&f, "press");
    f.pump_for(20);
    right_button(&f, "release");
    f.pump_for(20);
    assert_eq!(f.a.state.pointer_buttons, buttons);
    assert_eq!(f.stack_orders(), before);
}

fn right_button(f: &Fixture, action: &str) {
    f.bus.call(
        COMP,
        "comp.input.pointer.button",
        json!({"seat":"human","button":"right","action":action}),
    );
}

#[test]
#[ignore = "CBC render-node proof; requires built viud, mix and mixd"]
fn window_menu_unmapped_popup_times_out_and_target_destruction_closes() {
    if skip_or_reexec("window_menu_unmapped_popup_times_out_and_target_destruction_closes") {
        return;
    }
    let mut f = Fixture::new("window-menu-unmapped", false, 0, "titlebar");
    let _observer = f.bus.observe();
    let a = f.row("a");
    let b = f.row("b");
    let await_events = |f: &mut Fixture, expected: &[(bool, &Value)]| {
        let deadline = Instant::now() + Duration::from_secs(5);
        loop {
            let state = f.bus.call("headless-observer", "observer.menu", json!({}));
            let events = state["events"].as_array().unwrap();
            if events.len() >= expected.len() {
                let actual: Vec<_> = events
                    .iter()
                    .map(|e| (e["body"]["open"].as_bool().unwrap(), &e["body"]["id"]))
                    .collect();
                assert_eq!(actual, expected);
                break;
            }
            assert!(
                Instant::now() < deadline,
                "waiting for menu events: {state}"
            );
            f.pump_for(20);
        }
    };
    f.bus.call(COMP, "comp.window.menu", target(&a));
    await_events(&mut f, &[(true, &a["id"]), (false, &a["id"])]);
    let keys = f.a.state.keys;
    f.bus.call(
        COMP,
        "comp.input.key",
        json!({"seat":"human","key":"Escape","action":"tap"}),
    );
    f.pump_for(50);
    assert_eq!(f.a.state.keys, keys + 2);

    f.bus.call(COMP, "comp.window.menu", target(&b));
    f.b.destroy_window();
    await_events(
        &mut f,
        &[
            (true, &a["id"]),
            (false, &a["id"]),
            (true, &b["id"]),
            (false, &b["id"]),
        ],
    );
}

fn xwayland_fixture(
    label: &str,
) -> (
    Fixture,
    smithay::reexports::x11rb::rust_connection::RustConnection,
    usize,
) {
    let mut f = Fixture::start(
        label,
        Some((false, 0, "titlebar")),
        "1280x720",
        1.0,
        true,
        None,
    );
    Fixture::set(&f.bus, json!({"window.decorations":"auto"}));
    let deadline = Instant::now() + Duration::from_secs(10);
    let display = loop {
        let state = f
            .bus
            .call(COMP, "comp.props.get", json!({"path":"xwayland"}));
        if let Some(display) = state["display"].as_str() {
            break display.to_owned();
        }
        assert!(Instant::now() < deadline, "Xwayland did not start: {state}");
        f.pump_for(20);
    };
    let (conn, screen) = smithay::reexports::x11rb::connect(Some(&display)).unwrap();
    (f, conn, screen)
}

#[test]
#[ignore = "CBC render-node proof; requires Xwayland and built viud, mix and mixd"]
fn window_menu_key_hands_off_xwayland_focus() {
    use smithay::reexports::x11rb::{
        self,
        connection::Connection,
        protocol::{
            Event,
            xproto::{AtomEnum, ConnectionExt, CreateWindowAux, EventMask, PropMode, WindowClass},
        },
        wrapper::ConnectionExt as _,
    };
    if skip_or_reexec("window_menu_key_hands_off_xwayland_focus") {
        return;
    }
    let (mut f, conn, screen) = xwayland_fixture("window-menu-x11");
    let root = conn.setup().roots[screen].root;
    let wid = conn.generate_id().unwrap();
    let mask = EventMask::KEY_PRESS | EventMask::KEY_RELEASE;
    conn.create_window(
        x11rb::COPY_DEPTH_FROM_PARENT,
        wid,
        root,
        0,
        0,
        260,
        180,
        0,
        WindowClass::INPUT_OUTPUT,
        0,
        &CreateWindowAux::new().event_mask(mask),
    )
    .unwrap()
    .check()
    .unwrap();
    conn.change_property8(
        PropMode::REPLACE,
        wid,
        AtomEnum::WM_CLASS,
        AtomEnum::STRING,
        b"menu\0MenuFocus\0",
    )
    .unwrap()
    .check()
    .unwrap();
    conn.map_window(wid).unwrap().check().unwrap();
    let deadline = Instant::now() + Duration::from_secs(2);
    let window = loop {
        if let Some(row) = f.app_row("MenuFocus") {
            break target(&row);
        }
        assert!(Instant::now() < deadline, "Xwayland client did not map");
        f.pump_for(15);
    };
    let _observer = f.bus.observe();
    f.bus.call(COMP, "comp.window.focus", window.clone());
    let key = |f: &Fixture, key, modifiers| {
        f.bus.call(
            COMP,
            "comp.input.key",
            json!({"seat":"human","key":key,"modifiers":modifiers}),
        );
    };
    let wait_focus = |f: &mut Fixture, wanted| {
        let deadline = Instant::now() + Duration::from_secs(2);
        while (conn.get_input_focus().unwrap().reply().unwrap().focus == wid) != wanted {
            assert!(
                Instant::now() < deadline,
                "Xwayland window focus expected {wanted}"
            );
            f.pump_for(15);
        }
    };
    wait_focus(&mut f, true);
    key(&f, "space", vec!["alt"]);
    wait_focus(&mut f, false);
    key(&f, "Escape", vec![]);
    wait_focus(&mut f, true);
    // Xwayland gets the keys on its Wayland socket and answers this client on
    // another, so wait for the last key instead of asking once.
    let pressed_until = |f: &mut Fixture, last: u8| {
        let deadline = Instant::now() + Duration::from_secs(2);
        let mut presses = Vec::new();
        while presses.last() != Some(&last) {
            assert!(
                Instant::now() < deadline,
                "key {last} did not arrive: {presses:?}"
            );
            f.pump_for(15);
            while let Some(event) = conn.poll_for_event().unwrap() {
                match event {
                    Event::KeyPress(event) => presses.push(event.detail),
                    Event::KeyRelease(event) => {
                        assert_ne!(event.detail, 65, "Space release leaked")
                    }
                    _ => {}
                }
            }
        }
        presses
    };
    key(&f, "a", vec![]);
    let presses = pressed_until(&mut f, 38);
    // The change of the focus takes the window manager's X11 socket. When it is
    // served before the press of Alt (64), no window is there to get that press.
    assert!(matches!(presses[..], [38] | [64, 38]), "{presses:?}");
    // With the focus at rest nothing overtakes a modifier.
    key(&f, "b", vec!["ctrl"]);
    assert_eq!(pressed_until(&mut f, 56), [37, 56]);
}

#[test]
#[ignore = "CBC render-node proof; requires Xwayland and built viud, mix and mixd"]
fn window_lower_x11_title_press_reconciles_ewmh_stack() {
    use smithay::reexports::x11rb::{
        self,
        connection::Connection,
        protocol::xproto::{AtomEnum, ConnectionExt, CreateWindowAux, PropMode, WindowClass},
        wrapper::ConnectionExt as _,
    };
    if skip_or_reexec("window_lower_x11_title_press_reconciles_ewmh_stack") {
        return;
    }
    let (mut f, conn, screen) = xwayland_fixture("window-lower-x11");
    let root = conn.setup().roots[screen].root;
    let stacking = conn
        .intern_atom(false, b"_NET_CLIENT_LIST_STACKING")
        .unwrap()
        .reply()
        .unwrap()
        .atom;
    let x_stack = || {
        conn.get_property(false, root, stacking, AtomEnum::WINDOW, 0, 32)
            .unwrap()
            .reply()
            .unwrap()
            .value32()
            .unwrap()
            .collect::<Vec<_>>()
    };
    let mut map = |name: &str, class: &[u8], x: i32| {
        let xid = conn.generate_id().unwrap();
        conn.create_window(
            x11rb::COPY_DEPTH_FROM_PARENT,
            xid,
            root,
            0,
            0,
            260,
            180,
            0,
            WindowClass::INPUT_OUTPUT,
            0,
            &CreateWindowAux::new().background_pixel(0x336699),
        )
        .unwrap()
        .check()
        .unwrap();
        conn.change_property8(
            PropMode::REPLACE,
            xid,
            AtomEnum::WM_CLASS,
            AtomEnum::STRING,
            class,
        )
        .unwrap()
        .check()
        .unwrap();
        conn.map_window(xid).unwrap().check().unwrap();
        let deadline = Instant::now() + Duration::from_secs(5);
        let row = loop {
            if let Some(row) = f.app_row(name) {
                break row;
            }
            assert!(Instant::now() < deadline, "X11 window did not map: {name}");
            f.pump_for(20);
        };
        let mut args = target(&row);
        args["x"] = json!(x);
        args["y"] = json!(380);
        f.bus.call(COMP, "comp.window.place", args);
        (xid, row)
    };
    let (a, row) = map("FocusLowerA", b"a\0FocusLowerA\0", 120);
    let (b, peer) = map("FocusLowerB", b"b\0FocusLowerB\0", 720);
    let wait_stack = |f: &mut Fixture, expected: [u32; 2]| {
        let deadline = Instant::now() + Duration::from_secs(5);
        loop {
            let actual = x_stack();
            if actual == expected {
                break;
            }
            assert!(
                Instant::now() < deadline,
                "EWMH stack {actual:?}, expected {expected:?}"
            );
            f.pump_for(20);
        }
    };
    let move_pointer = |f: &Fixture, x, y| {
        f.bus.call(
            COMP,
            "comp.input.pointer.move",
            json!({"seat":"human","output":"headless-0","x":x,"y":y}),
        );
    };

    for title_click in [true, false] {
        move_pointer(&f, 1100.0, 640.0);
        f.bus.call(COMP, "comp.window.raise", target(&row));
        f.bus.call(COMP, "comp.window.raise", target(&peer));
        wait_stack(&mut f, [a, b]);
        let truth = f.bus.call(COMP, "viud.truth", json!({}));
        let titlebar = &truth["chrome"]["windows"][row["id"].to_string()]["titlebar"];
        let x = titlebar[0].as_f64().unwrap() + titlebar[2].as_f64().unwrap() / 2.0;
        let y = titlebar[1].as_f64().unwrap();
        let h = titlebar[3].as_f64().unwrap();
        move_pointer(&f, x, y + h + 30.0);
        wait_stack(&mut f, [b, a]);
        move_pointer(&f, x, y + h / 2.0);

        // A passes the Wayland windows on its way to the bottom. The
        // desired X11 order is unchanged, but pointer entry raised A in X11.
        if title_click {
            right_button(&f, "press");
            right_button(&f, "release");
        } else {
            let reply = f.bus.call(COMP, "comp.window.lower", target(&row));
            assert_eq!(reply["lowered"], true);
        }
        for order in f.stack_orders() {
            assert_eq!(order.as_array().unwrap().last(), Some(&row["id"]));
        }
        wait_stack(&mut f, [a, b]);
    }
}
