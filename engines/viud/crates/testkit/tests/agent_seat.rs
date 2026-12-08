// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright 2026 Mark Constable <mc@mixos.dev>
//! Real registry filtering, without a GPU, settingsd or a session desktop.
use comp_model::agent_seat::{self, Policy};
use std::{
    os::unix::net::{UnixListener, UnixStream},
    process::{Command, Stdio},
    time::{Duration, Instant},
};
use testkit::Harness;
use wayland_client::{
    Connection, Dispatch, QueueHandle,
    protocol::{wl_compositor, wl_registry, wl_seat, wl_surface},
};
use wayland_protocols_wlr::layer_shell::v1::client::{
    zwlr_layer_shell_v1::{self, ZwlrLayerShellV1},
    zwlr_layer_surface_v1::{self, ZwlrLayerSurfaceV1},
};

#[derive(Default)]
struct Registry {
    seats: Vec<(wl_seat::WlSeat, String)>,
    globals: Vec<(u32, String, u32)>,
}
impl Dispatch<wl_registry::WlRegistry, ()> for Registry {
    fn event(
        state: &mut Self,
        registry: &wl_registry::WlRegistry,
        event: wl_registry::Event,
        _: &(),
        _: &Connection,
        qh: &QueueHandle<Self>,
    ) {
        if let wl_registry::Event::Global {
            name,
            interface,
            version,
        } = event
        {
            state.globals.push((name, interface.clone(), version));
            if interface == "wl_seat" {
                state
                    .seats
                    .push((registry.bind(name, version.min(7), qh, ()), String::new()));
            }
        }
    }
}
wayland_client::delegate_noop!(Registry: ignore wl_compositor::WlCompositor);
wayland_client::delegate_noop!(Registry: ignore wl_surface::WlSurface);
wayland_client::delegate_noop!(Registry: ignore ZwlrLayerShellV1);
impl Dispatch<ZwlrLayerSurfaceV1, ()> for Registry {
    fn event(
        _: &mut Self,
        layer: &ZwlrLayerSurfaceV1,
        event: zwlr_layer_surface_v1::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let zwlr_layer_surface_v1::Event::Configure { serial, .. } = event {
            layer.ack_configure(serial);
        }
    }
}
impl Dispatch<wl_seat::WlSeat, ()> for Registry {
    fn event(
        state: &mut Self,
        seat: &wl_seat::WlSeat,
        event: wl_seat::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let wl_seat::Event::Name { name } = event {
            state.seats.iter_mut().find(|row| &row.0 == seat).unwrap().1 = name;
        }
    }
}

#[test]
fn registry_child() {
    // The socket is supplied as a positional argument after libtest's --skip,
    // avoiding another environment policy or runtime configuration mechanism.
    let args: Vec<_> = std::env::args().collect();
    let Some(path) = args
        .iter()
        .find_map(|arg| arg.strip_prefix("agent-seat-socket="))
    else {
        return;
    };
    let conn = Connection::from_socket(UnixStream::connect(path).unwrap()).unwrap();
    let mut queue = conn.new_event_queue::<Registry>();
    let registry = conn.display().get_registry(&queue.handle(), ());
    let mut state = Registry::default();
    queue.roundtrip(&mut state).unwrap();
    queue.roundtrip(&mut state).unwrap();
    println!("INITIAL_SEATS={}", state.seats.len());
    let mut layers = Vec::new();
    let mut surfaces = Vec::new();
    if args.iter().any(|arg| arg == "agent-seat-layer") {
        let find = |name: &str| {
            state
                .globals
                .iter()
                .find(|(_, interface, _)| interface == name)
                .unwrap()
                .0
        };
        let compositor: wl_compositor::WlCompositor =
            registry.bind(find("wl_compositor"), 4, &queue.handle(), ());
        let shell: ZwlrLayerShellV1 =
            registry.bind(find("zwlr_layer_shell_v1"), 1, &queue.handle(), ());
        for _ in 0..2 {
            let surface = compositor.create_surface(&queue.handle(), ());
            let layer = shell.get_layer_surface(
                &surface,
                None,
                zwlr_layer_shell_v1::Layer::Top,
                "example-panel".into(),
                &queue.handle(),
                (),
            );
            layer.set_size(64, 32);
            surface.commit();
            layers.push(layer);
            surfaces.push(surface);
            queue.roundtrip(&mut state).unwrap();
            queue.roundtrip(&mut state).unwrap();
        }
    }
    let names: Vec<_> = state.seats.iter().map(|row| row.1.as_str()).collect();
    println!("SEATS={}", names.join(","));
    for layer in layers {
        layer.destroy();
    }
    for surface in surfaces {
        surface.destroy();
    }
    queue.roundtrip(&mut state).unwrap();
}

