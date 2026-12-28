// SPDX-License-Identifier: MIT OR Apache-2.0
//! App-authored launch data. No application names or reducers live here.
use serde::Deserialize;
use std::path::{Component, Path, PathBuf};

#[derive(Clone, Debug, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Manifest {
    pub behaviour: String,
    /// Optional authored launch policy, evaluated before creating native owners.
    pub startup: Option<String>,
    pub service: String,
    pub title: String,
    pub help: Option<String>,
    pub service_pattern: Option<String>,
    pub size: [f32; 2],
    pub fullscreen: bool,
    pub commands: Vec<String>,
    pub command_descriptors: Vec<bus::CommandDescriptor>,
    pub tick_ms: Option<u64>,
    pub surface: String,
    pub frame: Option<String>,
    pub follow_settings: bool,
    /// Extra stored settings read by the session follower.
    #[serde(deserialize_with = "settings_selection")]
    pub settings: SettingsSelection,
    pub macros: bool,
    pub native_drive: bool,
    pub native_selection: bool,
    pub max_string_bytes: Option<usize>,
    pub app_id: Option<String>,
    pub drive: Option<String>,
    pub url: Option<String>,
    pub job_limit: usize,
    pub command_metadata: Vec<serde_json::Value>,
    /// Keep HELP dispatch in Mix when the bundle supplies its own handler.
    pub owner_help: bool,
    /// Ordinary Bus reply deadline; retained replies keep their own lifetime.
    pub reply_timeout_secs: u64,
    /// Keep the last authority-owned window choices while settingsd is absent.
    pub retain_window_on_loss: bool,
    /// Background surfaces can keep accepted appearance on authority loss;
    /// ordinary gold windows fall back to their file theme.
    pub retain_appearance_on_loss: bool,
    /// App-authored compatibility surface; native facilities append descriptors.
    pub bus_surface: Option<serde_json::Value>,
    pub log_filter: Option<String>,
    /// Compatibility refusals for application commands with non-object arguments.
    pub argument_error: Option<String>,
    pub argument_error_overrides: std::collections::BTreeMap<String, String>,
    pub native_ui: bool,
    pub native_macros: bool,
    /// Draw the shared macro popup even when the scene owns native input.
    /// Leave false when the scene supplies its own macro-window/menu control.
    pub host_macro_popup: bool,
    /// Let the bundle implement its declared macro workflows.
    pub macro_workflow: bool,
    pub native_debug: bool,
    /// Preserve applications whose gold HELP puts UI before debug commands.
    pub native_debug_after_ui: bool,
    pub activation: Option<String>,
    /// The app's open command, taking `{paths: [absolute path...]}`. When set
    /// (and the bundle has no `launch` program of its own), viu owns the
    /// standard command line `APP [--] [FILE...]`: it makes each FILE
    /// absolute against the caller's directory (`~` expands), sends `open`
    /// and then `activation` to a running instance, or delivers `open` to a
    /// new instance as soon as it is on the Bus.
    pub open: Option<String>,
    /// Discovery replies are owned by the authored behaviour instead of the SDK.
    pub authored_discovery: bool,
    pub window_app_id: Option<String>,
    pub command_namespace: Option<String>,
    pub text_replies: bool,
    pub preserve_request_body: bool,
    pub unknown_reply: Option<serde_json::Value>,
    pub unknown_handler: Option<String>,
    /// Retry a refused initial registration once as service-PID.
    pub registration_pid_fallback: bool,
    pub unknown_command: Option<String>,
    pub notice_command: Option<String>,
    pub launch: Option<String>,
    pub argument_error_exit: u8,
    pub app: Option<String>,
    pub bus_url: Option<String>,
    pub bus: bool,
    pub bus_metadata_v2: bool,
    pub require_bus: bool,
    pub forward_output: bool,
    pub allow_native_overrides: bool,
    pub launch_variants: std::collections::BTreeMap<String, String>,
    pub saved_version: Option<u32>,
    pub launch_model: bool,
    /// Close after a successful native quit reply when the bundle opts in.
    pub quit_reply_closes: bool,
}
#[derive(Clone, Debug, Default, Deserialize, serde::Serialize)]
#[serde(default, deny_unknown_fields)]
pub struct SettingsSelection {
    /// Use the scoped delta follower for both shared and declared settings.
    #[serde(skip_serializing)]
    pub scoped: bool,
    pub keys: Vec<String>,
    pub prefixes: Vec<String>,
    #[serde(skip)]
    pub(crate) registry_error: Option<String>,
}

