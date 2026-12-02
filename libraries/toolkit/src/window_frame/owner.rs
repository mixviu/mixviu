// SPDX-License-Identifier: MIT OR Apache-2.0
//! viud's applied decision, not a second interpretation of window placement.
use bus::native_client::SupervisedClient;
use raw_window_handle::{HasDisplayHandle, HasWindowHandle, RawDisplayHandle, RawWindowHandle};
use serde_json::{Value, json};
use std::sync::Arc;
use std::time::Duration;
use wayland_client::Proxy;

pub(super) fn key(ctx: &egui::Context) -> egui::Id {
    egui::Id::unique(("toolkit.viud-content-clip", ctx.viewport_id()))
}

fn decision(windows: &Value, pid: u32, surface: u32) -> bool {
    windows
        .as_object()
        .into_iter()
        .flat_map(|rows| rows.values())
        .any(|row| {
            row["pid"].as_u64() == Some(u64::from(pid))
                && row["wayland_surface_id"].as_u64() == Some(u64::from(surface))
                && row["content_clipped"] == true
        })
}

pub(super) fn install(
    ctx: &egui::Context,
    window: &Arc<impl HasWindowHandle + HasDisplayHandle + Send + Sync + 'static>,
) {
    let Ok(handle) = window.window_handle() else {
        return;
    };
    let RawWindowHandle::Wayland(handle) = handle.as_raw() else {
        return;
    };
    // The raw handle is owned by winit and remains valid for this synchronous
    // id lookup. No socket read or event dispatch occurs here.
    let surface = unsafe {
        wayland_client::backend::ObjectId::from_ptr(
            wayland_client::protocol::wl_surface::WlSurface::interface(),
            handle.surface.as_ptr().cast(),
        )
    };
    let Ok(surface) = surface else {
        return;
    };
    let surface = surface.protocol_id();
    let Ok(display) = window.display_handle() else {
        return;
    };
    let RawDisplayHandle::Wayland(display) = display.as_raw() else {
        return;
    };
    // Borrow winit’s display only to duplicate its poll fd for SO_PEERCRED.
    // Never read or dispatch this connection, including socket hand-offs.
    let backend = unsafe {
        wayland_backend::client::Backend::from_foreign_display(display.display.as_ptr().cast())
    };
    let Ok(socket) = backend.poll_fd().try_clone_to_owned() else {
        return;
    };
    let ctx = ctx.clone();
    let key = key(&ctx);
    let viewport = ctx.viewport_id();
    let window = Arc::downgrade(window);
    let _ = std::thread::Builder::new()
        .name("corner-owner".into())
        .spawn(move || {
            let Ok(runtime) = tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
            else {
                return;
            };
            runtime.block_on(async move {
                let socket = std::os::unix::net::UnixStream::from(socket);
                let Ok(socket) = tokio::net::UnixStream::from_std(socket) else {
                    return;
                };
                let Some(server_pid) = socket.peer_cred().ok().and_then(|peer| peer.pid()) else {
                    return;
                };
                drop(socket); // duplicated fd only; winit still owns its display

                let client = SupervisedClient::connect_options(
                    &format!("toolkit-corners-{}-{surface}", std::process::id()),
                    &bus::client_helpers::resolve_noded_url(),
                )
                .bounded_incoming(32)
                .start();
                let Some(mut incoming) = client.incoming_bounded() else {
                    return;
                };
                let comp = std::env::var("MIX_VIU_COMP_SERVICE").unwrap_or_else(|_| "comp".into());
                let mut connected = false;
                let mut refresh = true;
                while window.upgrade().is_some() {
                    if client.is_connected() && (refresh || !connected) {
                        if !connected {
                            let _ = tokio::time::timeout(
                                Duration::from_secs(2),
                                client.subscribe_topic("noded.props.changed"),
                            )
                            .await;
                            let _ = tokio::time::timeout(
                                Duration::from_secs(2),
                                client.call(&comp, "comp.props.watch", json!({})),
                            )
                            .await;
                        }
                        let info = tokio::time::timeout(
                            Duration::from_secs(2),
                            client.call(
                                &comp,
                                "comp.props.get",
                                json!({"path":"info.wayland_server_pid"}),
                            ),
                        )
                        .await;
                        let same_display = info
                            .ok()
                            .and_then(Result::ok)
                            .is_some_and(|path| path.as_u64() == Some(server_pid as u64));
                        let reply = tokio::time::timeout(
                            Duration::from_secs(2),
                            client.call(&comp, "comp.props.get", json!({"path":"windows"})),
                        )
                        .await;
                        let reply_ok = matches!(&reply, Ok(Ok(_)));
                        let clipped = reply.ok().and_then(Result::ok).is_some_and(|rows| {
                            same_display && decision(&rows, std::process::id(), surface)
                        });
                        let changed = ctx.data_mut(|d| {
                            let changed = d.get_temp::<bool>(key) != Some(clipped);
                            d.insert_temp(key, clipped);
                            changed
                        });
                        if changed {
                            ctx.request_repaint_of(viewport);
                        }
                        refresh = !reply_ok;
                    }
                    connected = client.is_connected();
                    if !connected {
                        let changed = ctx.data_mut(|d| {
                            let changed = d.get_temp::<bool>(key) == Some(true);
                            d.insert_temp(key, false);
                            changed
                        });
                        if changed { ctx.request_repaint_of(viewport); }
                    }
                    tokio::select! {
                        event = incoming.recv() => {
                            refresh = true;
                            if event.is_none() { break; }
                        }
                        _ = tokio::time::sleep(Duration::from_secs(1)) => {}
                    }
                }
                client.close().await;
            });
        });
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn only_matching_viud_surface_can_own_the_mask() {
        let mut rows = json!({"s1":{"pid":42,"wayland_surface_id":9,"content_clipped":true}});
        assert!(decision(&rows, 42, 9));
        assert!(!decision(&rows, 41, 9));
        assert!(!decision(&rows, 42, 10));
        rows["s1"]["content_clipped"] = false.into();
        assert!(!decision(&rows, 42, 9));
        assert!(!decision(
            &json!({"s1":{"pid":42,"wayland_surface_id":9}}),
            42,
            9
        ));
    }
}
