// SPDX-License-Identifier: MIT OR Apache-2.0
//! Native launch controls shared by Mix application bundles.
use crate::bundle::Bundle;
use std::path::Path;

fn application_plan(bundle: &Bundle, args: &[String]) -> Result<serde_json::Value, String> {
    let Some(relative) = &bundle.manifest.launch else {
        return Ok(serde_json::json!({}));
    };
    let path = Path::new(relative);
    if path
        .components()
        .any(|p| !matches!(p, std::path::Component::Normal(_)))
    {
        return Err("launch program must be bundle-relative".into());
    }
    let path = bundle
        .root
        .join(path)
        .canonicalize()
        .map_err(|e| e.to_string())?;
    if !path.starts_with(&bundle.root) {
        return Err("launch program escapes bundle".into());
    }
    let result = std::rc::Rc::new(std::cell::RefCell::new(None));
    let output = result.clone();
    let mut eval = mix::evaluator::Evaluator::new();
    eval.set_entry_script(&path.to_string_lossy());
    eval.register(
        "viu_launch_plan",
        mix::sync_ext(move |args| {
            let [value] = args.as_slice() else {
                return Err(mix::MixError::RuntimeError {
                    msg: "launch plan requires one object".into(),
                    span: None,
                });
            };
            *output.borrow_mut() = Some(crate::runtime::to_json(value)?);
            Ok(mix::value::Value::Nil)
        }),
    );
    let quoted = |value: &serde_json::Value| {
        serde_json::to_string(&value.to_string())
            .unwrap()
            .replace("${", "\\${")
    };
    let source = format!(
        "$app_args=json_parse({}); {}",
        quoted(&serde_json::json!(args)),
        std::fs::read_to_string(&path).map_err(|e| e.to_string())?
    );
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .map_err(|e| e.to_string())?
        .block_on(async {
            eval.execute_script_source(&source)
                .await
                .map_err(|e| crate::runtime::in_file(e, &source, &path))?;
            // On its own, so that no error of the file ends up in this text.
            eval.execute_script_source("viu_launch_plan(plan($app_args))")
                .await
        })
        .map_err(|e| e.to_string())?;
    let plan = result
        .borrow_mut()
        .take()
        .ok_or("launch program did not supply a plan")?;
    if !plan.is_object()
        || plan.get("headless").is_some_and(|v| !v.is_boolean())
        || plan.get("activation").is_some_and(|v| {
            v.as_array().is_none_or(|a| {
                a.len() > 8
                    || a.iter().any(|op| {
                        op["command"]
                            .as_str()
                            .is_none_or(|s| s.is_empty() || s.len() > 128)
                            || !op["body"].is_object()
                    })
            })
        })
    {
        return Err("invalid application launch plan".into());
    }
    Ok(plan)
}

/// The standard `APP [--] [FILE...]` plan for a bundle that names an `open`
/// command. Paths are made absolute here, against the caller's directory,
/// because a running instance that receives them has its own.
fn open_plan(
    open: &str,
    activation: Option<&str>,
    args: &[String],
    cwd: &Path,
    home: &str,
) -> Result<serde_json::Value, String> {
    let mut paths = Vec::new();
    let mut only_paths = false;
    for arg in args {
        if !only_paths && arg == "--" {
            only_paths = true;
        } else if !only_paths && arg.starts_with("--") {
            return Err(format!("unknown option {arg} (usage: [--] [FILE...])"));
        } else {
            let path = if arg == "~" {
                home.to_owned()
            } else if let Some(rest) = arg.strip_prefix("~/") {
                format!("{}/{rest}", home.trim_end_matches('/'))
            } else {
                arg.clone()
            };
            paths.push(if path.starts_with('/') {
                path
            } else {
                cwd.join(&path).to_string_lossy().into_owned()
            });
        }
    }
    let mut operations = Vec::new();
    if !paths.is_empty() {
        operations.push(serde_json::json!({"command": open, "body": {"paths": paths}}));
    }
    if let Some(command) = activation {
        operations.push(serde_json::json!({"command": command, "body": {}}));
    }
    let mut plan = serde_json::json!({"paths": paths});
    if !operations.is_empty() {
        plan["activation"] = serde_json::json!(operations);
    }
    Ok(plan)
}

