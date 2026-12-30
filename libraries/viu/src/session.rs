// SPDX-License-Identifier: MIT OR Apache-2.0
//! Read-only desktop profile follower on one owned Mix worker, sharing the
//! application's native Bus identity. Scoped subscriptions preserve event order.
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
    notices: Vec<Value>,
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
        scoped: false,
        keys: Vec::new(),
        prefixes,
        registry_error: None,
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
        let runtime = if declared.scoped {
            let scoped = include_str!("../../settings/mix/scoped.mix").replace(
                "require(\"default-profile.mix\")",
                &json!(settings::session::DEFAULT_PROFILE).to_string(),
            );
            include_str!("../mix/session-scoped.mix")
                .replace(
                    "$scoped=require(\"../../settings/mix/scoped.mix\")",
                    &scoped,
                )
                .replace("$scoped.", "")
        } else {
            include_str!("../mix/session-runtime.mix").into()
        };
        let source = format!(
            "{}\n{}",
            include_str!("../mix/session.mix"),
            runtime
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
        let mut shared = shared_selection(app);
        if declared.scoped {
            // Keep import markers explicit, including a never-seen (null) marker.
            shared.prefixes.retain(|prefix| prefix != "state");
            shared.prefixes.push("state.appearance".into());
        }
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
                    "registry_error":declared.registry_error,
                }),
            )
            .map_err(|e| format!("{e:?}"))?;
        Ok(Self {
            worker,
            pending: Some(pending),
            causes: BTreeSet::new(),
            hints: BTreeMap::new(),
            notices: Vec::new(),
            selector,
            retry: None,
            snapshot: json!({}),
            error: String::new(),
            retain_appearance_on_loss: false,
        })
    }
    pub(crate) fn notice(&mut self, notice: &crate::native_bus::Notice) {
        let topic = notice.command.as_str();
        if !self.selector.scoped {
            self.hint(topic, &notice.args);
            return;
        }
        if matches!(topic, "bus.connected" | "bus.disconnected") {
            self.notices.clear();
        } else if !matches!(topic, "bus.overflow" | "noded.props.changed")
            && !topic.starts_with(settings::topics::DELTA_TOPIC_PREFIX)
        {
            return;
        }
        // Buffer while the Mix worker is reading. A single repair covers
        // overflow, but keep the connection edge that establishes the scope.
        if self.notices.len() >= 64 {
            self.notices
                .retain(|n| n["command"] == "bus.connected" || n["command"] == "bus.disconnected");
            self.notices.push(json!({"command":"bus.overflow"}));
        }
        self.notices.push(json!({
            "command":topic,"args":notice.args,"headers":notice.headers
        }));
    }
    pub fn hint(&mut self, topic: &str, body: &Value) {
        if self.selector.scoped {
            if topic == "theme.changed" {
                self.causes.insert("theme");
            }
            return;
        }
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
            "bus.connected" if body["generation"].as_u64().is_some_and(|n| n > 1) => {
                self.causes.insert("reconnect")
            }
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
                let error = snapshot["state"]["error"].as_str().unwrap_or("");
                let error_changed = snapshot["state"]["error"] != self.snapshot["state"]["error"];
                if error_changed && !error.is_empty() {
                    let app = snapshot["state"]["app"].as_str().unwrap_or("");
                    tracing::warn!(app, %error, "Settings session");
                }
                self.error = error.into();
                self.retry = snapshot["state"]["retry"]
                    .as_f64()
                    .map(|s| Instant::now() + Duration::from_secs_f64(s.clamp(0.0, 30.0)));
                if snapshot["state"]["changed"] == true
                    || (error_changed && snapshot["state"]["revision"].is_string())
                {
                    changed = Some(snapshot.clone());
                }
                self.snapshot = snapshot;
            }
        }
        if self.retry.is_some_and(|at| at <= Instant::now()) {
            self.retry = None;
            self.causes.insert("retry");
        }
        if self.pending.is_none()
            && (!self.causes.is_empty() || !self.hints.is_empty() || !self.notices.is_empty())
        {
            let args = json!({"causes":self.causes,"hints":self.hints,"notices":self.notices});
            match self.worker.event("session.read".into(), args) {
                Ok(seq) => {
                    self.pending = Some(seq);
                    self.causes.clear();
                    self.hints.clear();
                    self.notices.clear();
                }
                Err(error) => self.error = format!("{error:?}"),
            }
        }
        changed
    }
    /// No settings are ever delivered, as while the Bus is out of reach.
    #[cfg(feature = "test-support")]
    pub(crate) fn withhold(&mut self) {
        // A reply that never comes: no answer matches it, and none is asked.
        self.pending = Some(u64::MAX);
        self.retry = None;
        self.snapshot = json!({});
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
        legacy: bool,
        transient: usize,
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
                let decoded = request.as_str().map(|s| serde_json::from_str(s).unwrap());
                let request = decoded.as_ref().unwrap_or(request);
                let attempt = {
                    let mut requests = self.requests.lock().unwrap();
                    requests.push(request.clone());
                    requests.len()
                };
                if attempt <= self.transient {
                    return Ok((20, MixValue::Nil));
                }
                let selection = request.get("prefixes").map(|prefixes| {
                    serde_json::from_value::<SettingsSelection>(json!({
                        "keys":request["keys"], "prefixes":prefixes
                    }))
                    .unwrap()
                });
                assert!(request.get("prefix").is_none());
                assert_eq!(request["view"], "values");
                if self.legacy && selection.is_some() {
                    return Ok((
                        10,
                        crate::runtime::from_json(json!({
                            "status":"validation_failed", "message":"unknown field `prefixes`"
                        }))?,
                    ));
                }
                if let Some(path) = self.refused.filter(|path| {
                    selection
                        .as_ref()
                        .is_some_and(|selector| selector.covers(path))
                }) {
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
                    selection.as_ref().map(|s| s.keys.as_slice()),
                    selection.as_ref().map(|s| s.prefixes.as_slice()),
                )
                .unwrap_or_else(|errors| panic!("{request}: {errors:?}"));
                Ok((
                    0,
                    crate::runtime::from_json(json!({
                        "status":"current","binding":request["binding"],"incarnation":"test","revision":"9007199254740993","values":values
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
        for (app, key, value, refused, legacy) in [
            (
                "term",
                "terminal.scrollback.lines",
                json!(2000),
                None,
                false,
            ),
            ("ced", "ced.editor.light", json!(true), None, false),
            ("email", "email.reader.font.size", json!(24), None, false),
            ("dopus", "appearance.mono_size", json!(16), None, false),
            ("prefs", "appearance.mono_size", json!(16), None, false),
            (
                "term",
                "terminal.scrollback.lines",
                json!(2000),
                Some("terminal.scrollback.lines"),
                false,
            ),
            ("term", "terminal.scrollback.lines", json!(2000), None, true),
            ("ced", "ced.editor.light", json!(true), None, true),
            ("email", "email.reader.font.size", json!(24), None, true),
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
                        legacy,
                        transient: 0,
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
            session.notice(&crate::native_bus::Notice {
                command: "bus.connected".into(),
                args: json!({"service":app,"generation":1}),
                headers: BTreeMap::new(),
                generation: 1,
            });
            settle(&mut session);
            let snapshot = &session.snapshot["state"]["values"];
            if declared.scoped && legacy {
                assert!(snapshot.is_null());
                assert_eq!(requests.lock().unwrap().len(), 1);
                continue;
            }
            if legacy {
                assert!(snapshot.get(key).is_none());
                assert!(requests.lock().unwrap()[1].get("prefixes").is_none());
                assert!(session.error.contains("settingsd is older than this viu"));
            } else if let Some(refused) = refused {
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
            assert_eq!(count, if legacy || refused.is_some() { 2 } else { 1 });
            if declared.scoped {
                let binding = &session.snapshot["state"]["binding"];
                let topic = settings::topics::delta_topic(binding["profile"].as_str().unwrap());
                session.notice(&crate::native_bus::Notice {
                    command: topic.clone(),
                    headers: BTreeMap::from([
                        ("topic".into(), topic),
                        ("broker_service".into(), "settingsd".into()),
                    ]),
                    args: json!({"schema":1,"binding":binding,"incarnation":"test",
                        "prev":"9007199254740993","revision":"9007199254740994",
                        "changed":{"ced.editor.light":false,"appearance.mode":"dark"}}),
                    generation: 1,
                });
                settle(&mut session);
                assert_eq!(session.snapshot["state"]["values"][key], false);
                assert_eq!(session.snapshot["appearance"]["mode"], "dark");
                assert_eq!(requests.lock().unwrap().len(), 1);
                continue;
            }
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

    #[test]
    fn transient_retries_settle_and_registry_error_survives_a_good_read() {
        let requests = Arc::new(Mutex::new(Vec::new()));
        let (tx, wakes) = mpsc::channel();
        let recorded = requests.clone();
        let declared = SettingsSelection {
            registry_error: Some(
                "Settings declaration unknown to this viu: key terminal.future".into(),
            ),
            ..Default::default()
        };
        for transient in [2, 3] {
            recorded.lock().unwrap().clear();
            let recorded = recorded.clone();
            let tx = tx.clone();
            let mut session = Session::embedded_with_settings(
                "term",
                "default",
                &declared,
                Arc::new(move || {
                    let _ = tx.send(());
                }),
                Box::new(move || {
                    Rc::new(SettingsFixture {
                        requests: recorded,
                        values: [("appearance.mode".into(), json!("light"))].into(),
                        refused: None,
                        legacy: false,
                        transient,
                    })
                }),
            )
            .unwrap();
            for delay in [0.25, 3.0] {
                let started = Instant::now();
                while session.pending.is_some() {
                    wakes.recv_timeout(Duration::from_secs(5)).unwrap();
                    session.poll();
                }
                let deadline = session.deadline().unwrap();
                assert!(deadline >= started + Duration::from_secs_f64(delay));
                session.retry = Some(Instant::now());
                session.poll();
            }
            while session.pending.is_some() {
                wakes.recv_timeout(Duration::from_secs(5)).unwrap();
                session.poll();
            }
            assert!(session.deadline().is_none());
            session.poll();
            assert_eq!(requests.lock().unwrap().len(), 3);
            assert!(session.error.contains("terminal.future"));
            if transient == 2 {
                assert_eq!(session.snapshot["appearance"]["mode"], "light");
                assert_eq!(session.error, declared.registry_error.as_deref().unwrap());
            } else {
                assert!(session.error.contains("Transient settings read failure"));
            }
        }
    }

    #[test]
    fn read_before_start_returns_without_publishing() {
        let (tx, wakes) = mpsc::channel();
        let mut runtime = Runtime::new(
            2,
            Arc::new(move || {
                let _ = tx.send(());
            }),
            None,
        );
        runtime
            .load(Program {
                path: PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("mix/session-runtime.mix"),
                source: include_str!("../mix/session-runtime.mix").into(),
                scene: "session".into(),
                citizen: "session-test".into(),
            })
            .unwrap();
        let seq = runtime
            .event(
                "session.read".into(),
                json!({"causes":["reconnect"],"hints":{}}),
            )
            .unwrap();
        loop {
            for done in runtime.drain() {
                if done.sequence == seq {
                    assert!(done.error.is_none(), "{:?}", done.error);
                    assert!(done.model.is_none());
                    return;
                }
            }
            wakes.recv_timeout(Duration::from_secs(5)).unwrap();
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

    fn uncovered_prefixes<'a>(
        source: &'a str,
        selector: &'a SettingsSelection,
        concatenations: &'a regex::Regex,
    ) -> impl Iterator<Item = &'a str> {
        concatenations.captures_iter(source).filter_map(|capture| {
            let literal = capture.get(1)?.as_str();
            let (prefix, _) = literal.rsplit_once('.')?;
            let domain = prefix.split('.').next()?;
            (settings::registry::is_prefix(domain)
                && !selector
                    .prefixes
                    .iter()
                    .any(|parent| crate::bundle::under_prefix(prefix, parent)))
            .then_some(literal)
        })
    }

    fn separately_owned(app: &str, file: &std::path::Path, key: &str) -> bool {
        app == "backdrop"
            && file == std::path::Path::new("core.mix")
            && key.starts_with("wallpaper.")
    }

    #[test]
    fn settings_declarations_cover_bundle_mix_paths() {
        let root = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../apps");
        let literals =
            regex::Regex::new(r#"["']([a-zA-Z0-9_-]+(?:\.[a-zA-Z0-9_-]+)+)["']"#).unwrap();
        let concatenations =
            regex::Regex::new(r#"["']([a-zA-Z0-9_-]+(?:\.[a-zA-Z0-9_-]*)+)["']\s*\.\."#).unwrap();
        let mut missing = Vec::new();
        for app in std::fs::read_dir(&root).unwrap() {
            let root = app.unwrap().path();
            if !root.join("contract.json").is_file() || !root.join("scene.mix").is_file() {
                continue;
            }
            use crate::bundle::Bundle;
            let base = Bundle::load(&root, &[]).unwrap().manifest;
            let mut launches = base
                .launch_variants
                .keys()
                .map(|arg| {
                    let manifest = Bundle::load(&root, std::slice::from_ref(arg))
                        .unwrap()
                        .manifest;
                    (arg.clone(), manifest)
                })
                .collect::<Vec<_>>();
            launches.push(("default".into(), base));
            let selectors = launches
                .into_iter()
                .map(|(launch, manifest)| {
                    let app = manifest.app().to_owned();
                    assert!(
                        manifest.settings.registry_error.is_none(),
                        "{app} ({launch}): {:?}",
                        manifest.settings.registry_error
                    );
                    let mut selector = shared_selection(&app);
                    selector.keys.extend(manifest.settings.keys);
                    selector.prefixes.extend(manifest.settings.prefixes);
                    (launch, app, selector)
                })
                .collect::<Vec<_>>();
            let mut dirs = vec![root.clone()];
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
                        for (launch, app, selector) in &selectors {
                            if app == "prefs" {
                                assert!(!source.contains("on viu.session"), "{}", path.display());
                                continue;
                            }
                            missing.extend(
                                uncovered_settings(&source, selector, &literals)
                                    .chain(uncovered_prefixes(&source, selector, &concatenations))
                                    .filter(|key| {
                                        !(root.ends_with("backdrop")
                                            && separately_owned(
                                                app,
                                                path.strip_prefix(&root).unwrap(),
                                                key,
                                            ))
                                    })
                                    .map(|key| format!("{} ({launch}): {key}", path.display())),
                            );
                        }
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
        let wire = std::fs::read_to_string(root.join("email/wire.mix")).unwrap();
        let mut narrowed = shared_selection("email");
        narrowed.keys.extend(
            uncovered_settings(&wire, &shared_selection("email"), &literals).map(str::to_owned),
        );
        narrowed.keys.push("email.reader.font.size".into());
        assert!(
            uncovered_settings(&wire, &narrowed, &literals)
                .next()
                .is_none()
        );
        assert!(
            uncovered_prefixes(&wire, &narrowed, &concatenations).any(|prefix| prefix == "email.")
        );
        assert!(separately_owned(
            "backdrop",
            "core.mix".as_ref(),
            "wallpaper.fit"
        ));
        assert!(!separately_owned(
            "backdrop",
            "nested/core.mix".as_ref(),
            "wallpaper.fit"
        ));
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
