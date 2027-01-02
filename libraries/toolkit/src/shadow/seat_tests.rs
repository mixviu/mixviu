// SPDX-License-Identifier: MIT OR Apache-2.0
//! A Wayland window with the two seats viud offers viu, without KWin shadows.
use super::*;
use crate::menu::{self, Entry, Row};
use std::os::unix::net::UnixStream;
use wayland_client::protocol::{wl_pointer, wl_seat};
use wayland_server::{
    Client, DataInit, Display, DisplayHandle, GlobalDispatch, New, protocol as s,
};

#[derive(Default)]
struct Server {
    surface: Option<s::wl_surface::WlSurface>,
    pointers: Vec<(&'static str, s::wl_pointer::WlPointer)>,
}

impl GlobalDispatch<s::wl_seat::WlSeat, &'static str> for Server {
    fn bind(
        _: &mut Self,
        _: &DisplayHandle,
        _: &Client,
        id: New<s::wl_seat::WlSeat>,
        name: &&'static str,
        init: &mut DataInit<'_, Self>,
    ) {
        let seat = init.init(id, *name);
        seat.capabilities(s::wl_seat::Capability::Pointer);
        seat.name((*name).into());
    }
}

impl GlobalDispatch<s::wl_compositor::WlCompositor, ()> for Server {
    fn bind(
        _: &mut Self,
        _: &DisplayHandle,
        _: &Client,
        id: New<s::wl_compositor::WlCompositor>,
        _: &(),
        init: &mut DataInit<'_, Self>,
    ) {
        init.init(id, ());
    }
}

macro_rules! requests {
    ($kind:ty, $data:ty, |$server:ident, $req:ident, $data_ref:ident, $init:ident| $body:block) => {
        impl wayland_server::Dispatch<$kind, $data> for Server {
            fn request(
                $server: &mut Self,
                _: &Client,
                _: &$kind,
                $req: <$kind as wayland_server::Resource>::Request,
                $data_ref: &$data,
                _: &DisplayHandle,
                $init: &mut DataInit<'_, Self>,
            ) $body
        }
    };
}
requests!(
    s::wl_seat::WlSeat,
    &'static str,
    |server, req, name, init| {
        if let s::wl_seat::Request::GetPointer { id } = req {
            server.pointers.push((*name, init.init(id, ())));
        }
    }
);
requests!(
    s::wl_compositor::WlCompositor,
    (),
    |server, req, _data, init| {
        if let s::wl_compositor::Request::CreateSurface { id } = req {
            server.surface = Some(init.init(id, ()));
        }
    }
);
requests!(s::wl_pointer::WlPointer, (), |_s, _r, _d, _i| {});
requests!(s::wl_surface::WlSurface, (), |_s, _r, _d, _i| {});

// Like winit, deliver the events of both seats without a seat label.
#[derive(Default)]
struct Host(Vec<egui::Event>);
const ZOOM: f32 = 1.5;
delegate_noop!(Host: ignore wl_compositor::WlCompositor);
delegate_noop!(Host: ignore wl_surface::WlSurface);
delegate_noop!(Host: ignore wl_callback::WlCallback);
delegate_noop!(Host: ignore wl_seat::WlSeat);

impl Dispatch<wl_registry::WlRegistry, ()> for Host {
    fn event(
        _: &mut Self,
        registry: &wl_registry::WlRegistry,
        event: wl_registry::Event,
        _: &(),
        _: &Connection,
        qh: &QueueHandle<Self>,
    ) {
        if let wl_registry::Event::Global {
            name, interface, ..
        } = event
        {
            match interface.as_str() {
                "wl_compositor" => {
                    let comp: wl_compositor::WlCompositor = registry.bind(name, 1, qh, ());
                    comp.create_surface(qh, ());
                }
                "wl_seat" => {
                    let seat: wl_seat::WlSeat = registry.bind(name, 5, qh, ());
                    seat.get_pointer(qh, ());
                }
                _ => {}
            }
        }
    }
}

impl Dispatch<wl_pointer::WlPointer, ()> for Host {
    fn event(
        host: &mut Self,
        _: &wl_pointer::WlPointer,
        event: wl_pointer::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        use wl_pointer::Event::*;
        host.0.push(match event {
            Motion {
                surface_x,
                surface_y,
                ..
            }
            | Enter {
                surface_x,
                surface_y,
                ..
            } => egui::Event::PointerMoved(egui::pos2(
                surface_x as f32 / ZOOM,
                surface_y as f32 / ZOOM,
            )),
            Leave { .. } => egui::Event::PointerGone,
            _ => return,
        });
    }
}

#[test]
fn seat_choice_follows_activity_on_the_shared_display() {
    exercise(&["seat0", "agent"]);
}

