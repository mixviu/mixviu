// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright 2026 Mark Constable <mc@mixviu.ai>
//! `inputd`, the input broker: keys become Bus commands.
//!
//! It registers the `inputd` Bus service and answers the `input.*` commands
//! over the shared [`Resolver`], with key and pointer injection through a
//! uinput device of its own; neither needs a physical keyboard. `--observe`
//! reads a keyboard without grabbing it and logs what each key would do.
//! `--grab-keyboards`, `--grab` and `--grab-name` enable interception: a keyboard is
//! grabbed, the person's bindings fire, the user keys they left unbound are
//! swallowed, and everything else is re-emitted on `inputd virtual
//! keyboard`. `--vt` limits the grab to the listed VTs.

mod devices;
mod discovery;
mod grab;
mod inject;
mod keymap_file;
mod reader;
mod service;

use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use bus::native_client::{ConnState, SupervisedClient};
use clap::Parser;
use inputd_core::Resolver;
use inputd_schema::{InputKeymap, KEYMAP_SCHEMA_VERSION, SERVICE};

use discovery::Selection;
use service::Shared;

#[derive(Parser, Debug)]
#[command(
    name = "inputd",
    about = "Input broker: keys become Bus commands. Serves the inputd service; --observe \
             reads a keyboard safely; --grab-keyboards intercepts physical keyboards, \
             including hot-plugged ones. Use --grab-keyboards --vt N for a desktop VT."
)]
struct Args {
    /// Read this keyboard event node without grabbing it: nothing is
    /// re-emitted and nothing fires. Needs root, and reads keystrokes.
    #[arg(long, value_name = "DEVICE", conflicts_with_all = ["grab", "grab_name", "grab_keyboards"])]
    observe: Option<String>,

    /// Grab physical keyboards and their key interfaces as they appear.
    /// Use --grab-name for a virtual keyboard.
    #[arg(long, conflicts_with_all = ["grab", "grab_name"])]
    grab_keyboards: bool,

    /// Grab this event node when available, including a virtual keyboard.
    /// Keys and non-key input reports are re-emitted on separate devices.
    /// Killing the process releases the grab.
    #[arg(long, value_name = "DEVICE")]
    grab: Option<String>,

    /// Grab the first available keyboard-capable node with this exact name
    /// in /proc/bus/input/devices (for example "keyd virtual keyboard").
    /// Use this in a unit when eventN can change across restarts.
    #[arg(long, value_name = "NAME", conflicts_with = "grab")]
    grab_name: Option<String>,

    /// Hold the grab only while one of these VTs is active
    /// (/sys/class/tty/tty0/active), released on every switch away.
    /// Without it the grab is held always.
    #[arg(long, value_name = "N[,M...]", value_delimiter = ',', num_args = 1..)]
    vt: Option<Vec<u16>>,

    /// Exit after this many seconds of grabbing, which releases the grab.
    /// For the first supervised run.
    /// At least 1: 0 would exit before the first grab.
    #[arg(long, value_name = "SECONDS", value_parser = clap::value_parser!(u64).range(1..))]
    grab_timeout: Option<u64>,

    /// The keymap file to load and write rebinds to. Defaults to
    /// inputd/keymap.json under the resolved etc root.
    #[arg(long, value_name = "PATH")]
    keymap: Option<PathBuf>,
}