pub(crate) fn under_prefix(path: &str, prefix: &str) -> bool {
    path == prefix
        || path
            .strip_prefix(prefix)
            .is_some_and(|tail| tail.starts_with('.'))
}

impl SettingsSelection {
    pub(crate) fn covers(&self, key: &str) -> bool {
        self.keys.iter().any(|path| path == key)
            || self.prefixes.iter().any(|prefix| under_prefix(key, prefix))
    }

    pub(crate) fn overlaps(&self, topic: &str) -> bool {
        self.covers(topic)
            || self
                .keys
                .iter()
                .chain(&self.prefixes)
                .any(|path| under_prefix(path, topic))
    }

    pub(crate) fn normalise(&mut self) {
        self.prefixes.sort_unstable();
        self.prefixes.dedup();
        let prefixes = self.prefixes.clone();
        self.prefixes.retain(|prefix| {
            !prefixes
                .iter()
                .any(|parent| prefix != parent && under_prefix(prefix, parent))
        });
        self.keys.sort_unstable();
        self.keys.dedup();
        self.keys
            .retain(|key| !self.prefixes.iter().any(|prefix| under_prefix(key, prefix)));
    }
}

fn settings_selection<'de, D: serde::Deserializer<'de>>(
    deserializer: D,
) -> Result<SettingsSelection, D::Error> {
    use serde::de::Error;
    use settings::{registry, topics};

    let value = serde_json::Value::deserialize(deserializer)?;
    let mut selection: SettingsSelection =
        serde_json::from_value(value.clone()).map_err(|error| {
            D::Error::custom(format!("invalid settings declaration {value}: {error}"))
        })?;
    if selection.keys.is_empty() && selection.prefixes.is_empty() {
        return Err(D::Error::custom(
            "settings needs at least one key or prefix",
        ));
    }
    for (field, paths) in [("keys", &selection.keys), ("prefixes", &selection.prefixes)] {
        if paths.len() > 64 {
            return Err(D::Error::custom(format!(
                "settings.{field} exceeds 64 entries"
            )));
        }
        for path in paths {
            let invalid =
                |why: &str| D::Error::custom(format!("settings.{field} entry {path:?}: {why}"));
            if path.len() > 256 || path.split('.').any(|part| !registry::scoped_id(part)) {
                return Err(invalid("expected a dotted path of at most 256 bytes"));
            }
            if field == "keys" {
                if registry::lookup(path).is_ok_and(|matched| matched.def.is_live()) {
                    return Err(invalid("live keys have their own owner"));
                }
            } else if registry::is_prefix(path) {
                topics::view_values(&Default::default(), Some(path), None, None)
                    .map_err(|errors| invalid(&errors[0].code))?;
            }
        }
    }
    let mut unknown = Vec::new();
    selection.keys.retain(|path| {
        let known = registry::lookup(path).is_ok();
        if !known {
            unknown.push(format!("key {path}"));
        }
        known
    });
    selection.prefixes.retain(|path| {
        let known = registry::is_prefix(path);
        if !known {
            unknown.push(format!("prefix {path}"));
        }
        known
    });
    if !unknown.is_empty() {
        selection.registry_error = Some(format!(
            "Settings declaration unknown to this viu: {}",
            unknown.join(", ")
        ));
    }
    selection.normalise();
    Ok(selection)
}

