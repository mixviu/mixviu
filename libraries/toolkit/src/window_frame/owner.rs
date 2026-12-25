// SPDX-License-Identifier: MIT OR Apache-2.0
//! viud's applied decision, not a second interpretation of window placement.
use bus::native_client::{BoundedIncomingReceiver, SupervisedClient};
use raw_window_handle::{RawDisplayHandle, RawWindowHandle};
use serde_json::{Value, json};
use std::os::fd::{AsRawFd, BorrowedFd};
use std::sync::{
    Arc,
    atomic::{AtomicBool, Ordering},
};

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

use std::time::Duration;
use wayland_client::Proxy;

#[path = "../../../../vendor/eframe/src/native/compositor_hidden.rs"]
mod compositor_hidden;

pub(super) fn key(ctx: &egui::Context) -> egui::Id {
    egui::Id::unique(("toolkit.viud-content-clip", ctx.viewport_id()))
}

// Any follower exit restores client masking and painting.
struct FollowerOwner {
    ctx: egui::Context,
    viewport: egui::ViewportId,
}

impl FollowerOwner {
    // The backstop reads window rows once per second. Only a change needs
    // a second Bus round trip to verify the display before publishing it.
    async fn change(
        &self,
        surface: u32,
        rows: Option<Value>,
        server_pid: u32,
        info: impl Future<Output = Option<Value>>,
    ) -> Option<Decision> {
        // An empty map confirms an unknown surface. A failed or malformed
        // read tells us nothing, so leave the previous decision alone.
        let rows = rows.filter(Value::is_object)?;
        let next = decision(&rows, std::process::id(), surface);
        let clip = egui::Id::unique(("toolkit.viud-content-clip", self.viewport));
        let hidden = compositor_hidden::key(self.viewport);
        let unchanged = self.ctx.data(|d| {
            next.clipped == d.get_temp::<bool>(clip).unwrap_or(false)
                && next.hidden == d.get_temp::<bool>(hidden).unwrap_or(false)
        });
        if unchanged || info.await?.as_u64()? != u64::from(server_pid) {
            return None;
        }
        Some(next)
    }

