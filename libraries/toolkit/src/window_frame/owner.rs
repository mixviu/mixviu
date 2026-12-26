// SPDX-License-Identifier: MIT OR Apache-2.0
//! viud's applied decision, not a second interpretation of window placement.
use super::bar_key;
use bus::native_client::{
    BoundedIncomingEvent, BoundedIncomingReceiver, ConnState, SupervisedClient,
};
use raw_window_handle::{RawDisplayHandle, RawWindowHandle};
use serde_json::{Value, json};
use std::collections::BTreeMap;
use std::os::fd::{AsRawFd, BorrowedFd};
use std::sync::{Arc, atomic::Ordering};
use std::time::Duration;
use tokio::sync::Notify;
use tokio::time::Instant;
use wayland_client::Proxy;

// Read-only SO_PEERCRED: do not register winit’s blocking fd in Tokio or
// change O_NONBLOCK on a duplicate (the status flags would affect winit too).
fn peer_pid(fd: BorrowedFd<'_>) -> Option<u32> {
    let mut peer = std::mem::MaybeUninit::<libc::ucred>::uninit();
    let mut size = std::mem::size_of::<libc::ucred>() as libc::socklen_t;
    // SAFETY: the live borrowed socket and correctly sized writable ucred
    // storage remain valid for this synchronous getsockopt call.
    let rc = unsafe {
        libc::getsockopt(
            fd.as_raw_fd(),
            libc::SOL_SOCKET,
            libc::SO_PEERCRED,
            peer.as_mut_ptr().cast(),
            &mut size,
        )
    };
    if rc != 0 || size as usize != std::mem::size_of::<libc::ucred>() {
        return None;
    }
    // SAFETY: successful SO_PEERCRED initialised exactly one complete ucred.
    u32::try_from(unsafe { peer.assume_init() }.pid).ok()
}

#[path = "../../../../vendor/eframe/src/native/compositor_hidden.rs"]
mod compositor_hidden;

fn input_key(viewport: egui::ViewportId) -> egui::Id {
    egui::Id::unique(("toolkit.hidden-input", viewport))
}

/// A person who types or clicks can see the window, so input on a viewport
/// believed hidden makes the follower check.
pub(super) fn hidden_input(ctx: &egui::Context) {
    if ctx.input(|i| i.events.is_empty()) {
        return;
    }
    let viewport = ctx.viewport_id();
    let input = ctx.data(|d| {
        (d.get_temp::<bool>(compositor_hidden::key(viewport)) == Some(true))
            .then(|| d.get_temp::<Arc<Notify>>(input_key(viewport)))
            .flatten()
    });
    if let Some(input) = input {
        input.notify_one();
    }
}

pub(super) fn key(ctx: &egui::Context) -> egui::Id {
    egui::Id::unique(("toolkit.viud-content-clip", ctx.viewport_id()))
}

// Any follower exit restores client masking and painting, including failed
// setup and unwind.
struct FollowerOwner {
    ctx: egui::Context,
    viewport: egui::ViewportId,
}

impl FollowerOwner {
    fn publish(&self, decision: Decision) {
        let key = egui::Id::unique(("toolkit.viud-content-clip", self.viewport));
        let follow = egui::Id::unique(("toolkit.follow-occlusion", self.viewport));
        let hidden = compositor_hidden::key(self.viewport);
        let repaint = self.ctx.data_mut(|d| {
            let was_hidden = d.get_temp::<bool>(hidden).unwrap_or(false);
            let hide = decision.hidden && d.get_temp::<bool>(follow) == Some(true);
            let bar = bar_key(self.viewport);
            let changed = d.get_temp::<bool>(key).unwrap_or(false) != decision.clipped
                || d.get_temp::<bool>(bar).unwrap_or(false) != decision.bar_hidden;
            d.insert_temp(bar, decision.bar_hidden);
            d.insert_temp(key, decision.clipped);
            d.insert_temp(hidden, hide);
            !hide && (was_hidden || changed)
        });
        if repaint {
            // A zero delay also asks for a settling frame. One pass can
            // consume all the damage accumulated while the window was hidden.
            self.ctx
                .request_repaint_after_for(Duration::from_nanos(1), self.viewport);
        }
    }

    fn clear(&self) {
        self.publish(Decision::default());
    }

    /// Painting is suspended now, which needs the window's opt-in as well.
    fn suspended(&self) -> bool {
        let hidden = compositor_hidden::key(self.viewport);
        self.ctx.data(|d| d.get_temp::<bool>(hidden)) == Some(true)
    }
}

impl Drop for FollowerOwner {
    fn drop(&mut self) {
        self.clear();
    }
}

/// The default is the safe state: the client masks its corners and paints.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
struct Decision {
    bar_hidden: bool,
    clipped: bool,
    hidden: bool,
}

struct WindowOwner {
    topic: String,
    pid: u64,
    surface: u64,
    server_pid: u64,
    same_display: Option<bool>,
    instance: Option<String>,
    publisher: Option<String>,
    topic_seq: Option<u64>,
    /// This surface's rows by viud window id. Only the leaves that `matches`
    /// and `decision` read are kept current.
    rows: BTreeMap<String, Value>,
    /// A read failed, so a change may be missing from `rows`.
    stale: bool,
}