#[test]
fn external_clients_only_see_the_opted_in_seat() {
    let mut harness = Harness::new();
    assert_eq!(harness.client.seat_count(), 2, "in-process exception");
    let path = std::env::temp_dir().join(format!("agent-seat-{}.sock", std::process::id()));
    let listener = UnixListener::bind(&path).unwrap();
    listener.set_nonblocking(true).unwrap();
    let exe = std::env::current_exe().unwrap();
    let decisions = harness.wire.state.seat.agent_clients.clone();
    let initial_clients = decisions.lock().unwrap().len();
    for (allowed, shell) in [(false, false), (true, false), (false, true), (true, true)] {
        agent_seat::install(Policy {
            allow: if allowed {
                vec![exe.file_name().unwrap().to_str().unwrap().into()]
            } else {
                vec![]
            },
            ..Default::default()
        });
        let mut command = Command::new(&exe);
        command
            .args(["--exact", "registry_child", "--nocapture", "--skip"])
            .arg(format!("agent-seat-socket={}", path.display()));
        if shell {
            command.args(["--skip", "agent-seat-layer"]);
        }
        let mut child = command
            .stdout(Stdio::piped())
            .stderr(Stdio::inherit())
            .spawn()
            .unwrap();
        let deadline = Instant::now() + Duration::from_secs(10);
        loop {
            match listener.accept() {
                Ok((stream, _)) => {
                    harness.attach_external(stream);
                    break;
                }
                Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {
                    assert!(Instant::now() < deadline, "child never connected");
                    std::thread::sleep(Duration::from_millis(1));
                }
                Err(error) => panic!("accept: {error}"),
            }
        }
        loop {
            harness.pump();
            if child.try_wait().unwrap().is_some() {
                break;
            }
            assert!(Instant::now() < deadline, "child hung");
            std::thread::sleep(Duration::from_millis(1));
        }
        let output = child.wait_with_output().unwrap();
        assert!(output.status.success());
        let text = String::from_utf8(output.stdout).unwrap();
        assert!(
            text.contains(if allowed {
                "INITIAL_SEATS=2\n"
            } else {
                "INITIAL_SEATS=1\n"
            }),
            "{text}"
        );
        let expected = if allowed || shell {
            "SEATS=seat0,agent"
        } else {
            "SEATS=seat0"
        };
        assert!(text.contains(&format!("{expected}\n")), "{text}");
        assert_eq!(
            harness
                .client
                .state
                .globals
                .iter()
                .filter(|(_, interface, _)| interface == "wl_seat")
                .count(),
            2,
            "another client's late seat must not be announced to this registry"
        );
        // Pump EOF without fetching another registry: disconnect itself must
        // retire the cached decision, even if no more clients ever connect.
        while decisions.lock().unwrap().len() != initial_clients {
            harness.pump();
            assert!(Instant::now() < deadline, "disconnected decision retained");
        }
        harness.pump();
        assert!(
            harness.wire.state.seat.agent_shell_globals.is_empty(),
            "disconnected shell global retained"
        );
    }
    agent_seat::install(Policy::default());
    std::fs::remove_file(path).unwrap();
}