#[test]
fn seat_choice_on_a_single_seat_without_viud_names() {
    exercise(&["default"]);
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum Step {
    Draw,
    Open,
    Return,
    Enter,
    Ahead,
    Coalesce,
    Leave,
}

fn exercise(names: &[&'static str]) {
    use Step::*;
    use wayland_server::Resource;

    let mut server = Server::default();
    let mut display = Display::new().unwrap();
    let mut dh = display.handle();
    dh.create_global::<Server, s::wl_compositor::WlCompositor, _>(1, ());
    for &name in names {
        dh.create_global::<Server, s::wl_seat::WlSeat, _>(5, name);
    }
    let (socket, client) = UnixStream::pair().unwrap();
    dh.insert_client(socket, Arc::new(())).unwrap();
    let window = Connection::from_socket(client).unwrap();
    let mut host = Host::default();
    let mut events = window.new_event_queue::<Host>();
    let _registry = window.display().get_registry(&events.handle(), ());
    // SAFETY: window outlives the toolkit queue and all its proxies.
    let guest = Connection::from_backend(unsafe {
        wayland_backend::client::Backend::from_foreign_display(window.backend().display_ptr())
    });
    let mut queue = guest.new_event_queue::<Globals>();
    let _registry = guest.display().get_registry(&queue.handle(), ());
    guest.display().sync(&queue.handle(), ());
    let mut globals = Globals::default();
    let ctx = egui::Context::default();
    ctx.set_zoom_factor(ZOOM);
    let owner = egui::Id::unique("test menu");
    let entries = ["First", "Last"].map(|id| Entry::Row(Row::command(id, id, None, true)));
    let mut pass = |moves: &[(&str, egui::Pos2)], step: Step| {
        for &(seat, pos) in moves {
            let pos = pos.to_vec2() * ZOOM;
            for (_, pointer) in server.pointers.iter().filter(|(name, _)| *name == seat) {
                let surface = server.surface.as_ref().unwrap();
                if step == Enter {
                    pointer.enter(1, surface, pos.x.into(), pos.y.into());
                } else if step == Leave && seat == "agent" {
                    pointer.leave(3, surface);
                } else {
                    if step == Coalesce {
                        pointer.motion(1, 0.0, 0.0);
                    }
                    pointer.motion(2, pos.x.into(), pos.y.into());
                }
                pointer.frame();
            }
        }
        // Only the host reads. Its sync makes even an idle step readable.
        window.display().sync(&events.handle(), ());
        window.flush().unwrap();
        display.dispatch_clients(&mut server).unwrap();
        display.flush_clients().unwrap();
        window.prepare_read().unwrap().read().unwrap();
        events.dispatch_pending(&mut host).unwrap();
        if step == Coalesce {
            host.0.remove(0);
        }
        if step == Return {
            host.0.push(egui::Event::Key {
                key: egui::Key::Enter,
                physical_key: None,
                pressed: true,
                repeat: false,
                modifiers: egui::Modifiers::NONE,
            });
        }
        let raw = egui::RawInput {
            events: std::mem::take(&mut host.0),
            ..Default::default()
        };
        let surface = server.surface.as_ref().map_or(0, |s| s.id().protocol_id());
        if step == Ahead {
            globals.begin_input(&mut queue, &ctx, &egui::RawInput::default(), surface);
        }
        globals.begin_input(&mut queue, &ctx, &raw, surface);
        let mut pick = None;
        ctx.run_ui(raw, |ui| {
            let anchor = (step == Open).then_some(egui::Pos2::ZERO);
            pick = pick
                .take()
                .or_else(|| menu::context_over(ui, owner, anchor, &entries));
        })
        .drop_without_applying_deltas();
        pick
    };
    for _ in 0..4 {
        pass(&[], Draw);
    }
    pass(&[], Open);
    let rows = menu::context_rows(&ctx, owner);
    let first = rows[0].1.center();
    let last = rows[1].1.center();
    pass(&[(names[0], first)], Enter);
    assert_eq!(pass(&[], Return).as_deref(), Some("First"));
    if names.len() == 1 {
        return;
    }
    pass(&[], Open);
    pass(&[("agent", first)], Enter);
    let person = ("seat0", last);
    let agent = ("agent", first + egui::Vec2::X);
    pass(&[person], Draw);
    pass(&[agent], Draw);
    assert_eq!(pass(&[], Return).as_deref(), Some("Last"));
    pass(&[], Open);
    pass(&[person, agent], Draw);
    assert!(pass(&[], Return).is_none());
    pass(&[person, ("agent", last)], Draw);
    assert!(pass(&[], Return).is_none());
    pass(&[agent, person], Draw);
    assert_eq!(pass(&[], Return).as_deref(), Some("Last"));
    for (step, moves) in [
        (Ahead, &[person][..]),
        (Coalesce, &[person]),
        (Leave, &[person, agent]),
    ] {
        pass(&[], Open);
        pass(moves, step);
        assert_eq!(pass(&[], Return).as_deref(), Some("Last"), "{step:?}");
    }
}