fn mix_json(value: &impl serde::Serialize) -> String {
    serde_json::to_string(&serde_json::to_string(value).unwrap())
        .unwrap()
        .replace("${", "\\${")
}

fn policy(bundle: &Bundle, args: &[String], comp: &str) -> Result<serde_json::Value, String> {
    if !bundle.manifest.launch_model {
        return application_plan(bundle, args);
    }
    let Some(relative) = bundle.manifest.launch.as_ref() else {
        return Ok(serde_json::json!({}));
    };
    let path = bundle
        .root
        .join(relative)
        .canonicalize()
        .map_err(|e| e.to_string())?;
    if !path.starts_with(&bundle.root) {
        return Err("launch policy escapes bundle".into());
    }
    let source = format!(
        "$app_args=json_parse({}); $app_launch=json_parse({}); {}",
        mix_json(&args),
        mix_json(&serde_json::json!({"comp": comp})),
        std::fs::read_to_string(&path).map_err(|e| e.to_string())?
    );
    let (tx, rx) = std::sync::mpsc::channel();
    let mut runtime = crate::runtime::Runtime::new(
        1,
        std::sync::Arc::new(move || {
            let _ = tx.send(());
        }),
        None,
    );
    runtime
        .load(crate::runtime::Program {
            path,
            source,
            scene: bundle.manifest.service.clone(),
            citizen: bundle.manifest.app().to_owned(),
        })
        .map_err(|e| format!("{e:?}"))?;
    rx.recv_timeout(std::time::Duration::from_secs(30))
        .map_err(|e| e.to_string())?;
    let completed = runtime
        .try_completion()
        .ok_or("launch policy did not complete")?;
    if let Some(error) = completed.error {
        return Err(error);
    }
    let plan = completed.model.ok_or("launch policy must publish a plan")?;
    if !plan.is_object()
        || plan["args"].as_array().is_none_or(|args| {
            args.len() > 256
                || args
                    .iter()
                    .any(|a| a.as_str().is_none_or(|s| s.len() > 8192))
        })
        || plan
            .get("stdout")
            .is_some_and(|v| v.as_str().is_none_or(|s| s.len() > 1_048_576))
        || ["headless", "exit"]
            .iter()
            .any(|key| plan.get(*key).is_some_and(|v| !v.is_boolean()))
        || plan.get("activation").is_some_and(|v| {
            v.as_array().is_none_or(|rows| {
                rows.len() > 4
                    || rows.iter().any(|row| {
                        row["command"]
                            .as_str()
                            .is_none_or(|s| s.is_empty() || s.len() > 128)
                            || !row["body"].is_object()
                    })
            })
        })
    {
        return Err("invalid bounded launch plan".into());
    }
    Ok(plan)
}