fn main() -> anyhow::Result<()> {
    buildinfo::exit_on_version!();
    init_logging();
    let args = Args::parse();

    let selection = match (args.grab_keyboards, args.grab, args.grab_name) {
        (true, _, _) => Some(Selection::Keyboards),
        (_, Some(path), _) => Some(Selection::Path(path)),
        (_, _, Some(name)) => Some(Selection::Name(name)),
        _ => None,
    };
    if args.vt.is_some() && selection.is_none() {
        anyhow::bail!("--vt requires --grab-keyboards, --grab or --grab-name");
    }
    let vts = args
        .vt
        .as_deref()
        .map(grab::parse_vts)
        .transpose()
        .map_err(anyhow::Error::msg)?;

    let path = args.keymap.unwrap_or_else(keymap_file::default_path);
    let (resolver, store) = prepare_keymap(path);

    // The reader thread sends resolved commands to the Bus side. The original
    // sender lives as long as the process, so the receiver never closes.
    let (fire_tx, fire_rx) = tokio::sync::mpsc::unbounded_channel::<reader::FiredCommand>();

    if let Some(selection) = selection {
        let status = Arc::clone(&store.devices);
        let options = reader::GrabOptions {
            selection,
            vts,
            timeout: args.grab_timeout.map(Duration::from_secs),
        };
        let (shared, tx) = (Arc::clone(&resolver), fire_tx.clone());
        std::thread::spawn(move || {
            // run_grab returns only on an error. The kernel has released
            // the grab with the fd; exit so systemd starts a fresh broker
            // rather than leaving one with no keyboard. A panic exits too:
            // a broker whose reader died must not stay up looking healthy.
            if let Err((status, error)) =
                reader_outcome(|| reader::run_grab(options, shared, tx, status))
            {
                tracing::error!(%error, "grab reader stopped");
                std::process::exit(status);
            }
        });
    } else if let Some(device) = args.observe {
        let shared = Arc::clone(&resolver);
        std::thread::spawn(move || {
            match reader_outcome(|| reader::run_observe(&device, shared)) {
                Ok(()) => {}
                // An observe error leaves the Bus service up, as before.
                Err((1, error)) => tracing::error!(%error, "observe reader stopped"),
                Err((status, error)) => {
                    tracing::error!(%error, "observe reader panicked");
                    std::process::exit(status);
                }
            }
        });
    }
    let _fire_tx = fire_tx;

    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()?;
    runtime.block_on(serve(resolver, store, fire_rx))
}

/// Logging is never a startup requirement. RUST_LOG keeps precedence;
/// absent or invalid overrides retain the frozen daemon's info fallback.
fn log_filter(
    rust_log: Option<std::ffi::OsString>,
    inputd_log: Option<std::ffi::OsString>,
) -> (tracing_subscriber::EnvFilter, Vec<String>) {
    let mut ignored = Vec::new();
    for (name, value) in [("RUST_LOG", rust_log), ("inputd log override", inputd_log)] {
        if let Some(value) = value {
            if let Some(value) = value.to_str() {
                if let Ok(filter) = tracing_subscriber::EnvFilter::try_new(value) {
                    return (filter, ignored);
                }
            }
            ignored.push(format!("ignored invalid {name}"));
        }
    }
    (tracing_subscriber::EnvFilter::new("info"), ignored)
}

fn init_logging() {
    let (filter, ignored) = log_filter(
        std::env::var_os("RUST_LOG"),
        paths::env::raw(paths::env::INPUTD_LOG),
    );
    if !ignored.is_empty() {
        use std::io::Write;
        let _ = writeln!(std::io::stderr(), "inputd: {}", ignored.join("; "));
    }
    let _ = tracing_subscriber::fmt()
        .with_env_filter(filter)
        .with_writer(std::io::stderr)
        .with_ansi(std::io::IsTerminal::is_terminal(&std::io::stderr()))
        .try_init();
}

fn prepare_keymap(path: PathBuf) -> (Shared, service::Store) {
    // The keymap file's rows if it loads; otherwise the defaults, seeded so
    // the file exists. An unusable document is moved aside, never deleted
    // (keymap_file::open). The path is kept even when writing is off, so
    // replies stay truthful and input.reload can turn writing back on.
    let opened = keymap_file::open(&path, &keymap_file::local_stamp());
    let keymap = InputKeymap {
        version: KEYMAP_SCHEMA_VERSION,
        physical: opened.rows,
    };
    let store = service::Store::new(Some(path), opened.recovered_from, opened.persist_disabled);
    let resolver: Shared = Arc::new(Mutex::new(Resolver::new(keymap)));

    (resolver, store)
}