impl Default for Manifest {
    fn default() -> Self {
        Self {
            behaviour: "app.mix".into(),
            startup: None,
            service: "viu-app".into(),
            title: "Viu".into(),
            help: None,
            service_pattern: None,
            size: [800.0, 600.0],
            fullscreen: false,
            commands: vec![],
            command_descriptors: vec![],
            tick_ms: None,
            surface: "window".into(),
            frame: None,
            follow_settings: false,
            settings: SettingsSelection::default(),
            macros: false,
            native_drive: false,
            native_selection: false,
            max_string_bytes: None,
            app_id: None,
            drive: None,
            url: None,
            job_limit: 4,
            command_metadata: vec![],
            owner_help: false,
            reply_timeout_secs: 180,
            retain_window_on_loss: true,
            retain_appearance_on_loss: false,
            bus_surface: None,
            log_filter: None,
            argument_error: None,
            argument_error_overrides: Default::default(),
            native_ui: false,
            native_macros: false,
            host_macro_popup: false,
            macro_workflow: false,
            native_debug: false,
            native_debug_after_ui: false,
            activation: None,
            open: None,
            authored_discovery: false,
            bus_metadata_v2: false,
            window_app_id: None,
            command_namespace: None,
            text_replies: false,
            preserve_request_body: false,
            unknown_reply: None,
            unknown_handler: None,
            registration_pid_fallback: false,
            unknown_command: None,
            notice_command: None,
            launch: None,
            argument_error_exit: 2,
            app: None,
            bus_url: None,
            bus: true,
            require_bus: false,
            forward_output: false,
            allow_native_overrides: true,
            launch_variants: Default::default(),
            saved_version: None,
            launch_model: false,
            quit_reply_closes: false,
        }
    }
}
impl Manifest {
    pub fn app(&self) -> &str {
        self.app
            .as_deref()
            .or(self.drive.as_deref())
            .unwrap_or(&self.service)
    }
    pub fn bus_url(&self) -> String {
        self.bus_url
            .clone()
            .or_else(|| self.url.clone())
            .unwrap_or_else(bus::client_helpers::resolve_noded_url)
    }
}
pub struct Bundle {
    pub root: PathBuf,
    pub manifest: Manifest,
    pub scene: String,
    pub program: crate::runtime::Program,
    pub launch: serde_json::Value,
    pub launch_plan: serde_json::Value,
    pub startup: Option<crate::runtime::Program>,
    #[cfg(feature = "test-support")]
    pub broker_options: Option<bus::native_client::UnixConnectOptions>,
}
impl Bundle {
    pub fn load(root: &Path, args: &[String]) -> Result<Self, String> {
        #[derive(Default, Deserialize)]
        #[serde(default, deny_unknown_fields)]
        struct Options {
            service: Option<String>,
            surface: Option<String>,
            url: Option<String>,
        }
        let (options, args) = if args.first().is_some_and(|s| s == "--host-options") {
            let options: Options =
                serde_json::from_str(args.get(1).ok_or("host options require JSON")?)
                    .map_err(|e| e.to_string())?;
            (options, &args[2..])
        } else {
            (Options::default(), args)
        };
        let root = root.canonicalize().map_err(|e| e.to_string())?;
        let path = root.join("contract.json");
        let mut manifest: Manifest = if path.exists() {
            let value: serde_json::Value =
                serde_json::from_str(&std::fs::read_to_string(path).map_err(|e| e.to_string())?)
                    .map_err(|e| e.to_string())?;
            serde_json::from_value(
                value
                    .get("host")
                    .cloned()
                    .unwrap_or_else(|| serde_json::json!({})),
            )
            .map_err(|e| e.to_string())?
        } else {
            Manifest::default()
        };
        if let Some(variant) = args.iter().find_map(|a| manifest.launch_variants.get(a)) {
            let path = root
                .join(variant)
                .canonicalize()
                .map_err(|e| e.to_string())?;
            if !path.starts_with(&root) {
                return Err("launch variant escapes bundle".into());
            }
            let value: serde_json::Value =
                serde_json::from_str(&std::fs::read_to_string(path).map_err(|e| e.to_string())?)
                    .map_err(|e| e.to_string())?;
            manifest = serde_json::from_value(value["host"].clone()).map_err(|e| e.to_string())?;
        }
        if let Some(error) = &manifest.settings.registry_error {
            tracing::warn!(app = manifest.app(), %error, "Settings declaration entries dropped");
        }
        manifest.app = Some(manifest.app().to_owned());
        if let Some(service) = options.service {
            manifest.service = service;
        }
        if let Some(surface) = options.surface {
            manifest.surface = surface;
        }
        if let Some(url) = options.url {
            manifest.url = Some(url);
        }
        if !manifest
            .size
            .iter()
            .all(|n| n.is_finite() && (64.0..=8192.0).contains(n))
            || manifest.service.is_empty()
            || manifest.service.len() > 64
            || !manifest
                .service
                .bytes()
                .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
            || manifest.commands.len() > 256
            || manifest
                .log_filter
                .as_ref()
                .is_some_and(|filter| filter.len() > 4096)
            || manifest.argument_error_overrides.len() > 256
            || manifest
                .argument_error
                .iter()
                .chain(manifest.argument_error_overrides.values())
                .any(|code| {
                    code.is_empty()
                        || code.len() > 64
                        || !code
                            .bytes()
                            .all(|b| b.is_ascii_uppercase() || b.is_ascii_digit() || b == b'_')
                })
            || manifest.command_descriptors.len() > 256
            || manifest.command_descriptors.iter().any(|d| {
                !manifest.commands.contains(&d.name)
                    || d.description.len() > 8192
                    || d.args.len() > 64
            })
            || manifest
                .max_string_bytes
                .is_some_and(|n| !(1_048_576..=32 * 1024 * 1024).contains(&n))
            || !(1..=16).contains(&manifest.job_limit)
            || manifest.app_id.as_ref().is_some_and(|id| {
                id.is_empty()
                    || id.len() > 128
                    || !id
                        .bytes()
                        .all(|b| b.is_ascii_alphanumeric() || b".-_".contains(&b))
            })
            || manifest.command_metadata.len() > 256
            || !(1..=180).contains(&manifest.reply_timeout_secs)
            || manifest.command_metadata.iter().any(|entry| {
                entry["name"]
                    .as_str()
                    .is_none_or(|name| name.is_empty() || name.len() > 128)
                    || !entry["description"].is_string()
                    || !entry["read_only"].is_boolean()
            })
            || !["window", "background", "headless", "osd"].contains(&manifest.surface.as_str())
            || manifest
                .notice_command
                .as_ref()
                .is_some_and(|s| s.is_empty() || s.len() > 128)
            || manifest
                .frame
                .as_deref()
                .is_some_and(|frame| frame != "gold" || manifest.surface == "background")
            || manifest
                .tick_ms
                .is_some_and(|n| !(100..=3_600_000).contains(&n))
        {
            return Err("invalid host size, service, commands or timer budget".into());
        }
        if let Some(surface) = &manifest.bus_surface
            && (!surface.is_object()
                || surface["commands"].as_array().is_none_or(|a| {
                    a.len() > 128
                        || a.iter().any(|c| {
                            c["name"]
                                .as_str()
                                .is_none_or(|s| s.is_empty() || s.len() > 128)
                                || !c["description"].is_string()
                                || !c["read_only"].is_boolean()
                        })
                }))
        {
            return Err("invalid app Bus surface".into());
        }
        let relative = Path::new(&manifest.behaviour);
        if relative
            .components()
            .any(|c| !matches!(c, Component::Normal(_)))
        {
            return Err("behaviour must be bundle-relative".into());
        }
        let path = root
            .join(relative)
            .canonicalize()
            .map_err(|e| e.to_string())?;
        if !path.starts_with(&root) {
            return Err("behaviour escapes bundle".into());
        }
        // JSON is valid Mix data except null (arguments are strings only).
        // All of it goes on the file's own first line, so that the lines an
        // error names are the file's.
        let args_source = format!(
            "$app_args = json_parse({}); ",
            serde_json::to_string(&serde_json::to_string(args).unwrap())
                .unwrap()
                .replace("${", "\\${"),
        );
        let source = format!(
            "{args_source}$app_startup = json_parse(\"{{}}\"); {}",
            std::fs::read_to_string(&path).map_err(|e| e.to_string())?
        );
        let startup = manifest
            .startup
            .as_ref()
            .map(|name| {
                let relative = Path::new(name);
                if relative
                    .components()
                    .any(|c| !matches!(c, Component::Normal(_)))
                {
                    return Err("startup must be bundle-relative".to_owned());
                }
                let path = root
                    .join(relative)
                    .canonicalize()
                    .map_err(|e| e.to_string())?;
                if !path.starts_with(&root) {
                    return Err("startup escapes bundle".into());
                }
                Ok(crate::runtime::Program {
                    source: format!(
                        "{args_source}{}",
                        std::fs::read_to_string(&path).map_err(|e| e.to_string())?
                    ),
                    path,
                    scene: manifest.service.clone(),
                    citizen: manifest.service.clone(),
                })
            })
            .transpose()?;
        let scene = std::fs::read_to_string(root.join("scene.mix")).map_err(|e| e.to_string())?;
        let program = crate::runtime::Program {
            path,
            source,
            scene: manifest.service.clone(),
            citizen: manifest.service.clone(),
        };
        Ok(Self {
            #[cfg(feature = "test-support")]
            broker_options: None,
            root,
            manifest,
            scene,
            program,
            launch: serde_json::json!({}),
            launch_plan: serde_json::json!({}),
            startup,
        })
    }
    pub(crate) fn startup_context(&mut self, value: &serde_json::Value) {
        self.program.source = self.program.source.replacen(
            "$app_startup = json_parse(\"{}\")",
            &format!(
                "$app_startup = json_parse({})",
                serde_json::to_string(&value.to_string())
                    .unwrap()
                    .replace("${", "\\${")
            ),
            1,
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn bundles_refuse_escape_and_invalid_host_data() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("app.mix"), "print($app_args)").unwrap();
        std::fs::write(dir.path().join("scene.mix"), "scene").unwrap();
        assert!(
            Bundle::load(dir.path(), &["a\"b".into()])
                .unwrap()
                .program
                .source
                .starts_with("$app_args = json_parse(")
        );
        for host in [
            serde_json::json!({"behaviour":"../app.mix"}),
            serde_json::json!({"startup":"../startup.mix"}),
            serde_json::json!({"tick_ms":1}),
            serde_json::json!({"size":[0,100]}),
            serde_json::json!({"reply_timeout_secs":0}),
            serde_json::json!({"reply_timeout_secs":181}),
            serde_json::json!({"settings":null}),
            serde_json::json!({"settings":{}}),
            serde_json::json!({"settings":{"keys":"email.accounts"}}),
            serde_json::json!({"settings":{"keys":[42]}}),
            serde_json::json!({"settings":{"keys":[""]}}),
            serde_json::json!({"settings":{"keys":["system.hostname"]}}),
            serde_json::json!({"settings":{"keys":vec!["email.accounts"; 65]}}),
            serde_json::json!({"settings":{"prefixes":["terminal.*"]}}),
            serde_json::json!({"settings":{"prefixes":["."]}}),
            serde_json::json!({"settings":{"prefixes":["email.reader."]}}),
            serde_json::json!({"settings":{"prefixes":["system"]}}),
        ] {
            std::fs::write(
                dir.path().join("contract.json"),
                serde_json::json!({"host":host}).to_string(),
            )
            .unwrap();
            assert!(Bundle::load(dir.path(), &[]).is_err(), "{host}");
        }
    }