impl WindowOwner {
    fn new(comp: &str, pid: u32, surface: u32, server_pid: u32) -> Self {
        Self {
            topic: format!("{comp}.props.changed"),
            pid: pid.into(),
            surface: surface.into(),
            server_pid: server_pid.into(),
            same_display: None,
            instance: None,
            publisher: None,
            topic_seq: None,
            rows: BTreeMap::new(),
            stale: false,
        }
    }

    fn matches(&self, row: &Value) -> bool {
        row["pid"].as_u64() == Some(self.pid)
            && row["wayland_surface_id"].as_u64() == Some(self.surface)
    }

    fn set_row(&mut self, id: &str, row: &Value) {
        if self.matches(row) {
            self.rows.insert(id.into(), row.clone());
        } else {
            self.rows.remove(id);
        }
    }

    fn decision(&self) -> Decision {
        self.rows
            .values()
            // Only duplicate projections of this native surface may share
            // a decision. Each viewport binds its own surface in bind().
            .filter(|row| self.matches(row))
            .map(|row| Decision {
                bar_hidden: row["title_bar"] == "hidden",
                clipped: row["content_clipped"] == true,
                // viud's occlusion record requires complete opaque coverage.
                hidden: row["visible"] == false
                    || row["minimized"] == true
                    || row["occluded"] == true,
            })
            .reduce(|a, b| Decision {
                bar_hidden: a.bar_hidden || b.bar_hidden,
                clipped: a.clipped || b.clipped,
                hidden: a.hidden && b.hidden,
            })
            .unwrap_or_default()
    }

    async fn resync(&mut self, get: &mut impl AsyncFnMut(&str) -> Option<Value>) {
        // A failed or malformed read tells us nothing: keep the last rows and
        // let the caller try again.
        self.stale = true;
        if self.same_display.is_none() {
            self.same_display = get("info.wayland_server_pid")
                .await
                .and_then(|value| value.as_u64())
                .map(|pid| pid == self.server_pid);
        }
        match self.same_display {
            None => return,
            Some(false) => self.rows.clear(),
            // Initially we have only Wayland's per-client surface ID. Comp
            // assigns its own key and exposes no lookup by (pid, surface).
            Some(true) => {
                let Some(Value::Object(rows)) = get("windows").await else {
                    return;
                };
                self.rows = rows.into_iter().filter(|(_, r)| self.matches(r)).collect();
            }
        }
        self.stale = false;
    }

    async fn read_row(&mut self, id: &str, get: &mut impl AsyncFnMut(&str) -> Option<Value>) {
        match get(&format!("windows.{id}")).await {
            Some(row) => self.set_row(id, &row),
            None => self.stale = true,
        }
    }

    /// Reads only this surface's rows again.
    async fn confirm(&mut self, get: &mut impl AsyncFnMut(&str) -> Option<Value>) {
        let ids: Vec<String> = self.rows.keys().cloned().collect();
        for id in ids {
            self.read_row(&id, get).await;
        }
    }

    async fn rebind(&mut self, get: &mut impl AsyncFnMut(&str) -> Option<Value>) {
        // A new broker connection can still belong to the same Wayland server.
        let instance = get("info.instance")
            .await
            .and_then(|value| value.as_str().map(str::to_owned));
        if instance.is_none() || self.instance != instance {
            self.same_display = None;
            self.instance = instance;
        }
        // Rows from before the break say nothing about this publisher.
        self.rows.clear();
        self.topic_seq = None;
        self.resync(get).await;
    }

    async fn event(
        &mut self,
        event: BoundedIncomingEvent,
        get: &mut impl AsyncFnMut(&str) -> Option<Value>,
    ) {
        let BoundedIncomingEvent::Command(event) = event else {
            self.topic_seq = None;
            self.resync(get).await;
            return;
        };
        if event.topic() != Some(self.topic.as_str())
            || event.header("broker_service") != self.topic.strip_suffix(".props.changed")
        {
            return;
        }
        // event_seq spans all compositor topics. The broker's topic_seq
        // tracks delivery on this subscription.
        let sequence = event.header("topic_seq").and_then(|seq| seq.parse().ok());
        if let Some(publisher) = event.header("broker_connection")
            && self.publisher.as_deref() != Some(publisher)
            && self.publisher.replace(publisher.to_owned()).is_some()
        {
            self.rebind(get).await;
            self.topic_seq = sequence;
            return;
        }
        let missed = self
            .topic_seq
            .zip(sequence)
            .is_some_and(|(last, next)| last.checked_add(1) != Some(next));
        self.topic_seq = sequence;
        let body = &event.args;
        if missed || body["gap"] == true {
            self.resync(get).await;
            return;
        }
        if self.same_display != Some(true) {
            return;
        }

        let Some(path) = body["path"]
            .as_str()
            .or_else(|| event.header("path"))
            .and_then(|path| path.strip_prefix("windows."))
        else {
            return;
        };
        let (id, leaf) = path.split_once('.').unwrap_or((path, ""));
        let new = body.get("new");
        match (leaf, new) {
            // An added row can bind an owner whose surface mapped after the read.
            ("", Some(row)) if row.is_null() || row.is_object() => self.set_row(id, row),
            ("", _) => self.read_row(id, get).await,
            ("pid" | "wayland_surface_id", _) => {
                let ours = if leaf == "pid" {
                    self.pid
                } else {
                    self.surface
                };
                match new {
                    Some(value) if value.is_null() || value.is_u64() => {
                        if value.as_u64() != Some(ours) {
                            self.rows.remove(id);
                        } else if !self.rows.contains_key(id) {
                            // The other half of the identity may match already.
                            self.read_row(id, get).await;
                        }
                    }
                    _ => self.read_row(id, get).await,
                }
            }
            ("title_bar" | "content_clipped" | "visible" | "minimized" | "occluded", _) => {
                if let Some(row) = self.rows.get_mut(id) {
                    match new {
                        Some(value)
                            if leaf == "title_bar" && (value.is_string() || value.is_null()) =>
                        {
                            row[leaf] = value.clone()
                        }
                        Some(value) if leaf != "title_bar" && value.is_boolean() => {
                            row[leaf] = value.clone()
                        }
                        _ => self.read_row(id, get).await,
                    }
                }
            }
            _ => {}
        }
    }
}