    fn publish(&self, decision: Decision) {
        let key = egui::Id::unique(("toolkit.viud-content-clip", self.viewport));
        let follow = egui::Id::unique(("toolkit.follow-occlusion", self.viewport));
        let hidden = compositor_hidden::key(self.viewport);
        let repaint = self.ctx.data_mut(|d| {
            let was_hidden = d.get_temp::<bool>(hidden).unwrap_or(false);
            let hide = decision.hidden && d.get_temp::<bool>(follow) == Some(true);
            let changed = d.get_temp::<bool>(key).unwrap_or(false) != decision.clipped;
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
}

impl Drop for FollowerOwner {
    fn drop(&mut self) {
        self.clear();
    }
}

#[derive(Default)]
struct Decision {
    clipped: bool,
    hidden: bool,
}

fn decision(windows: &Value, pid: u32, surface: u32) -> Decision {
    windows
        .as_object()
        .into_iter()
        .flat_map(|rows| rows.values())
        .filter(|row| {
            row["pid"].as_u64() == Some(u64::from(pid))
                && row["wayland_surface_id"].as_u64() == Some(u64::from(surface))
        })
        .map(|row| Decision {
            clipped: row["content_clipped"] == true,
            // viud's occlusion record requires complete opaque coverage.
            hidden: row["visible"] == false || row["minimized"] == true || row["occluded"] == true,
        })
        .reduce(|a, b| Decision {
            clipped: a.clipped || b.clipped,
            hidden: a.hidden && b.hidden,
        })
        .unwrap_or_default()
}

async fn follow(
    running: &AtomicBool,
    incoming: &mut BoundedIncomingReceiver,
    mut refresh: impl AsyncFnMut(),
) {
    // The first tick is immediate. Both notifications and the backstop
    // read current state, even after an apparently successful subscription.
    let mut timer = tokio::time::interval(Duration::from_secs(1));
    timer.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    while running.load(Ordering::Acquire) {
        tokio::select! {
            event = incoming.recv() => if event.is_none() { break; },
            _ = timer.tick() => {}
        }
        refresh().await;
    }
}

async fn subscribe(client: &SupervisedClient, comp: &str) {
    let topic = format!("{comp}.props.changed");
    let limit = Duration::from_secs(2);
    let (props, noded, watch) = tokio::join!(
        tokio::time::timeout(limit, client.subscribe_topic(&topic)),
        tokio::time::timeout(limit, client.subscribe_topic("noded.props.changed")),
        tokio::time::timeout(limit, client.call(comp, "comp.props.watch", json!({}))),
    );
    if !matches!(props, Ok(Ok(_))) || !matches!(noded, Ok(Ok(_))) || !matches!(watch, Ok(Ok(_))) {
        logging::info!(
            ?props,
            ?noded,
            ?watch,
            "visibility watch incomplete, polling"
        );
    }
}

type Hook = Arc<
    dyn Fn(
            &egui::Context,
            egui::ViewportId,
            RawWindowHandle,
            RawDisplayHandle,
        ) -> Option<Arc<AtomicBool>>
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
) -> Option<Arc<AtomicBool>> {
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
    let live = Arc::new(AtomicBool::new(true));
    let running = live.clone();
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
                let comp = std::env::var("MIX_VIU_COMP_SERVICE").unwrap_or_else(|_| "comp".into());
                let mut generation = None;
                follow(&running, &mut incoming, async || {
                    if !client.is_connected() {
                        generation = None;
                        owner.clear();
                        return;
                    }
                    let current = client.connection_generation();
                    if generation != Some(current) {
                        subscribe(&client, &comp).await;
                        generation = Some(current);
                    }
                    let get = async |path: &str| {
                        tokio::time::timeout(
                            Duration::from_secs(2),
                            client.call(&comp, "comp.props.get", json!({"path":path})),
                        )
                        .await
                        .ok()
                        .and_then(Result::ok)
                    };
                    let rows = get("windows").await;
                    let info = get("info.wayland_server_pid");
                    let change = owner.change(surface, rows, server_pid, info).await;
                    if !client.is_connected() || client.connection_generation() != current {
                        owner.clear();
                    } else if let Some(state) = change {
                        owner.publish(state);
                    }
                })
                .await;
                // Release once, before close can await while a replacement
                // follower starts for the same viewport.
                drop(owner);
                client.close().await;
            });
        })
        .ok()?;
    Some(live)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test(start_paused = true)]
    async fn lost_show_notification_recovers_on_the_next_tick() {
        let ctx = egui::Context::default();
        let viewport = egui::ViewportId::ROOT;
        crate::decorations::follow_occlusion(&ctx);
        let owner = FollowerOwner {
            ctx: ctx.clone(),
            viewport,
        };
        let hidden = compositor_hidden::key(viewport);
        let (_sender, mut incoming) = bus::native_client::bounded_incoming_injector(1);
        let running = AtomicBool::new(true);
        let start = tokio::time::Instant::now();
        let mut first = true;
        follow(&running, &mut incoming, async || {
            let rows =
                json!({"a":{"pid":std::process::id(),"wayland_surface_id":9,"visible":!first}});
            let info = std::future::ready(Some(json!(42)));
            owner.publish(owner.change(9, Some(rows), 42, info).await.unwrap());
            assert_eq!(ctx.data(|d| d.get_temp::<bool>(hidden)), Some(first));
            if !first {
                running.store(false, Ordering::Release);
            }
            first = false;
        })
        .await;
        assert_eq!(start.elapsed(), Duration::from_secs(1));
    }

    #[tokio::test]
    async fn only_an_authoritative_snapshot_can_clear_a_hidden_surface() {
        let owner = FollowerOwner {
            ctx: egui::Context::default(),
            viewport: egui::ViewportId::ROOT,
        };
        crate::decorations::follow_occlusion(&owner.ctx);
        let hidden = json!({"a":{"pid":std::process::id(),"wayland_surface_id":9,"visible":false}});
        owner.publish(decision(&hidden, std::process::id(), 9));
        let unexpected = async { panic!("unchanged rows need no display lookup") };
        let same = owner.change(9, Some(hidden), 42, unexpected).await;
        assert!(same.is_none());
        let poll = |rows, info| owner.change(9, rows, 42, std::future::ready(info));
        assert!(poll(Some(json!({})), None).await.is_none());
        assert!(poll(Some(json!({})), Some(json!(41))).await.is_none());
        assert!(poll(None, Some(json!(42))).await.is_none());
        assert!(poll(Some(Value::Null), Some(json!(42))).await.is_none());
        let unknown = poll(Some(json!({})), Some(json!(42))).await.unwrap();
        assert!(!unknown.hidden && !unknown.clipped);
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
        let mut rows = json!({"s1":{"pid":42,"wayland_surface_id":9,"content_clipped":true}});
        assert!(decision(&rows, 42, 9).clipped);
        assert!(!decision(&rows, 41, 9).clipped);
        assert!(!decision(&rows, 42, 10).clipped);
        rows["s1"]["content_clipped"] = false.into();
        assert!(!decision(&rows, 42, 9).clipped);
        rows["s1"]
            .as_object_mut()
            .unwrap()
            .remove("content_clipped");
        assert!(!decision(&rows, 42, 9).clipped);
    }

    #[test]
    fn every_output_must_hide_the_surface_but_any_can_clip_it() {
        let mut rows = json!({
            "a":{"pid":42,"wayland_surface_id":9,"occluded":true},
            "b":{"pid":42,"wayland_surface_id":9,"visible":true,"content_clipped":true},
            "other":{"pid":42,"wayland_surface_id":8,"visible":true}
        });
        let mixed = decision(&rows, 42, 9);
        assert!(!mixed.hidden);
        assert!(mixed.clipped);
        rows["b"]["minimized"] = true.into();
        assert!(decision(&rows, 42, 9).hidden);
        rows["a"]["occluded"] = false.into();
        assert!(!decision(&rows, 42, 9).hidden);
        assert!(!decision(&rows, 42, 10).hidden);
    }

    #[test]
    fn only_a_hidden_matching_surface_suspends_an_opted_in_viewport() {
        let ctx = egui::Context::default();
        let viewport = egui::ViewportId::ROOT;
        let hidden = compositor_hidden::key(viewport);
        let suspended = || ctx.data(|d| d.get_temp::<bool>(hidden)) == Some(true);
        let owner = FollowerOwner {
            ctx: ctx.clone(),
            viewport,
        };
        let mut rows = json!({"s1":{"pid":42,"wayland_surface_id":9,"occluded":true}});
        owner.publish(decision(&rows, 42, 9));
        assert!(!suspended());
        crate::decorations::follow_occlusion(&ctx);
        for state in [
            json!({"occluded":true}),
            json!({"visible":false}),
            json!({"minimized":true}),
        ] {
            rows["s1"] = state;
            rows["s1"]["pid"] = json!(42);
            rows["s1"]["wayland_surface_id"] = json!(9);
            owner.publish(decision(&rows, 42, 9));
            assert!(suspended());
            owner.publish(decision(&rows, 42, 10));
            assert!(!suspended());
        }
        owner.publish(decision(&rows, 42, 9));
        drop(owner);
        assert!(!suspended());
    }
}
