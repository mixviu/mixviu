// SPDX-License-Identifier: MIT OR Apache-2.0
//! viud's applied decision, not a second interpretation of window placement.
use bus::native_client::{
    BoundedIncomingEvent, BoundedIncomingReceiver, ConnState, SupervisedClient,
};
use raw_window_handle::{RawDisplayHandle, RawWindowHandle};
use serde_json::{Value, json};
use std::os::fd::{AsRawFd, BorrowedFd};
use std::sync::{Arc, atomic::Ordering};
use std::time::Duration;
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

pub(super) fn key(ctx: &egui::Context) -> egui::Id {
    egui::Id::unique(("toolkit.viud-content-clip", ctx.viewport_id()))
}

// Any follower exit restores client masking, including failed setup and unwind.
struct FollowerOwner {
    ctx: egui::Context,
    viewport: egui::ViewportId,
}

impl FollowerOwner {
    fn set(&self, clipped: bool) {
        let key = egui::Id::unique(("toolkit.viud-content-clip", self.viewport));
        let changed = self.ctx.data_mut(|d| {
            let changed = d.get_temp::<bool>(key).unwrap_or(false) != clipped;
            d.insert_temp(key, clipped);
            changed
        });
        if changed {
            self.ctx.request_repaint_of(self.viewport);
        }
    }
}

