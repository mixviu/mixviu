// SPDX-License-Identifier: MIT OR Apache-2.0
//! Read-only desktop profile follower on one owned Mix worker, sharing the
//! application's native Bus identity. Hints coalesce; idle has no timer.
use crate::bundle::SettingsSelection;
use crate::runtime::{BackendFactory, Program, Runtime, Wake};
use serde_json::{Value, json};
use std::{
    collections::{BTreeMap, BTreeSet},
    path::PathBuf,
    time::{Duration, Instant},
};

pub struct Session {
    worker: Runtime,
    pending: Option<u64>,
    causes: BTreeSet<&'static str>,
    hints: BTreeMap<String, Value>,
    selector: SettingsSelection,
    retry: Option<Instant>,
    pub snapshot: Value,
    pub error: String,
    retain_appearance_on_loss: bool,
}
fn appearance_snapshot(mut snapshot: Value, retain: bool) -> Value {
    if !retain && let Some(state) = snapshot["state"].as_object_mut() {
        state.remove("accepted_values");
    }
    snapshot
}

fn shared_selection(app: &str) -> SettingsSelection {
    // Server-expanded namespaces cover Look (including native menu and frame
    // rendering), the shared text pane, and this app's overrides and bindings.
    let mut prefixes = [
        "appearance",
        "state",
        "window",
        "menu",
        "accessibility",
        "tune",
    ]
    .map(str::to_owned)
    .to_vec();
    if settings::registry::scoped_id(app) {
        prefixes.extend([format!("apps.{app}"), format!("keymaps.{app}")]);
    }
    SettingsSelection {
        keys: Vec::new(),
        prefixes,
    }
}

