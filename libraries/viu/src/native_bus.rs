// SPDX-License-Identifier: MIT OR Apache-2.0
//! Bounded in-process adaptation of the existing native supervised Bus client.
//! Applications supply their command descriptors and own all command policy.
use crate::notice_queue::NoticeQueue;
use ::bus::{CommandDescriptor, SupervisedClient, native_client::BoundedIncomingEvent};
use mix::{BusHandler, MixError, MixResult, evaluator::BusFuture, value::Value as MixValue};
use serde_json::{Value, json};
use std::{
    collections::BTreeMap,
    rc::Rc,
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, AtomicU8, AtomicU64, Ordering},
        mpsc,
    },
    thread::JoinHandle,
    time::Duration,
};
use tokio::sync::oneshot;

pub struct Request {
    pub dispatch: Arc<Dispatch>,
    pub from: String,
    pub command: String,
    pub args: Value,
    pub body: String,
    pub headers: BTreeMap<String, String>,
    pub caller: Option<Value>,
    /// The connection the request came over, for `$event.generation`.
    pub generation: u64,
    pub reply: oneshot::Sender<(u8, Value)>,
    /// An application can request close for this reply. The owner acts only
    /// after the successful response has actually crossed the native transport.
    pub close_after_reply: Arc<AtomicBool>,
    /// 0 pending, 1 reply crossed the transport, 2 delivery failed/cancelled.
    pub delivery: Arc<AtomicU8>,
    /// A Mix owner may retain this request beyond its callback/admission timeout.
    pub deferred: Arc<AtomicBool>,
}
/// The owner and its deadline settle admission exactly once.
#[derive(Default)]
pub struct Dispatch(AtomicU8);
impl Dispatch {
    pub fn begin(&self) -> bool {
        self.0
            .compare_exchange(0, 1, Ordering::AcqRel, Ordering::Acquire)
            .is_ok()
            || self.0.load(Ordering::Acquire) == 1
    }
    fn expire(&self) -> bool {
        self.0
            .compare_exchange(0, 2, Ordering::AcqRel, Ordering::Acquire)
            .is_err()
            && self.0.load(Ordering::Acquire) == 1
    }
    fn should_close_after_reply(&self, requested: bool, rc: u8, sent: bool) -> bool {
        requested && rc == 0 && sent && self.0.load(Ordering::Acquire) == 1
    }
}
pub(crate) fn timeout_body(code: &str, dispatched: bool, reads: bool) -> Value {
    let mut body = json!({"error_code":code,"dispatched":dispatched,
        "outcome":if dispatched {"may_apply"} else {"dropped"},
        "effect":if reads {"reads"} else {"may_apply"},
        "safe_to_retry":!dispatched || reads});
    if code == "TIMEOUT" {
        body["message"] = json!("deferred request expired");
    }
    body
}
pub struct Notice {
    pub command: String,
    pub args: Value,
    pub headers: BTreeMap<String, String>,
    /// The connection this notice belongs to, as `bus.connected` counts
    /// them, or 0 for a local notice, which came over none. Reaches the
    /// behaviour as `$event.generation`.
    pub generation: u64,
}
/// A name reserved for what this process tells its app: of its own connection,
/// timers, watches, jobs, windows and session. The name picks the handler, so
/// the app can't tell a Bus message of that name from the real one, and none is
/// let in. That holds for a topic of that name as well, its gap markers too.
///
/// An app that registered as `viu` itself has topics of its own under `viu.`.
fn is_own_notice(name: &str, service: &str) -> bool {
    (name.starts_with("viu.") && service != "viu")
        || matches!(name, "bus.overflow" | "bus.hint.completed")
        || mix::is_own_event(name)
}
type SharedClient = tokio::sync::watch::Sender<Option<Arc<SupervisedClient>>>;
fn passive_frame_stats(
    contexts: &Mutex<BTreeMap<String, egui::Context>>,
    args: &Value,
) -> (u8, Value) {
    if !args.is_object() {
        return (10, json!({"error_code":"ARGUMENT"}));
    }
    // Never hold the registry lock while taking an egui context lock: a draw
    // may register its surface while already inside that context.
    let contexts = contexts.lock().unwrap().clone();
    if let Some(output) = args.get("output") {
        let Some(output) = output.as_str() else {
            return (10, json!({"error_code":"ARGUMENT"}));
        };
        return match contexts.get(output) {
            Some(ctx) => (0, toolkit::drive::frame_stats(ctx, egui::ViewportId::ROOT)),
            None => (10, json!({"error_code":"NOT_FOUND"})),
        };
    }
    if contexts.len() == 1 {
        return (
            0,
            toolkit::drive::frame_stats(contexts.values().next().unwrap(), egui::ViewportId::ROOT),
        );
    }
    let surfaces: BTreeMap<_, _> = contexts
        .iter()
        .map(|(name, ctx)| {
            (
                name,
                toolkit::drive::frame_stats(ctx, egui::ViewportId::ROOT),
            )
        })
        .collect();
    (
        0,
        json!({"available":!surfaces.is_empty(), "surfaces":surfaces}),
    )
}
struct Hint {
    id: u64,
    topic: String,
    body: Value,
    probe: Option<String>,
}
type HintFuture =
    std::pin::Pin<Box<dyn std::future::Future<Output = (u64, String, bool, bool)> + Send>>;
#[derive(Clone, Default)]
pub struct Policy {
    pub pid_fallback: bool,
    pub namespace: Option<String>,
    pub text_replies: bool,
    pub unknown_reply: Option<Value>,
    pub bus_metadata_v2: bool,
    #[cfg(feature = "test-support")]
    pub broker_options: Option<::bus::native_client::UnixConnectOptions>,
}

impl Policy {
    fn broker_options(&self) -> Option<::bus::native_client::UnixConnectOptions> {
        #[cfg(feature = "test-support")]
        if self.broker_options.is_some() {
            return self.broker_options.clone();
        }
        None
    }
}

enum Incoming {
    Legacy(::bus::native_client::BoundedIncomingReceiver),
    Verified(::bus::client::BoundedDeliveryReceiver),
}

impl Incoming {
    fn take(client: &SupervisedClient) -> Option<Self> {
        client
            .deliveries_bounded()
            .map(Self::Verified)
            .or_else(|| client.incoming_bounded().map(Self::Legacy))
    }

    async fn recv(&mut self) -> Option<(BoundedIncomingEvent, Option<Value>)> {
        use ::bus::client::BoundedDeliveryEvent;
        match self {
            Self::Legacy(lane) => lane.recv().await.map(|event| (event, None)),
            Self::Verified(lane) => Some(match lane.recv().await? {
                BoundedDeliveryEvent::Overflow { dropped } => {
                    (BoundedIncomingEvent::Overflow { dropped }, None)
                }
                BoundedDeliveryEvent::Command(delivery) => {
                    let caller = delivery.caller_metadata();
                    (
                        BoundedIncomingEvent::Command(delivery.into_command()),
                        caller,
                    )
                }
            }),
        }
    }
}
fn wire_body(value: &Value, text_replies: bool) -> String {
    if text_replies && let Some(text) = value.as_str() {
        return text.to_owned();
    }
    value.to_string()
}
fn canonical_wire(command: &str, registered: &str, namespace: &str) -> Option<String> {
    if matches!(command, "app.describe" | "app.quit") || command.starts_with("viu.") {
        return Some(command.into());
    }
    if command.starts_with(&format!("{registered}.")) {
        return Some(crate::native_registration::rename(
            command, registered, namespace,
        ));
    }
    (!command.contains('.')).then(|| command.to_owned())
}
/// Launch-time activation uses the existing native SDK and compositor path.
pub fn activate_existing(service: &str, command: &str, url: &str) -> Result<bool, String> {
    activate_existing_plan(service, &[json!({"command":command,"body":{}})], url)
}
pub fn activate_existing_plan(
    service: &str,
    operations: &[Value],

    url: &str,
) -> Result<bool, String> {
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .map_err(|e| e.to_string())?;
    runtime.block_on(async {
        let probe = format!("viu-launch-{}", std::process::id());
        let client = match tokio::time::timeout(
            Duration::from_secs(2),
            SupervisedClient::connect_options(&probe, url).connect(),
        )
        .await
        {
            Ok(Ok(client)) => client,
            _ => return Ok(false),
        };
        let result = async {
            let services = client.list_services().await.map_err(|e| e.to_string())?;
            if !services.iter().any(|s| s == service) {
                return Ok(false);
            }
            for operation in operations {
                let (rc, body, error) = client
                    .call_with_headers_raw_within(
                        service,
                        operation["command"]
                            .as_str()
                            .ok_or("activation command required")?,
                        &BTreeMap::new(),
                        &operation["body"].to_string(),
                        Duration::from_secs(10),
                    )
                    .await
                    .map_err(|e| e.to_string())?;
                if rc != 0 {
                    return Err(error.unwrap_or(body));
                }
            }
            Ok(true)
        }
        .await;
        client.close().await;
        result
    })
}

