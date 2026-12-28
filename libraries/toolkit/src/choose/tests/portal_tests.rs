// SPDX-License-Identifier: MIT OR Apache-2.0
use super::*;
use std::collections::HashMap;
use std::io::{BufRead, BufReader};
use std::process::{Child, Command, Stdio};
use std::sync::{Arc, atomic::AtomicUsize};
use zbus::Connection;
use zbus::zvariant::{OwnedObjectPath, OwnedValue, Value};

type Options = HashMap<String, OwnedValue>;
const DESKTOP: &str = "org.freedesktop.portal.Desktop";
const PATH: &str = "/org/freedesktop/portal/desktop";
const REQUEST: &str = "org.freedesktop.portal.Request";

struct GatedProperties {
    release: watch::Sender<bool>,
    entered: Arc<tokio::sync::Notify>,
    gets: Arc<AtomicUsize>,
    enumerations: Arc<AtomicUsize>,
}

struct ReleaseProperties(watch::Sender<bool>);
impl Drop for ReleaseProperties {
    fn drop(&mut self) {
        self.0.send_replace(true);
    }
}

#[zbus::interface(name = "org.freedesktop.DBus.Properties")]
impl GatedProperties {
    fn get(&self, interface: &str, property: &str) -> zbus::fdo::Result<OwnedValue> {
        if interface != "org.freedesktop.portal.FileChooser" {
            return Err(zbus::fdo::Error::UnknownInterface(interface.into()));
        }
        if property != "version" {
            return Err(zbus::fdo::Error::UnknownProperty(property.into()));
        }
        self.gets.fetch_add(1, Ordering::SeqCst);
        Ok(OwnedValue::from(4u32))
    }

    async fn get_all(&self, interface: &str) -> zbus::fdo::Result<Options> {
        if interface != "org.freedesktop.portal.FileChooser" {
            return Err(zbus::fdo::Error::UnknownInterface(interface.into()));
        }
        let mut release = self.release.subscribe();
        self.enumerations.fetch_add(1, Ordering::SeqCst);
        self.entered.notify_one();
        release.wait_for(|ready| *ready).await.unwrap();
        Ok(HashMap::from([
            ("version".into(), OwnedValue::from(4u32)),
            ("unrelated".into(), OwnedValue::from(0u32)),
        ]))
    }
}

pub(super) struct Process(Child);
impl Drop for Process {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

pub(super) fn dbus() -> (Process, String) {
    let mut child = Command::new("dbus-daemon")
        .args(["--session", "--nofork", "--print-address=1"])
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let mut address = String::new();
    BufReader::new(child.stdout.take().unwrap())
        .read_line(&mut address)
        .unwrap();
    (Process(child), address.trim().into())
}

pub(super) async fn connection(address: &str) -> Connection {
    zbus::connection::Builder::address(address)
        .unwrap()
        .build()
        .await
        .unwrap()
}

async fn serve_interface<I: zbus::object_server::Interface>(
    address: &str,
    path: &str,
    interface: I,
) -> Connection {
    // Lazy object_server().at() only stores the object: its dispatcher can
    // still be waiting to install the local MethodCall subscription. A call
    // read before that subscription exists is discarded, not queued for it.
    // Builder::build waits for dispatcher readiness before starting its socket
    // reader, so the first request is safe without a sleep or a warm-up call.
    zbus::connection::Builder::address(address)
        .unwrap()
        .serve_at(path, interface)
        .unwrap()
        .build()
        .await
        .unwrap()
}

struct RequestObject(Arc<AtomicUsize>);
#[zbus::interface(name = "org.freedesktop.portal.Request")]
impl RequestObject {
    fn close(&self) {
        self.0.fetch_add(1, Ordering::SeqCst);
    }
}

struct RequestWithoutClose;
#[zbus::interface(name = "org.freedesktop.portal.Request")]
impl RequestWithoutClose {
    fn ping(&self) -> bool {
        true
    }
}

struct GatedClose {
    entered: tokio::sync::mpsc::UnboundedSender<String>,
    release: watch::Receiver<bool>,
    unknown_method: bool,
}

#[zbus::interface(name = "org.freedesktop.portal.Request")]
impl GatedClose {
    async fn close(
        &self,
        #[zbus(header)] header: zbus::message::Header<'_>,
    ) -> zbus::fdo::Result<()> {
        let _ = self
            .entered
            .send(header.path().unwrap().as_str().to_owned());
        let mut release = self.release.clone();
        release
            .wait_for(|released| *released)
            .await
            .map_err(|_| zbus::fdo::Error::Failed("test reply gate dropped".into()))?;
        if self.unknown_method {
            Err(zbus::fdo::Error::UnknownMethod("request has ended".into()))
        } else {
            Ok(())
        }
    }