impl Session {
    pub fn with_appearance_retention(mut self, retain: bool) -> Self {
        self.retain_appearance_on_loss = retain;
        self
    }
    pub fn embedded(
        app: &str,
        instance: &str,
        wake: Wake,
        backend: BackendFactory,
    ) -> Result<Self, String> {
        Self::embedded_with_settings(app, instance, &SettingsSelection::default(), wake, backend)
    }
    pub fn embedded_with_settings(
        app: &str,
        instance: &str,
        declared: &SettingsSelection,
        wake: Wake,
        backend: BackendFactory,
    ) -> Result<Self, String> {
        let source = format!(
            "{}\n{}",
            include_str!("../mix/session.mix"),
            include_str!("../mix/session-runtime.mix")
                .replace("$session=require(\"session.mix\")", "")
                .replace("$session.session_", "session_")
        );
        Self::start(
            PathBuf::from("viu-session.mix"),
            source,
            app,
            instance,
            declared,
            wake,
            backend,
        )
    }
    pub fn new(
        path: PathBuf,
        app: &str,
        instance: &str,
        wake: Wake,
        backend: BackendFactory,
    ) -> Result<Self, String> {
        Self::start(
            path,
            include_str!("../mix/session-runtime.mix").into(),
            app,
            instance,
            &SettingsSelection::default(),
            wake,
            backend,
        )
    }
    fn start(
        path: PathBuf,
        source: String,
        app: &str,
        instance: &str,
        declared: &SettingsSelection,
        wake: Wake,
        backend: BackendFactory,
    ) -> Result<Self, String> {
        let mut worker = Runtime::new(2, wake, Some(backend));
        worker
            .load(Program {
                path,
                source,
                scene: "session".into(),
                citizen: app.into(),
            })
            .map_err(|e| format!("{e:?}"))?;
        let shared = shared_selection(app);
        let mut declared = declared.clone();
        declared.keys.retain(|key| !shared.covers(key));
        declared.prefixes.retain(|prefix| !shared.covers(prefix));
        let mut selector = declared.clone();
        selector.prefixes.extend(shared.prefixes.iter().cloned());
        selector.normalise();
        let topics: Vec<_> = settings::topics::PREFIXES
            .iter()
            .filter(|prefix| selector.overlaps(prefix))
            .map(|prefix| settings::topics::keys_topic("default", prefix))
            .chain(["noded.props.changed".into()])
            .collect();
        let pending = worker
            .event(
                "session.start".into(),
                json!({
                    "instance":instance,"app":app,"shared":shared,
                    "declared":declared,"selector":selector,"topics":topics,
                }),
            )
            .map_err(|e| format!("{e:?}"))?;
        Ok(Self {
            worker,
            pending: Some(pending),
            causes: BTreeSet::new(),
            hints: BTreeMap::new(),
            selector,
            retry: None,
            snapshot: json!({}),
            error: String::new(),
            retain_appearance_on_loss: false,
        })
    }
    pub fn hint(&mut self, topic: &str, body: &Value) {
        if let Some(prefix) = topic.strip_prefix("settingsd.desktop.keys.default.") {
            if self.selector.overlaps(prefix) {
                self.hints.insert(
                    prefix.into(),
                    json!({"incarnation":body["incarnation"],"changed_at":body["changed_at"]}),
                );
            }
            return;
        }
        let settings_registered = |value: &Value| {
            value
                .as_array()
                .is_some_and(|services| services.iter().any(|service| service == "settingsd"))
        };
        match topic {
            // The native bridge's first connection already unblocks the
            // bootstrap subscriptions. Only a later generation forces a read.
            "bus.connected" if body["generation"].is_number() => self.causes.insert("reconnect"),
            "bus.connected" => self.causes.insert("initial_connection"),
            "theme.changed" => self.causes.insert("theme"),
            "noded.props.changed"
                if body["path"] == "services.registered"
                    && settings_registered(&body["old"]) != settings_registered(&body["new"]) =>
            {
                self.causes.insert("availability")
            }
            _ => false,
        };
    }
    pub fn poll(&mut self) -> Option<Value> {
        let mut changed = None;
        for result in self.worker.drain() {
            if self.pending != Some(result.sequence) {
                continue;
            }
            self.pending = None;
            if let Some(error) = result.error {
                self.error = error;
            }
            if let Some(snapshot) = result.model {
                let snapshot = appearance_snapshot(snapshot, self.retain_appearance_on_loss);
                self.error = snapshot["state"]["error"].as_str().unwrap_or("").into();
                self.retry = snapshot["state"]["retry"]
                    .as_f64()
                    .map(|s| Instant::now() + Duration::from_secs_f64(s.clamp(0.0, 30.0)));
                if snapshot["state"]["changed"] == true {
                    changed = Some(snapshot.clone());
                }
                self.snapshot = snapshot;
            }
        }
        if self.retry.is_some_and(|at| at <= Instant::now()) {
            self.retry = None;
            self.causes.insert("retry");
        }
        if self.pending.is_none() && (!self.causes.is_empty() || !self.hints.is_empty()) {
            let args = json!({"causes":self.causes,"hints":self.hints});
            match self.worker.event("session.read".into(), args) {
                Ok(seq) => {
                    self.pending = Some(seq);
                    self.causes.clear();
                    self.hints.clear();
                }
                Err(error) => self.error = format!("{error:?}"),
            }
        }
        changed
    }
    pub fn deadline(&self) -> Option<Instant> {
        self.retry
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use mix::{
        BusHandler, MixResult,
        evaluator::{BusFuture, IncomingEvent},
        value::Value as MixValue,
    };
    use std::{
        rc::Rc,
        sync::{Arc, Mutex, mpsc},
    };

    struct SettingsFixture {
        requests: Arc<Mutex<Vec<Value>>>,
        values: settings::registry::Values,
        refused: Option<&'static str>,
    }

    impl BusHandler for SettingsFixture {
        fn send<'a>(
            &'a self,
            target: &'a str,
            command: &'a str,
            body: &'a MixValue,
        ) -> BusFuture<'a, MixResult<(i32, MixValue)>> {
            Box::pin(async move {
                assert_eq!((target, command), ("settingsd", "settings.get"));
                let payload = crate::runtime::to_json(body)?;
                let request = payload.get("body").unwrap_or(&payload);
                self.requests.lock().unwrap().push(request.clone());
                let selection: SettingsSelection = serde_json::from_value(json!({
                    "keys":request["keys"], "prefixes":request["prefixes"]
                }))
                .unwrap();
                assert!(request.get("prefix").is_none());
                assert_eq!(request["view"], "values");
                if let Some(path) = self.refused.filter(|path| selection.covers(path)) {
                    return Ok((
                        10,
                        crate::runtime::from_json(json!({
                            "status":"validation_failed", "diagnostics":[{"path":path}]
                        }))?,
                    ));
                }
                let values = settings::topics::view_values(
                    &self.values,
                    None,
                    Some(&selection.keys),
                    Some(&selection.prefixes),
                )
                .unwrap_or_else(|errors| panic!("{request}: {errors:?}"));
                Ok((
                    0,
                    crate::runtime::from_json(json!({
                        "binding":request["binding"],"incarnation":"test","revision":"9007199254740993","values":values
                    }))?,
                ))
            })
        }