/// Run a reader body on its thread. `Err((1, why))` when it returned an
/// error, `Err((101, why))` when it panicked (the panic itself is also
/// printed by the default hook).
fn reader_outcome(body: impl FnOnce() -> std::io::Result<()>) -> Result<(), (i32, String)> {
    match std::panic::catch_unwind(std::panic::AssertUnwindSafe(body)) {
        Ok(Ok(())) => Ok(()),
        Ok(Err(error)) => Err((1, error.to_string())),
        Err(panic) => {
            let why = panic
                .downcast_ref::<&str>()
                .map(|s| s.to_string())
                .or_else(|| panic.downcast_ref::<String>().cloned())
                .unwrap_or_else(|| "panic".to_string());
            Err((101, format!("panicked: {why}")))
        }
    }
}

/// Serve `input.*` and send fired commands, across broker restarts.
async fn serve(
    resolver: Shared,
    store: service::Store,
    mut fire_rx: tokio::sync::mpsc::UnboundedReceiver<reader::FiredCommand>,
) -> anyhow::Result<()> {
    let build = buildinfo::build_info!();
    let provenance = bus::RegisterProvenance::from_parts(
        build.pkg,
        build.version,
        build.git_sha,
        build.git_dirty,
        build.build_time,
        buildinfo::now_rfc3339(),
    );
    let (options, url) = bus::client_helpers::BrokerEnvironment::capture().resolve()?;
    let client = Arc::new(
        SupervisedClient::connect_options(SERVICE, &url)
            .verified_unix(options)
            .fatal_on_registration_rejection(true)
            .with_commands(service::command_manifest())
            .with_provenance(provenance)
            .start(),
    );
    // The Bus publisher logs manifest refusals and retains the declaration for reconnects.
    client
        .set_command_manifest(service::remote_manifest())
        .await;
    let mut incoming = client
        .deliveries()
        .ok_or_else(|| anyhow::anyhow!("incoming stream already taken"))?;
    let mut state = client.subscribe_state();
    // The injector outlives broker reconnects.
    let mut injector = inject::Injector::default();
    let mut fire_queues = FireQueues::new();
    loop {
        tokio::select! {
            changed = state.changed() => {
                if changed.is_err() {
                    break;
                }
                match *state.borrow_and_update() {
                    ConnState::Fatal => anyhow::bail!("Bus registration rejected: another inputd holds the name"),
                    ConnState::Connected => tracing::info!("registered as {SERVICE}; serving input.*"),
                    _ => {}
                }
            }
            delivery = incoming.recv() => {
                let Some(delivery) = delivery else { break };
                let command = delivery.command();
                if command.is_topic_delivery() {
                    continue;
                }
                let (rc, body) = service::dispatch(&resolver, &store, &mut injector, command, delivery.caller());
                if let Err(error) = client.respond(command, rc, &body).await {
                    tracing::warn!(%error, command_name = %command.command, "reply failed");
                }
            }
            fired = fire_rx.recv() => {
                let Some(fired) = fired else { break };
                fire_command(&mut fire_queues, &client, &fired);
            }
        }
    }
    Ok(())
}

/// The `(service, command)` a fired command is sent as: the row's explicit
/// `service` with the command unchanged, else the command's first dot-segment
/// (`desktop.workspace.next` -> `desktop`). `None` when there is no target.
fn fire_target(fired: &reader::FiredCommand) -> Option<(&str, &str)> {
    let service = match fired.service.as_deref() {
        Some(explicit) => explicit,
        None => fired.command.split('.').next().unwrap_or(""),
    };
    (!service.is_empty()).then_some((service, fired.command.as_str()))
}

/// How long one fired command may wait for its answer before the next queued
/// key for the same service goes. A fired key is a user action, so a target
/// that cannot answer in this time is reported, not waited on for the Bus's
/// default 60 s. A late answer only logs; the key was still delivered.
const FIRE_ANSWER_LIMIT: Duration = Duration::from_secs(2);
/// Keys queued per target service. Auto-repeat into a hung app fills this and
/// further presses are dropped instead of piling up requests.
const FIRE_QUEUE_DEPTH: usize = 16;
/// A queued key older than this is skipped rather than sent: once a hung app
/// recovers it must not receive a burst of presses released long ago.
const FIRE_STALE_AFTER: Duration = Duration::from_millis(1500);