type Hook = Arc<
    dyn Fn(
            &egui::Context,
            egui::ViewportId,
            RawWindowHandle,
            RawDisplayHandle,
        ) -> Option<Box<dyn Send + Sync>>
        + Send
        + Sync,
>;

pub(super) fn install_hook(ctx: &egui::Context) {
    let hook: Hook = Arc::new(bind);
    ctx.data_mut(|d| d.insert_temp(egui::Id::unique("toolkit.native-corner-owner"), hook));
}

fn bind(
    ctx: &egui::Context,
    viewport: egui::ViewportId,
    window: RawWindowHandle,
    display: RawDisplayHandle,
) -> Option<Box<dyn Send + Sync>> {
    let RawWindowHandle::Wayland(handle) = window else {
        return None;
    };
    // The raw handle is owned by winit and remains valid for this synchronous
    // id lookup. No socket read or event dispatch occurs here.
    let surface = unsafe {
        wayland_client::backend::ObjectId::from_ptr(
            wayland_client::protocol::wl_surface::WlSurface::interface(),
            handle.surface.as_ptr().cast(),
        )
    };
    let surface = surface.ok()?;
    let surface = surface.protocol_id();
    let RawDisplayHandle::Wayland(display) = display else {
        return None;
    };
    // Borrow winit’s display only for a read-only SO_PEERCRED query.
    // Never read or dispatch this connection, including socket hand-offs.
    let backend = unsafe {
        wayland_backend::client::Backend::from_foreign_display(display.display.as_ptr().cast())
    };
    let server_pid = peer_pid(backend.poll_fd())?;
    let (live, closed) = tokio::sync::oneshot::channel::<()>();
    let owner = FollowerOwner {
        ctx: ctx.clone(),
        viewport,
    };
    static NEXT: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
    let sequence = NEXT.fetch_add(1, Ordering::Relaxed);
    std::thread::Builder::new()
        .name("corner-owner".into())
        .spawn(move || {
            let Ok(runtime) = tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
            else {
                return;
            };
            runtime.block_on(async move {
                let comp = std::env::var("MIX_VIU_COMP_SERVICE").unwrap_or_else(|_| "comp".into());
                let client = SupervisedClient::connect_options(
                    &format!("csd-{}-{sequence}", std::process::id()),
                    &bus::client_helpers::resolve_noded_url(),
                )
                .bounded_incoming(32)
                .start();
                let Some(mut incoming) = client.incoming_bounded() else {
                    drop(owner);
                    client.close().await;
                    return;
                };
                tokio::select! {
                    biased;
                    _ = closed => {}
                    _ = follow(&client, &mut incoming, &owner, &comp, surface, server_pid) => {}
                }
                // Release once, before close can await while a replacement
                // follower starts for the same viewport.
                drop(owner);
                client.close().await;
            });
        })
        .ok()?;
    Some(Box::new(live))
}

const RETRY: Duration = Duration::from_secs(1);
const RETRY_MAX: Duration = Duration::from_secs(8);

/// When to try again after a failed read or watch. A follower with nothing
/// outstanding has no deadline, so an idle window causes no Bus traffic.
struct Retry {
    wait: Duration,
    at: Option<Instant>,
}

impl Retry {
    fn new() -> Self {
        Self {
            wait: RETRY,
            at: None,
        }
    }

    fn update(&mut self, needed: bool) {
        if !needed {
            *self = Self::new();
        } else if self.at.is_none() {
            // Later records must not push the deadline back.
            self.at = Some(Instant::now() + self.wait);
        }
    }

    async fn due(&mut self) {
        match self.at {
            Some(at) => tokio::time::sleep_until(at).await,
            None => std::future::pending().await,
        }
        self.at = None;
        self.wait = (self.wait * 2).min(RETRY_MAX);
    }
}

/// noded drops a record for a client that is too far behind, and when that was
/// the last one nothing says so. It needs a full queue, so it can only follow a
/// dense run of records: check once when such a run ends. This goes when noded
/// marks a dropped record.
#[derive(Default)]
struct Run {
    length: u32,
    quiet: Option<Instant>,
}

