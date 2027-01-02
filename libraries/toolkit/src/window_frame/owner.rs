// SPDX-License-Identifier: MIT OR Apache-2.0
//! viud's applied decision, not a second interpretation of window placement.
use super::WindowFrameState;
use bus::native_client::{
    BoundedIncomingEvent, BoundedIncomingReceiver, ConnState, IncomingCommand, SupervisedClient,
};
use raw_window_handle::{RawDisplayHandle, RawWindowHandle};
use serde_json::{Value, json};
use std::collections::BTreeMap;
use std::os::fd::{AsRawFd, BorrowedFd};
use std::sync::{Arc, atomic::Ordering};
use std::time::Duration;
use tokio::sync::{Notify, mpsc};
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

// Any follower exit restores client masking and painting, including failed
// setup and unwind.
struct FollowerOwner {
    ctx: egui::Context,
    viewport: egui::ViewportId,
}

impl FollowerOwner {
    fn publish(&self, decision: Decision) {
        let key = WindowFrameState::key(self.viewport);
        let corners = WindowFrameState {
            clipped: decision.clipped,
            square: decision.square,
            bar_hidden: decision.bar_hidden,
        };
        let follow = egui::Id::unique(("toolkit.follow-occlusion", self.viewport));
        let hidden = compositor_hidden::key(self.viewport);
        let repaint = self.ctx.data_mut(|d| {
            let was_hidden = d.get_temp::<bool>(hidden).unwrap_or(false);
            let hide = decision.hidden && d.get_temp::<bool>(follow) == Some(true);
            let changed = d.get_temp::<WindowFrameState>(key).unwrap_or_default() != corners;
            d.insert_temp(key, corners);
            d.insert_temp(hidden, hide);
            let shown = crate::decorations::set_window_hidden(d, self.viewport, decision.hidden);
            !hide && (was_hidden || changed || shown)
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
    square: bool,
    hidden: bool,
}

// Identity can change one leaf at a time. Keep just these bits so that
// another client's identical surface number never prompts a lookup.
#[derive(Default)]
struct WindowRow {
    same_pid: bool,
    same_surface: bool,
    clipped: bool,
    square: bool,
    bar_hidden: bool,
    invisible: bool,
    minimized: bool,
    occluded: bool,
}

impl WindowRow {
    fn ours(&self) -> bool {
        self.same_pid && self.same_surface
    }
}

struct WindowOwner {
    topic: String,
    pid: u64,
    surface: u64,
    server_pid: u64,
    same_display: Option<bool>,
    publisher: Option<String>,
    topic_seq: Option<u64>,
    rows: BTreeMap<String, WindowRow>,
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
            publisher: None,
            topic_seq: None,
            rows: BTreeMap::new(),
            stale: false,
        }
    }

    fn set_row(&mut self, id: &str, row: &Value) {
        if !row.is_object() {
            self.rows.remove(id);
            return;
        }
        self.rows.insert(
            id.into(),
            WindowRow {
                same_pid: row["pid"].as_u64() == Some(self.pid),
                same_surface: row["wayland_surface_id"].as_u64() == Some(self.surface),
                clipped: row["content_clipped"] == true,
                square: row["square_corners"] == true,
                bar_hidden: row["title_bar"] == "hidden",
                invisible: row["visible"] == false,
                minimized: row["minimized"] == true,
                occluded: row["occluded"] == true,
            },
        );
    }

    fn decision(&self) -> Decision {
        self.rows
            .values()
            .filter(|row| row.ours())
            .map(|row| Decision {
                clipped: row.clipped,
                square: row.square,
                bar_hidden: row.bar_hidden,
                // viud's occlusion record requires complete opaque coverage.
                hidden: row.invisible || row.minimized || row.occluded,
            })
            .reduce(|a, b| Decision {
                bar_hidden: a.bar_hidden || b.bar_hidden,
                clipped: a.clipped || b.clipped,
                // A row that does not supply the mask cannot override the
                // shape of a compositor clip, even for the same surface.
                square: match (a.clipped, b.clipped) {
                    (true, false) => a.square,
                    (false, true) => b.square,
                    _ => a.square || b.square,
                },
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
                self.rows.clear();
                for (id, row) in rows {
                    self.set_row(&id, &row);
                }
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

    fn bound(&self) -> bool {
        self.rows.values().any(WindowRow::ours)
    }

    /// Reads only this surface's rows again, or the list if none is left: the
    /// row may have been added or replaced by a record that was lost.
    async fn confirm(&mut self, get: &mut impl AsyncFnMut(&str) -> Option<Value>) {
        let ids: Vec<String> = self
            .rows
            .iter()
            .filter(|(_, row)| row.ours())
            .map(|(id, _)| id.clone())
            .collect();
        for id in ids {
            self.read_row(&id, get).await;
        }
        if !self.bound() {
            self.resync(get).await;
        }
    }

    async fn rebind(&mut self, get: &mut impl AsyncFnMut(&str) -> Option<Value>) {
        // Rows from before the break say nothing about this publisher.
        self.same_display = None;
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
        if missed || body["gap"] == true || event.header("gap") == Some("true") {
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
        if leaf.is_empty() {
            // viud supplies the row on add or replacement, null on removal.
            if let Some(row) = new.filter(|v| v.is_object() || v.is_null()) {
                self.set_row(id, row);
            } else {
                self.read_row(id, get).await;
            }
            return;
        }
        let Some(row) = self.rows.get_mut(id) else {
            return;
        };
        match (leaf, new) {
            ("pid", Some(v)) if v.is_u64() || v.is_null() => {
                row.same_pid = v.as_u64() == Some(self.pid)
            }
            ("wayland_surface_id", Some(v)) if v.is_u64() || v.is_null() => {
                row.same_surface = v.as_u64() == Some(self.surface)
            }
            ("content_clipped", Some(Value::Bool(v))) => row.clipped = *v,
            ("square_corners", Some(Value::Bool(v))) => row.square = *v,
            ("title_bar", Some(v)) if v.is_string() || v.is_null() => {
                row.bar_hidden = v == "hidden";
            }
            ("visible", Some(Value::Bool(v))) => row.invisible = !*v,
            ("minimized", Some(Value::Bool(v))) => row.minimized = *v,
            ("occluded", Some(Value::Bool(v))) => row.occluded = *v,
            ("pid" | "wayland_surface_id", _) => self.read_row(id, get).await,
            (
                "title_bar" | "content_clipped" | "square_corners" | "visible" | "minimized"
                | "occluded",
                _,
            ) if row.ours() => {
                self.read_row(id, get).await;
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
    // SAFETY: the painter supplies the live handles and owns the import.
    let parent = unsafe { crate::window_parent::bind(ctx, viewport, window, display) };
    let corners = follow_window(ctx, viewport, window, display);
    #[cfg(feature = "layer")]
    {
        // SAFETY: the painter drops this guard before the wgpu surface.
        let files = unsafe { crate::file_drag::register_surface(ctx, viewport, window, display) };
        if files.is_some() {
            return Some(Box::new((files, corners, parent)));
        }
    }
    (corners.is_some() || parent.is_some()).then(|| Box::new((corners, parent)) as _)
}

fn follow_window(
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
                let client = follower_client(
                    &format!("csd-{}-{sequence}", std::process::id()),
                    &bus::client_helpers::resolve_noded_url(),
                );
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

/// Refuses requests lost to an overflow, so that no caller waits for them.
fn follower_client(name: &str, url: &str) -> SupervisedClient {
    SupervisedClient::connect_options(name, url)
        .bounded_incoming_rpc(32)
        .start()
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
    // Only noded's PEER_OUTBOUND_BUFFER can drop a tail silently. The
    // smaller client lane reports its own loss explicitly.
    const DENSE: u32 = 256;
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

// An overflow marker precedes retained records. Discard stale deltas before
// replacing the baseline, but keep this connection's requests for a reply.
fn drain_stale(incoming: &mut BoundedIncomingReceiver, generation: u64) -> Vec<IncomingCommand> {
    let mut requests = Vec::new();
    while let Some(event) = incoming.try_recv() {
        if let BoundedIncomingEvent::Command(command) = event
            && command.generation == generation
            && !command.is_topic_delivery()
            && command.id.is_some()
        {
            requests.push(command);
        }
    }
    requests
}

async fn answer(client: &SupervisedClient, command: &IncomingCommand) {
    let (rc, body) = match command.command.as_str() {
        "HELP" | "app.describe" => (0, json!(bus::CommandDescriptor::discovery())),
        _ => (
            10,
            json!({"error_code":"UNKNOWN_COMMAND","command":command.command}),
        ),
    };
    let _ = client.respond(command, rc, &body.to_string()).await;
}

/// Follow the window and answer requests side by side. Following never waits
/// for a reply: a stalled socket must not hold up the window frame.
async fn follow(
    client: &SupervisedClient,
    incoming: &mut BoundedIncomingReceiver,
    owner: &FollowerOwner,
    comp: &str,
    surface: u32,
    server_pid: u32,
) {
    let (requests, mut queue) = mpsc::channel(32);
    let replies = async {
        while let Some(request) = queue.recv().await {
            let _ = tokio::time::timeout(Duration::from_secs(2), answer(client, &request)).await;
        }
    };
    tokio::select! {
        () = track(client, incoming, &requests, owner, comp, surface, server_pid) => {}
        () = replies => {}
    }
}

async fn track(
    client: &SupervisedClient,
    incoming: &mut BoundedIncomingReceiver,
    requests: &mpsc::Sender<IncomingCommand>,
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
                if let BoundedIncomingEvent::Command(command) = &event
                    && command.generation != generation
                {
                    continue;
                }
                // With 32 replies waiting, a request goes unanswered: the
                // window comes first, and the caller has a deadline.
                let event = match event {
                    BoundedIncomingEvent::Command(command)
                        if !command.is_topic_delivery() && command.id.is_some() =>
                    {
                        let _ = requests.try_send(command);
                        continue;
                    }
                    event => event,
                };
                if matches!(event, BoundedIncomingEvent::Overflow { .. }) {
                    for request in drain_stale(incoming, generation) {
                        let _ = requests.try_send(request);
                    }
                    run = Run::default();
                } else {
                    run.record();
                }
                window.event(event, &mut get).await;
                retry.update(window.stale || !subscribed || !watching);
            }
            () = retry.due() => {}
            () = run.ended() => window.confirm(&mut get).await,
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
        answers: bool,
    }

    impl Default for Props {
        fn default() -> Self {
            Self {
                requests: Vec::new(),
                row: row(),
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
                "info.wayland_server_pid" => Some(json!(123)),
                "windows" if self.row.is_null() => Some(json!({})),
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
        assert_eq!(props.requests, ["info.wayland_server_pid", "windows"]);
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
                let client = follower_client(&name, &url);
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
        let frame = |viewport| {
            ctx.data(|d| {
                d.get_temp::<WindowFrameState>(WindowFrameState::key(viewport))
                    .unwrap_or_default()
            })
        };
        async fn wait(check: impl Fn() -> bool) {
            tokio::time::timeout(Duration::from_secs(4), async {
                while !check() {
                    tokio::time::sleep(Duration::from_millis(5)).await;
                }
            })
            .await
            .unwrap();
        }
        wait(|| frame(root).clipped && frame(child).clipped).await;
        let baseline = reads.load(Ordering::Relaxed);
        for name in ["HELP", "app.describe"] {
            let reply = comp.call("follower-9", name, json!({})).await.unwrap();
            assert_eq!(reply, json!(bus::CommandDescriptor::discovery()));
        }
        let (rc, body, _) = comp
            .call_with_headers_raw("follower-9", "example.unknown", &BTreeMap::new(), "{}")
            .await
            .unwrap();
        assert_eq!(rc, 10);
        assert_eq!(
            serde_json::from_str::<Value>(&body).unwrap()["error_code"],
            "UNKNOWN_COMMAND"
        );
        assert_eq!(reads.load(Ordering::Relaxed), baseline);
        for (path, new) in [
            ("windows.s1.title_bar", json!("hidden")),
            ("windows.s1.square_corners", json!(true)),
            ("windows.s1.content_clipped", json!(false)),
            ("windows.s2.content_clipped", json!(false)),
        ] {
            let mut message = bus::BusMessage::new();
            message.set("command", "props.changed");
            message.body = json!({"path":path,"new":new}).to_string();
            let headers = BTreeMap::from([
                ("name".into(), "comp.props.changed".into()),
                ("retain".into(), "false".into()),
            ]);
            let (rc, body, _) = comp
                .call_with_headers_raw("noded", "topic.publish", &headers, &message.to_wire())
                .await
                .unwrap();
            assert_eq!(rc, 0, "{body}");
            if path == "windows.s1.content_clipped" {
                wait(|| !frame(root).clipped).await;
                assert!(frame(child).clipped);
            }
        }
        wait(|| !frame(child).clipped).await;
        assert!(frame(root).bar_hidden && frame(root).square);
        assert!(!frame(child).bar_hidden && !frame(child).square);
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
    async fn reconnect_checks_the_display_and_replaces_the_old_mask() {
        let mut window = subscribed().await;
        let mut props = Props::default();
        props.row["content_clipped"] = json!(false);
        window
            .rebind(&mut async |path: &str| props.get(path).await)
            .await;
        assert_eq!(props.requests, ["info.wayland_server_pid", "windows"]);
        assert!(!window.decision().clipped);
    }

    #[tokio::test]
    async fn another_compositor_that_does_not_answer_leaves_the_safe_state() {
        let mut window = subscribed().await;
        let mut props = Props {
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
    async fn late_mapping_replacement_and_removal_need_no_requests() {
        let mut window = WindowOwner::new("comp", 42, 9, 123);
        let mut props = Props {
            row: Value::Null,
            ..Props::default()
        };
        window
            .rebind(&mut async |path: &str| props.get(path).await)
            .await;
        assert_eq!(props.requests, ["info.wayland_server_pid", "windows"]);
        props.requests.clear();
        let mut other = row();
        other["pid"] = json!(17);
        for (new, clipped) in [
            (row(), true),
            (other, false),
            (row(), true),
            (Value::Null, false),
        ] {
            let delta = json!({"path":"windows.s2", "new":new});
            send(&mut window, &mut props, event("comp.props.changed", delta)).await;
            assert_eq!(window.decision().clipped, clipped);
        }
        assert!(props.requests.is_empty());
    }

    #[tokio::test(start_paused = true)]
    async fn fifty_changes_to_another_window_need_no_requests_even_when_hidden() {
        let mut window = subscribed().await;
        let mut props = Props::default();
        let mut run = Run::default();
        let hide = json!({"path":"windows.s1.occluded","new":true});
        send(&mut window, &mut props, numbered(1, hide)).await;
        let mut other = row();
        other["pid"] = json!(17);
        let add = json!({"path":"windows.s10","new":other});
        send(&mut window, &mut props, numbered(2, add)).await;
        for seq in 3..53 {
            run.record();
            let delta = json!({"path":"windows.s10.wayland_surface_id","new":9 + seq % 2});
            send(&mut window, &mut props, numbered(seq, delta)).await;
        }
        assert!(window.decision().hidden && window.decision().clipped);
        assert!(tokio::time::timeout(RETRY_MAX, run.ended()).await.is_err());
        assert!(props.requests.is_empty(), "{:?}", props.requests);
    }

    #[tokio::test]
    async fn overflow_discards_older_deltas_and_reads_once() {
        let mut window = subscribed().await;
        let mut props = Props::default();
        props.row["content_clipped"] = json!(false);
        let (tx, mut rx) = bus::native_client::bounded_incoming_injector(32);
        for seq in 1..=35 {
            let delta = json!({"path":"windows.s1.content_clipped","new":seq <= 32});
            let BoundedIncomingEvent::Command(command) = numbered(seq, delta) else {
                unreachable!()
            };
            assert!(tx.try_send(command));
        }
        drop(tx);
        while let Some(event) = rx.recv().await {
            if matches!(event, BoundedIncomingEvent::Overflow { .. }) {
                assert!(drain_stale(&mut rx, 1).is_empty());
            }
            send(&mut window, &mut props, event).await;
        }
        assert_eq!(rx.overflow_count(), 3);
        assert_eq!(props.requests, ["windows"]);
        assert!(!window.decision().clipped);
    }

    #[test]
    fn overflow_keeps_only_requests_of_the_live_connection() {
        let (tx, mut rx) = bus::native_client::bounded_incoming_injector(32);
        for (generation, id) in [(1, Some("old")), (2, None), (2, Some("live"))] {
            let BoundedIncomingEvent::Command(mut command) = numbered(1, json!({})) else {
                unreachable!()
            };
            command.generation = generation;
            if id.is_some() {
                command.command = "HELP".into();
                command.id = id.map(Into::into);
                command.headers.clear();
            }
            assert!(tx.try_send(command));
        }
        let kept = drain_stale(&mut rx, 2);
        assert_eq!(kept.len(), 1);
        assert_eq!(kept[0].id.as_deref(), Some("live"));
    }

    #[tokio::test]
    async fn a_check_after_a_lost_record_finds_the_row_and_its_mask() {
        let mut window = WindowOwner::new("comp", 42, 9, 123);
        let mut props = Props {
            row: Value::Null,
            ..Props::default()
        };
        window
            .rebind(&mut async |path: &str| props.get(path).await)
            .await;
        assert!(!window.bound());
        // The record that added the row was lost.
        props = Props::default();
        window
            .confirm(&mut async |path: &str| props.get(path).await)
            .await;
        assert_eq!(props.requests, ["windows"]);
        assert!(window.bound() && window.decision().clipped);
        // The record that ended the clip was lost; the window is visible.
        props = Props::default();
        props.row["content_clipped"] = json!(false);
        window
            .confirm(&mut async |path: &str| props.get(path).await)
            .await;
        assert_eq!(props.requests, ["windows.s1"]);
        assert!(!window.decision().clipped);
        props.requests.clear();
        let unmapped = json!({"path":"windows.s1.wayland_surface_id","new":null});
        send(
            &mut window,
            &mut props,
            event("comp.props.changed", unmapped),
        )
        .await;
        assert!(!window.bound());
        assert!(props.requests.is_empty());
    }

    #[tokio::test]
    async fn other_window_and_unread_leaves_make_zero_requests() {
        let mut window = subscribed().await;
        let mut props = Props::default();
        for path in [
            "windows.s10.content_clipped",
            "windows.s10.square_corners",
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
    async fn a_shape_delta_alone_repaints_without_a_read() {
        let mut window = subscribed().await;
        let mut props = Props::default();
        let ctx = egui::Context::default();
        let owner = FollowerOwner {
            ctx: ctx.clone(),
            viewport: egui::ViewportId::ROOT,
        };
        owner.publish(window.decision());
        assert!(
            !WindowFrameState::of(&ctx).square,
            "older rows omit the shape"
        );
        let wakes = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let observed = wakes.clone();
        ctx.set_request_repaint_callback(move |request| {
            assert_eq!(request.viewport_id, egui::ViewportId::ROOT);
            observed.fetch_add(1, Ordering::Relaxed);
        });
        for square in [true, true, false] {
            for _ in 0..3 {
                ctx.run_ui(egui::RawInput::default(), |_| {})
                    .drop_without_applying_deltas();
            }
            let before = WindowFrameState::of(&ctx);
            wakes.store(0, Ordering::Relaxed);
            let delta = json!({"path": "windows.s1.square_corners", "new": square});
            send(&mut window, &mut props, event("comp.props.changed", delta)).await;
            owner.publish(window.decision());
            let after = WindowFrameState::of(&ctx);
            assert!(before.clipped && after.clipped);
            assert_eq!(after.square, square);
            assert_eq!(wakes.load(Ordering::Relaxed), usize::from(before != after));
        }
        assert!(props.requests.is_empty());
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
        assert!(props.requests.is_empty());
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
        let root_key = WindowFrameState::key(egui::ViewportId::ROOT);
        let child_key = WindowFrameState::key(viewport);
        let corners = WindowFrameState {
            clipped: true,
            square: true,
            bar_hidden: true,
        };
        ctx.data_mut(|d| {
            d.insert_temp(root_key, corners);
            d.insert_temp(child_key, corners);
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
        let child = ctx.data(|d| d.get_temp::<WindowFrameState>(child_key));
        assert_eq!(child, Some(WindowFrameState::default()));
        assert_eq!(WindowFrameState::of(&ctx), corners);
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
        let shown = json!({
            "pid":42,"wayland_surface_id":9,"visible":true,
            "content_clipped":true,"square_corners":true
        });
        let other = json!({"pid":42,"wayland_surface_id":8,"visible":true});
        let mut window = holding(&[("a", hidden), ("b", shown.clone()), ("other", other)]);
        assert!(!window.decision().hidden);
        assert!(window.decision().clipped);
        assert!(window.decision().square);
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
    fn a_non_clipping_row_cannot_square_the_mask() {
        let mut square = row();
        square["square_corners"] = json!(true);
        square["content_clipped"] = json!(false);
        let window = holding(&[("s1", row()), ("s2", square)]);
        assert!(window.decision().clipped);
        assert!(!window.decision().square);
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
            square: false,
            hidden: true,
        };
        assert!(!crate::decorations::window_hidden(&ctx));
        owner.publish(hide);
        assert!(!suspended());
        assert!(
            crate::decorations::window_hidden(&ctx),
            "known without the opt-in, which only decides about painting"
        );
        assert_eq!(crate::decorations::times_shown(&ctx), 0);
        // Shown again without the opt-in: an app that rests needs a pass.
        for _ in 0..12 {
            ctx.run_ui(egui::RawInput::default(), |_| {})
                .drop_without_applying_deltas();
        }
        assert!(!ctx.has_requested_repaint());
        owner.publish(Decision {
            hidden: false,
            ..hide
        });
        assert!(ctx.has_requested_repaint());
        assert_eq!(crate::decorations::times_shown(&ctx), 1);
        owner.publish(hide);
        crate::decorations::follow_occlusion(&ctx);
        owner.publish(hide);
        assert!(suspended());
        owner.publish(Decision::default());
        assert!(!suspended());
        assert!(!crate::decorations::window_hidden(&ctx));
        owner.publish(hide);
        drop(owner);
        assert!(!suspended());
        assert!(!crate::decorations::window_hidden(&ctx));
    }
}