async fn send_hint(native: Arc<SupervisedClient>, hint: Hint) -> (u64, String, bool, bool) {
    let mut frame = ::bus::BusMessage::new();
    frame.set("command", &hint.topic);
    frame.body = hint.body.to_string();
    let headers = BTreeMap::from([
        ("name".into(), hint.topic.clone()),
        ("retain".into(), "false".into()),
    ]);
    let wire = frame.to_wire();
    let result = native
        .call_with_headers_raw_within(
            "noded",
            "topic.publish",
            &headers,
            &wire,
            Duration::from_secs(2),
        )
        .await;
    // The existing host's ping wakes its window/decoration registry after an
    // offered bar. Without this, a window mapped after the registry pass can
    // remain absent from the host's initial titlebar subscription set.
    let probe = if let Some(service) = hint.probe {
        matches!(
            native
                .call_with_headers_raw_within(
                    &service,
                    &format!("{service}.ping"),
                    &BTreeMap::new(),
                    "{}",
                    Duration::from_secs(2)
                )
                .await,
            Ok((0, _, _))
        )
    } else {
        true
    };
    (hint.id, hint.topic, matches!(result, Ok((0, _, _))), probe)
}

pub struct Endpoint {
    name: String,
    pub registration_failed: Arc<AtomicBool>,
    pub requests: mpsc::Receiver<Request>,
    pub notices: Arc<NoticeQueue>,
    pub close_requested: Arc<AtomicBool>,
    pub startup_error: Arc<Mutex<Option<String>>>,
    client: SharedClient,
    runtime_handle: Arc<Mutex<Option<tokio::runtime::Handle>>>,
    stats: Arc<Mutex<BTreeMap<String, egui::Context>>>,
    hints: tokio::sync::mpsc::Sender<Hint>,
    next_hint: AtomicU64,
    stop: Option<oneshot::Sender<()>>,
    thread: Option<JoinHandle<()>>,
}
/// Bundle-authored compatibility for native HELP and ordinary reply deadlines.
#[derive(Clone)]
pub struct RequestPolicy {
    pub help: Option<Value>,
    pub owner_help: bool,
    pub timeout: Duration,
    pub transport: Policy,
    /// `{command, body}` calls this instance makes to its own service once,
    /// after its first registration (the launch plan's open command).
    pub startup_calls: Vec<Value>,
}
impl Default for RequestPolicy {
    fn default() -> Self {
        Self {
            help: None,
            owner_help: false,
            timeout: Duration::from_secs(180),
            transport: Policy::default(),
            startup_calls: Vec::new(),
        }
    }
}
impl Endpoint {
    pub fn offline() -> Self {
        let (_, requests) = mpsc::sync_channel(1);
        let (hints, _) = tokio::sync::mpsc::channel(1);
        Self {
            name: String::new(),
            startup_error: Arc::new(Mutex::new(None)),
            registration_failed: Arc::new(AtomicBool::new(false)),
            requests,
            notices: Arc::default(),
            close_requested: Arc::new(AtomicBool::new(false)),
            client: tokio::sync::watch::channel(None).0,
            runtime_handle: Arc::default(),
            stats: Arc::default(),
            hints,
            next_hint: AtomicU64::new(0),
            stop: None,
            thread: None,
        }
    }
    pub fn start(
        name: String,
        url: String,
        commands: Vec<CommandDescriptor>,
        quit_command: String,
        wake: crate::runtime::Wake,
    ) -> Self {
        Self::start_described(name, url, commands, quit_command, wake, None, false)
    }
    pub fn start_described(
        name: String,
        url: String,
        commands: Vec<CommandDescriptor>,
        quit_command: String,
        wake: crate::runtime::Wake,
        help: Option<Value>,
        owner_help: bool,
    ) -> Self {
        Self::start_policy(
            name,
            url,
            commands,
            quit_command,
            wake,
            RequestPolicy {
                help,
                owner_help,
                ..Default::default()
            },
        )
    }
    pub fn start_described_policy(
        name: String,
        url: String,
        commands: Vec<CommandDescriptor>,
        quit: String,
        wake: Arc<dyn Fn() + Send + Sync>,
        help: Option<Value>,
        transport: Policy,
    ) -> Self {
        Self::start_policy(
            name,
            url,
            commands,
            quit,
            wake,
            RequestPolicy {
                help,
                transport,
                ..Default::default()
            },
        )
    }
    pub fn start_policy(
        name: String,
        url: String,
        commands: Vec<CommandDescriptor>,
        quit_command: String,
        wake: crate::runtime::Wake,
        policy: RequestPolicy,
    ) -> Self {
        let RequestPolicy {
            help,
            owner_help,
            timeout,
            startup_calls,
            ..
        } = policy.clone();
        let (tx, requests) = mpsc::sync_channel(32);
        let notices = Arc::new(NoticeQueue::default());
        let inbox = notices.clone();
        let close_requested = Arc::new(AtomicBool::new(false));
        let registration_failed = Arc::new(AtomicBool::new(false));
        let failed = registration_failed.clone();
        let close = close_requested.clone();
        let startup_error = Arc::new(Mutex::new(None));
        let startup_failed = startup_error.clone();

        let client: SharedClient = tokio::sync::watch::channel(None).0;
        let shared = client.clone();
        let runtime_handle = Arc::new(Mutex::new(None));
        let worker_handle = runtime_handle.clone();
        let (stop, mut stopped) = oneshot::channel();
        let (hints, mut hint_rx) = tokio::sync::mpsc::channel::<Hint>(1);
        let service_name = name.clone();
        let stats: Arc<Mutex<BTreeMap<String, egui::Context>>> = Arc::default();
        let passive_stats = stats.clone();
        let read_commands: std::collections::BTreeSet<_> = commands
            .iter()
            .filter(|d| d.read_only)
            .map(|d| d.name.clone())
            .collect();
        let stats_commands: std::collections::BTreeSet<_> = commands
            .iter()
            .filter(|d| d.read_only && d.name.ends_with(".ui.stats"))
            .map(|d| d.name.clone())
            .collect();
        let thread=std::thread::Builder::new().name("viu-native-bus".into()).spawn(move||{
            let rt=tokio::runtime::Builder::new_current_thread().enable_all().build().expect("native Bus runtime");
            *worker_handle.lock().unwrap() = Some(rt.handle().clone());
            rt.block_on(async move{
                let text_replies=policy.transport.text_replies;
                let pid_fallback=policy.transport.pid_fallback;
                let (registered,native)=if pid_fallback {
                    tokio::select!{_=&mut stopped=>return,c=crate::native_registration::connect(&name,&url,&commands,help.is_none() && !owner_help,true,policy.transport.bus_metadata_v2,policy.transport.broker_options())=>match c{Ok((registered,c))=>(registered,Arc::new(c)),Err(e)=>{eprintln!("native Bus: {e}");failed.store(true,Ordering::Release);*startup_failed.lock().unwrap_or_else(|e|e.into_inner())=Some(e.to_string());close.store(true,Ordering::Release);wake();return;}}}
                } else {
                let options=SupervisedClient::connect_options(&name,&url).with_provenance(crate::native_registration::provenance()).bounded_incoming_rpc(32).fatal_on_registration_rejection(true);
                let options=if help.is_none() && !owner_help{options.with_commands(commands)}else{options};
                let native=tokio::select!{_=&mut stopped=>return,c=crate::native_registration::connect_options(options,policy.transport.bus_metadata_v2,policy.transport.broker_options())=>match c{Ok(c)=>Arc::new(c),Err(e)=>{eprintln!("native Bus: {e}");failed.store(true,Ordering::Release);*startup_failed.lock().unwrap_or_else(|e|e.into_inner())=Some(e.to_string());close.store(e.registration_rejection_typed().is_some(),Ordering::Release);wake();return;}}};

                    (name.clone(),native)
                };
                let Some(mut incoming)=Incoming::take(&native)else{return;};
                shared.send_replace(Some(native.clone()));
                let mut state=native.subscribe_state();
                let post=|notice:Notice|{inbox.push_own(notice);wake();};
                post(Notice{command:"bus.connected".into(),args:json!({"service":registered,"generation":native.connection_generation()}),headers:BTreeMap::new(),generation:native.connection_generation()});
                let mut responses=tokio::task::JoinSet::new();
                if !startup_calls.is_empty(){
                    // Through the broker like any caller, so the behaviour
                    // handles (and replies to) it as an ordinary request.
                    let native=native.clone();let service=registered.clone();let calls=startup_calls.clone();
                    responses.spawn(async move{
                        for call in calls{
                            let Some(command)=call["command"].as_str()else{continue;};
                            match native.call_with_headers_raw_within(&service,command,&BTreeMap::new(),&call["body"].to_string(),timeout).await{
                                Ok((0,_,_))=>{}
                                Ok((rc,body,error))=>eprintln!("viu startup {command}: rc {rc} {}",error.unwrap_or(body)),
                                Err(e)=>eprintln!("viu startup {command}: {e}"),
                            }
                        }
                    });
                }
                let mut publishing:Option<HintFuture>=None;
                loop{
                    let (event, caller)=tokio::select!{
                        _=&mut stopped=>break,
                        _=responses.join_next(),if !responses.is_empty()=>continue,
                        hint=hint_rx.recv(),if publishing.is_none()=>{if let Some(hint)=hint {publishing=Some(Box::pin(send_hint(native.clone(),hint)));}continue;},
                        (id,topic,ok,probe_ok)=async{publishing.as_mut().expect("guarded hint future").await},if publishing.is_some()=>{publishing=None;post(Notice{command:"bus.hint.completed".into(),args:json!({"id":id,"topic":topic,"ok":ok,"probe_ok":probe_ok}),headers:BTreeMap::new(),generation:0});continue;},
                        changed=state.changed()=>{if changed.is_err(){break;}let connected=native.is_connected();if !connected {responses.abort_all();}post(Notice{command:if connected{"bus.connected"}else{"bus.disconnected"}.into(),args:json!({"generation":native.connection_generation(),"service":registered}),headers:BTreeMap::new(),generation:native.connection_generation()});continue;},
                        event=incoming.recv()=>match event{Some(event)=>event,None=>break}
                    };
                    let command=match event{
                        BoundedIncomingEvent::Overflow{dropped}=>{inbox.lost(dropped);wake();continue;},
                        BoundedIncomingEvent::Command(command)=>command
                    };
                    if command.id.is_none() || command.headers.get("type").is_some_and(|kind| kind == "event") {
                        let mut headers = command.headers;
                        let notice = headers.get("topic").cloned().unwrap_or(command.command);
                        if is_own_notice(&notice, &registered) { continue; }
                        headers.insert("type".into(), "event".into());
                        headers.remove("id");
                        headers.insert("from".into(), command.from);
                        // The connection that delivered it, as `bus.connected`
                        // counts them: an older one for a delivery queued
                        // before a drop and drained after the reconnect.
                        let bytes = command.body.len()
                            + headers.iter().map(|(name, value)| name.len() + value.len()).sum::<usize>();
                        inbox.push(Notice { command: notice, args: command.args, headers, generation: command.generation }, bytes);
                        wake();
                        continue;
                    }
                    toolkit::debug::received(&name,&command.command);
                    if command.command=="HELP" && command.args.is_object()&& let Some(help)=&help {let _=native.respond(&command,0,&help.to_string()).await;continue;}
                    if close.load(Ordering::Acquire){let _=native.respond(&command,10,&json!({"error_code":"CLOSING"}).to_string()).await;continue;}
                    if responses.len()>=32{let _=native.respond(&command,10,&json!({"error_code":"BUSY"}).to_string()).await;continue;}
                    let routed=if let Some(namespace)=&policy.transport.namespace {
                        match canonical_wire(&command.command,&registered,namespace) {
                            Some(command)=>command,
                            None=>{let body=policy.transport.unknown_reply.clone().unwrap_or_else(||json!({"error_code":"UNKNOWN_COMMAND"}));let _=native.respond(&command,10,&wire_body(&body,text_replies)).await;continue;}
                        }
                    } else {crate::native_registration::rename(&command.command,&registered,&name)};
                    if stats_commands.contains(&routed) && command.args.get("viewport").is_none() {
                        let mut answer = passive_frame_stats(&passive_stats, &command.args);
                        if answer.0 == 0 { answer.1["bus"] = inbox.stats(); }
                        let _ = native.respond(&command, answer.0, &wire_body(&answer.1,text_replies)).await;
                        continue;
                    }
                    let (reply,response)=oneshot::channel();
                    let close_after_reply=Arc::new(AtomicBool::new(false));
                    let delivery=Arc::new(AtomicU8::new(0));
                    let deferred=Arc::new(AtomicBool::new(false));
                    let dispatch=Arc::new(Dispatch::default());
                    let reads=read_commands.contains(&routed);
                    let request=Request{dispatch:dispatch.clone(),from:command.from.clone(),command:routed,args:if command.body.is_empty(){json!({})}else{command.args.clone()},body:command.body.clone(),headers:command.headers.clone(),caller,generation:command.generation,reply,close_after_reply:close_after_reply.clone(),delivery:delivery.clone(),deferred:deferred.clone()};
                    let admitted=tx.try_send(request).is_ok();
                    if admitted{wake();}
                    let native=native.clone();let wake=wake.clone();let close=close.clone();let quit=command.command==quit_command;let service=name.clone();
                    responses.spawn(async move{
                        let ack=Delivery{state:delivery,wake:wake.clone()};
                        let mut response=response;
                        let answer=if admitted{match tokio::time::timeout(timeout,&mut response).await{Ok(Ok(value))=>value,Err(_) if deferred.load(Ordering::Acquire)=>response.await.unwrap_or((20,json!({"error_code":"OWNER_CLOSED"}))),_=>(20,timeout_body("OWNER_TIMEOUT",dispatch.expire(),reads))}}else{(10,json!({"error_code":"BUSY"}))};
                        toolkit::debug::answered(&service,&command.command,answer.0);

                        let sent=matches!(tokio::time::timeout(Duration::from_secs(2),native.respond(&command,answer.0,&wire_body(&answer.1,text_replies))).await,Ok(Ok(())));
                        ack.state.store(if sent{1}else{2},Ordering::Release);wake();
                        if dispatch.should_close_after_reply(quit||close_after_reply.load(Ordering::Acquire),answer.0,sent){close.store(true,Ordering::Release);wake();}
                    });
                }
                responses.abort_all();while responses.join_next().await.is_some(){}
                drop(publishing);
                shared.send_replace(None);
                native.close().await;
            });
        }).expect("start native Bus owner");
        Self {
            name: service_name,
            requests,
            notices,
            close_requested,
            registration_failed,

            startup_error,
            client,
            runtime_handle,
            stats,
            hints,
            next_hint: AtomicU64::new(0),
            stop: Some(stop),
            thread: Some(thread),
        }
    }
    /// Register a host surface for read-only snapshots without an owner wake.
    pub fn stats_surface(&self, output: String, ctx: egui::Context) {
        self.stats.lock().unwrap().insert(output, ctx);
    }
    /// Retire a removed layer surface's passive snapshot.
    pub fn remove_stats_surface(&self, output: &str) {
        self.stats.lock().unwrap().remove(output);
    }
    /// Construct on the Mix worker. It shares the existing native connection;
    /// it creates no broker, socket, dispatcher or secondary service identity.
    pub fn backend(&self) -> crate::runtime::BackendFactory {
        let client = self.client.clone();
        let enabled = self.thread.is_some();
        Box::new(move || Rc::new(Bridge { client, enabled }))
    }
    pub fn backend_maker(&self) -> crate::runtime::BackendMaker {
        let shared = self.client.clone();
        let enabled = self.thread.is_some();
        Arc::new(move || {
            let client = shared.clone();
            Box::new(move || Rc::new(Bridge { client, enabled }))
        })
    }
    pub fn client(&self) -> Option<Arc<SupervisedClient>> {
        self.client.borrow().clone()
    }
    pub(crate) fn runtime_handle(&self) -> Option<tokio::runtime::Handle> {
        self.runtime_handle.lock().unwrap().clone()
    }
    pub fn service(&self) -> &str {
        &self.name
    }
    /// One bounded topic-publication slot on this same native connection.
    /// The owner coalesces data and retries a refused/failed hint; no transport
    /// or service identity is created. Completion is a native owner notice.
    pub fn hint(&self, topic: String, body: Value) -> Result<(), String> {
        self.hint_tracked(topic, body).map(|_| ())
    }
    pub(crate) fn hint_tracked(&self, topic: String, body: Value) -> Result<u64, String> {
        self.queue_hint(topic, body, None)
    }
    /// The same one-slot native hint lane, with a bounded existing-host ping.
    /// At most one future runs; normal requests remain independently serviced.
    pub fn hint_with_probe(
        &self,
        topic: String,
        body: Value,
        service: String,
    ) -> Result<(), String> {
        if service.is_empty()
            || service.len() > 64
            || !service
                .bytes()
                .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
        {
            return Err("invalid native probe service".into());
        }
        self.queue_hint(topic, body, Some(service)).map(|_| ())
    }
    fn queue_hint(&self, topic: String, body: Value, probe: Option<String>) -> Result<u64, String> {
        if topic.is_empty() || topic.len() > 256 || body.to_string().len() > 4096 {
            return Err("hint exceeds topic/body budget".into());
        }
        let id = self.next_hint.fetch_add(1, Ordering::Relaxed);
        self.hints
            .try_send(Hint {
                id,
                topic,
                body,
                probe,
            })
            .map_err(|_| "native hint slot is busy or closed".to_owned())?;
        Ok(id)
    }
}
struct Delivery {
    state: Arc<AtomicU8>,
    wake: crate::runtime::Wake,
}
impl Drop for Delivery {
    fn drop(&mut self) {
        let _ = self
            .state
            .compare_exchange(0, 2, Ordering::AcqRel, Ordering::Acquire);
        (self.wake)();
    }
}
impl Drop for Endpoint {
    fn drop(&mut self) {
        if let Some(stop) = self.stop.take() {
            let _ = stop.send(());
        }
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

fn failure(error: impl ToString) -> MixError {
    MixError::RuntimeError {
        msg: error.to_string(),
        span: None,
    }
}
struct SendOnly {
    target: String,
    command: String,
    body: String,
    timeout: Duration,
}
impl SendOnly {
    fn decode(spec: &Value) -> MixResult<Self> {
        let name = |key: &str, limit: usize| -> MixResult<String> {
            spec[key]
                .as_str()
                .filter(|s| {
                    !s.is_empty()
                        && s.len() <= limit
                        && s.bytes()
                            .all(|b| b.is_ascii_alphanumeric() || b"-_.".contains(&b))
                })
                .map(str::to_owned)
                .ok_or_else(|| failure(format!("native.send requires a bounded {key}")))
        };
        let timeout = match spec.get("timeout") {
            None => 2.0,
            Some(v) => v
                .as_f64()
                .ok_or_else(|| failure("native.send timeout must be numeric"))?,
        };
        if !timeout.is_finite() || !(0.1..=180.0).contains(&timeout) {
            return Err(failure("native.send timeout must be 0.1..180 seconds"));
        }
        let body = spec["body"].to_string();
        if body.len() > 1_048_576 {
            return Err(failure("native.send body exceeds budget"));
        }
        Ok(Self {
            target: name("target", 64)?,
            command: name("command", 256)?,
            body,
            timeout: Duration::from_secs_f64(timeout),
        })
    }
    async fn dispatch(self, native: Arc<SupervisedClient>) -> Result<(), String> {
        tokio::time::timeout(
            self.timeout,
            native.send_with_headers(&self.target, &self.command, &BTreeMap::new(), &self.body),
        )
        .await
        .map_err(|_| "native.send transport timeout".to_owned())?
        .map_err(|e| e.to_string())
    }
}
pub struct Bridge {
    client: SharedClient,
    enabled: bool,
}
impl Bridge {
    fn native(&self) -> MixResult<Arc<SupervisedClient>> {
        self.client
            .borrow()
            .clone()
            .ok_or_else(|| failure("native Bus not connected"))
    }
    /// Behaviour loading runs alongside initial registration. Subscriptions
    /// are declarations, so wait for that registration (or a reconnect) rather
    /// than permanently poisoning the evaluator on a transient transport edge.
    /// Ordinary RPCs retain their existing fail-fast semantics.
    async fn subscription(&self, topic: &str, subscribe: bool) -> MixResult<()> {
        // An explicitly offline host has no registration to await. Apps such
        // as OSD rely on this immediate refusal to arm their own retry timer.
        if !self.enabled {
            return Err(failure("native Bus not connected"));
        }
        tokio::time::timeout(Duration::from_secs(10), async {
            let mut ready = self.client.subscribe();
            let native = loop {
                if let Some(native) = ready.borrow_and_update().clone() {
                    break native;
                }
                ready.changed().await.map_err(failure)?;
            };
            let mut state = native.subscribe_state();
            loop {
                use ::bus::{ClientError, ConnState, SupervisedError};
                let current = *state.borrow_and_update();
                match current {
                    ConnState::Fatal | ConnState::ShuttingDown => {
                        return Err(failure("native Bus subscription stopped"));
                    }
                    ConnState::Connected => {}
                    _ => {
                        state.changed().await.map_err(failure)?;
                        continue;
                    }
                }
                let result = if subscribe {
                    native.subscribe_topic(topic).await
                } else {
                    native.unsubscribe_topic(topic).await
                };
                match result {
                    Ok(()) => return Ok(()),
                    Err(SupervisedError::Disconnected) => {}
                    Err(SupervisedError::Transport(ClientError::Closed | ClientError::Send(_))) => {
                    }
                    Err(error) => return Err(failure(error)),
                }
                // The failed socket can precede the supervisor's state edge.
                // Wait for it; successful subscriptions are already replayed
                // transactionally by the supervised client on the next dial.
                state.changed().await.map_err(failure)?;
            }
        })
        .await
        .map_err(|_| failure("native Bus subscription timed out"))?
    }
    fn payload(
        command: &str,
        args: &MixValue,
    ) -> MixResult<(BTreeMap<String, String>, String, bool)> {
        Self::payload_mode(command, args, false)
    }
    fn payload_mode(
        command: &str,
        args: &MixValue,
        all_headers: bool,
    ) -> MixResult<(BTreeMap<String, String>, String, bool)> {
        if let MixValue::Map(map) = args {
            let route = all_headers
                || map.contains_key("body")
                || (command.contains(".props.") && map.contains_key("namespace"));
            if route
                && map
                    .values()
                    .any(|v| matches!(v, MixValue::Bytes(_) | MixValue::Buffer(_)))
            {
                return Err(failure(
                    "native Bus headers/body do not accept bytes; encode them explicitly",
                ));
            }
        }
        let args = crate::runtime::to_json(args)?;
        let mut headers = BTreeMap::new();
        let header_route = (all_headers && args.is_object())
            || args.get("body").is_some()
            || (command.contains(".props.") && args.get("namespace").is_some());
        let body = if header_route {
            if let Some(map) = args.as_object() {
                for (key, value) in map {
                    if key != "body" && key != "timeout" && key != "reply_mode" && !value.is_null()
                    {
                        headers.insert(
                            key.clone(),
                            value
                                .as_str()
                                .map(str::to_owned)
                                .unwrap_or_else(|| value.to_string()),
                        );
                    }
                }
            }
            match args.get("body") {
                None => String::new(),
                Some(Value::String(body)) => body.clone(),
                Some(body) => body.to_string(),
            }
        } else if args.is_null() {
            String::new()
        } else {
            args.to_string()
        };
        Ok((headers, body, header_route))
    }
    async fn call_parts(
        &self,
        target: &str,
        command: &str,
        args: &MixValue,
    ) -> MixResult<(i32, MixValue, MixValue)> {
        let raw = crate::runtime::to_json(args)?["reply_mode"] == "raw";
        let native = match self.native() {
            Ok(native) => native,
            Err(error) if raw => return raw_transport_parts(error.to_string(), false),
            Err(error) => return Err(error),
        };
        // A local, send-only request on the existing supervised connection.
        // Unlike emit this retains request framing, and unlike RPC it never
        // waits for a recipient response. The application owns payload policy.
        if target == "viu-local" && command == "native.send.batch" {
            let spec = crate::runtime::to_json(args)?;
            let messages = spec["messages"]
                .as_array()
                .filter(|m| !m.is_empty() && m.len() <= 32)
                .ok_or_else(|| failure("native.send.batch requires 1..32 messages"))?;
            // Preflight the whole batch before any message crosses the Bus.
            let messages = messages
                .iter()
                .map(SendOnly::decode)
                .collect::<MixResult<Vec<_>>>()?;
            let mut running = tokio::task::JoinSet::new();
            let mut results = vec![Value::Null; messages.len()];
            for (index, message) in messages.into_iter().enumerate() {
                let native = native.clone();
                running.spawn(async move { (index, message.dispatch(native).await) });
            }
            while let Some(result) = running.join_next().await {
                let (index, result) = result.map_err(failure)?;
                results[index] = match result {
                    Ok(()) => json!({"dispatched":true}),
                    Err(error) => json!({"dispatched":false,"error":error}),
                };
            }
            let result = crate::runtime::from_json(json!({"results":results}))?;
            return Ok((0, result.clone(), result));
        }
        if target == "viu-local" && command == "native.send" {
            SendOnly::decode(&crate::runtime::to_json(args)?)?
                .dispatch(native)
                .await
                .map_err(failure)?;
            let sent = crate::runtime::from_json(json!({"dispatched":true}))?;
            return Ok((0, sent.clone(), sent));
        }
        let timeout = crate::runtime::to_json(args)?["timeout"]
            .as_f64()
            .unwrap_or(10.0);
        if !timeout.is_finite() || !(0.1..=86_400.0).contains(&timeout) {
            return Err(failure("native timeout must be 0.1..86400 seconds"));
        }
        let (headers, body, header_route) = Self::payload(command, args)?;
        let received = native
            .call_with_headers_raw_within(
                target,
                command,
                &headers,
                &body,
                Duration::from_secs_f64(timeout),
            )
            .await;
        let (rc, body, error) = match received {
            Ok(reply) => reply,
            Err(error) if raw => {
                let unknown = !matches!(
                    error,
                    ::bus::client::SupervisedError::Disconnected
                        | ::bus::client::SupervisedError::ShuttingDown
                );
                return raw_transport_parts(error.to_string(), unknown);
            }
            Err(error) => return Err(failure(error)),
        };
        if raw {
            return raw_reply_parts(rc, body, error);
        }
        reply_parts(rc, body, error, header_route)
    }
}
impl BusHandler for Bridge {
    fn send<'a>(
        &'a self,
        target: &'a str,
        command: &'a str,
        args: &'a MixValue,
    ) -> BusFuture<'a, MixResult<(i32, MixValue)>> {
        Box::pin(async move {
            let (rc, result, _) = self.call_parts(target, command, args).await?;
            Ok((rc, result))
        })
    }
    fn send_with_reply<'a>(
        &'a self,
        target: &'a str,
        command: &'a str,
        args: &'a MixValue,
    ) -> BusFuture<'a, MixResult<(i32, MixValue, MixValue)>> {
        Box::pin(async move { self.call_parts(target, command, args).await })
    }
    fn emit<'a>(
        &'a self,
        target: &'a str,
        command: &'a str,
        args: &'a MixValue,
    ) -> BusFuture<'a, MixResult<()>> {
        Box::pin(async move {
            let native = self.native()?;
            let (mut headers, body, _) = Self::payload_mode(command, args, true)?;
            headers.insert("type".into(), "event".into());
            native
                .send_with_headers(target, command, &headers, &body)
                .await
                .map_err(failure)
        })
    }
    fn port_exists<'a>(&'a self, target: &'a str) -> BusFuture<'a, MixResult<bool>> {
        Box::pin(async move {
            Ok(self
                .native()?
                .list_services()
                .await
                .map_err(failure)?
                .iter()
                .any(|s| s == target))
        })
    }
    fn next_incoming<'a>(&'a self) -> BusFuture<'a, Option<mix::evaluator::IncomingEvent>> {
        Box::pin(async { None })
    }
    fn subscribe_topic<'a>(&'a self, topic: &'a str) -> BusFuture<'a, MixResult<()>> {
        Box::pin(async move { self.subscription(topic, true).await })
    }
    fn unsubscribe_topic<'a>(&'a self, topic: &'a str) -> BusFuture<'a, MixResult<()>> {
        Box::pin(async move { self.subscription(topic, false).await })
    }
}