#[derive(Default, Debug, PartialEq)]
pub struct Options {
    pub title: Option<String>,
    pub app_id: Option<String>,
    pub service: Option<String>,
    pub comp: Option<String>,
    pub url: Option<String>,
    pub args: Vec<String>,
    pub separator: Option<usize>,
}
pub(crate) fn service_name(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= 64
        && value
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"-_.".contains(&b))
}
pub fn parse(args: &[String]) -> Result<Options, String> {
    let mut out = Options::default();
    let mut args = args.iter();
    while let Some(arg) = args.next() {
        if arg == "--" {
            out.separator = Some(out.args.len());
            out.args.extend(args.cloned());
            break;
        }
        if matches!(
            arg.as_str(),
            "--service" | "--comp" | "--noded-url" | "--title" | "--app-id"
        ) {
            let value = args
                .next()
                .filter(|v| !v.is_empty())
                .ok_or_else(|| format!("{arg} needs a value"))?
                .clone();
            if !matches!(arg.as_str(), "--noded-url" | "--title") && !service_name(&value) {
                return Err("invalid service name".into());
            }
            match arg.as_str() {
                "--title" => out.title = Some(value),
                "--app-id" => out.app_id = Some(value),
                "--service" => out.service = Some(value),
                "--comp" => out.comp = Some(value),
                _ => out.url = Some(value),
            }
        } else {
            out.args.push(arg.clone());
        }
    }
    Ok(out)
}
pub fn app_id(bundle: &Bundle) -> String {
    if let Some(app_id) = &bundle.manifest.app_id {
        return app_id.clone();
    }
    if let Some(app_id) = &bundle.manifest.window_app_id {
        return app_id.clone();
    }
    bundle
        .manifest
        .bus_surface
        .as_ref()
        .and_then(|s| s["app_id"].as_str())
        .map(str::to_owned)
        .unwrap_or_else(|| {
            format!(
                "mix.{}",
                if bundle.manifest.command_namespace.is_some() {
                    &bundle.manifest.service
                } else {
                    bundle.manifest.app()
                }
            )
        })
}
/// `viu` and the names under it. The topics of an app begin with its service
/// name, and the notices of its host begin with `viu.`
/// (`native_bus::is_own_notice`).
fn is_host_name(service: &str) -> bool {
    service == "viu" || service.starts_with("viu.")
}

/// What `MIX_VIU_SERVICE` says now: a launch policy or a startup program can
/// set it.
pub(crate) fn env_service() -> Option<String> {
    let env = std::env::var_os("MIX_VIU_SERVICE")?;
    Some(env.to_string_lossy().into_owned())
}

/// Refuses an app the service name of the host. `asked` is the name from the
/// manifest or `--service`, which the app is told as its own. `env` is
/// `MIX_VIU_SERVICE`, which wins over it where the endpoint starts, so both
/// count. `free` is a name that `--service` would take.
pub(crate) fn check_service(
    asked: &str,
    env: Option<&str>,
    free: Option<&str>,
) -> Result<(), String> {
    // The Bus trims a name, so one with a space at its end must not pass.
    if env.is_some_and(|env| !service_name(env)) {
        return Err("MIX_VIU_SERVICE is an invalid service name; change or unset it".into());
    }
    let (service, way) = if let Some(env) = env.filter(|env| is_host_name(env)) {
        (env, "change or unset MIX_VIU_SERVICE".to_owned())
    } else if !is_host_name(asked) {
        return Ok(());
    } else if let Some(free) = free {
        (asked, format!("choose another, such as --service {free}"))
    } else {
        (asked, "set another `service` in its manifest".to_owned())
    };
    Err(format!(
        "the service name {service} is kept for viu itself; {way}"
    ))
}

pub fn load(root: &Path, args: &[String]) -> Result<Bundle, String> {
    load_with_bundle_read(root, args, || {})
}

pub(crate) fn load_with_bundle_read(
    root: &Path,
    args: &[String],
    bundle_read: impl FnOnce(),
) -> Result<Bundle, String> {
    load_as(root, args, env_service, bundle_read)
}