type FireItem = (String, serde_json::Value, std::time::Instant);

/// One service's ordered queue, plus how many presses were dropped since it
/// last accepted one (so a held key into a hung app warns once, not 30/s).
struct FireQueue {
    tx: tokio::sync::mpsc::Sender<FireItem>,
    dropped: u64,
}

/// One ordered queue per target service: `tab.next` then `tab.prev` reach the
/// app in the order they were pressed, and a hung app only holds its own keys.
type FireQueues = std::collections::HashMap<String, FireQueue>;

/// Whether a key queued at `queued` is too old to send at `now`.
fn fire_is_stale(queued: std::time::Instant, now: std::time::Instant) -> bool {
    now.saturating_duration_since(queued) > FIRE_STALE_AFTER
}

/// Count a dropped press. True only for the first drop since the queue last
/// accepted a key, which is the one worth a warning.
fn fire_note_drop(queue: &mut FireQueue) -> bool {
    queue.dropped += 1;
    queue.dropped == 1
}

/// The worker for one service: send each queued command as a request and wait
/// for its answer (bounded by [`FIRE_ANSWER_LIMIT`]) before the next, so the
/// order of presses is kept. Keys older than [`FIRE_STALE_AFTER`] are skipped.
fn fire_worker(client: Arc<SupervisedClient>, service: String) -> FireQueue {
    let (tx, mut rx) = tokio::sync::mpsc::channel::<FireItem>(FIRE_QUEUE_DEPTH);
    tokio::spawn(async move {
        let headers = std::collections::BTreeMap::new();
        while let Some((command, body, queued)) = rx.recv().await {
            if fire_is_stale(queued, std::time::Instant::now()) {
                tracing::debug!(command, service, "stale fired command skipped");
                continue;
            }
            match client
                .call_with_headers_raw_within(
                    &service,
                    &command,
                    &headers,
                    &body.to_string(),
                    FIRE_ANSWER_LIMIT,
                )
                .await
            {
                Ok((0, _, _)) => {}
                Ok((rc, _, error)) => {
                    let error = error.unwrap_or_default();
                    tracing::warn!(rc, error, command, service, "fired command refused");
                }
                Err(error) => {
                    tracing::warn!(%error, command, service, "fired command not delivered or not answered");
                }
            }
        }
    });
    FireQueue { tx, dropped: 0 }
}

/// Queue a fired command as a request, with its args as the body, on its
/// service's ordered worker: the key loop never waits. A request (not a bare
/// send) because app handlers answer with `reply()`, which faults on a
/// delivery with no caller, so a bound key silently did nothing (Right
/// Shift+arrows in Term, 2026-12-19).
fn fire_command(
    queues: &mut FireQueues,
    client: &Arc<SupervisedClient>,
    fired: &reader::FiredCommand,
) {
    let Some((service, command)) = fire_target(fired) else {
        return;
    };
    let (service, command) = (service.to_owned(), command.to_owned());
    // Whatever admitted the row, a non-map never reaches the wire.
    let body = match fired.args.clone() {
        Some(args) if args.is_object() => args,
        Some(_) => {
            tracing::warn!(command_name = %fired.command, "non-object args dropped");
            serde_json::json!({})
        }
        None => serde_json::json!({}),
    };
    use tokio::sync::mpsc::error::TrySendError;
    let item = (command, body, std::time::Instant::now());
    let queue = queues
        .entry(service.clone())
        .or_insert_with(|| fire_worker(Arc::clone(client), service.clone()));
    match queue.tx.try_send(item) {
        Ok(()) => {
            if queue.dropped > 0 {
                tracing::warn!(
                    dropped = queue.dropped,
                    service,
                    "fired commands were dropped while the service was not answering"
                );
                queue.dropped = 0;
            }
        }
        Err(TrySendError::Full((command, _, _))) => {
            if fire_note_drop(queue) {
                tracing::warn!(
                    command,
                    service,
                    "fired command dropped: {FIRE_QUEUE_DEPTH} keys already waiting for this service; further drops are counted"
                );
            } else {
                tracing::debug!(command, service, "fired command dropped");
            }
        }
        Err(TrySendError::Closed(item)) => {
            // A worker only ends if its task died; start a fresh one.
            let fresh = fire_worker(Arc::clone(client), service.clone());
            if let Err(error) = fresh.tx.try_send(item) {
                tracing::warn!(%error, service, "fired command dropped: fresh worker refused it");
            }
            queues.insert(service, fresh);
        }
    }
}