impl Drop for FollowerOwner {
    fn drop(&mut self) {
        self.set(false);
    }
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
    window: Option<String>,
    clipped: bool,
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
            window: None,
            clipped: false,
        }
    }

    fn matches(&self, row: &Value) -> bool {
        row["pid"].as_u64() == Some(self.pid)
            && row["wayland_surface_id"].as_u64() == Some(self.surface)
    }

    fn set_row(&mut self, id: &str, row: &Value) {
        if self.matches(row) {
            self.window = Some(id.into());
            self.clipped = row["content_clipped"] == true;
        } else if self.window.as_deref() == Some(id) {
            self.window = None;
            self.clipped = false;
        }
    }

    async fn resync(&mut self, get: &mut impl AsyncFnMut(&str) -> Option<Value>) {
        if self.same_display.is_none() {
            self.same_display = get("info.wayland_server_pid")
                .await
                .and_then(|value| value.as_u64())
                .map(|pid| pid == self.server_pid);
        }
        self.window = None;
        self.clipped = false;
        // Initially we have only Wayland's per-client surface ID. Comp
        // assigns its own key and exposes no lookup by (pid, surface).
        if self.same_display == Some(true)
            && let Some(rows) = get("windows").await
            && let Some(rows) = rows.as_object()
            && let Some((id, row)) = rows.iter().find(|(_, row)| self.matches(row))
        {
            self.set_row(id, row);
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
        self.topic_seq = None;
        self.resync(get).await;
    }

    async fn event(
        &mut self,
        event: BoundedIncomingEvent,
        get: &mut impl AsyncFnMut(&str) -> Option<Value>,
    ) -> Option<bool> {
        let BoundedIncomingEvent::Command(event) = event else {
            self.topic_seq = None;
            self.resync(get).await;
            return Some(self.clipped);
        };
        if event.topic() != Some(self.topic.as_str())
            || event.header("broker_service") != self.topic.strip_suffix(".props.changed")
        {
            return None;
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
            return Some(self.clipped);
        }
        let missed = self
            .topic_seq
            .zip(sequence)
            .is_some_and(|(last, next)| last.checked_add(1) != Some(next));
        self.topic_seq = sequence;
        let body = &event.args;
        if missed || body["gap"] == true || self.same_display.is_none() {
            self.resync(get).await;
            return Some(self.clipped);
        }
        if self.same_display != Some(true) {
            return None;
        }

        let path = body["path"]
            .as_str()
            .or_else(|| event.header("path"))?
            .strip_prefix("windows.")?;
        let (id, leaf) = path.split_once('.').unwrap_or((path, ""));
        let own = self.window.as_deref() == Some(id);
        // An added row can bind an owner whose surface mapped after the read.
        let new = body.get("new");
        let added = leaf.is_empty() && new.is_some_and(|row| self.matches(row));
        if !(own || added) {
            return None;
        }
        match (leaf, new) {
            ("", Some(row)) if row.is_null() || row["content_clipped"].is_boolean() => {
                self.set_row(id, row);
            }
            ("content_clipped", Some(value)) if value.is_boolean() => {
                self.clipped = value.as_bool().unwrap_or(false);
            }
            ("pid", Some(value)) if value.is_null() || value.is_u64() => {
                if value.as_u64() != Some(self.pid) {
                    self.set_row(id, &Value::Null);
                }
            }
            ("wayland_surface_id", Some(value)) if value.is_u64() => {
                if value.as_u64() != Some(self.surface) {
                    self.set_row(id, &Value::Null);
                }
            }
            ("pid" | "wayland_surface_id" | "content_clipped" | "", _) => {
                let row = get(&format!("windows.{id}")).await.unwrap_or(Value::Null);
                self.set_row(id, &row);
            }
            _ => return None,
        }
        Some(self.clipped)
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
                    _ = follow(&client, &mut incoming, &owner, surface, server_pid) => {}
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

async fn follow(
    client: &SupervisedClient,
    incoming: &mut BoundedIncomingReceiver,
    owner: &FollowerOwner,
    surface: u32,
    server_pid: u32,
) {
    let comp = std::env::var("MIX_VIU_COMP_SERVICE").unwrap_or_else(|_| "comp".into());
    let mut window = WindowOwner::new(&comp, std::process::id(), surface, server_pid);
    let mut state = client.subscribe_state();
    let mut generation = 0;
    let mut subscribed = false;
    // These deadlines apply only to in-flight requests. Idle wakes come
    // from Bus delivery, connection state and the viewport lifetime.
    let deadline = Duration::from_secs(2);
    let mut get = async |path: &str| {
        tokio::time::timeout(
            deadline,
            client.call(&comp, "comp.props.get", json!({"path": path})),
        )
        .await
        .ok()
        .and_then(Result::ok)
    };
    loop {
        match *state.borrow_and_update() {
            ConnState::Connected => {}
            ConnState::Fatal | ConnState::ShuttingDown => return,
            ConnState::Connecting | ConnState::Disconnected => owner.set(false),
        }
        let current = client.connection_generation();
        if client.is_connected() && generation != current {
            generation = current;
            if !subscribed {
                subscribed = matches!(
                    tokio::time::timeout(deadline, client.subscribe_topic(&window.topic)).await,
                    Ok(Ok(()))
                );
            }
            let _ =
                tokio::time::timeout(deadline, client.call(&comp, "comp.props.watch", json!({})))
                    .await;
            window.publisher = None;
            window.rebind(&mut get).await;
            owner.set(
                client.is_connected()
                    && client.connection_generation() == generation
                    && window.clipped,
            );
        }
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
                if let Some(clipped) = window.event(event, &mut get).await {
                    owner.set(client.is_connected() && client.connection_generation() == generation && clipped);
                }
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

    #[derive(Default)]
    struct Props {
        requests: Vec<String>,
    }

    impl Props {
        async fn get(&mut self, path: &str) -> Option<Value> {
            self.requests.push(path.into());
            let row = json!({"pid": 42, "wayland_surface_id": 9, "content_clipped": true});
            match path {
                "info.instance" => Some(json!("instance-1")),
                "info.wayland_server_pid" => Some(json!(123)),
                "windows" => Some(json!({"s1": row})),
                "windows.s1" => Some(row),
                _ => None,
            }
        }
    }

    async fn subscribed() -> WindowOwner {
        let mut window = WindowOwner::new("comp", 42, 9, 123);
        let mut props = Props::default();
        window
            .rebind(&mut async |path: &str| props.get(path).await)
            .await;
        assert!(window.clipped);
        assert_eq!(
            props.requests,
            ["info.instance", "info.wayland_server_pid", "windows"]
        );
        window
    }

    #[tokio::test]
    async fn reconnect_to_same_compositor_keeps_the_pid() {
        let mut window = subscribed().await;
        let mut props = Props::default();
        window
            .rebind(&mut async |path: &str| props.get(path).await)
            .await;
        assert_eq!(props.requests, ["info.instance", "windows"]);
        assert!(window.clipped);
    }

    #[tokio::test]
    async fn other_window_makes_zero_requests() {
        let mut window = subscribed().await;
        let mut props = Props::default();
        window
            .event(
                event(
                    "comp.props.changed",
                    json!({"path": "windows.s10.content_clipped"}),
                ),
                &mut async |path: &str| props.get(path).await,
            )
            .await;
        assert!(props.requests.is_empty(), "{:?}", props.requests);
        assert!(window.clipped);
    }

    #[tokio::test]
    async fn noded_gap_makes_zero_requests() {
        let mut window = subscribed().await;
        let mut props = Props::default();
        window
            .event(
                event("noded.props.changed", json!({"gap": true, "lost_count": 1})),
                &mut async |path: &str| props.get(path).await,
            )
            .await;
        assert!(props.requests.is_empty(), "{:?}", props.requests);
        assert!(window.clipped);
    }

    #[tokio::test]
    async fn own_window_applies_delta_or_reads_only_its_row() {
        let mut window = subscribed().await;
        let mut props = Props::default();
        let path = "windows.s1.content_clipped";
        let clipped = window
            .event(
                event("comp.props.changed", json!({"path": path, "new": false})),
                &mut async |path: &str| props.get(path).await,
            )
            .await;
        assert!(props.requests.is_empty(), "{:?}", props.requests);
        assert_eq!(clipped, Some(false));

        let clipped = window
            .event(
                event("comp.props.changed", json!({"path": path})),
                &mut async |path: &str| props.get(path).await,
            )
            .await;
        assert_eq!(props.requests, ["windows.s1"]);
        assert_eq!(clipped, Some(true));
    }

    #[tokio::test]
    async fn gap_reads_windows_once_without_refetching_pid() {
        let mut window = subscribed().await;
        window.clipped = false;
        let mut props = Props::default();
        let clipped = window
            .event(
                event("comp.props.changed", json!({"gap": true, "lost_count": 1})),
                &mut async |path: &str| props.get(path).await,
            )
            .await;
        assert_eq!(props.requests, ["windows"]);
        assert_eq!(clipped, Some(true));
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
    #[test]
    fn only_matching_viud_surface_can_own_the_mask() {
        let mut window = WindowOwner::new("comp", 42, 9, 123);
        let mut row = json!({"pid": 42, "wayland_surface_id": 9, "content_clipped": true});
        window.set_row("s1", &row);
        assert!(window.clipped);
        row["pid"] = json!(41);
        window.set_row("s1", &row);
        assert!(!window.clipped);
        row["pid"] = json!(42);
        row["wayland_surface_id"] = json!(10);
        window.set_row("s1", &row);
        assert!(!window.clipped);
        row["wayland_surface_id"] = json!(9);
        row["content_clipped"] = json!(false);
        window.set_row("s1", &row);
        assert!(!window.clipped);
        window.set_row("s1", &Value::Null);
        assert!(window.window.is_none());
    }
}