/// `env` gives `MIX_VIU_SERVICE`, read after the launch policy has run.
fn load_as(
    root: &Path,
    args: &[String],
    env: impl FnOnce() -> Option<String>,
    bundle_read: impl FnOnce(),
) -> Result<Bundle, String> {
    let options = parse(args)?;
    let mut bundle = Bundle::load(root, &options.args)?;
    bundle_read();
    if !bundle.manifest.allow_native_overrides
        && (options.service.is_some()
            || options.comp.is_some()
            || options.url.is_some()
            || options.title.is_some()
            || options.app_id.is_some())
    {
        return Err("this launch variant runs alone, without native service overrides".into());
    }
    let comp = options
        .comp
        .unwrap_or_else(|| std::env::var("MIX_COMP_SERVICE").unwrap_or_else(|_| "comp".into()));
    let mut policy_args = options.args.clone();
    if let Some(index) = options.separator {
        policy_args.insert(index, "--".into());
    }
    let plan = match (&bundle.manifest.open, &bundle.manifest.launch) {
        (Some(open), None) => open_plan(
            open,
            bundle.manifest.activation.as_deref(),
            &policy_args,
            &std::env::current_dir().map_err(|e| e.to_string())?,
            &std::env::var("HOME").unwrap_or_else(|_| "/".into()),
        )?,
        _ => policy(
            &bundle,
            if bundle.manifest.launch_model {
                &policy_args
            } else {
                &options.args
            },
            &comp,
        )?,
    };
    if let Some(args) = plan["args"].as_array() {
        bundle = Bundle::load(
            root,
            &args
                .iter()
                .map(|arg| arg.as_str().unwrap().to_owned())
                .collect::<Vec<_>>(),
        )?;
    }
    bundle.launch_plan = plan;

    let app = bundle.manifest.app().to_owned();
    bundle.manifest.app = Some(app);
    if let Some(service) = options.service {
        bundle.manifest.service = service;
    }
    let pattern = bundle
        .manifest
        .service_pattern
        .as_deref()
        .map(regex::Regex::new)
        .transpose()
        .map_err(|e| e.to_string())?;
    let fits = |name: &str| pattern.as_ref().is_none_or(|p| p.is_match(name));
    if !fits(&bundle.manifest.service) {
        return Err("invalid service name".into());
    }
    let may = |free: &str| service_name(free) && !is_host_name(free) && fits(free);
    let free = Some(format!("{}-2", bundle.manifest.app()))
        .filter(|free| bundle.manifest.allow_native_overrides && may(free));
    check_service(&bundle.manifest.service, env().as_deref(), free.as_deref())?;
    bundle.manifest.bus_url = options.url;
    if let Some(title) = options.title {
        bundle.manifest.title = title;
    }
    if let Some(app_id) = options.app_id {
        bundle.manifest.app_id = Some(app_id);
    }
    let mut plan = bundle.launch_plan.clone();
    plan["comp"] = serde_json::json!(comp);
    bundle.launch = plan.clone();
    bundle.launch_plan = plan.clone();
    plan["app_id"] = serde_json::json!(app_id(&bundle));
    plan["title"] = serde_json::json!(bundle.manifest.title);
    let launch = serde_json::to_string(&plan).unwrap();

    // On the file's own first line, as in `Bundle::load`: the lines an error
    // names are the file's.
    bundle.program.source = format!(
        "$app_launch = json_parse({}); {}",
        serde_json::to_string(&launch)
            .unwrap()
            .replace("${", "\\${"),
        bundle.program.source
    );
    bundle.program.scene = bundle.manifest.service.clone();
    bundle.program.citizen = bundle.manifest.service.clone();
    if let Some(startup) = &mut bundle.startup {
        startup.scene = bundle.manifest.service.clone();
        startup.citizen = bundle.manifest.service.clone();
    }
    Ok(bundle)
}
#[cfg(test)]
mod tests {
    #[test]
    fn term_launcher_identity_matches_the_canonical_bundle_namespace() {
        let root = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../apps/term");
        let bundle = super::load(
            &root,
            &[
                "--service",
                "term",
                "--app-id",
                "mix.term",
                "--title",
                "Terminal",
                "--headless",
            ]
            .map(String::from),
        )
        .unwrap();
        assert_eq!(bundle.manifest.service, "term");
        for name in ["viu", "viu.second"] {
            let args = ["--service", name].map(String::from);
            let refused = super::load_as(&root, &args, || None, || {});
            let refused = refused.err().expect("a name of the host");
            assert!(refused.contains("--service term-2"), "{refused}");
            // The app itself is still told the name that was asked for.
            let refused = super::load_as(&root, &args, || Some("term-2".into()), || {});
            let refused = refused.err().expect("a name of the host");
            assert!(refused.contains("--service term-2"), "{refused}");
            let args = ["--service", "term-2"].map(String::from);
            let refused = super::load_as(&root, &args, || Some(name.into()), || {});
            let refused = refused.err().expect("a name of the host");
            assert!(refused.contains("unset MIX_VIU_SERVICE"), "{refused}");
        }
        assert_eq!(bundle.manifest.app(), "term");
        assert_eq!(super::app_id(&bundle), "mix.term");
        assert_eq!(bundle.manifest.title, "Terminal");
        assert!(bundle.program.source.contains("mix.term"));
        assert!(!bundle.startup.unwrap().source.contains("--service"));
    }
    #[test]
    fn no_setting_gives_an_app_the_service_name_of_the_host() {
        use super::check_service;
        for name in ["viu", "viu.second"] {
            let refused = check_service(name, None, Some("files-2")).unwrap_err();
            assert!(refused.ends_with("such as --service files-2"), "{refused}");
            let refused = check_service(name, None, None).unwrap_err();
            assert!(refused.ends_with("in its manifest"), "{refused}");
            // MIX_VIU_SERVICE wins over the other two, so it is what to change.
            let refused = check_service("files", Some(name), Some("files-2")).unwrap_err();
            assert!(refused.contains(name), "{refused}");
            assert!(refused.ends_with("unset MIX_VIU_SERVICE"), "{refused}");
            assert!(check_service(name, Some("files"), None).is_err());
        }
        for name in [" viu", "viu ", "viu\n", ""] {
            let refused = check_service("files", Some(name), None).unwrap_err();
            assert!(refused.contains("invalid service name"), "{refused}");
        }
        for name in ["files", "viu-2", "viul.a", "my.viu"] {
            assert!(check_service(name, None, None).is_ok(), "{name}");
        }
    }
    #[test]
    fn open_plan_makes_paths_absolute_and_orders_open_before_activation() {
        let cwd = std::path::Path::new("/work/dir");
        let args = ["a.txt", "~/b.md:12:3", "~", "/etc/hosts", "--", "--odd"].map(String::from);
        let plan = super::open_plan("ed.open", Some("ed.show"), &args, cwd, "/home/user").unwrap();
        let paths = serde_json::json!([
            "/work/dir/a.txt",
            "/home/user/b.md:12:3",
            "/home/user",
            "/etc/hosts",
            "/work/dir/--odd"
        ]);
        assert_eq!(plan["paths"], paths);
        assert_eq!(
            plan["activation"][0],
            serde_json::json!({"command":"ed.open","body":{"paths":paths}})
        );
        assert_eq!(
            plan["activation"][1],
            serde_json::json!({"command":"ed.show","body":{}})
        );
    }
    #[test]
    fn open_plan_without_files_only_activates_and_refuses_unknown_options() {
        let cwd = std::path::Path::new("/w");
        let plan = super::open_plan("ed.open", Some("ed.show"), &[], cwd, "/h").unwrap();
        assert_eq!(plan["paths"], serde_json::json!([]));
        assert_eq!(
            plan["activation"],
            serde_json::json!([{"command":"ed.show","body":{}}])
        );
        assert!(
            super::open_plan("ed.open", None, &[], cwd, "/h")
                .unwrap()
                .get("activation")
                .is_none()
        );
        assert!(super::open_plan("ed.open", None, &["--bad".into()], cwd, "/h").is_err());
    }
    #[test]
    fn workshop_launch_policy_is_mix_owned_and_forwards_macro_before_activation() {
        let root = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../apps/workshop");
        let bundle = super::load(
            &root,
            &["--headless", "--app", "email", "--id", "macro-id"].map(String::from),
        )
        .unwrap();
        assert_eq!(bundle.launch["headless"], true);
        assert_eq!(
            bundle.launch["initial_macro"],
            serde_json::json!({"app":"email","id":"macro-id"})
        );
        assert_eq!(
            bundle.launch["activation"][0]["command"],
            "workshop.macros.open"
        );
        assert_eq!(bundle.launch["activation"][1]["command"], "workshop.show");
        for args in [
            vec!["--bogus"],
            vec!["--bogus", "x"],
            vec!["--app"],
            vec!["--id", ""],
        ] {
            assert!(
                super::load(
                    &root,
                    &args.into_iter().map(String::from).collect::<Vec<_>>()
                )
                .is_err()
            );
        }
    }
    #[test]
    fn native_options_never_reach_mix_as_app_arguments() {
        let args = [
            "--service",
            "monitor.test",
            "--comp",
            "comp-test",
            "--noded-url",
            "ws://example.invalid/ws",
            "--node",
            "peer",
        ]
        .map(String::from);
        let parsed = super::parse(&args).unwrap();
        assert_eq!(parsed.service.as_deref(), Some("monitor.test"));
        assert_eq!(parsed.comp.as_deref(), Some("comp-test"));
        assert_eq!(parsed.args, ["--node", "peer"]);
        for args in [
            vec!["--service"],
            vec!["--comp", "bad name"],
            vec!["--noded-url", ""],
        ] {
            assert!(super::parse(&args.into_iter().map(String::from).collect::<Vec<_>>()).is_err());
        }
    }
    #[test]
    fn an_error_in_a_launch_program_names_its_own_file_and_place() {
        for (host, text, place) in [
            (
                serde_json::json!({"launch": "own.mix"}),
                "$x = [1 2]\n",
                "1:9:",
            ),
            (
                serde_json::json!({"launch": "own.mix"}),
                "-- first\r\n$x = [1 2]",
                "2:9:",
            ),
            (serde_json::json!({"launch": "own.mix"}), "$x = (", "1:"),
            (
                serde_json::json!({"launch": "own.mix", "launch_model": true}),
                "$x = [1 2]\n",
                "1:9:",
            ),
            (
                serde_json::json!({"launch": "own.mix", "launch_model": true}),
                "-- first\r\n$x = [1 2]",
                "2:9:",
            ),
        ] {
            let dir = tempfile::tempdir().unwrap();
            std::fs::write(dir.path().join("app.mix"), "nil\n").unwrap();
            std::fs::write(dir.path().join("scene.mix"), "scene").unwrap();
            std::fs::write(dir.path().join("own.mix"), text).unwrap();
            std::fs::write(
                dir.path().join("contract.json"),
                serde_json::json!({"host": host}).to_string(),
            )
            .unwrap();
            let error = super::load(dir.path(), &["a\"b".into()])
                .err()
                .expect("a mistake is an error");
            let file = dir.path().join("own.mix").canonicalize().unwrap();
            assert!(
                error.contains(&format!(" error at {}:{place}", file.display())),
                "{host} {text:?}: {error}"
            );
        }
    }
    #[test]
    fn service_override_keeps_canonical_facilities_and_literal_mix_arguments() {
        let root = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../apps/monitor");
        let bundle = super::load(
            &root,
            &[
                "--service".into(),
                "monitor.test".into(),
                "--comp".into(),
                "comp-test".into(),
                "--node".into(),
                "peer".into(),
            ],
        )
        .unwrap();
        assert_eq!(bundle.manifest.app(), "monitor");
        assert_eq!(bundle.manifest.service, "monitor.test");
        assert!(bundle.program.source.contains("comp-test"));
        assert_eq!(super::app_id(&bundle), "mix.monitor");
        assert!(bundle.program.source.contains("mix.monitor"));
        assert!(bundle.program.source.contains("peer"));
        assert!(!bundle.program.source.contains("\\\"--service\\\""));
        let mut plain = bundle;
        plain.manifest.bus_surface = None;
        assert_eq!(super::app_id(&plain), "mix.monitor");
    }
    #[test]
    fn explicit_window_app_id_survives_service_override() {
        let root = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../apps/term");
        let mut bundle = super::load(&root, &["--service".into(), "term.other".into()]).unwrap();
        assert_eq!(super::app_id(&bundle), "mix.term");
        assert!(bundle.program.source.contains("mix.term"));
        bundle.manifest.window_app_id = None;
        assert_eq!(super::app_id(&bundle), "mix.term.other");
        bundle.manifest.bus_surface = Some(serde_json::json!({"app_id":"example.terminal"}));
        assert_eq!(super::app_id(&bundle), "example.terminal");
        bundle.manifest.service = "term.third".into();
        assert_eq!(super::app_id(&bundle), "example.terminal");
    }
}