    #[test]
    fn manifest_validates_and_normalises_settings_in_launch_variants() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("scene.mix"), "{}").unwrap();
        std::fs::write(dir.path().join("app.mix"), "").unwrap();
        std::fs::write(
            dir.path().join("contract.json"),
            r#"{"host":{"launch_variants":{"--variant":"variant.json"}}}"#,
        )
        .unwrap();
        let variant = dir.path().join("variant.json");
        let args = ["--variant".into()];
        std::fs::write(
            &variant,
            r#"{"host":{"settings":{"keys":["terminal.unknown","terminal.padding"],"prefixes":["email.nope","email.reader"]}}}"#,
        )
        .unwrap();
        let selection = Bundle::load(dir.path(), &args).unwrap().manifest.settings;
        assert_eq!(selection.keys, ["terminal.padding"]);
        assert_eq!(selection.prefixes, ["email.reader"]);
        let error = selection.registry_error.unwrap();
        assert!(error.contains("terminal.unknown") && error.contains("email.nope"));
        std::fs::write(&variant, r#"{"host":{"settings":{"prefixes":["email."]}}}"#).unwrap();
        assert!(Bundle::load(dir.path(), &args).is_err());
        std::fs::write(
            &variant,
            r#"{"host":{"settings":{"keys":["terminal.padding","terminal.padding","email.accounts"],"prefixes":["email.reader","email"]}}}"#,
        ).unwrap();
        let selection = Bundle::load(dir.path(), &args).unwrap().manifest.settings;
        assert_eq!(selection.keys, ["terminal.padding"]);
        assert_eq!(selection.prefixes, ["email"]);
        let default = Bundle::load(dir.path(), &[]).unwrap().manifest.settings;
        assert!(default.keys.is_empty() && default.prefixes.is_empty());
    }
}