// Keep Mix's established result/reply distinction and exact peer rc. Header
// routing preserves structured refusals; JSON-body RPC preserves its message
// result. Both retain every parsed field in $reply, including JSON strings.
fn raw_reply_parts(
    rc: u8,
    body: String,
    error: Option<String>,
) -> MixResult<(i32, MixValue, MixValue)> {
    let envelope = crate::runtime::from_json(json!({"rc":rc,"body":body,"error":error}))?;
    Ok((i32::from(rc), envelope.clone(), envelope))
}

fn raw_transport_parts(
    message: String,
    outcome_unknown: bool,
) -> MixResult<(i32, MixValue, MixValue)> {
    let envelope = crate::runtime::from_json(
        json!({"rc":-1,"body":"","error":message,"transport_error":message,"outcome_unknown":outcome_unknown,"retried":false}),
    )?;
    Ok((-1, envelope.clone(), envelope))
}

fn reply_parts(
    rc: u8,
    body: String,
    error: Option<String>,
    header_route: bool,
) -> MixResult<(i32, MixValue, MixValue)> {
    let parsed = serde_json::from_str::<Value>(&body).ok();
    let reply = crate::runtime::from_json(parsed.clone().unwrap_or(Value::Null))?;
    if rc < 10 {
        let result = match parsed {
            Some(value) => crate::runtime::from_json(value)?,
            None if body.is_empty() => MixValue::Nil,
            None => MixValue::String(body),
        };
        return Ok((i32::from(rc), result, reply));
    }
    if header_route
        && parsed
            .as_ref()
            .is_some_and(|v| v.get("error_code").is_some())
    {
        return Ok((i32::from(rc), reply.clone(), reply));
    }
    let message = if header_route {
        parsed
            .as_ref()
            .and_then(|v| v.get("message").or_else(|| v.get("error")))
            .and_then(Value::as_str)
            .map(str::to_owned)
            .or(error)
            .unwrap_or_else(|| {
                if body.is_empty() {
                    format!("rc={rc} (no error body)")
                } else {
                    body
                }
            })
    } else {
        error.unwrap_or_else(|| {
            parsed
                .as_ref()
                .and_then(|v| v.get("error"))
                .and_then(Value::as_str)
                .map(str::to_owned)
                .unwrap_or_else(|| {
                    if body.trim().is_empty() {
                        "unknown error".into()
                    } else {
                        body.trim().into()
                    }
                })
        })
    };
    Ok((i32::from(rc), MixValue::String(message), reply))
}