        fn emit<'a>(
            &'a self,
            _: &'a str,
            _: &'a str,
            _: &'a MixValue,
        ) -> BusFuture<'a, MixResult<()>> {
            Box::pin(async { Ok(()) })
        }

        fn port_exists<'a>(&'a self, _: &'a str) -> BusFuture<'a, MixResult<bool>> {
            Box::pin(async { Ok(true) })
        }

        fn next_incoming<'a>(&'a self) -> BusFuture<'a, Option<IncomingEvent>> {
            Box::pin(async { None })
        }

        fn subscribe_topic<'a>(&'a self, _: &'a str) -> BusFuture<'a, MixResult<()>> {
            Box::pin(async { Ok(()) })
        }
    }

    #[test]
    fn bundle_sessions_read_only_shared_and_declared_settings() {
        for (app, key, value, refused) in [
            ("term", "terminal.scrollback.lines", json!(2000), None),
            ("ced", "ced.editor.light", json!(true), None),
            ("email", "email.reader.font.size", json!(24), None),
            ("dopus", "appearance.mono_size", json!(16), None),
            ("prefs", "appearance.mono_size", json!(16), None),
            (
                "term",
                "terminal.scrollback.lines",
                json!(2000),
                Some("terminal.scrollback.lines"),
            ),
        ] {
            let path = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
                .join("../../apps")
                .join(app);
            let manifest = crate::bundle::Bundle::load(&path, &[]).unwrap().manifest;
            let declared = manifest.settings;
            let requests = Arc::new(Mutex::new(Vec::new()));
            let (tx, wakes) = mpsc::channel();
            let wake: Wake = Arc::new(move || {
                let _ = tx.send(());
            });
            let recorded = requests.clone();
            let values = settings::registry::Values::from([
                (key.into(), value.clone()),
                ("appearance.mode".into(), json!("light")),
                ("menu.narrow_form".into(), json!("bar")),
                ("terminal.env.term".into(), json!("vt100")),
                ("apps.other.mode".into(), json!("dark")),
                ("keymaps.other.view.test".into(), json!(["Ctrl+N"])),
                (format!("keymaps.{app}.view.test"), json!(["Ctrl+Y"])),
            ]);
            let mut session = Session::embedded_with_settings(
                app,
                "default",
                &declared,
                wake,
                Box::new(move || {
                    Rc::new(SettingsFixture {
                        requests: recorded,
                        values,
                        refused,
                    })
                }),
            )
            .unwrap();
            let settle = |session: &mut Session| {
                session.poll();
                while session.pending.is_some() {
                    wakes.recv_timeout(Duration::from_secs(5)).unwrap();
                    session.poll();
                }
                assert!(session.deadline().is_none());
            };
            session.hint("bus.connected", &json!({"service":app}));
            settle(&mut session);
            let snapshot = &session.snapshot["state"]["values"];
            if let Some(refused) = refused {
                assert!(snapshot.get(key).is_none());
                assert!(session.error.contains(refused), "{}", session.error);
            } else {
                assert_eq!(snapshot[key], value);
                assert!(session.error.is_empty(), "{}", session.error);
                if app == "term" {
                    assert_eq!(snapshot["terminal.env.term"], "vt100");
                }
            }
            let native = <settings::view::Look as settings::view::View>::of(
                &serde_json::from_value(snapshot.clone()).unwrap(),
            );
            assert_eq!(native.narrow_form, "bar");
            assert!(snapshot.get("apps.other.mode").is_none());
            assert!(snapshot.get("keymaps.other.view.test").is_none());
            assert_eq!(session.snapshot["appearance"]["mode"], "light");
            assert_eq!(session.snapshot["keymap"]["view.test"], json!(["Ctrl+Y"]));
            assert!(
                session.snapshot["state"]["values"]
                    .get("wallpaper.fit")
                    .is_none()
            );
            let count = requests.lock().unwrap().len();
            assert_eq!(count, if refused.is_some() { 2 } else { 1 });
            session.hint(
                "settingsd.desktop.keys.default.appearance",
                &json!({"incarnation":"test","changed_at":"9007199254740993"}),
            );
            session.hint("settingsd.desktop.keys.default.wallpaper", &json!({}));
            settle(&mut session);
            assert_eq!(requests.lock().unwrap().len(), count);
            session.hint(
                "noded.props.changed",
                &json!({
                    "path":"services.registered", "old":["settingsd"], "new":["settingsd","other"]
                }),
            );
            settle(&mut session);
            assert_eq!(requests.lock().unwrap().len(), count);
            session.hint("settingsd.desktop.keys.default.keymaps", &json!({}));
            session.hint(
                "settingsd.desktop.keys.default.appearance",
                &json!({"incarnation":"test","changed_at":"9007199254740993"}),
            );
            settle(&mut session);
            assert_eq!(requests.lock().unwrap().len(), 2 * count);
            session.hint("bus.connected", &json!({"service":app,"generation":2}));
            settle(&mut session);
            assert_eq!(requests.lock().unwrap().len(), 3 * count);
        }
    }

    fn uncovered_settings<'a>(
        source: &'a str,
        selector: &'a SettingsSelection,
        literals: &'a regex::Regex,
    ) -> impl Iterator<Item = &'a str> {
        literals.captures_iter(source).filter_map(|capture| {
            let path = capture.get(1)?.as_str();
            settings::registry::lookup(path)
                .is_ok_and(|matched| !matched.def.is_live() && !selector.covers(path))
                .then_some(path)
        })
    }

    #[test]
    fn settings_declarations_cover_bundle_mix_literals() {
        let root = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../apps");
        let literals =
            regex::Regex::new(r#"["']([a-zA-Z0-9_-]+(?:\.[a-zA-Z0-9_-]+)+)["']"#).unwrap();
        let mut missing = Vec::new();
        for app in std::fs::read_dir(root).unwrap() {
            let root = app.unwrap().path();
            if !root.join("contract.json").is_file() || !root.join("scene.mix").is_file() {
                continue;
            }
            let manifest = crate::bundle::Bundle::load(&root, &[]).unwrap().manifest;
            let app = manifest.app().to_owned();
            let mut selector = shared_selection(&app);
            selector.keys.extend(manifest.settings.keys);
            selector.prefixes.extend(manifest.settings.prefixes);
            let mut dirs = vec![root];
            while let Some(dir) = dirs.pop() {
                for entry in std::fs::read_dir(dir).unwrap() {
                    let path = entry.unwrap().path();
                    let name = path.file_name().unwrap().to_string_lossy();
                    if path.is_dir() && name != "tests" {
                        dirs.push(path);
                    } else if name.ends_with(".mix")
                        && !name.contains("-test")
                        && !name.starts_with("test-")
                    {
                        let source = std::fs::read_to_string(&path).unwrap();
                        // Prefs owns its full editor snapshot. Backdrop's
                        // wallpaper reducer consumes its separate settings job.
                        if app == "prefs" {
                            assert!(!source.contains("on viu.session"), "{}", path.display());
                            continue;
                        }
                        missing.extend(
                            uncovered_settings(&source, &selector, &literals)
                                .filter(|key| {
                                    !(app == "backdrop"
                                        && name == "core.mix"
                                        && key.starts_with("wallpaper."))
                                })
                                .map(|key| format!("{}: {key}", path.display())),
                        );
                    }
                }
            }
        }
        assert!(
            missing.is_empty(),
            "Declare these settings dependencies:\n{}",
            missing.join("\n")
        );
        assert_eq!(
            uncovered_settings(
                r#"$scroll = $values["terminal.scrollback.lines"]"#,
                &shared_selection("term"),
                &literals,
            )
            .collect::<Vec<_>>(),
            ["terminal.scrollback.lines"],
        );
    }

    #[test]
    fn authority_loss_preserves_background_appearance_but_restores_window_file_palette() {
        let file = toolkit::Theme::embedded();
        let mut snapshot = json!({"state":{"lost":false,"values":{
            "appearance.mode":"light","appearance.scheme":"mono",
            "appearance.font_size":18,"appearance.density":"compact"
        }}});
        let (accepted, ui) =
            crate::appearance::session_base(&snapshot, "fixture", &file, &Default::default())
                .unwrap();
        snapshot["state"]["accepted_values"] = snapshot["state"]["values"].clone();
        snapshot["state"]["values"] = json!({});
        snapshot["state"]["lost"] = json!(true);
        let window = appearance_snapshot(snapshot.clone(), false);
        let background = appearance_snapshot(snapshot, true);
        let (fallback, _) =
            crate::appearance::session_base(&window, "fixture", &file, &ui).unwrap();
        let (retained, _) =
            crate::appearance::session_base(&background, "fixture", &file, &ui).unwrap();
        let colours = |theme: &toolkit::Theme| {
            let ctx = egui::Context::default();
            crate::appearance::install_theme(&ctx, theme).unwrap();
            (
                ctx.global_style().visuals.panel_fill,
                ctx.global_style().visuals.dark_mode,
            )
        };
        assert_ne!(colours(&accepted), colours(&file));
        assert_eq!(colours(&fallback), colours(&file));
        assert_eq!(colours(&retained), colours(&accepted));
        assert_eq!(window["state"]["values"], json!({}));
        assert_eq!(background["state"]["values"], json!({}));
    }
}