impl Run {
    const DENSE: u32 = 32;
    const QUIET: Duration = Duration::from_secs(1);

    fn record(&mut self) {
        let now = Instant::now();
        if self.quiet.is_some_and(|quiet| now >= quiet) && self.length < Self::DENSE {
            self.length = 0;
        }
        self.length = self.length.saturating_add(1);
        self.quiet = Some(now + Self::QUIET);
    }

    async fn ended(&mut self) {
        match self.quiet {
            Some(quiet) if self.length >= Self::DENSE => tokio::time::sleep_until(quiet).await,
            _ => std::future::pending().await,
        }
        *self = Self::default();
    }
}

async fn follow(
    client: &SupervisedClient,
    incoming: &mut BoundedIncomingReceiver,
    owner: &FollowerOwner,
    comp: &str,
    surface: u32,
    server_pid: u32,
) {
    let mut window = WindowOwner::new(comp, std::process::id(), surface, server_pid);
    let mut state = client.subscribe_state();
    let mut generation = 0;
    let mut subscribed = false;
    let mut watching = false;
    let mut retry = Retry::new();
    let mut run = Run::default();
    let input = Arc::new(Notify::new());
    let mut input_at = Instant::now();
    owner
        .ctx
        .data_mut(|d| d.insert_temp(input_key(owner.viewport), input.clone()));
    // This deadline applies only to in-flight requests. Idle wakes come
    // from Bus delivery, connection state and the viewport lifetime.
    let deadline = Duration::from_secs(2);
    let mut get = async |path: &str| {
        tokio::time::timeout(
            deadline,
            client.call(comp, "comp.props.get", json!({"path": path})),
        )
        .await
        .ok()
        .and_then(Result::ok)
    };
    loop {
        if matches!(
            *state.borrow_and_update(),
            ConnState::Fatal | ConnState::ShuttingDown
        ) {
            return;
        }
        let connected = client.is_connected();
        let current = client.connection_generation();
        let fresh = connected && generation != current;
        if fresh {
            generation = current;
            watching = false;
            window.publisher = None;
            retry = Retry::new();
        }
        if connected && retry.at.is_none() {
            if !(subscribed && watching) {
                if !subscribed {
                    subscribed = matches!(
                        tokio::time::timeout(deadline, client.subscribe_topic(&window.topic)).await,
                        Ok(Ok(()))
                    );
                }
                watching = matches!(
                    tokio::time::timeout(
                        deadline,
                        client.call(comp, "comp.props.watch", json!({}))
                    )
                    .await,
                    Ok(Ok(_))
                );
                if !(subscribed && watching) {
                    logging::info!(subscribed, watching, "corner owner watch incomplete");
                }
                // Read after the watch, so that no change falls between them.
                window.stale = true;
            }
            if fresh {
                window.rebind(&mut get).await;
            } else if window.stale {
                window.resync(&mut get).await;
            }
        }
        if client.is_connected() && client.connection_generation() == generation {
            owner.publish(window.decision());
        } else {
            owner.clear();
        }
        retry.update(connected && (window.stale || !subscribed || !watching));
        let suspended = owner.suspended();
        tokio::select! {
            biased;
            changed = state.changed() => {
                if changed.is_err() { return; }
            }
            event = incoming.recv() => {
                let Some(event) = event else { return; };
                if !client.is_connected() || client.connection_generation() != generation {
                    continue;
                }
                match &event {
                    BoundedIncomingEvent::Command(command) if command.generation != generation => continue,
                    BoundedIncomingEvent::Overflow { .. } => {
                        // Queued deltas can predate the lost tail. Drop them
                        // before taking the replacement baseline.
                        while incoming.try_recv().is_some() {}
                    }
                    _ => {}
                }
                run.record();
                window.event(event, &mut get).await;
                retry.update(window.stale || !subscribed || !watching);
            }
            () = retry.due() => {}
            () = run.ended() => {
                if suspended { window.confirm(&mut get).await; }
            }
            // At most one read a second, however much input arrives.
            () = async {
                tokio::time::sleep_until(input_at).await;
                input.notified().await;
            }, if suspended => {
                input_at = Instant::now() + Run::QUIET;
                window.confirm(&mut get).await;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use bus::native_client::IncomingCommand;

    fn event(topic: &str, args: Value) -> BoundedIncomingEvent {
        let publisher = topic.strip_suffix(".props.changed").unwrap();
        BoundedIncomingEvent::Command(IncomingCommand {
            generation: 1,
            from: publisher.into(),
            command: "props.changed".into(),
            id: None,
            body: args.to_string(),
            args,
            headers: [
                ("topic".into(), topic.into()),
                ("broker_service".into(), publisher.into()),
            ]
            .into(),
        })
    }

    fn numbered(seq: u64, args: Value) -> BoundedIncomingEvent {
        let mut event = event("comp.props.changed", args);
        if let BoundedIncomingEvent::Command(command) = &mut event {
            command.headers.insert("topic_seq".into(), seq.to_string());
        }
        event
    }

    fn row() -> Value {
        json!({
            "pid": 42, "wayland_surface_id": 9, "content_clipped": true,
            "visible": true, "minimized": false, "occluded": false
        })
    }

    struct Props {
        requests: Vec<String>,
        row: Value,
        instance: &'static str,
        answers: bool,
    }

    impl Default for Props {
        fn default() -> Self {
            Self {
                requests: Vec::new(),
                row: row(),
                instance: "instance-1",
                answers: true,
            }
        }
    }

    impl Props {
        async fn get(&mut self, path: &str) -> Option<Value> {
            self.requests.push(path.into());
            if !self.answers {
                return None;
            }
            match path {
                "info.instance" => Some(json!(self.instance)),
                "info.wayland_server_pid" => Some(json!(123)),
                "windows" => Some(json!({"s1": self.row})),
                "windows.s1" | "windows.s2" => Some(self.row.clone()),
                _ => None,
            }
        }
    }

    async fn send(window: &mut WindowOwner, props: &mut Props, event: BoundedIncomingEvent) {
        window
            .event(event, &mut async |path: &str| props.get(path).await)
            .await;
    }

    async fn subscribed() -> WindowOwner {
        let mut window = WindowOwner::new("comp", 42, 9, 123);
        let mut props = Props::default();
        window
            .rebind(&mut async |path: &str| props.get(path).await)
            .await;
        assert!(window.decision().clipped && !window.decision().hidden);
        assert_eq!(
            props.requests,
            ["info.instance", "info.wayland_server_pid", "windows"]
        );
        window
    }

    #[tokio::test]
    async fn one_bar_delta_resizes_the_band_without_a_bus_read() {
        let ctx = egui::Context::default();
        crate::install(&ctx, &crate::Theme::embedded());
        let owner = FollowerOwner {
            ctx: ctx.clone(),
            viewport: egui::ViewportId::ROOT,
        };
        let mut window = subscribed().await;
        let mut props = Props::default();
        let mut client = row();
        client["title_bar"] = json!("client");
        window.set_row("s1", &client);
        let registry = crate::Registry::<()>::new();
        let strings = crate::Strings::new("");
        let measure = |decision: Decision| {
            owner.publish(decision);
            let mut height = 0.0;
            ctx.run_ui(egui::RawInput::default(), |ui| {
                let top = ui.available_rect_before_wrap().top();
                crate::titlebar::show(ui, "Test", None, &registry, &(), &strings);
                height = ui.available_rect_before_wrap().top() - top;
            })
            .drop_without_applying_deltas();
            height
        };
        let original = measure(window.decision());
        assert!(original > 0.0);
        for (seq, state, height) in [(1, "hidden", 0.0), (2, "shown", original)] {
            let change = json!({"path":"windows.s1.title_bar","new":state});
            send(&mut window, &mut props, numbered(seq, change)).await;
            assert_eq!(measure(window.decision()), height);
            assert!(props.requests.is_empty());
        }
    }

    #[tokio::test]
    async fn live_followers_publish_each_surface_to_its_own_viewport() {
        tokio::task::LocalSet::new()
            .run_until(check_live_followers())
            .await;
    }

    async fn check_live_followers() {
        let broker = test_broker::Broker::start();
        let comp = Arc::new(
            SupervisedClient::connect_options("comp", &broker.url)
                .connect()
                .await
                .unwrap(),
        );
        let mut requests = comp.incoming().unwrap();
        let server = comp.clone();
        let reads = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let count = reads.clone();
        let responder = tokio::spawn(async move {
            while let Some(request) = requests.recv().await {
                let body = if request.command == "comp.props.get" {
                    count.fetch_add(1, Ordering::Relaxed);
                    let pid = std::process::id();
                    let args: Value = serde_json::from_str(&request.body).unwrap();
                    match args["path"].as_str() {
                        Some("info.instance") => json!("test"),
                        Some("info.wayland_server_pid") => json!(123),
                        Some("windows") => json!({
                            "s1":{"pid":pid,"wayland_surface_id":9,"content_clipped":true,"title_bar":"client"},
                            "s2":{"pid":pid,"wayland_surface_id":10,"content_clipped":true,"title_bar":"client"}
                        }),
                        _ => Value::Null,
                    }
                } else {
                    json!({})
                };
                server
                    .respond_parts(
                        request.generation,
                        &request.from,
                        &request.command,
                        request.id.as_deref(),
                        0,
                        &body.to_string(),
                    )
                    .await
                    .unwrap();
            }
        });
        let ctx = egui::Context::default();
        let root = egui::ViewportId::ROOT;
        let child = egui::ViewportId::from_hash_of("child");
        let start = |surface, viewport| {
            let url = broker.url.clone();
            let ctx = ctx.clone();
            tokio::task::spawn_local(async move {
                let name = format!("follower-{surface}");
                let client = SupervisedClient::connect_options(&name, &url)
                    .bounded_incoming(32)
                    .start();
                let mut incoming = client.incoming_bounded().unwrap();
                follow(
                    &client,
                    &mut incoming,
                    &FollowerOwner { ctx, viewport },
                    "comp",
                    surface,
                    123,
                )
                .await;
            })
        };
        let root_task = start(9, root);
        let child_task = start(10, child);
        let clipped = |viewport| {
            ctx.data(|d| {
                d.get_temp::<bool>(egui::Id::unique(("toolkit.viud-content-clip", viewport)))
            })
        };
        let hidden = |viewport| ctx.data(|d| d.get_temp::<bool>(bar_key(viewport)));
        async fn wait(check: impl Fn() -> bool) {
            tokio::time::timeout(Duration::from_secs(4), async {
                while !check() {
                    tokio::time::sleep(Duration::from_millis(5)).await;
                }
            })
            .await
            .unwrap();
        }
        wait(|| clipped(root) == Some(true) && clipped(child) == Some(true)).await;
        let baseline = reads.load(Ordering::Relaxed);
        for (path, new) in [
            ("windows.s1.title_bar", json!("hidden")),
            ("windows.s1.content_clipped", json!(false)),
            ("windows.s2.content_clipped", json!(false)),
        ] {
            let mut frame = bus::BusMessage::new();
            frame.set("command", "props.changed");
            frame.body = json!({"path":path,"new":new}).to_string();
            let headers = BTreeMap::from([
                ("name".into(), "comp.props.changed".into()),
                ("retain".into(), "false".into()),
            ]);
            let (rc, body, _) = comp
                .call_with_headers_raw("noded", "topic.publish", &headers, &frame.to_wire())
                .await
                .unwrap();
            assert_eq!(rc, 0, "{body}");
            if path == "windows.s1.content_clipped" {
                wait(|| clipped(root) == Some(false)).await;
                assert_eq!(clipped(child), Some(true));
            }
        }
        wait(|| clipped(child) == Some(false)).await;
        assert_eq!(hidden(root), Some(true));
        assert_eq!(hidden(child), Some(false));
        assert_eq!(reads.load(Ordering::Relaxed), baseline);
        crate::install(&ctx, &crate::Theme::embedded());
        let measure = |viewport_id| {
            let mut height = 0.0;
            let mut input = egui::RawInput {
                viewport_id,
                ..Default::default()
            };
            input.viewports.entry(viewport_id).or_default();
            ctx.run_ui(input, |ui| {
                let top = ui.available_rect_before_wrap().top();
                crate::titlebar::show(
                    ui,
                    "Test",
                    None,
                    &crate::Registry::<()>::new(),
                    &(),
                    &crate::Strings::new(""),
                );
                height = ui.available_rect_before_wrap().top() - top;
            })
            .drop_without_applying_deltas();
            height
        };
        assert_eq!(measure(root), 0.0);
        assert!(measure(child) > 0.0);
        for task in [root_task, child_task, responder] {
            task.abort();
        }
    }

    #[tokio::test]
    async fn reconnect_to_same_compositor_keeps_the_pid() {
        let mut window = subscribed().await;
        let mut props = Props::default();
        window
            .rebind(&mut async |path: &str| props.get(path).await)
            .await;
        assert_eq!(props.requests, ["info.instance", "windows"]);
        assert!(window.decision().clipped);
    }

    #[tokio::test]
    async fn another_compositor_that_does_not_answer_leaves_the_safe_state() {
        let mut window = subscribed().await;
        let mut props = Props {
            instance: "instance-2",
            answers: false,
            ..Props::default()
        };
        window
            .rebind(&mut async |path: &str| props.get(path).await)
            .await;
        assert_eq!(window.decision(), Decision::default());
        assert!(window.stale);
    }

    #[tokio::test]
    async fn other_window_and_unread_leaves_make_zero_requests() {
        let mut window = subscribed().await;
        let mut props = Props::default();
        for path in [
            "windows.s10.content_clipped",
            "windows.s10.visible",
            "windows.s1.x",
            "surfaces.s1.occluded",
        ] {
            send(
                &mut window,
                &mut props,
                event("comp.props.changed", json!({"path": path})),
            )
            .await;
        }
        assert!(props.requests.is_empty(), "{:?}", props.requests);
        assert!(window.decision().clipped);
    }

    #[tokio::test]
    async fn noded_gap_makes_zero_requests() {
        let mut window = subscribed().await;
        let mut props = Props::default();
        let gap = json!({"gap": true, "lost_count": 1});
        send(&mut window, &mut props, event("noded.props.changed", gap)).await;
        assert!(props.requests.is_empty(), "{:?}", props.requests);
        assert!(window.decision().clipped);
    }

    #[tokio::test]
    async fn own_window_applies_delta_or_reads_only_its_row() {
        let mut window = subscribed().await;
        let mut props = Props::default();
        let path = "windows.s1.content_clipped";
        let delta = event("comp.props.changed", json!({"path": path, "new": false}));
        send(&mut window, &mut props, delta).await;
        assert!(props.requests.is_empty(), "{:?}", props.requests);
        assert!(!window.decision().clipped);

        let delta = event("comp.props.changed", json!({"path": path}));
        send(&mut window, &mut props, delta).await;
        assert_eq!(props.requests, ["windows.s1"]);
        assert!(window.decision().clipped);
    }

    #[tokio::test]
    async fn hiding_and_showing_follow_deltas_without_a_read() {
        let mut window = subscribed().await;
        let mut props = Props::default();
        for (leaf, hide) in [("occluded", true), ("minimized", true), ("visible", false)] {
            let path = format!("windows.s1.{leaf}");
            for (value, hidden) in [(hide, true), (!hide, false)] {
                let delta = json!({"path": path, "new": value});
                send(&mut window, &mut props, event("comp.props.changed", delta)).await;
                assert_eq!(window.decision().hidden, hidden, "{leaf} = {value}");
            }
        }
        assert!(props.requests.is_empty(), "{:?}", props.requests);
    }

    #[tokio::test]
    async fn a_lost_show_record_is_found_by_the_next_number() {
        let mut window = subscribed().await;
        let mut props = Props::default();
        let hide = json!({"path": "windows.s1.occluded", "new": true});
        send(&mut window, &mut props, numbered(7, hide)).await;
        assert!(window.decision().hidden);
        // Record 8 showed the window; 9 is about another one.
        let other = json!({"path": "windows.s10.x", "new": 1.0});
        send(&mut window, &mut props, numbered(9, other)).await;
        assert_eq!(props.requests, ["windows"]);
        assert!(!window.decision().hidden);
    }

    #[tokio::test]
    async fn a_failed_read_keeps_the_state_and_asks_for_another() {
        let mut window = subscribed().await;
        let mut props = Props::default();
        let hide = json!({"path": "windows.s1.occluded", "new": true});
        send(&mut window, &mut props, event("comp.props.changed", hide)).await;
        props.answers = false;
        let gap = json!({"gap": true, "lost_count": 1});
        send(&mut window, &mut props, event("comp.props.changed", gap)).await;
        assert!(window.stale && window.decision().hidden && window.decision().clipped);
        props.answers = true;
        window
            .resync(&mut async |path: &str| props.get(path).await)
            .await;
        assert!(!window.stale && !window.decision().hidden);
    }

    #[tokio::test]
    async fn a_row_can_become_ours_one_leaf_at_a_time() {
        let mut window = subscribed().await;
        let mut props = Props::default();
        let closed = json!({"path": "windows.s1", "new": null});
        send(&mut window, &mut props, event("comp.props.changed", closed)).await;
        assert_eq!(window.decision(), Decision::default());
        let mut early = row();
        early["wayland_surface_id"] = json!(0);
        let opened = json!({"path": "windows.s2", "new": early});
        send(&mut window, &mut props, event("comp.props.changed", opened)).await;
        assert_eq!(window.decision(), Decision::default());
        let mapped = json!({"path": "windows.s2.wayland_surface_id", "new": 9});
        send(&mut window, &mut props, event("comp.props.changed", mapped)).await;
        assert_eq!(props.requests, ["windows.s2"]);
        assert!(window.decision().clipped);
    }

    #[tokio::test]
    async fn gap_reads_windows_once_without_refetching_pid() {
        let mut window = subscribed().await;
        let mut props = Props::default();
        let off = json!({"path": "windows.s1.content_clipped", "new": false});
        send(&mut window, &mut props, event("comp.props.changed", off)).await;
        let gap = json!({"gap": true, "lost_count": 1});
        send(&mut window, &mut props, event("comp.props.changed", gap)).await;
        assert_eq!(props.requests, ["windows"]);
        assert!(window.decision().clipped);
    }

    #[tokio::test]
    async fn a_confirming_read_asks_only_for_this_surface() {
        let mut window = subscribed().await;
        let mut props = Props::default();
        let hide = json!({"path": "windows.s1.occluded", "new": true});
        send(&mut window, &mut props, event("comp.props.changed", hide)).await;
        // The record that showed the window was the last one, and it was lost.
        assert!(window.decision().hidden);
        window
            .confirm(&mut async |path: &str| props.get(path).await)
            .await;
        assert_eq!(props.requests, ["windows.s1"]);
        assert!(!window.decision().hidden);
    }

    #[tokio::test(start_paused = true)]
    async fn only_a_dense_run_that_ended_asks_for_a_check() {
        async fn ends(run: &mut Run) -> Option<Duration> {
            let start = Instant::now();
            tokio::time::timeout(Duration::from_secs(60), run.ended())
                .await
                .ok()
                .map(|()| start.elapsed())
        }
        let mut run = Run::default();
        assert_eq!(ends(&mut run).await, None);
        for _ in 1..Run::DENSE {
            run.record();
        }
        assert_eq!(ends(&mut run).await, None, "one short of a dense run");
        run.record();
        assert_eq!(
            ends(&mut run).await,
            None,
            "the quiet second started a new run"
        );
        for _ in 0..Run::DENSE {
            run.record();
            tokio::time::advance(Duration::from_millis(100)).await;
        }
        assert_eq!(ends(&mut run).await, Some(Duration::from_millis(900)));
        assert_eq!(ends(&mut run).await, None, "one check for each run");
    }

    #[tokio::test]
    async fn input_on_a_hidden_viewport_wakes_the_follower() {
        let ctx = egui::Context::default();
        let input = Arc::new(Notify::new());
        let pass = |events: Vec<egui::Event>| {
            let raw = egui::RawInput {
                events,
                ..Default::default()
            };
            ctx.run_ui(raw, |ui| hidden_input(ui.ctx()))
                .drop_without_applying_deltas();
        };
        let woken = async || {
            tokio::time::timeout(Duration::from_millis(1), input.notified())
                .await
                .is_ok()
        };
        let focus = || vec![egui::Event::WindowFocused(true)];
        ctx.data_mut(|d| d.insert_temp(input_key(egui::ViewportId::ROOT), input.clone()));
        pass(focus());
        assert!(!woken().await, "a visible viewport");
        let hidden = compositor_hidden::key(egui::ViewportId::ROOT);
        ctx.data_mut(|d| d.insert_temp(hidden, true));
        pass(vec![]);
        assert!(!woken().await, "no input");
        pass(focus());
        assert!(woken().await);
    }

    #[tokio::test(start_paused = true)]
    async fn retries_back_off_and_stop() {
        let mut retry = Retry::new();
        for seconds in [1, 2, 4, 8, 8] {
            let start = Instant::now();
            retry.update(true);
            tokio::time::advance(Duration::from_millis(500)).await;
            // Another record in the meantime does not move the deadline.
            retry.update(true);
            retry.due().await;
            assert_eq!(start.elapsed(), Duration::from_secs(seconds));
        }
        retry.update(false);
        let idle = tokio::time::timeout(Duration::from_secs(3600), retry.due()).await;
        assert!(idle.is_err());
        assert_eq!(retry.wait, RETRY);
    }

    #[tokio::test]
    async fn ended_follower_stream_restores_client_mask_for_its_viewport() {
        let ctx = egui::Context::default();
        let viewport = egui::ViewportId::from_hash_of("child");
        let root_key = key(&ctx);
        let child_key = egui::Id::unique(("toolkit.viud-content-clip", viewport));
        ctx.data_mut(|d| {
            d.insert_temp(root_key, true);
            d.insert_temp(child_key, true);
        });
        let (sender, mut incoming) = bus::native_client::bounded_incoming_injector(1);
        let owner = FollowerOwner {
            ctx: ctx.clone(),
            viewport,
        };
        drop(sender);
        async move {
            let _owner = owner;
            while let Some(_event) = incoming.recv().await {}
        }
        .await;
        assert_eq!(ctx.data(|d| d.get_temp::<bool>(child_key)), Some(false));
        assert_eq!(ctx.data(|d| d.get_temp::<bool>(root_key)), Some(true));
    }

    #[test]
    fn peer_detection_accepts_a_blocking_wayland_socket_without_mutating_it() {
        use std::os::fd::AsFd;
        let (socket, _peer) = std::os::unix::net::UnixStream::pair().unwrap();
        assert_eq!(peer_pid(socket.as_fd()), Some(std::process::id()));
        // SAFETY: F_GETFL only reads flags on the live socket fd.
        assert_eq!(
            unsafe { libc::fcntl(socket.as_raw_fd(), libc::F_GETFL) } & libc::O_NONBLOCK,
            0
        );
    }
    fn holding(rows: &[(&str, Value)]) -> WindowOwner {
        let mut window = WindowOwner::new("comp", 42, 9, 123);
        for (id, row) in rows {
            window.set_row(id, row);
        }
        window
    }

    #[test]
    fn only_matching_viud_surface_can_own_the_mask() {
        assert!(holding(&[("s1", row())]).decision().clipped);
        for (leaf, value) in [
            ("pid", json!(41)),
            ("wayland_surface_id", json!(10)),
            ("content_clipped", json!(false)),
            ("content_clipped", Value::Null),
        ] {
            let mut other = row();
            other[leaf] = value;
            let mut window = holding(&[("s1", row())]);
            window.set_row("s1", &other);
            assert!(!window.decision().clipped, "{other}");
        }
        let mut window = holding(&[("s1", row())]);
        window.set_row("s1", &Value::Null);
        assert!(window.rows.is_empty());
    }

    #[test]
    fn every_output_must_hide_the_surface_but_any_can_clip_it() {
        let hidden = json!({"pid":42,"wayland_surface_id":9,"occluded":true});
        let shown = json!({"pid":42,"wayland_surface_id":9,"visible":true,"content_clipped":true});
        let other = json!({"pid":42,"wayland_surface_id":8,"visible":true});
        let mut window = holding(&[("a", hidden), ("b", shown.clone()), ("other", other)]);
        assert!(!window.decision().hidden);
        assert!(window.decision().clipped);
        let mut minimized = shown;
        minimized["minimized"] = true.into();
        window.set_row("b", &minimized);
        assert!(window.decision().hidden);
        window.set_row(
            "a",
            &json!({"pid":42,"wayland_surface_id":9,"occluded":false}),
        );
        assert!(!window.decision().hidden);
    }

    #[test]
    fn only_a_hidden_surface_suspends_an_opted_in_viewport() {
        let ctx = egui::Context::default();
        let viewport = egui::ViewportId::ROOT;
        let hidden = compositor_hidden::key(viewport);
        let suspended = || ctx.data(|d| d.get_temp::<bool>(hidden)) == Some(true);
        let owner = FollowerOwner {
            ctx: ctx.clone(),
            viewport,
        };
        let hide = Decision {
            bar_hidden: false,
            clipped: true,
            hidden: true,
        };
        owner.publish(hide);
        assert!(!suspended());
        crate::decorations::follow_occlusion(&ctx);
        owner.publish(hide);
        assert!(suspended());
        owner.publish(Decision::default());
        assert!(!suspended());
        owner.publish(hide);
        drop(owner);
        assert!(!suspended());
    }
}