pub fn activate_existing_commands(
    service: &str,
    commands: &[(&str, Value)],
    url: &str,
) -> Result<bool, String> {
    let operations = commands
        .iter()
        .map(|(command, body)| json!({"command":command,"body":body}))
        .collect::<Vec<_>>();
    activate_existing_plan(service, &operations, url)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[tokio::test]
    async fn directed_events_reach_the_notice_lane_even_with_a_legacy_id() {
        use ::bus::native_client::NodedClient;

        let broker = test_broker::Broker::start();
        let endpoint = Endpoint::start(
            "reader".into(),
            broker.url.clone(),
            Vec::new(),
            "app.quit".into(),
            Arc::new(|| {}),
        );
        tokio::time::timeout(Duration::from_secs(5), async {
            while endpoint.client().is_none() {
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
        })
        .await
        .unwrap();
        let caller = NodedClient::connect_anonymous(&broker.url).await.unwrap();
        for id in [None, Some("legacy-event")] {
            let mut event = ::bus::BusMessage::new()
                .with_header("type", "event")
                .with_header("to", "reader")
                .with_header("command", "article.changed")
                .with_body(r#"{"id":42}"#);
            if let Some(id) = id {
                event.set("id", id);
            }
            caller.send_raw(&event).await.unwrap();
            let notice = tokio::time::timeout(Duration::from_secs(3), async {
                loop {
                    match endpoint.notices.try_recv() {
                        Some(notice) if notice.command != "bus.connected" => break notice,
                        _ => tokio::time::sleep(Duration::from_millis(5)).await,
                    }
                }
            })
            .await
            .unwrap();
            assert_eq!(notice.command, "article.changed");
            assert_eq!(notice.args, json!({"id":42}));
            assert!(!notice.headers.contains_key("id"));
            assert!(endpoint.requests.try_recv().is_err());
        }
        caller.close().await;
    }

    #[test]
    fn an_app_called_viu_keeps_its_own_topics() {
        assert!(is_own_notice("viu.macros.finished", "workshop"));
        assert!(!is_own_notice("viu.macros.finished", "viu"));
        assert!(!is_own_notice("viui.changed", "workshop"));
        assert!(is_own_notice("timer.tick", "viu"));
        assert!(is_own_notice("bus.overflow", "viu"));
    }

    #[tokio::test]
    async fn no_client_can_send_a_notice_of_the_apps_own() {
        use ::bus::native_client::NodedClient;

        let broker = test_broker::Broker::start();
        let endpoint = Endpoint::start(
            "reader".into(),
            broker.url.clone(),
            Vec::new(),
            "app.quit".into(),
            Arc::new(|| {}),
        );
        let next = async || {
            tokio::time::timeout(Duration::from_secs(5), async {
                loop {
                    match endpoint.notices.try_recv() {
                        Some(notice) => break notice,
                        None => tokio::time::sleep(Duration::from_millis(5)).await,
                    }
                }
            })
            .await
            .unwrap()
        };
        // The real one arrives.
        assert_eq!(next().await.command, "bus.connected");
        let caller = NodedClient::connect_anonymous(&broker.url).await.unwrap();
        let send = async |headers: &[(&str, &str)], n: usize| {
            let mut event = ::bus::BusMessage::new()
                .with_header("type", "event")
                .with_header("to", "reader")
                .with_body(&json!({ "n": n }).to_string());
            for (name, value) in headers {
                event.set(name, value);
            }
            caller.send_raw(&event).await.unwrap();
        };
        for (n, name) in [
            "bus.connected",
            "bus.disconnected",
            "bus.overflow",
            "bus.hint.completed",
            "timer.tick",
            "proc.line",
            "fs.changed",
            "viu.timer",
            "viu.session",
            "viu.job.completed",
        ]
        .into_iter()
        .enumerate()
        {
            send(&[("command", name)], n).await;
            send(&[("command", "article.changed"), ("topic", name)], n).await;
            // One sender's events keep their order: the next to arrive is
            // this one, or a forged one got in.
            send(&[("command", "article.changed")], n).await;
            let notice = next().await;
            assert_eq!(
                (notice.command.as_str(), &notice.args["n"]),
                ("article.changed", &json!(n)),
                "{name}"
            );
        }
        // Word of lost records keeps the name of its topic.
        let marker = [
            ("command", "timer.tick"),
            ("topic", "article.news"),
            ("gap", "true"),
        ];
        send(&marker, 0).await;
        let notice = next().await;
        assert_eq!(notice.command, "article.news");
        assert_eq!(notice.headers["gap"], "true");
        caller.close().await;
    }

    #[tokio::test]
    async fn a_burst_waits_for_an_app_that_is_busy() {
        use ::bus::native_client::NodedClient;

        let broker = test_broker::Broker::start();
        let endpoint = Endpoint::start(
            "reader".into(),
            broker.url.clone(),
            Vec::new(),
            "app.quit".into(),
            Arc::new(|| {}),
        );
        tokio::time::timeout(Duration::from_secs(5), async {
            while endpoint.client().is_none() {
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
        })
        .await
        .unwrap();
        // The app reads nothing until all are here or lost. Sent in parts that
        // fit the broker's own queue of 256: what it drops, nobody is told of.
        const BURST: u64 = 2000;
        const PART: u64 = 128;
        let caller = NodedClient::connect_anonymous(&broker.url).await.unwrap();
        for n in 0..BURST {
            let event = ::bus::BusMessage::new()
                .with_header("type", "event")
                .with_header("to", "reader")
                .with_header("command", "article.changed")
                .with_body(&json!({ "n": n }).to_string());
            caller.send_raw(&event).await.unwrap();
            if (n + 1) % PART == 0 || n + 1 == BURST {
                tokio::time::timeout(Duration::from_secs(10), async {
                    while endpoint.notices.accounted() <= n {
                        tokio::time::sleep(Duration::from_millis(1)).await;
                    }
                })
                .await
                .expect("every event arrives or is counted");
            }
        }
        let (mut seen, mut lost) = (Vec::new(), 0);
        let end = std::time::Instant::now() + Duration::from_secs(10);
        while seen.len() as u64 + lost < BURST && std::time::Instant::now() < end {
            let Some(notice) = endpoint.notices.try_recv() else {
                tokio::time::sleep(Duration::from_millis(5)).await;
                continue;
            };
            match notice.command.as_str() {
                "article.changed" => seen.push(notice.args["n"].as_u64().unwrap()),
                "bus.overflow" => lost += notice.args["dropped"].as_u64().unwrap(),
                _ => {}
            }
        }
        // Not where: the client hands its own loss over ahead of older events.
        println!("burst of {BURST}: {} arrived, {lost} lost", seen.len());
        assert_eq!(seen.len() as u64 + lost, BURST, "every loss is told");
        assert!(seen.len() > 32, "only {} arrived", seen.len());
        assert!(seen.is_sorted_by(|a, b| a < b), "in order");
        caller.close().await;
    }

    #[tokio::test]
    async fn a_full_inbox_still_hears_of_a_lost_connection_and_the_new_one() {
        let mut broker = test_broker::Broker::bounce_stable();
        let endpoint = Endpoint::start(
            "reader".into(),
            broker.url.clone(),
            Vec::new(),
            "app.quit".into(),
            Arc::new(|| {}),
        );
        // The state of the connection runs ahead of its notice: wait for that.
        let told = async |command: &str| {
            tokio::time::timeout(Duration::from_secs(10), async {
                while endpoint.notices.last().as_deref() != Some(command) {
                    tokio::time::sleep(Duration::from_millis(5)).await;
                }
            })
            .await
            .unwrap_or_else(|_| panic!("no {command}"));
        };
        told("bus.connected").await;
        assert_eq!(
            endpoint.notices.try_recv().unwrap().command,
            "bus.connected"
        );
        let full = crate::notice_queue::MAX_NOTICES;
        for n in 0..full + 1 {
            endpoint.notices.push(
                Notice {
                    command: "article.changed".into(),
                    args: json!({ "n": n }),
                    headers: BTreeMap::new(),
                    generation: 1,
                },
                8,
            );
        }
        broker.stop();
        told("bus.disconnected").await;
        broker.bounce();
        told("bus.connected").await;
        let told: Vec<_> = std::iter::from_fn(|| endpoint.notices.try_recv())
            .skip(full)
            .map(|notice| (notice.command, notice.args["generation"].as_u64()))
            .collect();
        assert_eq!(told[0], ("bus.overflow".into(), None));
        assert_eq!(told[1].0, "bus.disconnected");
        assert_eq!(told[2], ("bus.connected".into(), Some(2)));
        assert_eq!(told.len(), 3);
    }

    #[tokio::test]
    async fn notices_say_which_connection_they_came_over() {
        use ::bus::native_client::NodedClient;

        // Every `bus.connected` counts its connection, the first one too, and
        // a delivery carries the count of the connection it came over: the
        // same count, so a behaviour can tell a delivery queued before a drop
        // from one of the connection it last heard of.
        let mut broker = test_broker::Broker::bounce_stable();
        let endpoint = Endpoint::start(
            "reader".into(),
            broker.url.clone(),
            Vec::new(),
            "app.quit".into(),
            Arc::new(|| {}),
        );
        for generation in 1..=2u64 {
            if generation == 2 {
                broker.stop();
                broker.bounce();
            }
            tokio::time::timeout(Duration::from_secs(10), async {
                loop {
                    match endpoint.notices.try_recv() {
                        Some(notice) if notice.command == "bus.connected" => {
                            assert_eq!(notice.generation, generation);
                            assert_eq!(notice.args["generation"], json!(generation));
                            break;
                        }
                        _ => tokio::time::sleep(Duration::from_millis(5)).await,
                    }
                }
            })
            .await
            .unwrap();
            let caller = NodedClient::connect_anonymous(&broker.url).await.unwrap();
            let event = ::bus::BusMessage::new()
                .with_header("type", "event")
                .with_header("to", "reader")
                .with_header("command", "article.changed")
                .with_body(r#"{"id":42}"#);
            caller.send_raw(&event).await.unwrap();
            let notice = tokio::time::timeout(Duration::from_secs(3), async {
                loop {
                    match endpoint.notices.try_recv() {
                        Some(notice) if notice.command == "article.changed" => break notice,
                        _ => tokio::time::sleep(Duration::from_millis(5)).await,
                    }
                }
            })
            .await
            .unwrap();
            assert_eq!(notice.generation, generation);
            // A directed request says it too.
            let request = ::bus::BusMessage::new()
                .with_header("type", "request")
                .with_header("to", "reader")
                .with_header("command", "article.read")
                .with_header("id", "read-1")
                .with_body("{}");
            caller.send_raw(&request).await.unwrap();
            let request = tokio::time::timeout(Duration::from_secs(3), async {
                loop {
                    match endpoint.requests.try_recv() {
                        Ok(request) => break request,
                        _ => tokio::time::sleep(Duration::from_millis(5)).await,
                    }
                }
            })
            .await
            .unwrap();
            assert_eq!(request.command, "article.read");
            assert_eq!(request.generation, generation);
            caller.close().await;
        }
    }

    #[test]
    fn timeout_and_dispatch_agree_under_a_race() {
        for _ in 0..128 {
            let state = Arc::new(Dispatch::default());
            let barrier = Arc::new(std::sync::Barrier::new(2));
            let worker = {
                let state = state.clone();
                let barrier = barrier.clone();
                std::thread::spawn(move || {
                    barrier.wait();
                    state.begin()
                })
            };
            barrier.wait();
            let dispatched = state.expire();
            assert_eq!(worker.join().unwrap(), dispatched);
            assert_eq!(state.begin(), dispatched);
            for reads in [false, true] {
                let body = timeout_body("TIMEOUT", dispatched, reads);
                assert_eq!(body["safe_to_retry"], !dispatched || reads);
                assert_eq!(
                    body["outcome"],
                    if dispatched { "may_apply" } else { "dropped" }
                );
            }
        }
    }
    #[test]
    fn only_a_dispatched_successful_and_delivered_quit_may_close() {
        let fresh = Dispatch::default();
        assert!(!fresh.should_close_after_reply(true, 0, true));
        assert!(!fresh.expire());
        assert!(!fresh.begin());
        assert!(!fresh.should_close_after_reply(true, 0, true));
        assert!(!fresh.should_close_after_reply(true, 20, true));

        let dispatched = Dispatch::default();
        assert!(dispatched.begin());
        assert!(dispatched.expire());
        assert!(dispatched.should_close_after_reply(true, 0, true));
        assert!(!dispatched.should_close_after_reply(false, 0, true));
        assert!(!dispatched.should_close_after_reply(true, 20, true));
        assert!(!dispatched.should_close_after_reply(true, 0, false));
    }
    #[test]
    fn explicitly_offline_subscriptions_fail_without_waiting_for_registration() {
        let endpoint = Endpoint::offline();
        let bridge = endpoint.backend()();
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        rt.block_on(async {
            for subscribe in [true, false] {
                let result = tokio::time::timeout(Duration::from_millis(100), async {
                    if subscribe {
                        bridge.subscribe_topic("offline.topic").await
                    } else {
                        bridge.unsubscribe_topic("offline.topic").await
                    }
                })
                .await
                .expect("offline host has no registration to wait for");
                let message = result.unwrap_err().to_string();
                assert!(message.contains("native Bus not connected"));
            }
        });
    }
    #[test]
    fn passive_stats_native_loop_plain_namespaced_and_multi_instance() {
        use ::bus::native_client::{NodedClient, UnixConnectOutcome};
        for namespace in [None, Some("gallery")] {
            for multi_instance in [false, true] {
                let broker = test_broker::Broker::start();
                let runtime = tokio::runtime::Builder::new_current_thread()
                    .enable_all()
                    .build()
                    .unwrap();
                runtime.block_on(async {
                    let base = if namespace.is_some() {
                        "gallery-wire"
                    } else {
                        "gallery"
                    };
                    // Hold the base registration to force the real PID-suffix
                    // ladder, rather than manufacturing a renamed command.
                    let occupied = if multi_instance {
                        let UnixConnectOutcome::VerifiedUnix(client) =
                            NodedClient::connect_unix(base, &broker.url, &broker.options(), None)
                                .await
                                .unwrap()
                        else {
                            panic!("native fixture required");
                        };
                        Some(client)
                    } else {
                        None
                    };
                    let endpoint = Endpoint::start_policy(
                        base.into(),
                        broker.url.clone(),
                        vec![bus::CommandDescriptor::new(
                            "gallery.ui.stats",
                            &[],
                            "Passive frame statistics",
                            true,
                        )],
                        "app.quit".into(),
                        Arc::new(|| {}),
                        RequestPolicy {
                            // Authored namespaces supply their own discovery;
                            // plain registrations use the native manifest.
                            owner_help: namespace.is_some(),
                            timeout: Duration::from_secs(2),
                            transport: Policy {
                                namespace: namespace.map(str::to_owned),
                                pid_fallback: multi_instance,
                                ..Default::default()
                            },
                            ..Default::default()
                        },
                    );
                    let ctx = egui::Context::default();
                    let launch_start = std::time::Instant::now();
                    toolkit::drive::record_launch(&ctx, launch_start, [0.0; 4]);
                    ctx.data_mut(|data| {
                        data.insert_temp(
                            egui::Id::unique(("ui.stats.v3", egui::ViewportId::ROOT)),
                            (
                                7_u64,
                                std::collections::VecDeque::from([3.0_f64]),
                                launch_start,
                                [321_u32, 123],
                                1.5_f32,
                                "fixture backend".to_owned(),
                                "passive route".to_owned(),
                                21.0_f64,
                                3.0_f64,
                                [Some((3.0_f64, launch_start)), None, None],
                            ),
                        )
                    });
                    endpoint.stats_surface(String::new(), ctx);
                    tokio::time::timeout(Duration::from_secs(5), async {
                        while endpoint.client().is_none() {
                            tokio::time::sleep(Duration::from_millis(5)).await;
                        }
                    })
                    .await
                    .unwrap();
                    let registered = endpoint.client().unwrap().service_name().to_owned();
                    assert_eq!(
                        registered,
                        if multi_instance {
                            format!("{base}-{}", std::process::id())
                        } else {
                            base.into()
                        }
                    );
                    let UnixConnectOutcome::VerifiedUnix(caller) =
                        NodedClient::connect_unix("", &broker.url, &broker.options(), None)
                            .await
                            .unwrap()
                    else {
                        panic!("native fixture required");
                    };
                    // No owner pump or responder exists. A successful bounded
                    // reply plus an empty owner channel proves interception.
                    let (rc, body, _) = caller
                        .client()
                        .call_with_headers_raw_within(
                            &registered,
                            &format!("{registered}.ui.stats"),
                            &BTreeMap::new(),
                            "{}",
                            Duration::from_secs(1),
                        )
                        .await
                        .unwrap();
                    assert!(
                        endpoint.requests.try_recv().is_err(),
                        "stats reached owner: {namespace:?}, {multi_instance}"
                    );
                    assert_eq!(rc, 0);
                    let answer: Value = serde_json::from_str(&body).unwrap();
                    assert_eq!(answer["frames_drawn"], 7);
                    assert_eq!(answer["adapter"], "passive route");
                    assert_eq!(answer["bus"], json!({"lost":0,"most_waiting":0}));
                    assert_eq!(
                        answer["launch"]["frames"],
                        json!([{"elapsed_ms":0.0,"cpu_ms":3.0}])
                    );
                    caller.client().close().await;
                    if let Some(occupied) = occupied {
                        occupied.client().close().await;
                    }
                });
            }
        }
    }
    #[test]
    fn passive_stats_select_outputs_without_owner_requests() {
        let endpoint = Endpoint::offline();
        let ctx = egui::Context::default();
        endpoint.stats_surface("first".into(), ctx.clone());
        endpoint.stats_surface("second".into(), egui::Context::default());
        let (_, all) = passive_frame_stats(&endpoint.stats, &json!({}));
        assert_eq!(all["surfaces"].as_object().unwrap().len(), 2);
        let (_, selected) = passive_frame_stats(&endpoint.stats, &json!({"output":"first"}));
        assert_eq!(selected["available"], false);
        assert_eq!(
            passive_frame_stats(&endpoint.stats, &json!({"output":"absent"})).0,
            10
        );
        assert_eq!(passive_frame_stats(&endpoint.stats, &json!([])).0, 10);
        assert_eq!(
            passive_frame_stats(&endpoint.stats, &json!({"output":42})).1["error_code"],
            "ARGUMENT"
        );
        endpoint.remove_stats_surface("second");
        assert_eq!(endpoint.stats.lock().unwrap().len(), 1);
        assert!(endpoint.requests.try_recv().is_err());
    }
    #[test]
    fn raw_transport_failure_keeps_delivery_uncertainty_and_never_claims_retry() {
        for unknown in [false, true] {
            let (rc, _, reply) = raw_transport_parts("transport fault".into(), unknown).unwrap();
            assert_eq!(rc, -1);
            let reply = crate::runtime::to_json(&reply).unwrap();
            assert_eq!(reply["outcome_unknown"], unknown);
            assert_eq!(reply["retried"], false);
            assert_eq!(reply["transport_error"], "transport fault");
        }
    }
    #[test]
    fn raw_reply_envelope_preserves_whitespace_and_error_separately() {
        for body in [" { \"x\" : 1 } \n", "permission denied\n", "", "\"text\""] {
            let (rc, result, reply) =
                raw_reply_parts(17, body.into(), Some("refused".into())).unwrap();
            assert_eq!(rc, 17);
            let value = crate::runtime::to_json(&reply).unwrap();
            assert_eq!(value, json!({"rc":17,"body":body,"error":"refused"}));
            assert_eq!(crate::runtime::to_json(&result).unwrap(), value);
        }
        let args = crate::runtime::from_json(json!({"body":"{}","reply_mode":"raw","timeout":30}))
            .unwrap();
        let (headers, body, route) = Bridge::payload("echo", &args).unwrap();
        assert!(route);
        assert_eq!(body, "{}");
        assert!(!headers.contains_key("reply_mode"));
        assert!(!headers.contains_key("timeout"));
    }
    #[test]
    fn send_only_keeps_request_framing_without_waiting_for_a_recipient_reply() {
        let broker = test_broker::Broker::start();
        let sender = Endpoint::start(
            "send-source".into(),
            broker.url.clone(),
            Vec::new(),
            "app.quit".into(),
            Arc::new(|| {}),
        );
        let receiver = Endpoint::start(
            "send-target".into(),
            broker.url.clone(),
            Vec::new(),
            "app.quit".into(),
            Arc::new(|| {}),
        );
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        runtime.block_on(async {
            tokio::time::timeout(Duration::from_secs(5), async {
                while sender.client().is_none() || receiver.client().is_none() {
                    tokio::time::sleep(Duration::from_millis(5)).await;
                }
            }).await.unwrap();
            let local = crate::local_ui::LocalUi::new(Arc::new(|| {}));
            let bridge = (local.backend(sender.backend()))();
            let spec = crate::runtime::from_json(json!({"target":"send-target","command":"sample.completed","body":{"text":"中","pid":42},"timeout":2})).unwrap();
            // The receiver deliberately holds its reply until after this
            // completes: an accidental RPC must time out this outer bound.
            let (rc, result) = tokio::time::timeout(Duration::from_secs(1), bridge.send("viu-local", "native.send", &spec)).await.unwrap().unwrap();
            assert_eq!(rc, 0);
            assert_eq!(crate::runtime::to_json(&result).unwrap(), json!({"dispatched":true}));
            let request = tokio::time::timeout(Duration::from_secs(2), async {
                loop {
                    if let Ok(request) = receiver.requests.try_recv() { break request; }
                    tokio::time::sleep(Duration::from_millis(5)).await;
                }
            }).await.unwrap();
            assert_eq!(request.command, "sample.completed");
            assert_eq!(request.from, "send-source");
            assert_eq!(request.headers.get("type").map(String::as_str), Some("request"));
            assert!(request.headers.get("id").is_some_and(|v| !v.is_empty()));
            assert_eq!(serde_json::from_str::<Value>(&request.body).unwrap(), json!({"text":"中","pid":42}));
            request.reply.send((0, json!({}))).unwrap();
            for invalid in [json!({"target":"send-target","command":"sample.completed","timeout":0}), json!({"target":"send-target","command":"sample.completed","timeout":"2"}), json!({"target":"send-target\nforged","command":"sample.completed"})] {
                let invalid = crate::runtime::from_json(invalid).unwrap();
                assert!(bridge.send("viu-local", "native.send", &invalid).await.is_err());
            }
            assert!(receiver.requests.try_recv().is_err());
            let batch = crate::runtime::from_json(json!({"messages":[
                {"target":"send-target","command":"sample.completed","body":{"pane":1},"timeout":2},
                {"target":"send-target","command":"sample.completed","body":{"pane":2},"timeout":2}
            ]})).unwrap();
            let (rc, result) = tokio::time::timeout(Duration::from_secs(1), bridge.send("viu-local", "native.send.batch", &batch)).await.unwrap().unwrap();
            assert_eq!(rc, 0);
            assert_eq!(crate::runtime::to_json(&result).unwrap(), json!({"results":[{"dispatched":true},{"dispatched":true}]}));
            let mut panes = Vec::new();
            for _ in 0..2 {
                let request = tokio::time::timeout(Duration::from_secs(2), async {
                    loop {
                        if let Ok(request) = receiver.requests.try_recv() { break request; }
                        tokio::time::sleep(Duration::from_millis(5)).await;
                    }
                }).await.unwrap();
                assert_eq!(request.headers.get("type").map(String::as_str), Some("request"));
                panes.push(serde_json::from_str::<Value>(&request.body).unwrap()["pane"].as_u64().unwrap());
                request.reply.send((0,json!({}))).unwrap();
            }
            panes.sort();
            assert_eq!(panes, [1,2]);
            let invalid = crate::runtime::from_json(json!({"messages":[
                {"target":"send-target","command":"sample.completed","body":{"pane":3}},
                {"target":"send-target","command":"sample.completed","timeout":"bad"}
            ]})).unwrap();
            assert!(bridge.send("viu-local","native.send.batch",&invalid).await.is_err());
            assert!(receiver.requests.try_recv().is_err(), "batch preflight must precede every send");
        });
    }
    #[test]
    fn native_transport_preserves_original_envelopes_and_plain_text_reply_bytes() {
        use ::bus::native_client::{NodedClient, UnixConnectOutcome};
        let broker = test_broker::Broker::start();
        let endpoint = Endpoint::start_described_policy(
            "wire-example".into(),
            broker.url.clone(),
            Vec::new(),
            "app.quit".into(),
            Arc::new(|| {}),
            Some(json!([])),
            Policy {
                namespace: Some("example".into()),
                text_replies: true,
                unknown_reply: Some(json!("unknown command; use HELP")),
                ..Default::default()
            },
        );
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        runtime.block_on(async {
            let UnixConnectOutcome::VerifiedUnix(caller) =
                NodedClient::connect_unix("", &broker.url, &broker.options(), None)
                    .await
                    .unwrap()
            else {
                panic!("native observer required")
            };
            tokio::time::timeout(Duration::from_secs(5), async {
                while endpoint.client().is_none() {
                    tokio::time::sleep(Duration::from_millis(5)).await;
                }
            })
            .await
            .unwrap();
            let headers = BTreeMap::new();
            for (original, answer, expected) in [
                (
                    " \n{\"x\":99,\"x\":1,\"text\":\"中\"}",
                    json!("line one\nquote: \"中\""),
                    "line one\nquote: \"中\"".to_owned(),
                ),
                (
                    "{\"x\":}",
                    json!({"error_code":"INVALID_ARGUMENT"}),
                    json!({"error_code":"INVALID_ARGUMENT"}).to_string(),
                ),
            ] {
                let call = caller.client().call_with_headers_raw_within(
                    "wire-example",
                    "wire-example.inspect",
                    &headers,
                    original,
                    Duration::from_secs(5),
                );
                let respond = async {
                    let request = loop {
                        match endpoint.requests.try_recv() {
                            Ok(request) => break request,
                            Err(mpsc::TryRecvError::Empty) => {
                                tokio::time::sleep(Duration::from_millis(5)).await
                            }
                            Err(error) => panic!("native owner closed: {error}"),
                        }
                    };
                    assert_eq!(request.command, "example.inspect");
                    assert_eq!(request.body, original);
                    request.reply.send((10, answer)).unwrap();
                };
                let (result, ()) = tokio::time::timeout(Duration::from_secs(6), async {
                    tokio::join!(call, respond)
                })
                .await
                .unwrap();
                let (rc, body, _) = result.unwrap();
                assert_eq!(rc, 10);
                assert_eq!(body.as_bytes(), expected.as_bytes());
            }
            let (rc, body, _) = caller
                .client()
                .call_with_headers_raw_within(
                    "wire-example",
                    "example.inspect",
                    &headers,
                    "{}",
                    Duration::from_secs(5),
                )
                .await
                .unwrap();
            assert_eq!((rc, body), (10, "unknown command; use HELP".into()));
            assert!(
                endpoint.requests.try_recv().is_err(),
                "foreign namespace reached reducer"
            );
            caller.client().close().await;
        });
    }
    #[test]
    fn selected_namespace_refuses_other_instances_but_keeps_host_controls() {
        assert_eq!(
            canonical_wire("term-42.tabs", "term-42", "term"),
            Some("term.tabs".into())
        );
        assert_eq!(
            canonical_wire("term.other.ui.capture", "term.other", "term"),
            Some("term.ui.capture".into())
        );
        for command in ["term.tabs", "term-420.tabs", "other.tabs"] {
            assert_eq!(canonical_wire(command, "term-42", "term"), None);
        }
        for command in [
            "HELP",
            "INFO",
            "help",
            "app.describe",
            "app.quit",
            "viu.capture",
        ] {
            assert_eq!(
                canonical_wire(command, "term-42", "term"),
                Some(command.into())
            );
        }
    }
    #[test]
    fn text_reply_policy_preserves_raw_bytes_and_structured_json() {
        let text = json!("line one\nquote: \"unicode 中\"\n");
        assert_eq!(wire_body(&text, true), "line one\nquote: \"unicode 中\"\n");
        assert_eq!(wire_body(&text, false), text.to_string());
        for value in [
            json!({"shown":true,"target":{"id":7}}),
            json!([{"name":"HELP"}]),
            json!(null),
        ] {
            assert_eq!(wire_body(&value, true), value.to_string());
        }
    }
    #[test]
    fn native_reply_routes_preserve_structured_refusals_and_scalar_bodies() {
        let body = json!({"error_code":"INVALID_NAME","message":"try another name","retry":true})
            .to_string();
        let (rc, result, reply) = reply_parts(10, body.clone(), None, true).unwrap();
        assert_eq!(rc, 10);
        assert_eq!(
            crate::runtime::to_json(&result).unwrap(),
            json!({"error_code":"INVALID_NAME","message":"try another name","retry":true})
        );
        assert_eq!(crate::runtime::to_json(&reply).unwrap()["retry"], true);
        let (_, result, reply) = reply_parts(10, body.clone(), None, false).unwrap();
        assert_eq!(crate::runtime::to_json(&result).unwrap(), json!(body));
        assert_eq!(
            crate::runtime::to_json(&reply).unwrap()["error_code"],
            "INVALID_NAME"
        );
        let (rc, result, reply) = reply_parts(5, "warning text".into(), None, false).unwrap();
        assert_eq!(rc, 5);
        assert_eq!(
            crate::runtime::to_json(&result).unwrap(),
            json!("warning text")
        );
        assert!(crate::runtime::to_json(&reply).unwrap().is_null());
        let (_, _, reply) = reply_parts(0, "\"typed string\"".into(), None, false).unwrap();
        assert_eq!(
            crate::runtime::to_json(&reply).unwrap(),
            json!("typed string")
        );
    }
    #[test]
    fn native_props_namespace_routes_headers_and_flat_paths_keep_json() {
        let args = crate::runtime::from_json(json!({"namespace":"sample","path":"test","value":3}))
            .unwrap();
        let (headers, body, route) = Bridge::payload("settings.props.set", &args).unwrap();
        assert!(route);
        assert!(body.is_empty());
        assert_eq!(headers["value"], "3");
        let args = crate::runtime::from_json(json!({"path":"test"})).unwrap();
        let (headers, body, route) = Bridge::payload("settings.props.get", &args).unwrap();
        assert!(!route);
        assert!(headers.is_empty());
        assert_eq!(
            serde_json::from_str::<Value>(&body).unwrap()["path"],
            "test"
        );
    }
}
