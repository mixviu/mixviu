// SPDX-License-Identifier: MIT OR Apache-2.0
//! Read-only desktop profile follower on one owned Mix worker, sharing the
//! application's native Bus identity. Hints coalesce; idle has no timer.
use crate::runtime::{BackendFactory, Program, Runtime, Wake};
use serde_json::{Value, json};
use std::{
    collections::BTreeMap,
    path::PathBuf,
    time::{Duration, Instant},
};

pub struct Session {
    worker: Runtime,
    pending: Option<u64>,
    dirty: bool,
    hints: BTreeMap<String, Value>,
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
        Self::embedded_with_keys(app, instance, &[], wake, backend)
    }
    pub fn embedded_with_keys(
        app: &str,
        instance: &str,
        settings_keys: &[String],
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
            settings_keys,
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
            &[],
            wake,
            backend,
        )
    }
    fn start(
        path: PathBuf,
        source: String,
        app: &str,
        instance: &str,
        settings_keys: &[String],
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
        let shared_keys: Vec<_> = settings::registry::keys()
            .iter()
            .filter(|def| {
                !def.is_live() && !def.path.contains('<') && settings::topics::in_look(def.path)
            })
            .map(|def| def.path)
            .collect();
        let pending = worker
            .event(
                "session.start".into(),
                json!({
                    "instance":instance,"app":app,"shared_keys":shared_keys,
                    "app_scope":settings::registry::scoped_id(app).then_some(app),
                    "settings_keys":settings_keys,"topic_prefixes":settings::topics::PREFIXES,
                }),
            )
            .map_err(|e| format!("{e:?}"))?;
        Ok(Self {
            worker,
            pending: Some(pending),
            dirty: false,
            hints: BTreeMap::new(),
            retry: None,
            snapshot: json!({}),
            error: String::new(),
            retain_appearance_on_loss: false,
        })
    }
    pub fn hint(&mut self, topic: &str, body: &Value) {
        if let Some(prefix) = topic.strip_prefix("settingsd.desktop.keys.default.") {
            self.hints.insert(
                prefix.into(),
                json!({"prefix":prefix,"incarnation":body["incarnation"],"changed_at":body["changed_at"]}),
            );
            return;
        }
        if topic == "bus.connected"
            || topic == "theme.changed"
            || topic == "settingsd.desktop.look.default"
            || (topic == "noded.props.changed"
                && (body["path"].is_null() || body["path"] == "services.registered"))
        {
            self.dirty = true;
        }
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
            self.dirty = true;
        }
        if self.pending.is_none() && (self.dirty || !self.hints.is_empty()) {
            let args = json!({"force":self.dirty,"hints":self.hints.values().collect::<Vec<_>>()});
            match self.worker.event("session.read".into(), args) {
                Ok(seq) => {
                    self.pending = Some(seq);
                    self.dirty = false;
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
                let keys: Option<Vec<String>> =
                    serde_json::from_value(request["keys"].clone()).unwrap();
                let prefix = request["prefix"].as_str();
                assert!(keys.is_some() ^ prefix.is_some());
                let values = settings::topics::view_values(&self.values, prefix, keys.as_deref())
                    .unwrap_or_else(|errors| panic!("{request}: {errors:?}"));
                Ok((
                    0,
                    crate::runtime::from_json(json!({
                        "binding":request["binding"],"incarnation":"test","revision":"1","values":values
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
        for (app, key, value) in [
            ("term", "terminal.scrollback.lines", json!(2000)),
            ("ced", "ced.editor.light", json!(true)),
            ("email", "email.reader.font.size", json!(24)),
            ("dopus", "appearance.mono_size", json!(16)),
        ] {
            let path = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
                .join("../../apps")
                .join(app);
            let manifest = crate::bundle::Bundle::load(&path, &[]).unwrap().manifest;
            let mut declared = manifest.settings_keys;
            if app == "email" {
                // Exercise an overlapping declared prefix through today's singular-prefix API.
                declared.push("email.reader.".into());
            }
            let requests = Arc::new(Mutex::new(Vec::new()));
            let (tx, wakes) = mpsc::channel();
            let wake: Wake = Arc::new(move || {
                let _ = tx.send(());
            });
            let recorded = requests.clone();
            let values = settings::registry::Values::from([
                (key.into(), value.clone()),
                ("appearance.mode".into(), json!("light")),
                (format!("keymaps.{app}.view.test"), json!(["Ctrl+Y"])),
            ]);
            let mut session = Session::embedded_with_keys(
                app,
                "default",
                &declared,
                wake,
                Box::new(move || {
                    Rc::new(SettingsFixture {
                        requests: recorded,
                        values,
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
                assert!(session.error.is_empty(), "{}", session.error);
            };
            settle(&mut session);
            assert_eq!(session.snapshot["state"]["values"][key], value);
            assert_eq!(session.snapshot["appearance"]["mode"], "light");
            assert_eq!(session.snapshot["keymap"]["view.test"], json!(["Ctrl+Y"]));
            assert!(
                session.snapshot["state"]["values"]
                    .get("wallpaper.fit")
                    .is_none()
            );
            let count = requests.lock().unwrap().len();
            assert_eq!(count, if app == "email" { 4 } else { 3 });
            session.hint(
                "settingsd.desktop.keys.default.appearance",
                &json!({"incarnation":"test","changed_at":"1"}),
            );
            session.hint("settingsd.desktop.keys.default.wallpaper", &json!({}));
            settle(&mut session);
            assert_eq!(requests.lock().unwrap().len(), count);
            session.hint("settingsd.desktop.keys.default.appearance", &json!({}));
            settle(&mut session);
            assert_eq!(requests.lock().unwrap().len(), 2 * count);
        }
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