#[cfg(test)]
mod fire_queue_tests {
    use super::*;

    #[test]
    fn a_held_key_warns_once_per_stall() {
        let (tx, _rx) = tokio::sync::mpsc::channel::<FireItem>(1);
        let mut queue = FireQueue { tx, dropped: 0 };
        assert!(fire_note_drop(&mut queue));
        assert!(!fire_note_drop(&mut queue));
        assert!(!fire_note_drop(&mut queue));
        assert_eq!(queue.dropped, 3);
        queue.dropped = 0;
        assert!(fire_note_drop(&mut queue), "a new stall warns again");
    }

    #[test]
    fn keys_older_than_the_limit_are_stale() {
        let now = std::time::Instant::now();
        let fresh = now - Duration::from_millis(200);
        let old = now - Duration::from_secs(3);
        assert!(!fire_is_stale(fresh, now));
        assert!(fire_is_stale(old, now));
        assert!(
            !fire_is_stale(now, fresh),
            "a clock step backwards is not stale"
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use inputd_core::{Edge, SCENE_EDITOR_CHORDS, SCENE_EDITOR_KEY, default_keymap};

    #[test]
    fn logging_overrides_are_optional_and_never_fallible() {
        let (filter, ignored) = log_filter(None, None);
        assert_eq!(filter.to_string(), "info");
        assert!(ignored.is_empty());
        let (filter, ignored) = log_filter(None, Some("[bad".into()));
        assert_eq!(filter.to_string(), "info");
        assert_eq!(ignored, ["ignored invalid inputd log override"]);
        let (filter, ignored) = log_filter(Some("inputd=debug".into()), Some("[bad".into()));
        assert_eq!(filter.to_string(), "inputd=debug");
        assert!(ignored.is_empty());
        let (filter, ignored) = log_filter(Some("[bad".into()), Some("inputd=trace".into()));
        assert_eq!(filter.to_string(), "inputd=trace");
        assert_eq!(ignored, ["ignored invalid RUST_LOG"]);
        use std::os::unix::ffi::OsStringExt;
        let (filter, ignored) = log_filter(None, Some(std::ffi::OsString::from_vec(vec![255])));
        assert_eq!(filter.to_string(), "info");
        assert_eq!(ignored.len(), 1);
    }

    #[test]
    fn empty_environment_pre_bus_startup_child() {
        // Also run normally by the harness. The parent below runs this exact
        // same startup path with env_clear(), without any installed defaults.
        init_logging();
        let args = Args::try_parse_from(["inputd"]).unwrap();
        assert!(args.grab.is_none() && args.grab_name.is_none() && args.observe.is_none());
        assert!(keymap_file::default_path().is_absolute());
        let exe = std::env::current_exe().unwrap();
        let dir = tempfile::tempdir_in(exe.parent().unwrap()).unwrap();
        let path = dir.path().join("keymap.json");
        let (resolver, _store) = prepare_keymap(path.clone());
        assert_eq!(
            resolver.lock().unwrap().physical_rows().to_vec(),
            default_keymap().physical
        );
        assert!(path.is_file());
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        runtime.block_on(async { tokio::task::yield_now().await });
        // Stop before the live Bus or any reader; neither is needed to prove
        // logging, CLI, keymap/resolver and runtime startup headlessly.
    }

    #[test]
    fn empty_environment_pre_bus_startup_succeeds() {
        let output = std::process::Command::new(std::env::current_exe().unwrap())
            .env_clear()
            .args([
                "--exact",
                "tests::empty_environment_pre_bus_startup_child",
                "--nocapture",
            ])
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "{}\n{}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
    }

    fn fired(command_name: &str, service: Option<&str>) -> reader::FiredCommand {
        reader::FiredCommand {
            command: command_name.to_string(),
            args: None,
            service: service.map(str::to_string),
        }
    }

    #[test]
    fn an_explicit_service_is_the_target_and_the_command_is_unchanged() {
        let f = fired("desktop.clipboard.menu", Some("desktop-vt1"));
        assert_eq!(
            fire_target(&f),
            Some(("desktop-vt1", "desktop.clipboard.menu"))
        );
    }

    #[test]
    fn an_absent_service_routes_by_first_segment() {
        let f = fired("desktop.workspace.next", None);
        assert_eq!(fire_target(&f), Some(("desktop", "desktop.workspace.next")));
    }

    #[test]
    fn no_derivable_target_fires_nothing() {
        assert_eq!(fire_target(&fired(".x", None)), None);
        assert_eq!(fire_target(&fired("desktop.x", Some(""))), None);
    }

    #[test]
    fn the_scene_editor_chord_fires_a_safe_open_at_the_loader() {
        let r = Resolver::new(default_keymap());
        for modifiers in SCENE_EDITOR_CHORDS {
            let out = r.resolve(SCENE_EDITOR_KEY, modifiers, Edge::Press);
            let f = reader::FiredCommand {
                command: out.command.expect("bound").as_str().to_string(),
                args: out.args,
                service: out.service,
            };
            assert_eq!(fire_target(&f), Some(("scenes", "scenes.editor.open")));
            assert_eq!(f.args, Some(serde_json::json!({"safe": true})));
        }
    }

    #[test]
    fn a_reader_panic_or_error_becomes_an_exit_status() {
        assert_eq!(reader_outcome(|| Ok(())), Ok(()));
        let (status, why) =
            reader_outcome(|| Err(std::io::Error::other("device went away"))).unwrap_err();
        assert_eq!((status, why.as_str()), (1, "device went away"));
        let (status, why) = reader_outcome(|| panic!("latch table corrupt")).unwrap_err();
        assert_eq!(status, 101);
        assert!(why.contains("latch table corrupt"), "{why}");
        let owned = String::from("formatted panic");
        let (status, why) = reader_outcome(move || panic!("{owned}")).unwrap_err();
        assert_eq!(status, 101);
        assert!(why.contains("formatted panic"), "{why}");
    }

    #[test]
    fn a_zero_grab_timeout_is_refused() {
        assert!(
            Args::try_parse_from([
                "inputd",
                "--grab",
                "/dev/input/event1",
                "--grab-timeout",
                "0"
            ])
            .is_err()
        );
        let args = Args::try_parse_from([
            "inputd",
            "--grab",
            "/dev/input/event1",
            "--grab-timeout",
            "30",
        ])
        .unwrap();
        assert_eq!(args.grab_timeout, Some(30));
    }

    #[test]
    fn the_cli_takes_a_vt_list_and_refuses_bad_combinations() {
        let args = Args::try_parse_from([
            "inputd",
            "--grab-name",
            "keyd virtual keyboard",
            "--vt",
            "1,4",
        ])
        .unwrap();
        assert_eq!(args.vt, Some(vec![1, 4]));
        let all = Args::try_parse_from(["inputd", "--grab-keyboards", "--vt", "4"]).unwrap();
        assert!(all.grab_keyboards);
        for flag in ["--observe", "--grab", "--grab-name"] {
            assert!(Args::try_parse_from(["inputd", "--grab-keyboards", flag, "test"]).is_err());
        }
        assert!(
            Args::try_parse_from(["inputd", "--grab", "/dev/input/event1", "--grab-name", "x"])
                .is_err()
        );
        assert!(
            Args::try_parse_from(["inputd", "--observe", "/dev/input/event1", "--grab", "x"])
                .is_err()
        );
        let plain = Args::try_parse_from(["inputd"]).unwrap();
        assert!(plain.vt.is_none() && plain.grab.is_none() && plain.keymap.is_none());
    }
}