    // A write-lock barrier: reply only after earlier Close handlers have left
    // their read locks, so their path notifications can be drained exactly.
    fn drained(&mut self) {}
}

struct Call {
    method: &'static str,
    options: Options,
    path: String,
    owner: String,
}

struct TeardownPortal {
    close_entered: tokio::sync::mpsc::UnboundedSender<String>,
    method_entered: tokio::sync::mpsc::UnboundedSender<String>,
    method_release: watch::Receiver<bool>,
    close_release: watch::Receiver<bool>,
}

#[zbus::interface(name = "org.freedesktop.portal.FileChooser")]
impl TeardownPortal {
    #[zbus(property, name = "version")]
    fn version(&self) -> u32 {
        4
    }

    async fn open_file(
        &self,
        _parent: &str,
        _title: &str,
        options: Options,
        #[zbus(connection)] connection: &Connection,
        #[zbus(header)] header: zbus::message::Header<'_>,
    ) -> zbus::fdo::Result<OwnedObjectPath> {
        let sender = header
            .sender()
            .unwrap()
            .as_str()
            .trim_start_matches(':')
            .replace('.', "_");
        let token = String::try_from(options["handle_token"].try_clone().unwrap()).unwrap();
        let predicted = format!("/org/freedesktop/portal/desktop/request/{sender}/{token}");
        let actual = "/org/freedesktop/portal/desktop/request/legacy";
        for path in [predicted.as_str(), actual] {
            connection
                .object_server()
                .at(
                    path,
                    GatedClose {
                        entered: self.close_entered.clone(),
                        release: self.close_release.clone(),
                        unknown_method: false,
                    },
                )
                .await
                .unwrap();
        }
        self.method_entered.send(predicted).unwrap();
        self.method_release
            .clone()
            .wait_for(|ready| *ready)
            .await
            .unwrap();
        Ok(actual.try_into().unwrap())
    }
}

#[tokio::test]
async fn portal_cancel_shares_one_close_budget_and_polls_the_late_handle() {
    teardown_session(false).await;
}

#[tokio::test]
async fn portal_cancel_interrupts_a_hung_recovery_close() {
    teardown_session(true).await;
}

async fn teardown_session(recovery: bool) {
    let (_process, address) = dbus();
    let (close_tx, mut closes) = tokio::sync::mpsc::unbounded_channel();
    let (method_tx, mut methods) = tokio::sync::mpsc::unbounded_channel();
    let (method_release, method_gate) = watch::channel(recovery);
    let (close_release, close_gate) = watch::channel(false);
    let server = serve_interface(
        &address,
        PATH,
        TeardownPortal {
            close_entered: close_tx,
            method_entered: method_tx,
            method_release: method_gate,
            close_release: close_gate,
        },
    )
    .await;
    server.request_name(DESKTOP).await.unwrap();
    let client = connection(&address).await;
    let (cancel, mut cancelled) = watch::channel(false);
    let req = request("{}").unwrap();
    if !recovery {
        tokio::time::pause();
    }
    real_time_bound(async {
        let session_client = client.clone();
        let mut task = tokio::spawn(async move {
            portal::session_broken_stream(
                &session_client,
                &req,
                &mut cancelled,
                if recovery { 2 } else { 0 },
                None,
            )
            .await
        });
        let predicted = methods.recv().await.unwrap();
        let actual = "/org/freedesktop/portal/desktop/request/legacy";
        let mut observed = Vec::new();
        if recovery {
            observed.push(closes.recv().await.unwrap());
            assert_eq!(observed, [actual]);
            // Let the sweep's real timer dispatch Close, then freeze its hung
            // acknowledgement: cancellation must not wait for that deadline.
            tokio::time::pause();
            cancel.send_replace(true);
            observed.push(closes.recv().await.unwrap());
            assert_eq!(task.await.unwrap().unwrap(), None);
            assert_eq!(observed, [actual, actual]);
        } else {
            let deadline = tokio::time::Instant::now() + portal::CLOSE_BOUND;
            cancel.send_replace(true);
            observed.push(closes.recv().await.unwrap());
            assert_eq!(observed, [predicted.as_str()]);
            // Retain late method replies for the shared teardown budget, even
            // after discovery's shorter transport bound has elapsed.
            tokio::time::advance(IO_BOUND + Duration::from_millis(100)).await;
            method_release.send_replace(true);
            // The actual handle must be closed while the first Close is hung.
            observed.push(closes.recv().await.unwrap());
            assert_eq!(observed, [predicted.as_str(), actual]);
            // Measure from cancellation, not from the second Close. Both hung
            // calls must still be pending just before the ONE shared deadline.
            tokio::time::advance(deadline - tokio::time::Instant::now() - Duration::from_millis(1))
                .await;
            tokio::select! {
                biased;
                result = &mut task => panic!("teardown ended before its budget: {result:?}"),
                _ = std::future::ready(()) => {}
            }
            // Cross only the timer-wheel rounding tick. An independently timed
            // late Close still has 2.1 seconds left and must fail this assertion.
            tokio::time::advance(Duration::from_millis(2)).await;
            assert_eq!(task.await.unwrap().unwrap(), None);
        }
        close_release.send_replace(true);
        for path in [predicted.as_str(), actual] {
            client
                .call_method(
                    Some(server.unique_name().unwrap().as_str()),
                    path,
                    Some(REQUEST),
                    "Drained",
                    &(),
                )
                .await
                .unwrap();
        }
        assert!(
            matches!(
                closes.try_recv(),
                Err(tokio::sync::mpsc::error::TryRecvError::Empty)
            ),
            "surplus Close after {observed:?}"
        );
    })
    .await;
}

struct Portal {
    calls: tokio::sync::mpsc::UnboundedSender<Call>,
    closed: Arc<AtomicUsize>,
    early: Option<u32>,
    version_gate: Option<Arc<VersionGate>>,
}

struct VersionGate {
    entered: tokio::sync::Notify,
    release: watch::Sender<bool>,
}

impl Portal {
    async fn begin(
        &self,
        connection: &Connection,
        header: zbus::message::Header<'_>,
        method: &'static str,
        options: Options,
    ) -> zbus::fdo::Result<OwnedObjectPath> {
        let sender = header.sender().unwrap().as_str().to_owned();
        let token = String::try_from(options["handle_token"].try_clone().unwrap()).unwrap();
        let path = format!(
            "/org/freedesktop/portal/desktop/request/{}/{}",
            sender.trim_start_matches(':').replace('.', "_"),
            token
        );
        connection
            .object_server()
            .at(path.as_str(), RequestObject(self.closed.clone()))
            .await
            .unwrap();
        if self.early == Some(99) {
            connection
                .object_server()
                .remove::<RequestObject, _>(path.as_str())
                .await
                .unwrap();
        } else if let Some(code) = self.early
            && code != 98
        {
            emit(connection, &sender, &path, code).await;
        }
        self.calls
            .send(Call {
                method,
                options,
                path: path.clone(),
                owner: sender,
            })
            .unwrap();
        if self.early == Some(98) {
            std::future::pending::<()>().await;
        }
        Ok(path.try_into().unwrap())
    }
}

#[zbus::interface(name = "org.freedesktop.portal.FileChooser")]
impl Portal {
    #[zbus(property, name = "version")]
    async fn version(&self) -> u32 {
        if let Some(gate) = &self.version_gate {
            let mut release = gate.release.subscribe();
            gate.entered.notify_one();
            release.wait_for(|ready| *ready).await.unwrap();
        }
        4
    }
    async fn open_file(
        &self,
        _parent: &str,
        _title: &str,
        options: Options,
        #[zbus(connection)] connection: &Connection,
        #[zbus(header)] header: zbus::message::Header<'_>,
    ) -> zbus::fdo::Result<OwnedObjectPath> {
        self.begin(connection, header, "OpenFile", options).await
    }
    async fn save_file(
        &self,
        _parent: &str,
        _title: &str,
        options: Options,
        #[zbus(connection)] connection: &Connection,
        #[zbus(header)] header: zbus::message::Header<'_>,
    ) -> zbus::fdo::Result<OwnedObjectPath> {
        self.begin(connection, header, "SaveFile", options).await
    }
    async fn save_files(
        &self,
        _parent: &str,
        _title: &str,
        options: Options,
        #[zbus(connection)] connection: &Connection,
        #[zbus(header)] header: zbus::message::Header<'_>,
    ) -> zbus::fdo::Result<OwnedObjectPath> {
        self.begin(connection, header, "SaveFiles", options).await
    }
}

async fn emit(connection: &Connection, owner: &str, path: &str, code: u32) {
    connection
        .emit_signal(
            Some(owner),
            path,
            REQUEST,
            "Response",
            &(code, Options::new()),
        )
        .await
        .unwrap();
}

async fn serve(
    address: &str,
    early: Option<u32>,
) -> (
    Connection,
    tokio::sync::mpsc::UnboundedReceiver<Call>,
    Arc<AtomicUsize>,
) {
    serve_gated(address, early, None).await
}

async fn serve_gated(
    address: &str,
    early: Option<u32>,
    version_gate: Option<Arc<VersionGate>>,
) -> (
    Connection,
    tokio::sync::mpsc::UnboundedReceiver<Call>,
    Arc<AtomicUsize>,
) {
    let (tx, rx) = tokio::sync::mpsc::unbounded_channel();
    let closed = Arc::new(AtomicUsize::new(0));
    let connection = serve_interface(
        address,
        PATH,
        Portal {
            calls: tx,
            closed: closed.clone(),
            early,
            version_gate,
        },
    )
    .await;
    connection.request_name(DESKTOP).await.unwrap();
    (connection, rx, closed)
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn portal_hung_method_acknowledgement_is_bounded_and_final() {
    let (_process, address) = dbus();
    let (_server, mut calls, closed) = serve(&address, Some(98)).await;
    let client = connection(&address).await;
    let req = request("{}").unwrap();
    let (_cancel_tx, mut cancel) = watch::channel(false);
    let result = tokio::time::timeout(
        Duration::from_secs(7),
        portal::session(&client, &req, &mut cancel),
    )
    .await
    .unwrap()
    .unwrap();
    assert!(
        matches!(result, Some(Outcome::Failed(message)) if message.contains("acknowledgement"))
    );
    assert!(
        calls.try_recv().is_ok(),
        "the portal actually opened its Request"
    );
    assert_eq!(closed.load(Ordering::SeqCst), 1);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn portal_maps_all_methods_and_subscribes_before_early_response() {
    let (_process, address) = dbus();
    let (release, _) = watch::channel(false);
    let gate = Arc::new(VersionGate {
        entered: tokio::sync::Notify::new(),
        release,
    });
    let (_server, mut calls, _) = serve_gated(&address, Some(1), Some(gate.clone())).await;
    for (body, method) in [
        (
            json!({"mode":"open","multiple":true,"directory":true}),
            "OpenFile",
        ),
        (
            json!({"mode":"save","current_file":"file:///tmp/%FF.md"}),
            "SaveFile",
        ),
        (
            json!({"mode":"save_files","files":["a.md",{"bytes":"%FF.md"}]}),
            "SaveFiles",
        ),
    ] {
        let mut body = body;
        body["current_folder"] = json!("file:///tmp/%FE");
        body["accept_label"] = json!("Pick");
        body["choices"] = json!([{"id":"check","label":"Check","options":[]}]);
        if method != "SaveFiles" {
            body["filters"] = json!([{"name":"Text","patterns":["*.md"],"mime_types":["text/*"]}]);
            body["current_filter"] = json!({"name":"Other","patterns":["*.txt"],"mime_types":[]});
        }
        let request = request(&body.to_string()).unwrap();
        let client = connection(&address).await;
        let (_cancel_tx, mut cancel) = watch::channel(false);
        // Mapping and subscribe-before-call are event assertions. Transport
        // deadlines are exercised by the separate hung-method fixture.
        gate.release.send_replace(false);
        let (result, ()) = tokio::join!(
            portal::session_semantics(&client, &request, &mut cancel),
            async {
                gate.entered.notified().await;
                assert!(
                    calls.try_recv().is_err(),
                    "method preceded version dispatch"
                );
                gate.release.send_replace(true);
            }
        );
        let result = result.unwrap();
        assert_eq!(result, Some(Outcome::Cancelled));
        let call = calls.recv().await.unwrap();
        assert_eq!(call.method, method);
        assert_eq!(
            String::try_from(call.options["accept_label"].try_clone().unwrap()).unwrap(),
            "Pick"
        );
        let folder =
            Vec::<u8>::try_from(call.options["current_folder"].try_clone().unwrap()).unwrap();
        assert_eq!(
            folder,
            if method == "SaveFile" {
                b"/tmp\0".to_vec()
            } else {
                b"/tmp/\xfe\0".to_vec()
            }
        );
        let choices = Vec::<(String, String, Vec<(String, String)>, String)>::try_from(
            call.options["choices"].try_clone().unwrap(),
        )
        .unwrap();
        assert_eq!(choices[0].3, "false");
        if method == "SaveFiles" {
            assert!(!call.options.contains_key("filters"));
            assert_eq!(
                Vec::<Vec<u8>>::try_from(call.options["files"].try_clone().unwrap()).unwrap(),
                [b"a.md\0".to_vec(), b"\xff.md\0".to_vec()]
            );
        } else {
            let filter = <(String, Vec<(u32, String)>)>::try_from(
                call.options["current_filter"].try_clone().unwrap(),
            )
            .unwrap();
            assert_eq!(filter.0, "Other");
        }
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn no_owner_skips_system_and_response_two_reaches_fallback() {
    let (_process, address) = dbus();
    let client = connection(&address).await;
    let req = request("{}").unwrap();
    let (_cancel_tx, mut cancel) = watch::channel(false);
    assert!(
        portal::session(&client, &req, &mut cancel)
            .await
            .unwrap()
            .is_none()
    );
    let (_server, _calls, _) = serve(&address, Some(2)).await;
    let (tx, rx) = mpsc::channel();
    let emitter = Emitter {
        tx,
        ctx: Context::default(),
        viewport: ViewportId::ROOT,
    };
    let mut system_cancel = cancel.clone();
    cascade(
        async { None },
        async {
            portal::session(&client, &req, &mut system_cancel)
                .await
                .unwrap()
        },
        cancel,
        &emitter,
    )
    .await;
    assert!(rx.try_iter().any(|m| matches!(m, Message::Fallback)));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn portal_stall_keeps_frames_running_and_drop_closes_request() {
    let (_process, address) = dbus();
    let (_server, mut calls, closed) = serve(&address, None).await;
    let mut handle = choose(request("{}").unwrap());
    handle.driver = Some(Box::new(move |request, cancel, emitter| {
        runtime().block_on(async {
            let client = connection(&address).await;
            let mut system_cancel = cancel.clone();
            cascade(
                async { None },
                async {
                    portal::session(&client, &request, &mut system_cancel)
                        .await
                        .unwrap()
                },
                cancel,
                &emitter,
            )
            .await;
        });
    }));
    let ctx = Context::default();
    frame(&ctx, ViewportId::ROOT, &mut handle);
    let _call = tokio::time::timeout(Duration::from_secs(5), calls.recv())
        .await
        .unwrap()
        .unwrap();
    // Exceed the connection/probe bound; an open chooser has no user deadline.
    let start = std::time::Instant::now();
    let mut frames = 0;
    while start.elapsed() < IO_BOUND + Duration::from_millis(100) {
        assert!(frame(&ctx, ViewportId::ROOT, &mut handle).is_none());
        frames += 1;
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    assert!(frames > 20);
    assert_eq!(handle.tier(), Tier::System);
    drop(handle);
    tokio::time::timeout(Duration::from_secs(5), async {
        while closed.load(Ordering::SeqCst) == 0 {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn portal_response_zero_preserves_bytes_choices_and_filter() {
    let (_process, address) = dbus();
    let (server, mut calls, _) = serve(&address, None).await;
    let client = connection(&address).await;
    let req = request(r#"{"filters":[{"name":"Text","patterns":["*.md"],"mime_types":[]}],"choices":[{"id":"check","label":"Check","options":[]}]}"#).unwrap();
    let (_cancel_tx, mut cancel) = watch::channel(false);
    let task =
        tokio::spawn(async move { portal::session(&client, &req, &mut cancel).await.unwrap() });
    let call = tokio::time::timeout(Duration::from_secs(5), calls.recv())
        .await
        .expect("portal method was not called")
        .unwrap();
    let mut results = Options::new();
    results.insert(
        "uris".into(),
        OwnedValue::try_from(Value::from(vec!["file:///tmp/%FF.md"])).unwrap(),
    );
    results.insert(
        "choices".into(),
        OwnedValue::try_from(Value::from(vec![("check", "true")])).unwrap(),
    );
    results.insert(
        "current_filter".into(),
        OwnedValue::try_from(Value::from(("Text", vec![(0u32, "*.md")]))).unwrap(),
    );
    server
        .emit_signal(
            Some(call.owner.as_str()),
            call.path.as_str(),
            REQUEST,
            "Response",
            &(0u32, results),
        )
        .await
        .unwrap();
    let Some(Outcome::Chosen {
        paths,
        choices,
        current_filter,
        ..
    }) = tokio::time::timeout(Duration::from_secs(10), task)
        .await
        .expect("portal outcome did not arrive")
        .unwrap()
    else {
        panic!("not chosen")
    };
    assert_eq!(path_bytes(&paths[0]), b"/tmp/\xff.md");
    assert_eq!(choices["check"], "true");
    assert_eq!(current_filter.unwrap().name, "Text");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn portal_malformed_response_zero_is_final_in_the_handle() {
    let (_process, address) = dbus();
    let (_server, _calls, _) = serve(&address, Some(0)).await;
    let mut handle = choose(request("{}").unwrap());
    handle.driver = Some(Box::new(move |req, cancel, emitter| {
        runtime().block_on(async {
            let client = connection(&address).await;
            let mut system_cancel = cancel.clone();
            cascade(
                async { None },
                async {
                    portal::session(&client, &req, &mut system_cancel)
                        .await
                        .unwrap()
                },
                cancel,
                &emitter,
            )
            .await;
        });
    }));
    let ctx = Context::default();
    let outcome = tokio::time::timeout(Duration::from_secs(10), async {
        loop {
            if let Some(answer) = frame(&ctx, ViewportId::ROOT, &mut handle) {
                break answer;
            }
            assert!(handle.fallback.is_none());
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .unwrap();
    assert!(matches!(outcome, Outcome::Failed(_)));
    assert_eq!(handle.tier(), Tier::System);
}

#[test]
fn portal_selected_filter_is_matched_by_name_after_backend_normalisation() {
    let req = request(r#"{"filters":[{"name":"Text","patterns":["*.txt"],"mime_types":[]},{"name":"Images","patterns":["*.[pP][nN][gG]"],"mime_types":[]}]}"#).unwrap();
    let mut values = Options::new();
    values.insert(
        "uris".into(),
        OwnedValue::try_from(Value::from(vec!["file:///tmp/a.png"])).unwrap(),
    );
    // KDE normalises case-pair globs before returning the selected tuple.
    // This filter also differs from the request's initial current_filter.
    values.insert(
        "current_filter".into(),
        OwnedValue::try_from(Value::from(("Images", vec![(0u32, "*.png")]))).unwrap(),
    );
    let Outcome::Chosen { current_filter, .. } = portal::decode(&req, 0, &values).unwrap() else {
        panic!()
    };
    assert_eq!(current_filter, Some(req.filters[1].clone()));
}

#[test]
fn a_portal_save_over_an_existing_file_counts_as_agreed() {
    let here = std::env::current_exe().unwrap();
    let new = here.with_file_name("no such draft.eml");
    for (mode, path, expected) in [
        ("save", &here, true),
        ("save", &new, false),
        ("open", &here, false),
    ] {
        let req = request(&format!(r#"{{"mode":"{mode}"}}"#)).unwrap();
        let mut values = Options::new();
        let uri = files::chooser::file_uri(&path_bytes(path)).unwrap();
        values.insert(
            "uris".into(),
            OwnedValue::try_from(Value::from(vec![uri])).unwrap(),
        );
        let Outcome::Chosen { replace, .. } = portal::decode(&req, 0, &values).unwrap() else {
            panic!()
        };
        assert_eq!(replace, expected, "{mode} {path:?}");
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn portal_dead_response_stream_is_rebuilt_once_before_close_recovery() {
    let (_process, address) = dbus();
    let (server, mut calls, closed) = serve(&address, None).await;
    let client = connection(&address).await;
    let (_tx, mut cancel) = watch::channel(false);
    let (rebuilt_tx, rebuilt) = tokio::sync::oneshot::channel();
    // Six bounded discovery/subscription operations, the method acknowledgement,
    // a possible owner sweep and the rebuilt subscription: nine IO_BOUNDs.
    // Reserve one more IO_BOUND plus five seconds for scheduling on busy workers.
    let budget = IO_BOUND * 10 + Duration::from_secs(5);
    let task = tokio::spawn(async move {
        portal::session_broken_stream(
            &client,
            &request("{}").unwrap(),
            &mut cancel,
            1,
            Some(rebuilt_tx),
        )
        .await
        .unwrap()
    });
    let call = tokio::time::timeout(budget, calls.recv())
        .await
        .unwrap()
        .unwrap();
    tokio::time::timeout(budget, rebuilt)
        .await
        .unwrap()
        .unwrap();
    emit(&server, &call.owner, &call.path, 1).await;
    assert_eq!(
        tokio::time::timeout(budget, task).await.unwrap().unwrap(),
        Some(Outcome::Cancelled)
    );
    assert_eq!(closed.load(Ordering::SeqCst), 0);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn portal_recovery_close_of_an_ended_request_falls_through() {
    let (_process, address) = dbus();
    let (_server, mut calls, closed) = serve(&address, Some(99)).await;
    let client = connection(&address).await;
    let (_tx, mut cancel) = watch::channel(false);
    let task = tokio::spawn(async move {
        portal::session_broken_stream(&client, &request("{}").unwrap(), &mut cancel, 2, None).await
    });
    let _call = tokio::time::timeout(Duration::from_secs(5), calls.recv())
        .await
        .unwrap()
        .unwrap();
    assert!(
        tokio::time::timeout(Duration::from_secs(8), task)
            .await
            .unwrap()
            .unwrap()
            .is_err()
    );
    assert_eq!(closed.load(Ordering::SeqCst), 0);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn portal_close_unknown_method_is_an_acknowledged_end() {
    let (_process, address) = dbus();
    let (server, _, _) = serve(&address, None).await;
    let path = "/org/freedesktop/portal/desktop/request/ended";
    server
        .object_server()
        .at(path, RequestWithoutClose)
        .await
        .unwrap();
    let client = connection(&address).await;
    let result = tokio::time::timeout(
        portal::CLOSE_BOUND + IO_BOUND,
        portal::close(&client, server.unique_name().unwrap().as_str(), path),
    )
    .await
    .expect("portal Close exceeded its teardown bound");
    assert!(result.is_ok(), "received Close result: {result:?}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn portal_close_fast_success_calls_the_request_close_method() {
    let (_process, address) = dbus();
    let closed = Arc::new(AtomicUsize::new(0));
    let path = "/org/freedesktop/portal/desktop/request/fast";
    let server = serve_interface(&address, path, RequestObject(closed.clone())).await;
    let client = connection(&address).await;
    let result = tokio::time::timeout(
        portal::CLOSE_BOUND + IO_BOUND,
        portal::close(&client, server.unique_name().unwrap().as_str(), path),
    )
    .await
    .expect("fast portal Close exceeded its teardown bound");
    assert!(result.is_ok(), "received Close result: {result:?}");
    assert_eq!(closed.load(Ordering::SeqCst), 1, "Close was not dispatched");
}

// Keep the paused clock from auto-advancing while D-Bus needs real I/O.
// The independent wall-clock guard also catches a removed product timeout.
async fn real_time_bound<T>(future: impl std::future::Future<Output = T>) -> T {
    tokio::pin!(future);
    let start = std::time::Instant::now();
    loop {
        tokio::select! {
            biased;
            result = &mut future => return result,
            _ = tokio::task::yield_now() => {}
        }
        assert!(
            start.elapsed() < Duration::from_secs(30),
            "portal fixture stalled"
        );
    }
}

async fn gated_close(unknown_method: bool, answer: bool) {
    let (_process, address) = dbus();
    let path = "/org/freedesktop/portal/desktop/request/gated";
    let (entered_tx, mut entered) = tokio::sync::mpsc::unbounded_channel();
    let (release, gate) = watch::channel(false);
    let server = serve_interface(
        &address,
        path,
        GatedClose {
            entered: entered_tx,
            release: gate,
            unknown_method,
        },
    )
    .await;
    let client = connection(&address).await;
    let owner = server.unique_name().unwrap().as_str().to_owned();
    // Bound the whole call independently of production: a broken Close without
    // its timeout must fail here even when the fake never releases its reply.
    tokio::time::pause();
    let call = async move {
        tokio::time::timeout(
            portal::CLOSE_BOUND + IO_BOUND,
            portal::close(&client, &owner, path),
        )
        .await
        .expect("portal Close hung beyond its teardown bound with the reply gate closed")
    };
    tokio::pin!(call);
    real_time_bound(async {
        tokio::select! {
            result = &mut call => panic!("Close ended before dispatch: {result:?}"),
            entry = entered.recv() => assert_eq!(entry.expect("fake portal Close notification dropped"), path),
        }
        if answer {
            // Deliberately withhold the reply beyond the old discovery/Close bound.
            // The handler-entry signal pins dispatch; only this test opens the gate.
            tokio::time::advance(IO_BOUND + Duration::from_millis(100)).await;
            tokio::select! {
                biased;
                result = &mut call => panic!("Close ended before the fake reply was released: {result:?}"),
                _ = std::future::ready(()) => {}
            }
            release.send_replace(true);
            let result = call.await;
            assert!(result.is_ok(), "received delayed Close result: {result:?}");
        } else {
            // Tokio's timer wheel rounds deadlines to millisecond ticks.
            tokio::time::advance(portal::CLOSE_BOUND + Duration::from_millis(1)).await;
            let result = call.await;
            let error = result.expect_err("Close acknowledged a fake that never replied");
            assert!(
                error
                    .to_string()
                    .contains("portal Close acknowledgement timed out"),
                "received stalled Close error: {error:#}"
            );
            assert!(!*release.borrow(), "never-replying fake was released");
        }
    }).await;
}

#[tokio::test]
async fn portal_close_delayed_unknown_method_is_an_acknowledged_end() {
    gated_close(true, true).await;
}

#[tokio::test]
async fn portal_close_delayed_success_is_an_acknowledged_end() {
    gated_close(false, true).await;
}

#[tokio::test]
async fn portal_close_never_replying_request_is_bounded() {
    gated_close(false, false).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn portal_version_get_does_not_wait_for_unrelated_get_all() {
    let (_process, address) = dbus();
    let (server, mut calls, closed) = serve(&address, Some(99)).await;
    let (release, _) = watch::channel(false);
    let release_guard = ReleaseProperties(release.clone());
    let entered = Arc::new(tokio::sync::Notify::new());
    let gets = Arc::new(AtomicUsize::new(0));
    let enumerations = Arc::new(AtomicUsize::new(0));
    assert!(
        !server
            .object_server()
            .remove::<zbus::fdo::Properties, _>(PATH)
            .await
            .unwrap()
    );
    assert!(
        server
            .object_server()
            .at(
                PATH,
                GatedProperties {
                    release: release.clone(),
                    entered: entered.clone(),
                    gets: gets.clone(),
                    enumerations: enumerations.clone(),
                }
            )
            .await
            .unwrap()
    );

    // Prove over D-Bus that enumeration is pending but version itself responds.
    let probe = connection(&address).await;
    let owner = server.unique_name().unwrap().as_str().to_owned();
    let enumeration_probe = probe.clone();
    let enumeration_owner = owner.clone();
    let enumeration = tokio::spawn(async move {
        enumeration_probe
            .call_method(
                Some(enumeration_owner.as_str()),
                PATH,
                Some("org.freedesktop.DBus.Properties"),
                "GetAll",
                &("org.freedesktop.portal.FileChooser",),
            )
            .await
    });
    tokio::time::timeout(IO_BOUND, entered.notified())
        .await
        .unwrap();
    let reply = tokio::time::timeout(
        IO_BOUND,
        probe.call_method(
            Some(owner.as_str()),
            PATH,
            Some("org.freedesktop.DBus.Properties"),
            "Get",
            &("org.freedesktop.portal.FileChooser", "version"),
        ),
    )
    .await
    .unwrap()
    .unwrap();
    assert_eq!(
        u32::try_from(reply.body().deserialize::<OwnedValue>().unwrap()).unwrap(),
        4
    );
    assert_eq!(gets.load(Ordering::SeqCst), 1);
    assert!(!enumeration.is_finished());

    let client = connection(&address).await;
    let (_tx, mut cancel) = watch::channel(false);
    let task = tokio::spawn(async move {
        portal::session_broken_stream(&client, &request("{}").unwrap(), &mut cancel, 2, None).await
    });
    let call = tokio::time::timeout(Duration::from_secs(5), calls.recv()).await;
    let result = tokio::time::timeout(Duration::from_secs(8), task).await;
    let gate_still_closed = !*release.borrow() && !enumeration.is_finished();
    // Release/reap the probe even when an outcome assertion is about to fail.
    drop(release_guard);
    let values = tokio::time::timeout(IO_BOUND, enumeration)
        .await
        .unwrap()
        .unwrap()
        .unwrap()
        .body()
        .deserialize::<Options>()
        .unwrap();
    assert!(values.contains_key("unrelated"));
    assert!(gate_still_closed);
    assert!(
        matches!(call, Ok(Some(_))),
        "no chooser method; client={result:?}"
    );
    let result = result.unwrap().unwrap();
    assert_eq!(
        result.unwrap_err().to_string(),
        "portal request cancelled after transport failure"
    );
    assert_eq!(closed.load(Ordering::SeqCst), 0);
    assert_eq!(
        gets.load(Ordering::SeqCst),
        2,
        "chooser must read version itself"
    );
    assert_eq!(
        enumerations.load(Ordering::SeqCst),
        1,
        "chooser must not enumerate other properties"
    );
}
